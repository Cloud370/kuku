//! Independent wire peer. Exercise insertion, execution and background work
//! as three distinct lifetimes, without a host-specific adapter.
use super::peer::{Peer, configure, mock, results, tool};
use httpmock::MockServer;
use serde_json::{Value, json};

const PATH: &str = "/v2/chat/completions";

async fn fixture() -> (tempfile::TempDir, MockServer, Peer, Value) {
    let root = tempfile::tempdir().unwrap();
    let server = MockServer::start_async().await;
    configure(root.path(), &server.url("/v2"));
    let mut peer = Peer::v2(root.path()).await;
    let result = peer
        .call(
            "session/new",
            json!({"cwd":root.path().join("work"),
        "configOptions":[{"type":"id","configId":"model","value":"model.local.first"}]}),
        )
        .await;
    assert_eq!(result["configOptions"][0]["configId"], "model");
    (root, server, peer, result["sessionId"].clone())
}

async fn idle(peer: &mut Peer, reason: &str) {
    let idle = peer
        .until_update(|u| u["state"] == "idle" && u["stopReason"].is_string())
        .await;
    assert_eq!(idle["stopReason"], reason, "{:?}", peer.updates);
}

async fn permission(peer: &mut Peer) -> Value {
    let request = peer.receive().await;
    assert_eq!(request["method"], "session/request_permission", "{request}");
    assert!(request["params"]["title"].is_string());
    assert_eq!(request["params"]["subject"]["type"], "tool_call");
    assert!(request["params"]["subject"]["toolCall"]["toolCallId"].is_string());
    assert!(
        peer.updates
            .iter()
            .any(|p| p["update"]["state"] == "requires_action")
    );
    request
}

#[tokio::test]
async fn insertion_and_replay_use_the_same_ids_across_connections() {
    let (root, server, mut peer, sid) = fixture().await;
    let model = mock(&server, PATH, |_| true, json!({"content":"Only once"})).await;
    let prompt =
        json!({"sessionId":sid,"idempotencyKey":"key","prompt":[{"type":"text","text":"Hello"}]});
    let ack = peer.call("session/prompt", prompt.clone()).await;
    assert!(ack["messageId"].is_string());
    assert!(ack.get("stopReason").is_none());
    assert!(
        peer.updates
            .iter()
            .any(|p| p["update"]["state"] == "running")
    );
    assert_eq!(
        peer.updates.last().unwrap()["update"]["messageId"],
        ack["messageId"]
    );
    idle(&mut peer, "end_turn").await;
    let reply = peer
        .updates
        .iter()
        .find(|p| p["update"]["sessionUpdate"] == "agent_message_chunk")
        .unwrap()["update"]["messageId"]
        .clone();
    assert!(reply.is_string());
    peer.close().await;
    let mut peer = Peer::v2(root.path()).await;
    let mut resume =
        json!({"sessionId":sid,"cwd":root.path().join("work"),"replayFrom":{"type":"start"}});
    peer.call("session/resume", resume.clone()).await;
    let updates: Vec<_> = peer.updates.iter().map(|p| &p["update"]).collect();
    assert_eq!(updates.last().unwrap()["state"], "idle");
    assert_eq!(
        updates[updates.len() - 2]["sessionUpdate"],
        "replay_complete"
    );
    assert_eq!(
        updates
            .iter()
            .filter(|u| u["sessionUpdate"] == "replay_complete")
            .count(),
        1
    );
    assert!(
        updates
            .iter()
            .any(|u| u["messageId"] == reply && u["content"][0]["text"] == "Only once")
    );
    assert!(
        updates
            .iter()
            .any(|u| u["messageId"] == ack["messageId"] && u["content"][0]["text"] == "Hello")
    );
    assert_eq!(peer.call("session/prompt", prompt).await, ack);
    assert!(peer.updates.is_empty());
    peer.call("session/close", json!({"sessionId":sid})).await;
    resume["replayFrom"] = Value::Null;
    peer.call("session/resume", resume).await;
    assert_eq!(peer.updates.len(), 1);
    assert_eq!(peer.updates[0]["update"]["state"], "idle");
    peer.close().await;
    assert_eq!(model.hits_async().await, 1);
}

