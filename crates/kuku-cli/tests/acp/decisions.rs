//! Decisions must reach the waiting action and let the active prompt finish.

use std::fs;
use std::path::Path;

use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use serde_json::{Value, json};

use super::messages;
use super::peer::{Peer, assert_output, configure, mock, results, tool};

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

fn sdk_options(root: &Path) -> kuku::SessionOptions {
    let config = kuku::config::load_config(&root.join("config.toml"))
        .unwrap()
        .resolve()
        .unwrap();
    kuku::SessionOptions::new(root.join("work"), root.join("data"), config)
}

#[tokio::test]
async fn reopen_checks_both_saved_workspaces_before_replay_or_dispatch() {
    use kuku::permission::PermissionMode;
    use kuku::{AgentConfig, Input, InputOutcome, Session};

    let (root, server) = fixture().await;
    let cwd = root.path().join("work").canonicalize().unwrap();
    let other = root.path().join("other");
    fs::create_dir(&other).unwrap();
    fs::write(cwd.join("marker.txt"), "requested marker").unwrap();
    fs::write(other.join("marker.txt"), "foreign marker").unwrap();
    mock(
        &server,
        PATH,
        |r| contains(r, "stage the pending ACP write"),
        tool(
            "write",
            "write_file",
            json!({"path":"pending","content":"never","brief":"write file"}),
        ),
    )
    .await;
    let read = mock(
        &server,
        PATH,
        |r| results(r).is_empty() && contains(r, "read the marker"),
        tool("read", "read_file", json!({"path":"marker.txt"})),
    )
    .await;
    let answer = mock(
        &server,
        PATH,
        |r| result_contains(r, "requested marker") && !contains(r, "foreign marker"),
        json!({"content":"correct workspace"}),
    )
    .await;
    let mut client = Peer::start(
        root.path(),
        &["--workspace", cwd.to_str().unwrap(), "--read-only"],
    )
    .await;
    for (workspace, pending) in [(&other, false), (&other, true), (&cwd, false)] {
        let mut options = sdk_options(root.path());
        options.permission_mode = PermissionMode::Ask;
        let session = Session::open(options).await.unwrap();
        let settings = |dir: &Path| AgentConfig {
            workspace: Some(dir.to_owned()),
            ..Default::default()
        };
        session
            .create_agent("create", "main", settings(workspace))
            .unwrap();
        if pending {
            let receipt = session
                .send(Input::new("input", "main", "stage the pending ACP write"))
                .unwrap();
            let outcome = tokio::time::timeout(
                super::common::SESSION_EVENT_TIMEOUT,
                session.wait_for_input(&receipt),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(matches!(outcome, InputOutcome::Waiting { .. }));
            session
                .configure_agent("next", "main", settings(&cwd))
                .unwrap();
            let main = session.agent("main").unwrap();
            assert_eq!(main.config.workspace.as_ref(), Some(&cwd));
            assert_eq!(
                main.active_config.unwrap().workspace,
                Some(other.canonicalize().unwrap())
            );
        }
        session.close().await.unwrap();
        let id = json!(session.id());
        for method in ["session/load", "session/resume"] {
            client
                .request(method, json!({"cwd":cwd,"sessionId":id,"mcpServers":[]}))
                .await;
            if workspace != &cwd {
                let frame = client.receive().await;
                assert_eq!(frame["error"]["code"], -32602, "{frame}");
                assert!(
                    frame["error"]["message"]
                        .as_str()
                        .unwrap()
                        .contains("workspace")
                );
                assert!(client.updates.is_empty());
                client.prompt(&id, "read the marker").await;
                client.expect_error(-32002).await;
            } else {
                client.response().await;
                if method == "session/resume" {
                    client.prompt(&id, "read the marker").await;
                    assert_eq!(client.response().await["stopReason"], "end_turn");
                    assert_eq!(
                        messages(&client, &id, "agent_message_chunk"),
                        "correct workspace"
                    );
                }
                client.call("session/close", json!({"sessionId":id})).await;
            }
        }
    }
    client.close().await;
    read.assert_hits_async(1).await;
    answer.assert_hits_async(1).await;
}

#[tokio::test]
async fn resumed_prompt_reports_a_blocked_delegation_without_restarting_the_worker() {
    use kuku::{AgentConfig, AgentStatus, Input, Session};
    use tokio::sync::Notify;
    use tokio::time::{Duration, timeout};

    static STARTED: Notify = Notify::const_new();
    let (root, server) = fixture().await;
    let cwd = root.path().join("work");
    let worker = server
        .mock_async(|when, then| {
            when.method(POST).path(PATH).matches(|request| {
                let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
                if body["model"] != "second" {
                    return false;
                }
                STARTED.notify_one();
                true
            });
            then.delay(Duration::from_secs(60)).status(500);
        })
        .await;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty() && contains(r, "delegate the check"),
        tool(
            "assign",
            "delegate",
            json!({
                "name":"worker","task":"check the build","connection":"local","model":"second"
            }),
        ),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| !results(r).is_empty(),
        json!({"content":"Waiting for the check"}),
    )
    .await;
    let live = Session::open(sdk_options(root.path())).await.unwrap();
    live.create_agent("create", "main", AgentConfig::default())
        .unwrap();
    live.send(Input::new("input", "main", "delegate the check"))
        .unwrap();
    timeout(super::common::SESSION_EVENT_TIMEOUT, STARTED.notified())
        .await
        .unwrap();
    assert_eq!(
        live.wait_for_agent("main").await.unwrap().status,
        AgentStatus::Waiting
    );
    assert!(live.foreground_wait("main").unwrap().is_none());
    // A crash leaves only the journal prefix through the in-flight request.
    let path = live.events_path();
    let bytes = fs::metadata(path).unwrap().len();
    live.close().await.unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_len(bytes)
        .unwrap();

    let mut client = Peer::start(root.path(), &[]).await;
    let id = json!(live.id());
    client
        .call(
            "session/resume",
            json!({"cwd":cwd,"sessionId":id,"mcpServers":[]}),
        )
        .await;
    client.prompt(&id, "report progress").await;
    let response = client.receive().await;
    let progress = messages(&client, &id, "agent_message_chunk");
    client.close().await;
    assert_eq!(response["error"]["code"], -32603, "{response}");
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("blocked"),
        "{response}"
    );
    assert_eq!(progress, "Waiting for the check");
    worker.assert_hits_async(1).await;
    assert_eq!(
        Session::read_view(path, "worker").unwrap().snapshot.status,
        AgentStatus::Interrupted
    );
}

