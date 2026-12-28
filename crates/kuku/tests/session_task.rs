mod common;

#[path = "../examples/session_task.rs"]
mod example;

use std::fs;
use std::path::Path;

use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use serde_json::{Value, json};

use kuku::event::{EventPayload, EventStore, StoredEvent};
use kuku::session::TurnIndex;
use kuku::{Activation, AgentStatus, Input, Session, SessionOptions};

const CONTEXT_TOKENS: u32 = 16_384;
#[tokio::test]
async fn example_separates_request_bytes_from_context_tokens_and_reports_settlement() {
    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    // The user input alone crosses the byte limit, regardless of tool descriptions.
    // Leave room in the token window for the selected tools and the reply.
    let line = "A line of example task input.\n";
    let input = line.repeat(CONTEXT_TOKENS as usize / line.len() + 1);
    assert!(input.len() > CONTEXT_TOKENS as usize);
    prepare(root, &server, &input);
    let response = common::openai_sse_response(json!({
        "choices": [{"message": {"content": "done"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 7000, "completion_tokens": 1},
    }));
    let provider = server
        .mock_async(move |when, then| {
            when.method(POST).path("/chat/completions");
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response);
        })
        .await;

    let failed = run_example(
        root,
        "failed.json",
        &["--max-request-bytes", &CONTEXT_TOKENS.to_string()],
        false,
    )
    .await;
    assert_eq!(CONTEXT_TOKENS, failed["limits"]["max_context_tokens"]);
    assert_eq!(CONTEXT_TOKENS, failed["limits"]["max_request_bytes"]);
    assert_eq!("interrupted", failed["agent"]["status"]);
    assert_eq!(failed["agent"]["last_error"], failed["error"]);
    let error = failed["error"].as_str().unwrap();
    assert!(error.contains("prepared model request exceeds the configured byte limit"));
    assert!(error.ends_with(&format!("bytes, limit {CONTEXT_TOKENS} bytes)")));
    assert_eq!(0, failed["agent"]["usage"]["model_requests"]);
    assert_eq!(json!([]), failed["provider_settings"]);
    assert_terminal(&failed);
    provider.assert_hits_async(0).await;

    let completed = run_example(root, "completed.json", &[], true).await;
    let request_byte_limit = Value::Null;
    assert_eq!(CONTEXT_TOKENS, completed["limits"]["max_context_tokens"]);
    assert_eq!(request_byte_limit, completed["limits"]["max_request_bytes"]);
    assert_eq!(Value::Null, completed["limits"]["max_output_tokens"]);
    assert_eq!("idle", completed["agent"]["status"]);
    assert_eq!("done", completed["agent"]["last_output"]);
    assert_eq!(Value::Null, completed["error"]);
    assert_eq!(1, completed["agent"]["usage"]["model_requests"]);
    let settings = &completed["provider_settings"][0];
    assert_eq!(CONTEXT_TOKENS, settings["context_window_tokens"]);
    assert_eq!(request_byte_limit, settings["max_request_bytes"]);
    assert_eq!(1024, settings["max_output_tokens"]);
    assert!(settings["request_bytes"].as_u64().unwrap() > u64::from(CONTEXT_TOKENS));
    assert_terminal(&completed);
    provider.assert_hits_async(1).await;
}

#[tokio::test]
async fn delivery_retries_report_the_original_turn_and_leave_other_work_queued() {
    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    prepare(
        root,
        &server,
        &"same prompt, different commands\n".repeat(160),
    );
    let provider = server
        .mock_async(|when, then| {
            when.method(POST).path("/chat/completions");
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(common::openai_sse_response(json!({
                    "choices": [{"message": {"content": "second answer"}, "finish_reason": "stop"}],
                })));
        })
        .await;
    let first = ["--session-id", "retry", "--command-id", "first"];
    let second = ["--session-id", "retry", "--command-id", "second"];
    let mut limited = first.to_vec();
    limited.extend(["--max-request-bytes", "4096"]);
    let failed = run_example(root, "failed.json", &limited, false).await;
    assert_eq!("interrupted", failed["input_outcome"]["status"]);
    assert_eq!(
        failed["agent"]["last_error"],
        failed["input_outcome"]["error"]
    );
    let completed = run_example(root, "completed.json", &second, true).await;
    assert_eq!("second answer", completed["input_outcome"]["output"]);
    assert_eq!(
        completed["agent"]["turn"],
        completed["input_outcome"]["turn"]
    );
    assert_ne!(failed["agent"]["turn"], completed["agent"]["turn"]);
    assert_eq!(1, completed["streaming"]["model_request_events"]);

    let config = kuku::config::load_config(&root.join("config.toml"))
        .unwrap()
        .resolve()
        .unwrap();
    let mut options =
        SessionOptions::new(root.join("workspace"), root.join("session-data"), config);
    options.session_id = Some("retry".into());
    let session = Session::open(options).await.unwrap();
    session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("later", "main", "leave this queued")
        })
        .unwrap();
    session.close().await.unwrap();

    for (args, original, success) in [(&first, failed, false), (&second, completed, true)] {
        let retry = run_example(root, "retry.json", args, success).await;
        assert_eq!(original["receipt"], retry["receipt"]);
        assert_eq!(original["input_outcome"], retry["input_outcome"]);
        assert_eq!(original["error"], retry["error"]);
        assert_eq!("second answer", retry["agent"]["last_output"]);
        assert_eq!(1, retry["agent"]["pending_inputs"]);
        assert_eq!(0, retry["streaming"]["model_request_events"]);
    }
    provider.assert_hits_async(1).await;
}