async fn blocked(peer: &mut Peer, server: &MockServer, sid: &Value) -> Value {
    mock(
        server,
        PATH,
        |r| results(r).is_empty(),
        tool(
            "write",
            "write_file",
            json!({"path":"note.txt","content":"yes"}),
        ),
    )
    .await;
    peer.prompt(sid, "Write the note").await;
    assert!(peer.response().await["messageId"].is_string());
    permission(peer).await
}

#[tokio::test]
async fn concurrent_prompt_waits_for_insertion_and_steers_the_next_step() {
    let (root, server, mut peer, sid) = fixture().await;
    let request = blocked(&mut peer, &server, &sid).await;
    let follow = mock(
        &server,
        PATH,
        |r| {
            !results(r).is_empty()
                && String::from_utf8_lossy(r.body.as_deref().unwrap())
                    .contains("additional constraint")
        },
        json!({"content":"Updated"}),
    )
    .await;
    let config = peer
        .call(
            "session/set_config_option",
            json!({"sessionId":sid,"configId":"reasoning_effort","type":"id","value":"low"}),
        )
        .await;
    assert!(
        config["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|o| o["currentValue"] == "low")
    );
    peer.prompt(&sid, "additional constraint").await;
    peer.select(&request, "allow_once").await;
    let result = peer.response().await;
    assert!(result["messageId"].is_string());
    assert_eq!(
        peer.updates.last().unwrap()["update"]["messageId"],
        result["messageId"]
    );
    idle(&mut peer, "end_turn").await;
    assert_eq!(follow.hits_async().await, 1);
    assert_eq!(
        std::fs::read_to_string(root.path().join("work/note.txt")).unwrap(),
        "yes"
    );
    let diff = peer
        .updates
        .iter()
        .find_map(|p| {
            p["update"]["content"]
                .as_array()?
                .iter()
                .find(|b| b["type"] == "diff")
        })
        .unwrap();
    assert_eq!(diff["changes"][0]["operation"], "add");
    assert_eq!(diff["patch"]["format"], "git_patch");
    peer.close().await;
}

#[tokio::test]
async fn cancel_retracts_held_prompts_and_invalidates_the_exact_decision() {
    let (root, server, mut peer, sid) = fixture().await;
    let request = blocked(&mut peer, &server, &sid).await;
    peer.prompt(&sid, "withdraw me").await;
    peer.cancel(&sid).await;
    peer.expect_error(-32800).await;
    let cancel = peer.receive().await;
    assert_eq!(cancel["method"], "$/cancel_request");
    assert_eq!(cancel["params"]["requestId"], request["id"]);
    peer.select(&request, "allow_once").await;
    idle(&mut peer, "cancelled").await;
    assert!(
        !peer
            .updates
            .iter()
            .any(|p| p["update"]["sessionUpdate"] == "user_message")
    );
    peer.close().await;
    assert!(!root.path().join("work/note.txt").exists());
}

#[tokio::test]
async fn resume_during_a_decision_keeps_the_callback_and_retries_share_one_insertion() {
    let (root, server, mut peer, sid) = fixture().await;
    let request = blocked(&mut peer, &server, &sid).await;
    mock(
        &server,
        PATH,
        |r| !results(r).is_empty(),
        json!({"content":"No write"}),
    )
    .await;
    let resume =
        json!({"sessionId":sid,"cwd":root.path().join("work"),"replayFrom":{"type":"start"}});
    peer.call("session/resume", resume).await;
    assert_eq!(
        peer.updates.last().unwrap()["update"]["state"],
        "requires_action"
    );
    assert_eq!(
        peer.updates[peer.updates.len() - 2]["update"]["sessionUpdate"],
        "replay_complete"
    );
    for id in ["a", "b"] {
        let frame = json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":sid,
            "prompt":[{"type":"text","text":"Extra"}],"idempotencyKey":"same"}});
        peer.send_line(&format!("{frame}\n")).await;
    }
    peer.select(&request, "reject_once").await;
    let first = peer.receive().await;
    let second = peer.receive().await;
    assert_eq!(first["id"], "a");
    assert_eq!(second["id"], "b");
    assert!(first["result"]["messageId"].is_string());
    assert_eq!(first["result"], second["result"]);
    idle(&mut peer, "end_turn").await;
    assert_eq!(
        peer.updates
            .iter()
            .filter(|p| p["update"]["messageId"] == first["result"]["messageId"])
            .count(),
        1
    );
    peer.close().await;
}