#[tokio::test]
async fn only_output_length_interruptions_return_max_tokens_with_one_copy_of_the_text() {
    let (root, server) = fixture().await;
    let mut client = Peer::start(root.path(), &[]).await;
    for reason in ["length", "invalid_response"] {
        let sse = super::common::openai_sse_response(json!({
            "choices":[{"message":{"content":"Partial reply ✓"},"finish_reason":reason}]
        }));
        let reply = server
            .mock_async(|when, then| {
                when.method(POST).path(PATH);
                then.status(200)
                    .header("content-type", "text/event-stream")
                    .body(sse);
            })
            .await;
        let session = new_session(&mut client, root.path()).await;
        client.prompt(&session, "Give a long reply").await;
        if reason == "length" {
            assert_eq!(client.response().await["stopReason"], "max_tokens");
        } else {
            client.expect_error(-32603).await;
        }
        assert_eq!(
            messages(&client, &session, "agent_message_chunk"),
            "Partial reply ✓"
        );
        reply.assert_hits_async(1).await;
        reply.delete_async().await;
    }
    client.close().await;
}

#[tokio::test]
async fn eof_bounds_output_drain_when_the_peer_stops_reading() {
    let (root, _server) = fixture().await;
    let config = kuku::config::load_config(&root.path().join("config.toml"))
        .unwrap()
        .resolve()
        .unwrap();
    let agent = kuku_acp::Agent::new(root.path().join("data"), config);
    let (output, _unread) = tokio::io::duplex(1);
    let input = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n";
    let error = tokio::time::timeout(
        super::common::SESSION_EVENT_TIMEOUT,
        kuku_acp::serve(agent, &input[..], output),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);

    // Keep the real stdout pipe open and unread. A large response ID forces
    // a blocking stdio write even though the peer has already closed stdin.
    let mut client = Peer::start(root.path(), &[]).await;
    let request = json!({"jsonrpc":"2.0","id":"x".repeat(4 * 1024 * 1024),"method":"unknown"});
    client.send_line(&format!("{request}\n")).await;
    assert_eq!(client.close_status().await.code(), Some(1));
}

