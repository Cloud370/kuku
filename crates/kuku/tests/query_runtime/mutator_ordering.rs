use std::future::Future as _;
use std::task::Poll;

use super::*;

async fn wait_for_file(path: &std::path::Path) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while !path.exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("command did not reach the read barrier");
}

fn tool_end_status(event: UiEvent, expected_id: &str) -> (String, Option<serde_json::Value>) {
    match event {
        UiEvent::ToolEnd {
            id, status, result, ..
        } => {
            assert_eq!(id, expected_id);
            (status, result)
        }
        other => panic!("expected ToolEnd for {expected_id}, got {other:?}"),
    }
}

async fn next_tool_start(run: &mut Run, tool_call_id: &str) -> UiEvent {
    loop {
        let event = run.next().await.unwrap().expect("event");
        if matches!(&event, UiEvent::ToolStart { id, .. } if id == tool_call_id) {
            return event;
        }
    }
}

#[derive(Debug)]
struct CommandApproval;

impl kuku::permission::ToolAuthorizer for CommandApproval {
    fn authorize(
        &self,
        action: &kuku::permission::ToolAuthorization,
    ) -> kuku::Result<kuku::permission::AuthorizationDecision> {
        use kuku::permission::AuthorizationDecision::{Allow, Defer};
        Ok(if action.tool.name == "run_command" {
            Defer
        } else {
            Allow
        })
    }
}