#[tokio::test]
async fn unanswered_question_returns_waiting_without_timing_out_or_resubmitting() {
    fn asked(request: &HttpMockRequest) -> bool {
        let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
        body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|msg| msg["role"] == "tool")
    }

    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    prepare(root.path(), &server, "wait for a choice");
    let question = json!({"tool_calls": [{
        "id": "choice", "type": "function", "function": {
            "name": "ask_user",
            "arguments": json!({"question": "Which one?", "options": ["A", "B"], "if_unanswered": "wait"}).to_string(),
        },
    }]});
    let mut mocks = Vec::new();
    for (matcher, message, finish) in [
        (
            asked as fn(&HttpMockRequest) -> bool,
            json!({"content": "pending choice"}),
            "stop",
        ),
        (|request| !asked(request), question, "tool_calls"),
    ] {
        mocks.push(
            server
                .mock_async(|when, then| {
                    when.method(POST).path("/chat/completions").matches(matcher);
                    then.status(200)
                        .header("content-type", "text/event-stream")
                        .body(common::openai_sse_response(json!({
                            "choices": [{"message": message, "finish_reason": finish}],
                        })));
                })
                .await,
        );
    }
    let args = ["--session-id", "question", "--command-id", "task"];
    let waiting = run_example(root.path(), "waiting.json", &args, false).await;
    assert_eq!(false, waiting["task_deadline_elapsed"]);
    assert_eq!("waiting", waiting["agent"]["status"]);
    assert_eq!("waiting", waiting["input_outcome"]["status"]);
    assert_eq!(waiting["agent"]["turn"], waiting["input_outcome"]["turn"]);
    assert!(waiting["error"].as_str().unwrap().contains("waiting"));
    let retry = run_example(root.path(), "retry.json", &args, false).await;
    assert_eq!(waiting["receipt"], retry["receipt"]);
    assert_eq!(waiting["input_outcome"], retry["input_outcome"]);
    for mock in mocks {
        mock.assert_hits_async(1).await;
    }
}

#[tokio::test]
async fn timeout_cancels_the_turn_without_reporting_success() {
    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    prepare(root.path(), &server, "wait for cancellation");
    let provider = server
        .mock_async(|when, then| {
            when.method(POST).path("/chat/completions");
            then.status(200).delay(std::time::Duration::from_secs(10));
        })
        .await;
    let report = run_example(root.path(), "cancelled.json", &["--timeout", "1"], false).await;
    assert_eq!(true, report["task_deadline_elapsed"]);
    assert_eq!("stopped", report["agent"]["status"]);
    assert_eq!("stopped", report["input_outcome"]["status"]);
    assert_eq!(report["agent"]["turn"], report["input_outcome"]["turn"]);
    assert_terminal(&report);
    provider.assert_hits_async(1).await;
}