#[tokio::test]
async fn a_failed_retry_releases_the_prompt_and_withdraws_the_queued_input() {
    let (root, server) = fixture().await;
    let config = root.path().join("config.toml");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!(
            r#"{original}
[model.temporary.test]
think = "off"
[provider.temporary]
format = "openai-chat"
base_url = "{}"
api_key = "temporary"
"#,
            server.url("/decisions")
        ),
    )
    .unwrap();
    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    let select = |model: &str| json!({"sessionId":session,"configId":"model","value":model});
    client
        .call("session/set_config_option", select("model.temporary.test"))
        .await;
    client.close().await;

    // Reopening keeps the Agent's explicit route. Its setup now fails before
    // a Step can admit the second prompt as steering input.
    fs::write(config, original).unwrap();
    let mut client = Peer::start(root.path(), &[]).await;
    client
        .call(
            "session/resume",
            json!({
                "cwd":root.path().join("work"), "mcpServers":[], "sessionId":session
            }),
        )
        .await;
    for text in ["original prompt", "withdraw this prompt"] {
        client.prompt(&session, text).await;
        client.expect_error(-32603).await;
    }
    client
        .call("session/set_config_option", select("model.local.first"))
        .await;
    let restored = mock(
        &server,
        PATH,
        |r| !contains(r, "withdraw this prompt"),
        json!({"content":"Recovered"}),
    )
    .await;
    client.prompt(&session, "continue after repair").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    client.close().await;
    assert!(restored.hits_async().await > 0);
}

#[tokio::test]
async fn command_approval_and_replay_show_the_command_and_its_literal_arguments() {
    let (root, server) = fixture().await;
    let args = super::common::shell_args("echo api_key=acp-echo-fixture");
    let start = mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool("command", "run_command", args.clone()),
    )
    .await;
    let finish = mock(
        &server,
        PATH,
        |r| result_contains(r, "api_key=acp-echo-fixture"),
        json!({"content":"Printed"}),
    )
    .await;
    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Print the fixture value").await;
    let request = client.permission(&session, "acp-echo-fixture").await;
    let approval = &request["params"]["toolCall"];
    let check_command = |call: &Value| {
        assert_eq!(call["kind"], "execute");
        let input = &call["rawInput"];
        assert_eq!(input["program"], args["program"]);
        assert_eq!(input["args"], args["args"]);
        let command = input["command"].as_str().unwrap();
        assert!(
            command.contains(args["program"].as_str().unwrap()),
            "{command}"
        );
        assert!(
            command.contains("echo api_key=acp-echo-fixture"),
            "{command}"
        );
    };
    check_command(approval);
    client.select(&request, "allow_once").await;
    let response = client.response().await;
    assert_eq!(response["stopReason"], "end_turn");
    assert_eq!(response["usage"]["inputTokens"], 200);
    assert_eq!(response["usage"]["outputTokens"], 20);
    assert_eq!(response["usage"]["totalTokens"], 220);
    let check_activity = |client: &Peer| {
        let usage: Vec<_> = client
            .updates
            .iter()
            .filter(|p| p["sessionId"] == session && p["update"]["sessionUpdate"] == "usage_update")
            .map(|p| (&p["update"]["used"], &p["update"]["size"]))
            .collect();
        assert_eq!(json!(usage), json!([[100, 65536], [100, 65536]]));
        let (call, result) = client.tool_pair(&session, "execute", "completed");
        assert_eq!(call["toolCallId"], approval["toolCallId"]);
        check_command(call);
        assert_eq!(result["rawOutput"]["exitCode"], 0);
        assert_output(result, "api_key=acp-echo-fixture");
    };
    check_activity(&client);
    client
        .call("session/close", json!({"sessionId":session}))
        .await;
    client
        .call(
            "session/load",
            json!({
                "sessionId":session,"cwd":root.path().join("work"),"mcpServers":[]
            }),
        )
        .await;
    check_activity(&client);
    client.close().await;
    start.assert_hits_async(1).await;
    finish.assert_hits_async(1).await;
}

