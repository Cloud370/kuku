//! Decisions must reach the waiting action and let the active prompt finish.

use std::fs;
use std::path::Path;

use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use serde_json::{Value, json};

use super::messages;
use super::peer::{Peer, configure, mock, results, tool};

const PATH: &str = "/decisions/chat/completions";

async fn fixture() -> (tempfile::TempDir, MockServer) {
    let root = tempfile::tempdir().unwrap();
    let server = MockServer::start_async().await;
    configure(root.path(), &server.url("/decisions"));
    (root, server)
}

async fn new_session(client: &mut Peer, root: &Path) -> Value {
    let new = client
        .call(
            "session/new",
            json!({"cwd":root.join("work"),"mcpServers":[]}),
        )
        .await;
    new["sessionId"].clone()
}

fn contains(request: &HttpMockRequest, text: &str) -> bool {
    String::from_utf8_lossy(request.body.as_deref().unwrap()).contains(text)
}

fn result_contains(request: &HttpMockRequest, text: &str) -> bool {
    matches!(results(request).as_slice(), [result] if result["content"].to_string().contains(text))
}

#[tokio::test]
async fn foreground_script_continues_after_its_write_is_approved() {
    let (root, server) = fixture().await;
    let code =
        r#"await tools.write_file({path:"script.txt",content:"saved"}); return "script resumed";"#;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool("script", "run_js", json!({"code":code})),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| result_contains(r, "script resumed"),
        json!({"content":"Saved"}),
    )
    .await;

    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client
        .prompt(&session, "Write a file from JavaScript")
        .await;
    let request = client.permission(&session, "script.txt").await;
    assert_eq!(
        request["params"]["toolCall"]["rawInput"]["content"],
        "saved"
    );
    let file = root.path().join("work/script.txt");
    assert!(!file.exists());
    client.select(&request, "allow_once").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert_eq!(messages(&client, &session, "agent_message_chunk"), "Saved");
    assert_eq!(fs::read_to_string(file).unwrap(), "saved");
    client.close().await;
}

#[tokio::test]
async fn new_prompt_after_eof_can_reject_the_original_write_and_continue() {
    let (root, server) = fixture().await;
    let write = tool(
        "write",
        "write_file",
        json!({"path":"pending.txt","content":"never","brief":"create file"}),
    );
    let first = mock(&server, PATH, |r| results(r).is_empty(), write).await;
    // The new message can join the resumed Turn or start the next one.
    mock(
        &server,
        PATH,
        |r| result_contains(r, "denied") && !contains(r, "follow-up delivery"),
        json!({"content":"Write denied"}),
    )
    .await;
    let follow = mock(
        &server,
        PATH,
        |r| result_contains(r, "denied") && contains(r, "follow-up delivery"),
        json!({"content":"Handled follow-up"}),
    )
    .await;

    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Create pending.txt").await;
    let original = client.permission(&session, "pending.txt").await;
    client.close().await;

    let mut client = Peer::start(root.path(), &[]).await;
    client
        .call(
            "session/load",
            json!({
                "sessionId":session,"cwd":root.path().join("work"),"mcpServers":[]
            }),
        )
        .await;
    client.prompt(&session, "Check follow-up delivery").await;
    let pending = client.permission(&session, "pending.txt").await;
    let old = &original["params"]["toolCall"];
    let new = &pending["params"]["toolCall"];
    assert_eq!(new["toolCallId"], old["toolCallId"]);
    assert_eq!(new["rawInput"], old["rawInput"]);
    client.select(&pending, "reject_once").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert!(messages(&client, &session, "agent_message_chunk").ends_with("Handled follow-up"));
    client.close().await;
    assert!(!root.path().join("work/pending.txt").exists());
    assert_eq!(first.hits_async().await, 1);
    assert_eq!(follow.hits_async().await, 1);
}

fn question(required: bool) -> Value {
    tool(
        "question",
        "ask_user",
        json!({
            "question":"Which zone?","options":["local","UTC"],"required":required
        }),
    )
}

async fn ask_for_zone(client: &mut Peer, root: &Path, required: bool) -> Value {
    let session = new_session(client, root).await;
    client.prompt(&session, "Choose the report time zone").await;
    // Ask mode gates the session action separately from the user's answer.
    let permission = client.permission(&session, "ask_user").await;
    assert_eq!(
        permission["params"]["toolCall"]["rawInput"]["required"],
        required
    );
    client.select(&permission, "allow_once").await;
    session
}

#[tokio::test]
async fn optional_question_finishes_after_approval_without_a_form() {
    let (root, server) = fixture().await;
    mock(&server, PATH, |r| results(r).is_empty(), question(false)).await;
    mock(
        &server,
        PATH,
        |r| result_contains(r, "pending"),
        json!({"content":"Report ready"}),
    )
    .await;
    let mut client =
        Peer::with_capabilities(root.path(), &[], json!({"elicitation":{"form":{}}})).await;
    let session = ask_for_zone(&mut client, root.path(), false).await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert_eq!(
        messages(&client, &session, "agent_message_chunk"),
        "Report ready"
    );
    client.close().await;
}

async fn required_zone_mocks(server: &MockServer) -> (httpmock::Mock<'_>, httpmock::Mock<'_>) {
    let asked = mock(server, PATH, |r| results(r).is_empty(), question(true)).await;
    mock(
        server,
        PATH,
        |r| result_contains(r, "pending") && !contains(r, "custom-zone"),
        json!({"content":"Waiting for a choice"}),
    )
    .await;
    let answered = mock(
        server,
        PATH,
        |r| contains(r, "custom-zone"),
        json!({"content":"Choice recorded"}),
    )
    .await;
    (asked, answered)
}

