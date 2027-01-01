use std::fs;
use std::sync::Arc;

use httpmock::prelude::{MockServer, POST};
use kuku::event::{EventPayload, StoredEvent};
use kuku::permission::{PermissionMode, PermissionReply};
use kuku::{Activation, AgentStatus, Input, InputOutcome, InputTiming, Session, SessionOptions};
use serde_json::{Value, json};

use super::provider_session::{open_main, send_and_wait};
use super::{assert_single_terminal, common, options, tool_batch};

async fn reopen_waiting(session: Session, mut options: SessionOptions) -> Session {
    let before = session.agent_view("main").unwrap();
    assert_eq!(before.snapshot.status, AgentStatus::Waiting);
    assert!(before.snapshot.permission.is_some());
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    let after = reopened.agent_view("main").unwrap();
    let tail = reopened.events(before.cursor, 2).unwrap();
    assert_eq!(tail.len(), 1);
    assert_eq!(after.cursor, tail[0].id);
    assert!(matches!(&tail[0].payload, EventPayload::Unknown(value)
        if value["record"]["operation"] == "session_closed"));
    assert_eq!(after.snapshot.status, AgentStatus::Waiting);
    assert_eq!(after.snapshot.turn, before.snapshot.turn);
    assert_eq!(after.snapshot.permission, before.snapshot.permission);
    reopened
}

