use std::fs;
use std::sync::Arc;

use httpmock::prelude::{MockServer, POST};
use kuku::event::EventPayload;
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{AgentStatus, Observation};
use serde_json::json;

use super::provider_session::{open_main, send_and_wait};
use super::{assert_single_terminal, common, options, tool_batch};

#[derive(Debug)]
struct CommandApproval;

impl ToolAuthorizer for CommandApproval {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(if action.tool.name == "run_command" {
            AuthorizationDecision::Defer
        } else {
            AuthorizationDecision::Allow
        })
    }
}

#[tokio::test]
async fn independent_work_can_pass_an_edit_that_waits_for_an_approved_command() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let target = workspace.path().join("race.txt");
    fs::write(&target, "alpha\n").unwrap();
    let mut command = common::shell_args(
        r#"saved=$(cat race.txt)
while [ ! -f release-command ]; do sleep 0.02; done
printf '%s\ncommand\n' "$saved" > race.txt"#,
    );
    command["timeout"] = json!(15);
    let first = tool_batch(
        &server,
        json!([
            {"type":"tool_use","id":"command","name":"run_command","input":command},
            {"type":"tool_use","id":"edit","name":"edit_file",
             "input":{"path":"race.txt","old_text":"alpha","new_text":"edited"}},
            {"type":"tool_use","id":"find","name":"find_files","input":{"pattern":"*.txt"}},
            {"type":"tool_use","id":"models","name":"list_models","input":{}}
        ]),
    )
    .await;
    let last = server
        .mock_async(|when, then| {
            when.method(POST)
                .path("/v1/messages")
                .body_contains(r#""tool_use_id":"command""#)
                .body_contains(r#""tool_use_id":"edit""#)
                .body_contains(r#""tool_use_id":"find""#)
                .body_contains(r#""tool_use_id":"models""#);
            then.status(200).body(common::anthropic_sse_response(json!({
                "content": [{"type":"text","text":"done"}]
            })));
        })
        .await;
    let mut options = options(workspace.path(), data.path(), server.base_url());
    options.authorizer = Arc::new(CommandApproval);
    let session = open_main(options).await;
    let waiting = send_and_wait(&session, "input", "Run the batch.", AgentStatus::Waiting).await;
    let request = waiting.permission.unwrap();
    assert_eq!(request.tool_call_id, "command");
    let mut observer = session.observe(0);
    session
        .reply_permission("approve", "main", &request.id, true)
        .unwrap();

    // Release the command only when independent work has actually finished.
    tokio::time::timeout(common::SESSION_EVENT_TIMEOUT, async {
        loop {
            if let Observation::Committed(event) = observer.next().await.unwrap().unwrap()
                && let EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    ..
                } = &event.payload
            {
                assert_eq!(tool_call_id, "models", "workspace work crossed the barrier");
                assert_eq!(status, "ok");
                break;
            }
        }
    })
    .await
    .expect("independent tool did not bypass the waiting edit");
    fs::write(workspace.path().join("release-command"), "go").unwrap();
    let done = session.wait_for_agent("main").await.unwrap();
    assert_eq!(done.status, AgentStatus::Idle, "{:?}", done.last_error);
    assert_eq!(fs::read_to_string(target).unwrap(), "edited\ncommand\n");
    let events = session.events(0, 256).unwrap();
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    last.assert_hits_async(1).await;
    assert_single_terminal(&events, request.turn, AgentStatus::Idle);

    let dispatched = |id: &str| {
        events.iter().find(|event| matches!(&event.payload,
            EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched" && value["tool_call_id"] == id
        )).unwrap().id
    };
    let finished = |id: &str| {
        events
            .iter()
            .find_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    structured,
                    ..
                } if tool_call_id == id => {
                    assert_eq!(status, "ok", "{event:?}");
                    if id == "edit" {
                        assert_eq!(structured.as_ref().unwrap()["replacement_count"], 1);
                    }
                    Some(event.id)
                }
                _ => None,
            })
            .unwrap()
    };
    assert!(dispatched("command") < dispatched("models"));
    assert!(finished("models") < finished("command"));
    assert!(finished("command") < dispatched("edit"));
    assert!(finished("edit") < dispatched("find"));
    finished("find");
}