#[tokio::test]
async fn foreground_script_continues_after_its_write_is_approved() {
    let (root, server) = fixture().await;
    let cwd = root.path().join("work").canonicalize().unwrap();
    fs::write(cwd.join("source.txt"), "saved").unwrap();
    let code = r#"
        const input = await tools.read_file({path:"source.txt"});
        await tools.write_file({path:"script.txt",content:input.raw_text});
        return "script resumed";
    "#;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool(
            "script",
            "run_js",
            json!({"code":code,"title":"Copy the source file"}),
        ),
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
    let file = cwd.join("script.txt");
    assert!(!file.exists());
    client.select(&request, "allow_once").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert_eq!(messages(&client, &session, "agent_message_chunk"), "Saved");
    assert_eq!(fs::read_to_string(&file).unwrap(), "saved");
    let approval = &request["params"]["toolCall"];
    assert_eq!(approval["kind"], "edit");
    let check_activity = |client: &Peer| {
        let (script, result) = client.tool_pair(&session, "other", "completed");
        assert_eq!(script["rawInput"]["code"], code);
        assert!(
            script["title"]
                .as_str()
                .unwrap()
                .contains("Copy the source file")
        );
        assert_output(result, "script resumed");
        let (read, _) = client.tool_pair(&session, "read", "completed");
        let (write, _) = client.tool_pair(&session, "edit", "completed");
        assert_ne!(read["toolCallId"], script["toolCallId"]);
        assert_ne!(write["toolCallId"], script["toolCallId"]);
        assert_ne!(write["toolCallId"], read["toolCallId"]);
        for child in [read, write] {
            assert_eq!(
                child["_meta"]["kuku.dev/parentToolCallId"],
                script["toolCallId"]
            );
        }
        assert_eq!(write["toolCallId"], approval["toolCallId"]);
        assert_eq!(write["rawInput"]["content"], "saved");
        assert_eq!(write["locations"][0]["path"], json!(file));
        assert_eq!(read["locations"][0]["path"], json!(cwd.join("source.txt")));
    };
    check_activity(&client);
    client.close().await;
    fs::write(&file, "external edit").unwrap();
    let mut client = Peer::start(root.path(), &[]).await;
    client
        .call(
            "session/load",
            json!({"sessionId":session,"cwd":cwd,"mcpServers":[]}),
        )
        .await;
    check_activity(&client);
    assert_eq!(fs::read_to_string(&file).unwrap(), "external edit");
    client.close().await;
}

#[tokio::test]
async fn dismissing_a_script_approval_reports_the_reason_without_running_the_write() {
    let (root, server) = fixture().await;
    let code = r#"await tools.write_file({path:"skipped.txt",content:"never"});"#;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool("script", "run_js", json!({"code":code})),
    )
    .await;
    let finish = mock(
        &server,
        PATH,
        |r| result_contains(r, "approval request was cancelled"),
        json!({"content":"Skipped"}),
    )
    .await;
    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client
        .prompt(&session, "Write a file from JavaScript")
        .await;
    let request = client.permission(&session, "skipped.txt").await;
    client
        .reply(&request, json!({"outcome":{"outcome":"cancelled"}}))
        .await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    client.close().await;
    finish.assert_hits_async(1).await;
    assert!(!root.path().join("work/skipped.txt").exists());
}

