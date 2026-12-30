use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use httpmock::prelude::{MockServer, POST};
use kuku::event::{EventPayload, ModelStopReason, StoredEvent};
use kuku::log::{LogLevel, LogRecord, LogScope, logs_root, session_log_path};
use kuku::{
    AdapterFuture, AgentStatus, Input, ModelAdapter, ModelEvent, ModelRequest, ModelStream,
    Observation, Session, SessionObserver, SessionOptions, UiEvent,
};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_stream::wrappers::ReceiverStream;

use super::common::{SESSION_EVENT_TIMEOUT as WAIT, anthropic_sse_response, test_config};
use super::provider_session::{open_main, send_and_wait};
use super::{assert_single_terminal, options};

#[derive(Debug)]
struct ControlledModel(Mutex<Option<mpsc::Receiver<kuku::Result<ModelEvent>>>>);

impl ModelAdapter for ControlledModel {
    fn stream(&self, _: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        let stream = self.0.lock().unwrap().take().expect("one model request");
        Box::pin(async move { Ok(Box::pin(ReceiverStream::new(stream)) as ModelStream) })
    }
}

async fn controlled_session(
    workspace: &Path,
    data: &Path,
) -> (Session, mpsc::Sender<kuku::Result<ModelEvent>>) {
    let (send, receive) = mpsc::channel(1);
    let mut options = SessionOptions::new(workspace, data, test_config());
    options.model_adapter = Some(Arc::new(ControlledModel(Mutex::new(Some(receive)))));
    send.try_send(Ok(ModelEvent::StreamStart {
        request_id: "fixture".into(),
    }))
    .unwrap();
    (open_main(options).await, send)
}

#[tokio::test]
async fn closing_during_turn_setup_retires_the_admitted_input() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let server = MockServer::start_async().await;
    let fresh = server
        .mock_async(|when, then| {
            when.method(POST)
                .path("/v1/messages")
                .body_contains("fresh task");
            then.status(200).body(anthropic_sse_response(json!({
                "content": [{"type":"text","text":"done"}]
            })));
        })
        .await;
    let mut settings = options(workspace.path(), data.path(), server.base_url());
    let session = open_main(settings.clone()).await;
    settings.session_id = Some(session.id().into());
    let paused = kuku::test_support::pause_next_turn_start(session.events_path());
    let original = session.send(Input::new("old", "main", "old task")).unwrap();
    let release = timeout(WAIT, paused).await.unwrap().unwrap();
    let turn = session.agent("main").unwrap().turn.unwrap();

    // Poll close once to set the shutdown barrier before the worker checks its execution.
    let mut close = std::pin::pin!(session.close());
    tokio::select! {
        biased;
        result = &mut close => panic!("closed while the worker was paused: {result:?}"),
        _ = std::future::ready(()) => {}
    }
    drop(release);
    timeout(WAIT, close).await.unwrap().unwrap();

    let session = Session::open(settings).await.unwrap();
    assert_eq!(session.agent("main").unwrap().status, AgentStatus::Stopped);
    assert_eq!(
        session.input_outcome(&original).unwrap(),
        kuku::InputOutcome::Stopped { turn }
    );
    let events = session.events(0, 128).unwrap();
    assert_single_terminal(&events, turn, AgentStatus::Stopped);
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::TurnCancelled {
            stop_source: kuku::StopSource::SessionClosed,
            ..
        }
    )));
    let new = session
        .send(Input::new("new", "main", "fresh task"))
        .unwrap();
    assert_eq!(
        session.wait_for_agent("main").await.unwrap().status,
        AgentStatus::Idle
    );
    let admissions: Vec<_> = session
        .events(0, 128)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::Unknown(data) if data["record"]["operation"] == "inputs_accepted" => {
                Some(data["record"]["receipt_ids"].clone())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        admissions,
        [json!([original.event_id]), json!([new.event_id])]
    );
    fresh.assert_hits_async(1).await;
    session.close().await.unwrap();
}

#[tokio::test]
async fn cancel_interrupts_stream_preflight_before_any_response_content() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (session, stream) = controlled_session(workspace.path(), data.path()).await;
    session.send(Input::new("input", "main", "wait")).unwrap();
    // Capacity returns only after preflight consumes the stream-start frame.
    drop(timeout(WAIT, stream.reserve()).await.unwrap().unwrap());
    timeout(WAIT, session.cancel("main"))
        .await
        .unwrap()
        .unwrap();
    assert!(stream.is_closed());
    let stopped = session.agent("main").unwrap();
    assert_eq!(stopped.status, AgentStatus::Stopped);
    let events = session.events(0, 128).unwrap();
    assert_single_terminal(&events, stopped.turn.unwrap(), AgentStatus::Stopped);
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ModelResponse { .. } | EventPayload::ModelError { .. }
    )));
    session.close().await.unwrap();
}