#[tokio::test]
async fn example_inherits_retry_policy_and_bounds_attempts_only_when_requested() {
    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    prepare(root, &server, "finish the task");
    let response = common::openai_sse_response(json!({
        "choices": [{"message": {"content": "done"}, "finish_reason": "stop"}],
    }));
    let provider = server
        .mock_async(move |when, then| {
            when.method(POST).path("/chat/completions");
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response.clone());
        })
        .await;

    let default = run_example(root, "default.json", &[], true).await;
    assert_eq!(Value::Null, default["limits"]["max_requests"]);
    assert_eq!(5, default["limits"]["automatic_retries"]);
    assert_eq!(1, default["agent"]["usage"]["model_requests"]);
    provider.assert_hits_async(1).await;

    let capped = run_example(
        root,
        "capped.json",
        &["--max-requests", "1", "--max-output-tokens", "512"],
        true,
    )
    .await;
    assert_eq!(1, capped["limits"]["max_requests"]);
    assert_eq!(5, capped["limits"]["automatic_retries"]);
    assert_eq!(512, capped["limits"]["max_output_tokens"]);
    assert_eq!(512, capped["provider_settings"][0]["max_output_tokens"]);
    assert_eq!(1, capped["agent"]["usage"]["model_requests"]);
    provider.assert_hits_async(2).await;

    let no_retry = run_example(root, "no-retry.json", &["--no-provider-retry"], true).await;
    assert_eq!(0, no_retry["limits"]["automatic_retries"]);
    assert_eq!(1, no_retry["agent"]["usage"]["model_requests"]);
    provider.assert_hits_async(3).await;
}

#[tokio::test]
async fn temporary_rate_limit_respects_retry_and_request_budgets() {
    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    prepare(root.path(), &server, "finish the task");
    let one_attempt_budget = ["--max-requests", "1"];
    let two_attempt_budget = ["--max-requests", "2"];
    for (header, body, attempts, options) in [
        (
            "0",
            r#"{"error":{"code":"rate_limit_exceeded"}}"#,
            2,
            &two_attempt_budget[..],
        ),
        (
            "0",
            r#"{"error":{"code":"insufficient_quota"}}"#,
            1,
            &[][..],
        ),
        (
            "120",
            r#"{"error":{"code":"rate_limit_exceeded"}}"#,
            2,
            &two_attempt_budget[..],
        ),
        (
            "60",
            r#"{"error":{"code":"rate_limit_exceeded"}}"#,
            1,
            &one_attempt_budget[..],
        ),
    ] {
        let provider = server
            .mock_async(move |when, then| {
                when.method(POST).path("/chat/completions");
                then.status(429).header("retry-after", header).body(body);
            })
            .await;
        let output = format!("rate-{attempts}-{header}.json");
        let report = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_example(root.path(), &output, options, false),
        )
        .await
        .expect("terminal failures must return control without a retry delay");
        provider.assert_hits_async(attempts).await;
        assert_eq!(
            attempts,
            report["agent"]["usage"]["model_requests"].as_u64().unwrap() as usize
        );
        provider.delete_async().await;
    }
}

fn prepare(root: &Path, server: &MockServer, prompt: &str) {
    fs::create_dir(root.join("workspace")).unwrap();
    fs::write(root.join("config.toml"), config(server)).unwrap();
    fs::write(root.join("prompt.txt"), prompt).unwrap();
}

async fn run_example(root: &Path, output: &str, extra_args: &[&str], passed: bool) -> Value {
    let mut args = Vec::new();
    for (flag, path) in [
        ("--workspace", "workspace"),
        ("--data-dir", "session-data"),
        ("--config", "config.toml"),
        ("--prompt-file", "prompt.txt"),
        ("--output", output),
    ] {
        args.extend([flag.into(), root.join(path).to_str().unwrap().into()]);
    }
    args.extend([
        "--max-context-tokens".into(),
        CONTEXT_TOKENS.to_string(),
        "--timeout".into(),
        "10".into(),
        "--no-agents".into(),
        "--no-skills".into(),
    ]);
    args.extend(extra_args.iter().map(|value| (*value).to_owned()));
    let args = example::arguments(args.into_iter()).unwrap();
    let completed = example::execute(args).await.unwrap();
    let report: Value = serde_json::from_slice(&fs::read(root.join(output)).unwrap()).unwrap();
    assert_eq!(passed, completed, "{output} error: {}", report["error"]);
    assert_eq!(passed, report["runtime_completed"]);
    assert_eq!(true, report["cleanup"]["closed"]);
    report
}