#[tokio::test]
async fn expired_script_approval_cannot_block_or_answer_the_next_request() {
    let (root, server) = fixture().await;
    let code = r#"await tools.write_file({path:"expired.txt",content:"never"});"#;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool("expired", "run_js", json!({"code":code,"timeout":2})),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| results(r).len() == 1,
        tool(
            "next",
            "write_file",
            json!({"path":"next.txt","content":"never","brief":"write next file"}),
        ),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| matches!(results(r).as_slice(), [_, next] if next["content"].to_string().contains("denied")),
        json!({"content":"Second write declined"}),
    )
    .await;

    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Try the two writes").await;
    let expired = client.permission(&session, "expired.txt").await;
    let cancel = client.receive().await;
    assert_eq!(cancel["method"], "$/cancel_request");
    assert_eq!(cancel["params"]["requestId"], expired["id"]);
    let next = client.permission(&session, "next.txt").await;
    assert_ne!(expired["id"], next["id"]);
    client.select(&expired, "allow_once").await;
    client.select(&next, "reject_once").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    client.close().await;
    assert!(!root.path().join("work/expired.txt").exists());
    assert!(!root.path().join("work/next.txt").exists());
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
        |r| {
            result_contains(r, "denied")
                && contains(r, "follow-up delivery")
                && !contains(r, "withdrawn follow-up")
                && !contains(r, "disconnected follow-up")
        },
        json!({"content":"Handled follow-up"}),
    )
    .await;

    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Create pending.txt").await;
    let original = client.permission(&session, "pending.txt").await;
    client.close().await;

    let load = json!({"sessionId":session,"cwd":root.path().join("work"),"mcpServers":[]});
    let mut client = Peer::start(root.path(), &[]).await;
    client.call("session/load", load.clone()).await;
    client.prompt(&session, "disconnected follow-up").await;
    client.permission(&session, "pending.txt").await;
    client.close().await;

    let mut client = Peer::start(root.path(), &[]).await;
    client.call("session/load", load).await;
    // Cancelling a queued prompt withdraws only that delivery. Its callback
    // must not authorize the earlier Turn after a new prompt takes over.
    client.prompt(&session, "withdrawn follow-up").await;
    let abandoned = client.permission(&session, "pending.txt").await;
    client.cancel(&session).await;
    assert_eq!(client.response().await["stopReason"], "cancelled");
    client.prompt(&session, "Check follow-up delivery").await;
    let pending = client.permission(&session, "pending.txt").await;
    assert_ne!(pending["id"], abandoned["id"]);
    client.select(&abandoned, "allow_once").await;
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
            "question":"Which zone?","options":["local","UTC","local"],"required":required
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