#[tokio::test]
async fn cancellation_keeps_reported_usage_before_and_after_first_output_once() {
    for streaming in [false, true] {
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (session, stream) = controlled_session(workspace.path(), data.path()).await;
        session.send(Input::new("input", "main", "wait")).unwrap();
        timeout(WAIT, async {
            stream
                .send(Ok(ModelEvent::Report {
                    report: kuku::ProviderReport {
                        cost_usd: Some(0.00001),
                        ..Default::default()
                    },
                }))
                .await
                .unwrap();
            stream
                .send(Ok(ModelEvent::StreamUsage {
                    input_tokens: Some(40),
                    output_tokens: None,
                    cache_read_input_tokens: Some(10),
                    cache_creation_input_tokens: None,
                }))
                .await
                .unwrap();
            if streaming {
                stream
                    .send(Ok(ModelEvent::TextDelta {
                        text: "partial".into(),
                    }))
                    .await
                    .unwrap();
                stream
                    .send(Ok(ModelEvent::StreamUsage {
                        input_tokens: None,
                        output_tokens: Some(2),
                        cache_read_input_tokens: None,
                        cache_creation_input_tokens: None,
                    }))
                    .await
                    .unwrap();
            }
            // The one-slot channel is empty after the worker consumes the last frame.
            drop(stream.reserve().await.unwrap());
            session.cancel("main").await.unwrap();
        })
        .await
        .unwrap();
        let stopped = session.agent("main").unwrap();
        let usage = stopped.usage;
        assert_eq!(AgentStatus::Stopped, stopped.status);
        assert_eq!(1, usage.model_requests);
        assert_eq!(u64::from(!streaming), usage.unreported_requests);
        assert_eq!(Some(40), usage.input_tokens);
        assert_eq!(streaming.then_some(2), usage.output_tokens);
        assert_eq!(Some(25.0), usage.cache_hit_percent());
        assert_eq!(10_000, usage.costs.reported_nanodollars);
        assert_eq!(0, usage.costs.estimated_requests);
        assert_eq!(0, usage.ttft_requests);
        assert_eq!(0, usage.measured_elapsed_us);
        let events = session.events(0, 128).unwrap();
        assert_single_terminal(&events, stopped.turn.unwrap(), AgentStatus::Stopped);
        assert_eq!(1, events.iter().filter(|event| matches!(
            &event.payload, EventPayload::Unknown(value) if value["kind"] == "runtime.model_usage"
        )).count());
        let path = session.events_path().to_owned();
        session.close().await.unwrap();
        assert_eq!(
            usage,
            Session::read_view(&path, "main").unwrap().snapshot.usage
        );
        let (index, _) = kuku::session::TurnIndex::read(&path).unwrap();
        let point = &index.history_points("main", u64::MAX, 1)[0];
        let (_, summary) = index.summary_at(point.event_id).unwrap();
        assert_eq!(usage.input_tokens, summary.input_tokens);
        assert_eq!(usage.output_tokens, summary.output_tokens);
        assert_eq!(usage.cache_hit_percent(), summary.cache_hit_percent);
    }
}