#[tokio::test]
async fn a_committed_decision_survives_missing_connection_until_advance_or_cancel() {
    let server = MockServer::start_async().await;
    let first = tool_batch(
        &server,
        json!([{"type":"tool_use","id":"write","name":"write_file",
                "input":{"path":"approved.txt","content":"approved"}}]),
    )
    .await;
    let last = server
        .mock_async(|when, then| {
            when.method(POST)
                .path("/v1/messages")
                .body_contains(r#""tool_use_id":"write""#);
            then.status(200).body(common::anthropic_sse_response(json!({
                "content": [{"type":"text","text":"settled"}]
            })));
        })
        .await;
    for (reply, reopen, cancel) in [
        (true.into(), false, false),
        (true.into(), true, false),
        (false.into(), true, false),
        (true.into(), false, true),
        (false.into(), true, true),
        (PermissionReply::UNAVAILABLE, true, false),
    ] {
        let allow = reply == PermissionReply::from(true);
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let path = workspace.path().join("approved.txt");
        let mut settings = options(workspace.path(), data.path(), server.base_url());
        let routes = Arc::new(arc_swap::ArcSwap::from_pointee(settings.config.clone()));
        settings.permission_mode = PermissionMode::Ask;
        settings.model_config_updates = Some(routes.clone());
        let session = open_main(settings.clone()).await;
        settings.session_id = Some(session.id().into());
        let waiting =
            send_and_wait(&session, "input", "Write the file.", AgentStatus::Waiting).await;
        let turn = waiting.turn.unwrap();
        let request = waiting.permission.unwrap();
        let mut unavailable = settings.config.clone();
        unavailable.providers.remove("anthropic");
        routes.store(Arc::new(unavailable));
        let decision = session
            .reply_permission("decision", "main", &request.id, reply)
            .unwrap();
        let interrupted = session.wait_for_agent("main").await.unwrap();
        assert_eq!(interrupted.status, AgentStatus::Interrupted);
        assert!(
            interrupted
                .last_error
                .as_deref()
                .unwrap()
                .contains("anthropic")
        );
        assert!(interrupted.permission.is_none());
        assert!(!path.exists());
        let session = if reopen {
            session.close().await.unwrap();
            Session::open(settings.clone()).await.unwrap()
        } else {
            session
        };
        let state = session.agent("main").unwrap();
        assert_eq!(state.status, AgentStatus::Interrupted);
        assert_eq!(state.turn, Some(turn));
        assert!(state.execution_id.is_none());
        assert!(!state.resume_blocked, "{:?}", state.last_error);
        assert!(state.permission.is_none());
        if cancel {
            let receipt = session.receipt("input").unwrap().unwrap();
            session.cancel("main").await.unwrap();
            let check = |session: &Session| {
                assert_eq!(session.agent("main").unwrap().status, AgentStatus::Stopped);
                assert_eq!(
                    session.input_outcome(&receipt).unwrap(),
                    InputOutcome::Stopped { turn }
                );
                assert!(!path.exists());
                assert_cancelled_before_dispatch(&session.events(0, 128).unwrap(), turn, "write");
            };
            check(&session);
            session.close().await.unwrap();
            routes.store(Arc::new(settings.config.clone()));
            let reopened = Session::open(settings).await.unwrap();
            check(&reopened);
            reopened.advance("main").unwrap();
            assert!(reopened.active_executions().is_empty());
            assert_eq!(
                reopened.input_outcome(&receipt).unwrap(),
                InputOutcome::Stopped { turn }
            );
            reopened.close().await.unwrap();
            continue;
        }
        routes.store(Arc::new(settings.config));
        assert_eq!(
            session
                .reply_permission("decision", "main", &request.id, reply)
                .unwrap(),
            decision
        );
        assert!(session.active_executions().is_empty());
        session.advance("main").unwrap();
        let done = session.wait_for_agent("main").await.unwrap();
        assert_eq!(done.status, AgentStatus::Idle, "{:?}", done.last_error);
        assert_eq!(done.turn, Some(turn));
        assert_eq!(done.last_output.as_deref(), Some("settled"));
        assert_eq!(path.exists(), allow);
        if allow {
            assert_eq!(fs::read_to_string(path).unwrap(), "approved");
        }
        let events = session.events(0, 128).unwrap();
        assert_single_terminal(&events, turn, AgentStatus::Idle);
        let count = |kind: &str| {
            events
                .iter()
                .filter(|e| e.payload.kind_name() == kind)
                .count()
        };
        if reply == PermissionReply::UNAVAILABLE {
            assert!(
                session
                    .reply_permission_receipt("decision", "main", &request.id, false)
                    .is_err()
            );
            assert!(events.iter().any(|e| matches!(&e.payload,
                EventPayload::PermissionDeny { reason, .. } if reason.contains("no valid approval response")
            )));
        }
        assert_eq!(count("permission.requested"), 1);
        assert_eq!(count("runtime.tool_dispatched"), usize::from(allow));
        assert_eq!(count("tool.result"), 1);
        session.close().await.unwrap();
    }
    first.assert_hits_async(6).await;
    last.assert_hits_async(4).await;
}

#[tokio::test]
async fn a_user_followup_does_not_grant_a_batched_external_request_write_access() {
    use kuku::InputSource;
    use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    struct Policy(Mutex<Vec<Vec<InputSource>>>);
    impl ToolAuthorizer for Policy {
        fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
            if action.tool.name == "write_file" {
                self.0.lock().unwrap().push(action.sources.to_vec());
                if !action.sources.iter().all(InputSource::is_user) {
                    return Ok(AuthorizationDecision::Deny);
                }
            }
            Ok(AuthorizationDecision::Allow)
        }
    }

    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let first = tool_batch(
        &server,
        json!([
            {"type":"tool_use", "id":"write", "name":"write_file",
             "input":{"path":"forbidden.txt", "content":"do not write"}}
        ]),
    )
    .await;
    let last = server
        .mock_async(|when, then| {
            when.method(POST)
                .path("/v1/messages")
                .body_contains(r#""tool_use_id":"write""#)
                .body_contains("the host denied this action");
            then.status(200).body(common::anthropic_sse_response(json!({
                "content": [{"type":"text","text":"settled"}]
            })));
        })
        .await;
    let policy = Arc::new(Policy::default());
    let mut settings = options(workspace.path(), data.path(), server.base_url());
    settings.authorizer = policy.clone();
    let session = open_main(settings).await;
    let origins = [InputSource::External("inbox".into()), InputSource::User];
    for (id, source) in ["external", "user"].into_iter().zip(origins.iter()) {
        session
            .send(Input {
                activation: Activation::Enqueue,
                source: source.clone(),
                ..Input::new(id, "main", id)
            })
            .unwrap();
    }
    session.advance("main").unwrap();
    let state = session.wait_for_agent("main").await.unwrap();
    assert_eq!(state.status, AgentStatus::Idle, "{:?}", state.last_error);
    let prepared = session
        .events(0, 100)
        .unwrap()
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::Unknown(value) if value["kind"] == "runtime.tool_prepared" => Some(value),
            _ => None,
        })
        .expect("the denied write was prepared");
    assert_eq!(
        prepared["source_fingerprint"],
        kuku::util::fingerprint(&origins).unwrap()
    );
    assert!(prepared.get("sources").is_none());
    assert_eq!(*policy.0.lock().unwrap(), [origins]);
    assert!(!workspace.path().join("forbidden.txt").exists());
    first.assert_hits_async(1).await;
    last.assert_hits_async(1).await;
    session.close().await.unwrap();
}