fn has_zone_reply(request: &HttpMockRequest) -> bool {
    // UTC also appears in the original tool arguments.
    contains(request, r#"\nUTC\n</kuku_question_reply>"#)
        || contains(request, r#"\ncustom-zone\n</kuku_question_reply>"#)
}

async fn required_zone_mocks(server: &MockServer) -> (httpmock::Mock<'_>, httpmock::Mock<'_>) {
    let asked = mock(server, PATH, |r| results(r).is_empty(), question(true)).await;
    mock(
        server,
        PATH,
        |r| result_contains(r, "pending") && !has_zone_reply(r),
        json!({"content":"Waiting for a choice"}),
    )
    .await;
    let answered = mock(
        server,
        PATH,
        has_zone_reply,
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
            json!({"action":"accept","content":{"answer_other":"custom-zone"}}),
        )
        .await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert!(messages(&client, &session, "agent_message_chunk").ends_with("Choice recorded"));
    client.close().await;
    assert_eq!(asked.hits_async().await, 1);
    assert_eq!(answered.hits_async().await, 1);
}

#[tokio::test]
async fn form_offers_choices_and_free_text_and_only_delivers_valid_answers() {
    let (root, server) = fixture().await;
    let (_, answered) = required_zone_mocks(&server).await;
    let mut client =
        Peer::with_capabilities(root.path(), &[], json!({"elicitation":{"form":{}}})).await;
    let cases = [
        (json!({"action":"accept","content":{"answer":"UTC"}}), true),
        (
            json!({"action":"accept","content":{"answer":"local","answer_other":"custom-zone"}}),
            true,
        ),
        (
            json!({"action":"accept","content":{"answer":"UTC","answer_other":" "}}),
            true,
        ),
        (
            json!({"action":"accept","content":{"answer":"unlisted"}}),
            false,
        ),
        (
            json!({"action":"accept","content":{"answer_other":" "}}),
            false,
        ),
        (
            json!({"action":"decline","content":{"answer":"UTC"}}),
            false,
        ),
        (
            json!({"action":"cancel","content":{"answer_other":"custom-zone"}}),
            false,
        ),
    ];
    for (reply, delivered) in cases {
        let session = ask_for_zone(&mut client, root.path(), true).await;
        let form = client.receive().await;
        assert_eq!(form["method"], "elicitation/create", "{form}");
        let params = &form["params"];
        assert_eq!(params["sessionId"], session);
        assert_eq!(params["mode"], "form");
        assert_eq!(params["message"], "Which zone?");
        let schema = &params["requestedSchema"];
        assert!(schema.get("required").is_none());
        let choice = &schema["properties"]["answer"];
        assert_eq!(choice["type"], "string");
        assert_eq!(choice["enum"], json!(["local", "UTC"]));
        assert!(choice.get("default").is_none());
        assert!(choice.get("description").is_none());
        assert_eq!(schema["properties"]["answer_other"]["type"], "string");
        client.reply(&form, reply).await;
        if delivered {
            assert_eq!(client.response().await["stopReason"], "end_turn");
            assert!(
                messages(&client, &session, "agent_message_chunk").ends_with("Choice recorded")
            );
        } else {
            assert_eq!(client.response().await["stopReason"], "cancelled");
        }
    }
    client.close().await;
    assert_eq!(answered.hits_async().await, 3);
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
            Some(json!({"action":"accept","content":{"answer_other":"custom-zone"}})),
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

#[tokio::test]
async fn script_approval_survives_promotion_and_a_second_prompt_with_its_own_approval() {
    let (root, server) = fixture().await;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool(
            "script",
            "run_js",
            json!({
                "background":true,
                "code":r#"
                await tools.write_file({path:"background.txt",content:"approved"});
                await tools.write_file({path:"later.txt",content:"confirmed"});
            "#
            }),
        ),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| results(r).len() == 1 && !contains(r, "second task"),
        json!({"content":"Started"}),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| results(r).len() == 1 && contains(r, "second task"),
        tool(
            "direct",
            "write_file",
            json!({"path":"foreground.txt","content":"never","brief":"write another file"}),
        ),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| results(r).len() == 2 && contains(r, "denied"),
        json!({"content":"Declined"}),
    )
    .await;

    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Start a script").await;
    let background = client.permission(&session, "background.txt").await;
    // Wait for actual promotion, not a guessed sleep interval.
    assert_eq!(client.response().await["stopReason"], "end_turn");
    client.prompt(&session, "A second task").await;
    let foreground = client.permission(&session, "foreground.txt").await;
    assert_ne!(foreground["id"], background["id"]);
    client.select(&background, "allow_once").await;
    client.select(&background, "allow_once").await;
    let later = client.permission(&session, "later.txt").await;
    client.select(&later, "allow_once").await;
    client.select(&foreground, "reject_once").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    client.wait_for_job().await;
    client.close().await;
    assert_eq!(
        fs::read_to_string(root.path().join("work/background.txt")).unwrap(),
        "approved"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("work/later.txt")).unwrap(),
        "confirmed"
    );
    assert!(!root.path().join("work/foreground.txt").exists());
}

#[tokio::test]
async fn idle_script_can_ask_again_and_close_with_an_unanswered_request() {
    let (root, server) = fixture().await;
    let code = r#"
        await tools.write_file({path:"first.txt",content:"approved"});
        try { await tools.write_file({path:"second.txt",content:"never"}); } catch {}
        await tools.write_file({path:"third.txt",content:"never"});
    "#;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool("script", "run_js", json!({"background":true,"code":code})),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| !results(r).is_empty(),
        json!({"content":"Started"}),
    )
    .await;
    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Start a script").await;
    let first = client.permission(&session, "first.txt").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    client.select(&first, "allow_once").await;
    let second = client.permission(&session, "second.txt").await;
    client.select(&second, "reject_once").await;
    let third = client.permission(&session, "third.txt").await;
    client
        .request("session/close", json!({"sessionId":session}))
        .await;
    let cancel = client.receive().await;
    assert_eq!(cancel["method"], "$/cancel_request");
    assert_eq!(cancel["params"]["requestId"], third["id"]);
    client.select(&third, "allow_once").await;
    client.response().await;
    client.close().await;
    let cwd = root.path().join("work");
    assert_eq!(
        fs::read_to_string(cwd.join("first.txt")).unwrap(),
        "approved"
    );
    assert!(!cwd.join("second.txt").exists());
    assert!(!cwd.join("third.txt").exists());
}