async fn observed_request_log(observer: &mut SessionObserver, session: &Session) -> LogRecord {
    timeout(WAIT, async {
        let mut start = None;
        let mut request = None;
        loop {
            let observation = observer.next().await.unwrap().expect("live request log");
            let Observation::Live {
                agent, turn, event, ..
            } = observation
            else {
                continue;
            };
            assert_eq!(agent, "main");
            match *event {
                UiEvent::TurnStart { turn } => assert!(start.replace(turn).is_none()),
                UiEvent::ModelRequest {
                    turn, request_id, ..
                } => {
                    assert_eq!(start, Some(turn));
                    assert!(request.replace(request_id).is_none());
                }
                UiEvent::Log { record } if record.kind == "runtime.model_request" => {
                    assert_eq!(record.level, LogLevel::Info);
                    assert_eq!(record.scope, LogScope::Runtime);
                    assert_eq!(record.session_id.as_deref(), Some(session.id()));
                    assert_eq!(record.turn, Some(turn));
                    assert_eq!(
                        record.data.as_ref().unwrap()["request_id"],
                        request.unwrap()
                    );
                    return record;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("missing runtime.model_request observation")
}

fn log_records(path: &Path) -> Vec<LogRecord> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn assert_persisted_logs(data: &Path, session: &Session, log: &LogRecord, events: &[StoredEvent]) {
    let session_log = session_log_path(data, session.id()).unwrap();
    assert!(log_records(&session_log).iter().any(|record| {
        record.kind == "session.turn_start"
            && record.scope == LogScope::Session
            && record.session_id == log.session_id
            && record.turn == log.turn
    }));
    let runtime = fs::read_dir(logs_root(data).join("runtime")).unwrap();
    let records = runtime
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .flat_map(|path| log_records(&path));
    assert_eq!(records.filter(|record| record == log).count(), 1);
    for event in events {
        let payload = serde_json::to_value(&event.payload).unwrap();
        assert!(payload.get("log").is_none() && payload.get("debug").is_none());
        assert_ne!(event.payload.kind_name(), "runtime.model_request");
    }
}

#[tokio::test]
async fn request_log_is_observable_before_flush_and_persists_on_completion() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (session, stream) = controlled_session(workspace.path(), data.path()).await;
    let mut observer = session.observe(0);
    session.send(Input::new("input", "main", "say ok")).unwrap();
    timeout(
        WAIT,
        stream.send(Ok(ModelEvent::TextDelta { text: "ok".into() })),
    )
    .await
    .unwrap()
    .unwrap();
    let log = observed_request_log(&mut observer, &session).await;
    let runtime = logs_root(data.path()).join("runtime");
    assert!(!runtime.exists() || fs::read_dir(runtime).unwrap().next().is_none());
    drop(observer);
    for event in [
        ModelEvent::StopReason {
            reason: ModelStopReason::EndTurn,
        },
        ModelEvent::StreamEnd,
    ] {
        timeout(WAIT, stream.send(Ok(event)))
            .await
            .unwrap()
            .unwrap();
    }
    drop(stream);
    let done = session.wait_for_agent("main").await.unwrap();
    assert_eq!(done.status, AgentStatus::Idle, "{:?}", done.last_error);
    assert_eq!(done.last_output.as_deref(), Some("ok"));
    assert_eq!(done.turn, log.turn);
    let events = session.events(0, 128).unwrap();
    assert_single_terminal(&events, done.turn.unwrap(), AgentStatus::Idle);
    assert!(matches!(
        &events[0].payload,
        EventPayload::SessionCreated { session_id, ts, created_at, .. }
            if session_id == session.id() && ts.ends_with('Z') && created_at.ends_with('Z')
    ));
    assert_persisted_logs(data.path(), &session, &log, &events);
    session.close().await.unwrap();
    assert_eq!(fs::read_dir(workspace.path()).unwrap().count(), 0);
}

async fn check_provider_failure(status: u16, body: &str, expected_kind: &str) {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let server = MockServer::start_async().await;
    let response = server
        .mock_async(|when, then| {
            when.method(POST).path("/v1/messages");
            then.status(status).body(body);
        })
        .await;
    let session = open_main(options(workspace.path(), data.path(), server.base_url())).await;
    let mut observer = session.observe(0);
    let failed = send_and_wait(&session, "input", "summarize", AgentStatus::Interrupted).await;
    assert!(failed.last_error.is_some());
    let log = observed_request_log(&mut observer, &session).await;
    let turn = failed.turn.unwrap();
    assert_eq!(log.turn, Some(turn));
    let events = session.events(0, 128).unwrap();
    assert_single_terminal(&events, turn, AgentStatus::Interrupted);
    let errors: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ModelError {
                turn,
                kind,
                request_id,
                ..
            } => {
                assert_eq!(log.data.as_ref().unwrap()["request_id"], *request_id);
                Some((*turn, kind.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(errors, [(turn, expected_kind)]);
    assert_persisted_logs(data.path(), &session, &log, &events);
    session.close().await.unwrap();
    response.assert_hits_async(1).await;
}

#[tokio::test]
async fn provider_rejection_keeps_request_diagnostics_and_interrupts_once() {
    check_provider_failure(500, "provider unavailable", "provider_unavailable").await;
    check_provider_failure(413, "context too large", "context_too_large").await;
}

#[tokio::test]
async fn stream_errors_keep_request_diagnostics_and_interrupt_once() {
    let error = "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"overloaded\"}}\n\n";
    check_provider_failure(200, error, "provider_unavailable").await;
    let reply = anthropic_sse_response(json!({"content":[{"type":"text","text":"partial"}]}));
    let (truncated, _) = reply.split_once("event: message_delta").unwrap();
    check_provider_failure(200, truncated, "invalid_response").await;
}

#[tokio::test]
async fn prompt_render_failure_interrupts_once_before_model_dispatch() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let prompts = tempfile::tempdir().unwrap();
    fs::create_dir(prompts.path().join("blocks")).unwrap();
    fs::write(
        prompts.path().join("blocks/project-policy.md"),
        "{{missing_key}}",
    )
    .unwrap();
    let server = MockServer::start_async().await;
    let request = server
        .mock_async(|when, then| {
            when.method(POST);
            then.status(500);
        })
        .await;
    let mut options = options(workspace.path(), data.path(), server.base_url());
    options.prompts_dir = Some(prompts.path().into());
    let session = open_main(options).await;
    let failed = send_and_wait(&session, "input", "summarize", AgentStatus::Interrupted).await;
    let error = failed.last_error.unwrap();
    assert!(error.contains("missing_key"), "{error}");
    let events = session.events(0, 128).unwrap();
    assert_single_terminal(&events, failed.turn.unwrap(), AgentStatus::Interrupted);
    assert!(!events.iter().any(|event| matches!(
        event.payload.kind_name(),
        "runtime.step_prepared" | "runtime.model_dispatched"
    )));
    session.close().await.unwrap();
    request.assert_hits_async(0).await;
}