#[tokio::test]
async fn form_after_eof_uses_a_new_callback_for_the_same_question() {
    let (root, server) = fixture().await;
    let (asked, answered) = required_zone_mocks(&server).await;
    let forms = json!({"elicitation":{"form":{}}});
    let mut client = Peer::with_capabilities(root.path(), &[], forms.clone()).await;
    let session = ask_for_zone(&mut client, root.path(), true).await;
    let original = client.receive().await;
    assert_eq!(original["method"], "elicitation/create");
    client.close().await;

    let mut client = Peer::with_capabilities(root.path(), &[], forms).await;
    client
        .call(
            "session/resume",
            json!({"sessionId":session,"cwd":root.path().join("work"),"mcpServers":[]}),
        )
        .await;
    client.prompt(&session, "Resume the report").await;
    let pending = client.receive().await;
    assert_eq!(pending["method"], "elicitation/create");
    assert_eq!(pending["params"], original["params"]);
    assert_ne!(pending["id"], original["id"]);
    client.reply(&original, json!({"action":"decline"})).await;
    client
        .reply(
            &pending,
            json!({"action":"accept","content":{"answer":"custom-zone"}}),
        )
        .await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert!(messages(&client, &session, "agent_message_chunk").ends_with("Choice recorded"));
    client.close().await;
    assert_eq!(asked.hits_async().await, 1);
    assert_eq!(answered.hits_async().await, 1);
}

#[tokio::test]
async fn form_answer_continues_the_prompt_and_decline_cancels_it() {
    let (root, server) = fixture().await;
    let (_, answered) = required_zone_mocks(&server).await;
    let mut client =
        Peer::with_capabilities(root.path(), &[], json!({"elicitation":{"form":{}}})).await;
    for accept in [true, false] {
        let session = ask_for_zone(&mut client, root.path(), true).await;
        let form = client.receive().await;
        assert_eq!(form["method"], "elicitation/create", "{form}");
        let params = &form["params"];
        assert_eq!(params["sessionId"], session);
        assert_eq!(params["mode"], "form");
        assert_eq!(params["message"], "Which zone?");
        assert_eq!(
            params["requestedSchema"]["properties"]["answer"]["type"],
            "string"
        );
        if accept {
            client
                .reply(
                    &form,
                    json!({"action":"accept","content":{"answer":"custom-zone"}}),
                )
                .await;
            assert_eq!(client.response().await["stopReason"], "end_turn");
            assert!(
                messages(&client, &session, "agent_message_chunk").ends_with("Choice recorded")
            );
        } else {
            client.reply(&form, json!({"action":"decline"})).await;
            assert_eq!(client.response().await["stopReason"], "cancelled");
        }
    }
    client.close().await;
    assert_eq!(answered.hits_async().await, 1);
}

#[tokio::test]
async fn retried_prompt_can_answer_decline_or_cancel_the_original_question() {
    let (root, server) = fixture().await;
    let asked = mock(&server, PATH, |r| results(r).is_empty(), question(true)).await;
    let failed = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(PATH)
                .matches(|r| result_contains(r, "pending") && !contains(r, "Resume the report"));
            then.status(400)
                .header("content-type", "application/json")
                .json_body(
                    json!({"error":{"type":"invalid_request_error","message":"fixture failure"}}),
                );
        })
        .await;
    let resumed = mock(
        &server,
        PATH,
        |r| contains(r, "Resume the report") && !contains(r, "custom-zone"),
        json!({"content":"Waiting for a choice"}),
    )
    .await;
    let answered = mock(
        &server,
        PATH,
        |r| contains(r, "custom-zone"),
        json!({"content":"Choice recorded"}),
    )
    .await;

    let mut client =
        Peer::with_capabilities(root.path(), &[], json!({"elicitation":{"form":{}}})).await;
    let cases = [
        (
            Some(json!({"action":"accept","content":{"answer":"custom-zone"}})),
            "end_turn",
        ),
        (Some(json!({"action":"decline"})), "cancelled"),
        (Some(json!({"action":"cancel"})), "cancelled"),
        (None, "cancelled"),
    ];
    let count = cases.len();
    for (reply, expected) in cases {
        let session = ask_for_zone(&mut client, root.path(), true).await;
        client.expect_error(-32603).await;
        client.prompt(&session, "Resume the report").await;
        let form = client.receive().await;
        assert_eq!(form["method"], "elicitation/create", "{form}");
        assert_eq!(form["params"]["sessionId"], session);
        assert_eq!(form["params"]["message"], "Which zone?");
        if let Some(reply) = reply {
            client.reply(&form, reply).await;
        } else {
            client.cancel(&session).await;
        }
        assert_eq!(client.response().await["stopReason"], expected);
    }
    client.close().await;
    assert_eq!(asked.hits_async().await, count);
    assert_eq!(failed.hits_async().await, count);
    assert_eq!(resumed.hits_async().await, count);
    assert_eq!(answered.hits_async().await, 1);
}

#[tokio::test]
async fn text_only_client_receives_a_direct_question_instead_of_a_form_wait() {
    let (root, server) = fixture().await;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty() && contains(r, "Ask for decisions in your reply"),
        question(true),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| result_contains(r, "denied"),
        json!({"content":"Which zone?"}),
    )
    .await;
    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Choose the report time zone").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert_eq!(
        messages(&client, &session, "agent_message_chunk"),
        "Which zone?"
    );
    client.close().await;
}