#[tokio::test(flavor = "current_thread")]
async fn command_mutation_finishes_before_same_run_edit_starts() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(command_mutation_finishes_before_same_run_edit_starts),
    ) else {
        return;
    };
    let target = env.workspace.as_path().join("race.txt");
    std::fs::write(&target, "alpha\n").unwrap();

    let snapshot_server = MockServer::start();
    snapshot_server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/messages")
            .body_contains(r#""tool_result""#)
            .body_contains("1\\talpha");
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_snapshot_done",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Snapshot ready."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 8, "output_tokens": 4}
            })));
    });
    snapshot_server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/messages")
            .body_contains("prepare race snapshot");
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_snapshot",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "Reading the target."},
                    {"type": "tool_use", "id": "toolu_snapshot", "name": "read_file", "input": {"path": "race.txt"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 5, "output_tokens": 6}
            })));
    });

    let session_id = "s_same_run_mutator_ordering";
    let snapshot = query("prepare race snapshot")
        .session(session_id)
        .tool_authorizer(std::sync::Arc::new(CommandApproval))
        .connection("anthropic")
        .model("claude-sonnet-4-6")
        .base_url(snapshot_server.base_url())
        .api_key("test-key")
        .config(test_config())
        .run()
        .await
        .unwrap();
    assert_eq!(snapshot.text, "Snapshot ready.");

    let race_server = MockServer::start();
    race_server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/messages")
            .body_contains("run conflicting mutations");
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_race",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "Mutating the target."},
                    {"type": "tool_use", "id": "toolu_command", "name": "run_command", "input": {
                        "shell":"sh","cwd":".","command": "saved=$(cat race.txt); printf ready > command-read; while [ ! -f release-command ]; do sleep 0.01; done; printf '%s\\ncommand\\n' \"$saved\" > race.txt",
                        "timeout": 10,
                        "brief": "write from a captured copy"
                    }},
                    {"type": "tool_use", "id": "toolu_edit", "name": "edit_file", "input": {
                        "path": "race.txt",
                        "old_text": "alpha",
                        "new_text": "edited",
                        "brief": "edit the captured line"
                    }}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 8, "output_tokens": 12}
            })));
    });

    let mut run = query("run conflicting mutations")
        .session(session_id)
        .tool_authorizer(std::sync::Arc::new(CommandApproval))
        .connection("anthropic")
        .model("claude-sonnet-4-6")
        .base_url(race_server.base_url())
        .api_key("test-key")
        .config(test_config())
        .start()
        .await
        .unwrap();

    let command_request = next_permission_request(&mut run).await;
    assert_eq!(command_request.tool_call_id, "toolu_command");
    let command_start = run
        .decide(&command_request.id, PermissionChoice::Once)
        .await
        .unwrap();
    assert!(
        matches!(command_start, Some(UiEvent::ToolStart { ref id, .. }) if id == "toolu_command")
    );
    wait_for_file(&env.workspace.as_path().join("command-read")).await;

    let mut next_event = Box::pin(run.next());
    let early_edit_event = std::future::poll_fn(|cx| {
        Poll::Ready(match next_event.as_mut().poll(cx) {
            Poll::Ready(event) => Some(event),
            Poll::Pending => None,
        })
    })
    .await;
    drop(next_event);

    std::fs::write(env.workspace.as_path().join("release-command"), "go").unwrap();
    assert!(
        early_edit_event.is_none(),
        "edit advanced while the command was active: {early_edit_event:?}"
    );
    let _ = next_tool_end(&mut run, "toolu_command").await;
    let _ = next_tool_start(&mut run, "toolu_edit").await;
    let edit_end = next_tool_end(&mut run, "toolu_edit").await;

    let (status, result) = tool_end_status(edit_end, "toolu_edit");
    assert_eq!("ok", status);
    assert_eq!(1, result.unwrap()["replacement_count"]);
    assert_eq!(
        "edited\ncommand\n",
        std::fs::read_to_string(target).unwrap()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn read_only_tool_starts_while_ordered_tool_waits_for_active_mutation() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(read_only_tool_starts_while_ordered_tool_waits_for_active_mutation),
    ) else {
        return;
    };
    std::fs::write(env.workspace.as_path().join("queued-read.txt"), "visible\n").unwrap();

    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(httpmock::Method::POST)
            .path("/v1/messages")
            .body_contains("run mixed concurrency");
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_mixed_concurrency",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "tool_use", "id": "toolu_blocking_command", "name": "run_command", "input": {
                        "shell":"sh","cwd":".","command": "printf ready > mixed-command-ready; while [ ! -f release-mixed-command ]; do sleep 0.01; done",
                        "timeout": 10,
                        "brief": "wait for release"
                    }},
                    {"type": "tool_use", "id": "toolu_ordered_read", "name": "read_file", "input": {
                        "path": "queued-read.txt"
                    }},
                    {"type": "tool_use", "id": "toolu_independent_find", "name": "find_files", "input": {
                        "pattern": "*.txt"
                    }}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 8, "output_tokens": 12}
            })));
    });

    let mut run = query("run mixed concurrency")
        .session("s_mixed_same_run_concurrency")
        .tool_authorizer(std::sync::Arc::new(CommandApproval))
        .connection("anthropic")
        .model("claude-sonnet-4-6")
        .base_url(server.base_url())
        .api_key("test-key")
        .config(test_config())
        .start()
        .await
        .unwrap();

    let command_request = next_permission_request(&mut run).await;
    assert_eq!(command_request.tool_call_id, "toolu_blocking_command");
    let command_start = run
        .decide(&command_request.id, PermissionChoice::Once)
        .await
        .unwrap();
    assert!(
        matches!(command_start, Some(UiEvent::ToolStart { ref id, .. }) if id == "toolu_blocking_command")
    );
    wait_for_file(&env.workspace.as_path().join("mixed-command-ready")).await;

    let mut next_event = Box::pin(run.next());
    let early_event = std::future::poll_fn(|cx| {
        Poll::Ready(match next_event.as_mut().poll(cx) {
            Poll::Ready(event) => Some(event),
            Poll::Pending => None,
        })
    })
    .await;
    drop(next_event);
    std::fs::write(env.workspace.as_path().join("release-mixed-command"), "go").unwrap();

    let event = early_event.expect("independent read-only tool was blocked behind ordered work");
    assert!(matches!(
        event.unwrap().expect("read-only tool event"),
        UiEvent::ToolStart { ref id, .. } if id == "toolu_independent_find"
    ));
    let _ = next_tool_end(&mut run, "toolu_independent_find").await;
}