fn assert_terminal(report: &Value) {
    let path = Path::new(report["events_path"].as_str().unwrap());
    let persisted = Session::read_agents(path).unwrap();
    assert_eq!(report["agents"], json!(persisted));
    let events = EventStore::replay(path).unwrap();
    let turn = report["agent"]["turn"].as_u64().unwrap();
    let settlements = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.operation"
                    && value["record"]["operation"] == "turn_settled" =>
            {
                Some((event, &value["record"]))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(1, settlements.len());
    let (event, settlement) = settlements[0];
    assert_eq!("main", settlement["address"]);
    assert_eq!(turn, settlement["turn"]);
    assert_eq!(report["agent"]["status"], settlement["status"]);
    assert_eq!(report["agent"]["last_error"], settlement["error"]);
    let terminals = events
        .iter()
        .filter(|item| {
            item.payload.completed_turn().is_some()
                || (item.payload.kind_name().starts_with("turn.")
                    && !matches!(item.payload, EventPayload::TurnStarted { .. }))
        })
        .collect::<Vec<_>>();
    assert_eq!(1, terminals.len());
    let terminal = terminals[0];
    if report["runtime_completed"] == true {
        assert_eq!(terminal.id, event.id);
        assert_eq!(event.payload.completed_turn(), Some(("main", turn)));
        assert_eq!(report["agent"]["last_output"], settlement["output"]);
        assert_eq!(1, report["facts"]["turns_completed"]);
        let (index, _) = TurnIndex::read(path).unwrap();
        assert_eq!(turn, index.summary_at(event.id).unwrap().0);
        assert_eq!(
            event.id,
            index.history_points("main", u64::MAX, 1)[0].event_id
        );
        assert_settlement_boundary(&events, event.id, turn, &settlement["output"]);
    } else {
        assert!(terminal.id < event.id);
        assert!(event.payload.completed_turn().is_none());
        assert!(report["facts"].get("turns_completed").is_none());
        let (agent, id, status) = match &terminal.payload {
            EventPayload::TurnInterrupted {
                conversation, turn, ..
            } => (conversation, *turn, "interrupted"),
            EventPayload::TurnCancelled {
                conversation, turn, ..
            } => (conversation, *turn, "stopped"),
            other => panic!("unexpected terminal event {other:?}"),
        };
        assert_eq!(("main", turn), (agent.as_str(), id));
        assert_eq!(status, settlement["status"]);
    }
}

fn assert_settlement_boundary(events: &[StoredEvent], settlement: u64, turn: u64, output: &Value) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("events.jsonl");
    let mut journal = Vec::new();
    for event in events.iter().take_while(|event| event.id <= settlement) {
        serde_json::to_writer(&mut journal, event).unwrap();
        journal.push(b'\n');
    }
    // Without the terminating newline, even a complete JSON object is an uncommitted tail.
    fs::write(&path, &journal[..journal.len() - 1]).unwrap();
    let (before, cursor) = Session::read_agents_with_cursor(&path).unwrap();
    assert!(cursor < settlement);
    assert_eq!(before[0].status, AgentStatus::Interrupted);
    assert!(before[0].last_output.is_none());
    assert!(
        TurnIndex::read(&path)
            .unwrap()
            .0
            .summary_at(settlement)
            .is_none()
    );

    fs::write(&path, journal).unwrap();
    let (after, cursor) = Session::read_agents_with_cursor(&path).unwrap();
    assert_eq!(cursor, settlement);
    assert_eq!(after[0].status, AgentStatus::Idle);
    assert_eq!(after[0].last_output.as_deref(), output.as_str());
    let (index, _) = TurnIndex::read(&path).unwrap();
    assert_eq!(turn, index.summary_at(settlement).unwrap().0);
    assert_eq!(
        settlement,
        index.history_points("main", u64::MAX, 1)[0].event_id
    );
}

fn config(server: &MockServer) -> String {
    format!(
        r#"default_model = {{ connection = "test-route", model = "session-task-fixture" }}
[model.test-route."session-task-fixture"]
think = "off"
context_window = 65536
max_output_tokens = 1024
[provider.test-route]
format = "openai-chat"
base_url = "{}"
api_key = "mock-only"
profile = "compatible"
[discovery]
auto_discover = false
[handoff]
enabled = false
[plugin]
enabled = false
"#,
        server.url("")
    )
}