#[cfg(unix)]
#[tokio::test]
async fn terminal_survives_foreground_idle_and_only_its_advertised_id_cancels_it() {
    let (_root, server, mut peer, sid) = fixture().await;
    mock(&server,PATH,|r|results(r).is_empty(),tool("long","run_command",json!({
        "program":"/bin/sh","args":["-c","echo marker; sleep 12"],"timeout":15,"background":true,"title":"Delay"
    }))).await;
    mock(
        &server,
        PATH,
        |r| !results(r).is_empty(),
        json!({"content":"Sent"}),
    )
    .await;
    peer.prompt(&sid, "Start a background command").await;
    peer.response().await;
    let request = permission(&mut peer).await;
    peer.select(&request, "allow_once").await;
    idle(&mut peer, "end_turn").await;
    let background = &peer.updates.last().unwrap()["update"]["background"];
    let key = background[0]["terminalId"].clone();
    assert!(key.is_string(), "{background}");
    assert!(
        peer.updates.iter().any(|p| p["update"]["terminalId"] == key
            && p["update"]["capabilities"]["cancel"].is_object())
    );
    peer.cancel(&sid).await;
    peer.request(
        "tool_call/cancel",
        json!({"sessionId":sid,"toolCallId":key}),
    )
    .await;
    peer.expect_error(-32602).await;
    peer.call("terminal/cancel", json!({"sessionId":sid,"terminalId":key}))
        .await;
    let exit = peer
        .until_update(|u| u["terminalId"] == key && u["exitStatus"].is_object())
        .await;
    assert!(exit["output"]["data"].is_string());
    peer.until_update(|u| u["state"] == "idle" && u["background"] == json!([]))
        .await;
    assert!(
        peer.updates
            .iter()
            .any(|p| p["update"]["toolCallId"] == key && p["update"]["status"] == "cancelled")
    );
    peer.close().await;
}

#[tokio::test]
async fn script_job_can_be_stopped_by_call_id_after_the_foreground_prompt() {
    let (_root, server, mut peer, sid) = fixture().await;
    mock(
        &server,
        PATH,
        |r| results(r).is_empty(),
        tool(
            "script",
            "run_js",
            json!({
                "code":"await new Promise(resolve=>setTimeout(resolve,12000));return true;",
                "timeout":15,"background":true,"title":"Delay"
            }),
        ),
    )
    .await;
    mock(
        &server,
        PATH,
        |r| !results(r).is_empty(),
        json!({"content":"Sent"}),
    )
    .await;
    peer.prompt(&sid, "Run a script in the background").await;
    peer.response().await;
    idle(&mut peer, "end_turn").await;
    let background = &peer.updates.last().unwrap()["update"]["background"];
    let key = background[0]["toolCallId"].clone();
    assert!(key.is_string(), "{background}");
    assert!(
        peer.updates.iter().any(|p| p["update"]["toolCallId"] == key
            && p["update"]["capabilities"]["cancel"].is_object())
    );
    peer.call(
        "tool_call/cancel",
        json!({"sessionId":sid,"toolCallId":key}),
    )
    .await;
    peer.until_update(|u| u["state"] == "idle" && u["background"] == json!([]))
        .await;
    assert!(
        peer.updates
            .iter()
            .any(|p| p["update"]["toolCallId"] == key && p["update"]["status"] == "cancelled"),
        "{:?}",
        peer.updates
    );
    peer.close().await;
}