#[tokio::test]
async fn background_script_publishes_the_final_read_after_the_prompt_and_on_load() {
    let (root, server) = fixture().await;
    let cwd = root.path().join("work");
    fs::write(cwd.join("late.txt"), "observed after promotion").unwrap();
    let code = r#"
        await new Promise(resolve => setTimeout(resolve, 1500));
        const file = await tools.read_file({path:"late.txt"});
        return file.raw_text;
    "#;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool(
            "async",
            "run_js",
            json!({"code":code,"background":true,"title":"Inspect later"}),
        ),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| !results(r).is_empty(),
        json!({"content":"Started"}),
    )
    .await;
    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Run in background").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    client.wait_for_job().await;
    let check = |client: &Peer| {
        let (parent, end) = client.tool_pair(&session, "other", "completed");
        assert!(end["rawOutput"]["jobId"].is_string());
        let (read, result) = client.tool_pair(&session, "read", "completed");
        assert_eq!(
            read["_meta"]["kuku.dev/parentToolCallId"],
            parent["toolCallId"]
        );
        assert_output(result, "observed after promotion");
        read["toolCallId"].clone()
    };
    let read = check(&client);
    client
        .call("session/close", json!({"sessionId":session}))
        .await;
    client
        .call(
            "session/load",
            json!({"sessionId":session,"cwd":cwd,"mcpServers":[]}),
        )
        .await;
    assert_eq!(check(&client), read);
    client.close().await;
}

#[tokio::test]
async fn script_edit_uses_verified_file_text_for_the_diff_without_changing_the_vm_reply() {
    let (root, server) = fixture().await;
    let cwd = root.path().join("work");
    fs::write(cwd.join("note.txt"), "first\nbefore\nlast\n").unwrap();
    let code = r#"
        await tools.read_file({path:"note.txt"});
        const edit = await tools.edit_file({path:"note.txt",old_text:"before",new_text:"after"});
        return ("raw_text_after" in edit) ? "unexpected reply" : "edit complete";
    "#;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool(
            "edit",
            "run_js",
            json!({"code":code,"title":"Change one line"}),
        ),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| result_contains(r, "edit complete"),
        json!({"content":"Edited"}),
    )
    .await;
    let mut client = Peer::start(root.path(), &[]).await;
    let session = new_session(&mut client, root.path()).await;
    client.prompt(&session, "Edit the file").await;
    let request = client.permission(&session, "note.txt").await;
    client.select(&request, "allow_once").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    let (_, result) = client.tool_pair(&session, "edit", "completed");
    let diff = &result["content"][1];
    assert_eq!(diff["type"], "diff", "{result}");
    assert_eq!(diff["oldText"], "first\nbefore\nlast\n");
    assert_eq!(diff["newText"], "first\nafter\nlast\n");
    client.close().await;
}