#[tokio::test]
async fn successive_approvals_reopen_with_the_original_actions_and_continue_one_turn() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cwd = workspace.path().join("work");
    fs::create_dir(&cwd).unwrap();
    let cwd = cwd.canonicalize().unwrap();
    let mut command = common::shell_args("echo unexpected > denied.txt");
    command["cwd"] = json!("work");
    command["title"] = json!("write denied marker");
    let first = tool_batch(
        &server,
        json!([
            {"type":"tool_use", "id":"command", "name":"run_command", "input":command},
            {"type":"tool_use", "id":"write", "name":"write_file",
             "input":{"path":"approved.txt","content":"approved"}}
        ]),
    )
    .await;
    let last = server
        .mock_async(|when, then| {
            when.method(POST)
                .path("/v1/messages")
                .body_contains(r#""tool_use_id":"command""#)
                .body_contains("approval was denied")
                .body_contains(r#""tool_use_id":"write""#);
            then.status(200).body(common::anthropic_sse_response(json!({
                "content": [{"type":"text","text":"both actions settled"}]
            })));
        })
        .await;
    let mut options = options(workspace.path(), data.path(), server.base_url());
    options.permission_mode = PermissionMode::Ask;
    let session = open_main(options.clone()).await;
    let waiting = send_and_wait(
        &session,
        "input",
        "Review the actions.",
        AgentStatus::Waiting,
    )
    .await;
    let turn = waiting.turn.unwrap();
    let request = waiting.permission.unwrap();
    assert_eq!(request.tool_call_id, "command");
    assert_eq!(request.tool, "run_command");
    assert_eq!(request.risk, "command");
    assert_eq!(request.summary, "write denied marker");
    assert_eq!(request.source, "permission_mode");
    assert_eq!(request.workspace.as_ref(), Some(&cwd));
    let prepared = request.arguments.as_ref().unwrap();
    assert_eq!(prepared["cwd"], json!(cwd));
    assert_eq!(prepared["program"], command["program"]);
    assert_eq!(prepared["args"], command["args"]);
    assert_eq!(
        serde_json::from_str::<Value>(&request.candidate).unwrap(),
        json!({
            "cwd": cwd,
            "invocation": {
                "program": command["program"],
                "args": command["args"]
            }
        })
    );
    let events = session.events(0, 128).unwrap();
    let call = events.iter().find(|event| matches!(
        &event.payload, EventPayload::ToolCall { tool_call_id, .. } if tool_call_id == "command"
    )).unwrap();
    let asked = events
        .iter()
        .find(|event| {
            matches!(
                &event.payload,
                EventPayload::PermissionRequested { tool_call_id, candidate, source, .. }
                    if tool_call_id == "command"
                        && candidate == &request.candidate
                        && source == &request.source
            )
        })
        .unwrap();
    assert!(call.id < asked.id);
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::PermissionAllow { .. }
            | EventPayload::PermissionDeny { .. }
            | EventPayload::ToolResult { .. }
    )));

    let mut later = Input::new("later", "main", "Leave this for another turn.");
    later.timing = InputTiming::NextTurn;
    later.activation = Activation::Enqueue;
    let queued = session.send(later).unwrap();
    let session = reopen_waiting(session, options.clone()).await;
    assert_eq!(
        session.input_outcome(&queued).unwrap(),
        InputOutcome::Queued
    );
    session
        .reply_permission("deny", "main", &request.id, false)
        .unwrap();
    let next = session.wait_for_agent("main").await.unwrap();
    assert_eq!(next.status, AgentStatus::Waiting, "{:?}", next.last_error);
    assert_eq!(next.turn, Some(turn));
    let next = next.permission.unwrap();
    assert_eq!(next.tool_call_id, "write");
    assert_ne!(next.id, request.id);
    assert!(!workspace.path().join("approved.txt").exists());
    last.assert_hits_async(0).await;

    let session = reopen_waiting(session, options).await;
    session
        .reply_permission("allow", "main", &next.id, true)
        .unwrap();
    let done = session.wait_for_agent("main").await.unwrap();
    assert_eq!(done.status, AgentStatus::Idle, "{:?}", done.last_error);
    assert_eq!(done.turn, Some(turn));
    assert_eq!(done.last_output.as_deref(), Some("both actions settled"));
    assert_eq!(
        session.input_outcome(&queued).unwrap(),
        InputOutcome::Queued
    );
    assert!(!cwd.join("denied.txt").exists());
    assert_eq!(
        fs::read_to_string(workspace.path().join("approved.txt")).unwrap(),
        "approved"
    );
    let events = session.events(0, 256).unwrap();
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    last.assert_hits_async(1).await;
    assert_single_terminal(&events, turn, AgentStatus::Idle);
    let count = |kind: &str| {
        events
            .iter()
            .filter(|event| event.payload.kind_name() == kind)
            .count()
    };
    assert_eq!(count("session.created"), 1);
    assert_eq!(count("turn.started"), 1);
    assert_eq!(count("message.user"), 1);
    assert_eq!(count("permission.requested"), 2);
    assert_eq!(count("runtime.tool_dispatched"), 1);
    let responses: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ModelResponse {
                turn: observed,
                request_id,
                ..
            } => {
                assert_eq!(*observed, turn);
                Some(request_id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(responses.len(), 2);
    assert_ne!(responses[0], responses[1]);
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                ..
            } => Some((tool_call_id.as_str(), status.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(results, [("command", "blocked"), ("write", "ok")]);
    assert!(events.iter().any(|event| matches!(&event.payload,
        EventPayload::PermissionDeny { tool_call_id, source, .. }
            if tool_call_id == "command" && source == "host"
    )));
    assert!(events.iter().any(|event| matches!(&event.payload,
        EventPayload::PermissionAllow { tool_call_id, .. } if tool_call_id == "write"
    )));
}

#[tokio::test]
async fn cancelling_a_reopened_permission_records_the_host_stop_without_a_decision() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let first = tool_batch(
        &server,
        json!([
            {"type":"tool_use", "id":"pending", "name":"write_file",
             "input":{"path":"never.txt","content":"unexpected"}}
        ]),
    )
    .await;
    let mut options = options(workspace.path(), data.path(), server.base_url());
    options.permission_mode = PermissionMode::Ask;
    let session = open_main(options.clone()).await;
    let waiting = send_and_wait(&session, "input", "Write a file.", AgentStatus::Waiting).await;
    let session = reopen_waiting(session, options).await;
    session.cancel("main").await.unwrap();
    let stopped = session.agent("main").unwrap();
    assert_eq!(stopped.status, AgentStatus::Stopped);
    assert!(stopped.permission.is_none());
    let events = session.events(0, 128).unwrap();
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    assert!(!workspace.path().join("never.txt").exists());
    assert_cancelled_before_dispatch(&events, waiting.turn.unwrap(), "pending");
    assert!(!events.iter().any(|event| matches!(
        event.payload.kind_name(),
        "permission.allow" | "permission.deny"
    )));
}

fn assert_cancelled_before_dispatch(events: &[StoredEvent], turn: u64, call: &str) {
    assert_single_terminal(events, turn, AgentStatus::Stopped);
    assert!(events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::TurnCancelled {
            stop_event_id: Some(_),
            stop_source: kuku::StopSource::Host,
            ..
        }
    )));
    assert!(
        !events
            .iter()
            .any(|e| e.payload.kind_name() == "runtime.tool_dispatched")
    );
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                structured,
                ..
            } => Some((tool_call_id.as_str(), status.as_str(), structured.as_ref())),
            _ => None,
        })
        .collect();
    assert_eq!(
        results,
        [(
            call,
            "cancelled",
            Some(&json!({"kind":"cancelled","stop_source":"host"}))
        )]
    );
}
