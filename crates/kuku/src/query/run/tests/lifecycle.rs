use super::*;
use crate::log::{BufferedLogWriter, LogLevel};
use crate::query::provider::emit_runtime_log;

fn reply() -> Vec<ProviderChunk> {
    vec![
        ProviderChunk::TextDelta {
            text: "complete".into(),
        },
        ProviderChunk::StopReason {
            reason: ModelStopReason::EndTurn,
        },
        ProviderChunk::StreamEnd,
    ]
}

#[tokio::test]
async fn completion_without_an_observer_does_not_settle_the_turn() {
    let mut fixture = Fixture::new().await;
    let turn = fixture.run.work.turn;
    fixture.stream(reply());
    let WorkerExit::Completed(output) = fixture.drive().await.unwrap() else {
        panic!("expected the model reply");
    };
    assert_eq!(output.text, "complete");
    assert_eq!(output.turn, turn);
    assert!(fixture.events().iter().any(|event| matches!(
        &event.payload, EventPayload::ModelResponse { text, .. } if text == "complete"
    )));
    fixture.assert_unsettled();
    assert!(matches!(
        fixture.drive().await,
        Err(DriveFailure::Execution(Error::InvalidEventStream(message)))
            if message.contains("without a durable completion")
    ));
}

#[tokio::test]
async fn question_pause_releases_execution_and_returns_a_typed_exit() {
    let mut fixture = Fixture::new().await;
    let pending = &fixture.run.work;
    pending
        .session
        .request_question(
            "main",
            pending.execution,
            pending.turn,
            "ask",
            serde_json::from_value(serde_json::json!({
                "question": "Choose a target", "options": ["first", "second"], "required": true
            }))
            .unwrap(),
            "Wait for a target.",
        )
        .unwrap();
    fixture.stream(reply());
    assert!(matches!(fixture.drive().await, Ok(WorkerExit::Paused)));
    assert!(fixture.session().active_executions().is_empty());
    assert_eq!(
        fixture.session().agent("main").unwrap().status,
        crate::AgentStatus::Waiting
    );
    fixture.assert_unsettled();
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.payload, EventPayload::TurnInterrupted { .. }))
    );
}

#[tokio::test]
async fn partial_stream_error_returns_visible_text_for_session_settlement() {
    let mut fixture = Fixture::new().await;
    fixture.stream(vec![
        ProviderChunk::TextDelta {
            text: "unfinished".into(),
        },
        ProviderChunk::ServerError {
            code: "rate_limit_error".into(),
            message: "slow down".into(),
        },
    ]);
    assert!(matches!(
        fixture.drive().await,
        Err(DriveFailure::PartialReply(Error::Provider { kind, .. }, reply))
            if reply.text == "unfinished" && !reply.truncated && kind.as_event_kind() == "rate_limited"
    ));
    let events = fixture.events();
    assert!(events.iter().any(|event| matches!(
        &event.payload, EventPayload::ModelError { kind, .. } if kind == "rate_limited"
    )));
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ModelResponse { .. } | EventPayload::TurnInterrupted { .. }
    )));
}

#[tokio::test]
async fn log_progress_and_best_effort_persistence_are_independent_of_observation() {
    for fail_write in [false, true] {
        let mut fixture = Fixture::new().await;
        let path = fixture.directory.path().join("runtime.jsonl");
        let mut observer = fixture.session().observe_agent_with_activity(0, "main");
        let pending = &mut fixture.run.work;
        pending.runtime_log_writer = BufferedLogWriter::with_flush_every(&path, 1);
        if fail_write {
            pending.runtime_log_writer.set_fail_after_bytes(Some(0));
        }
        emit_runtime_log(pending, LogLevel::Warn, "runtime.test", "test log", None).unwrap();
        assert_eq!(
            std::fs::read_to_string(path).is_ok_and(|s| s.contains("runtime.test")),
            !fail_write
        );
        let mut logged = false;
        while let Some(observation) = observer.try_next().unwrap() {
            if let crate::Observation::Live { event, .. } = observation {
                logged |=
                    matches!(*event, UiEvent::Log { record } if record.kind == "runtime.test");
            }
        }
        assert!(logged);
        drop(observer);
        fixture.stream(reply());
        assert!(matches!(
            fixture.drive().await,
            Ok(WorkerExit::Completed(_))
        ));
    }
}

#[tokio::test]
async fn completion_flush_failure_does_not_block_delivery() {
    let mut fixture = Fixture::new().await;
    let path = fixture.directory.path().join("runtime.jsonl");
    let pending = &mut fixture.run.work;
    pending.runtime_log_writer = BufferedLogWriter::with_flush_every(&path, 64);
    pending.runtime_log_writer.set_fail_after_bytes(Some(0));
    emit_runtime_log(pending, LogLevel::Info, "runtime.test", "test log", None).unwrap();
    assert!(!path.exists());
    fixture.stream(reply());
    assert!(
        matches!(fixture.drive().await, Ok(WorkerExit::Completed(output)) if output.text == "complete")
    );
}

#[tokio::test]
async fn completion_persists_runtime_model_usage_log() {
    let mut fixture = Fixture::new().await;
    let log_path = fixture.directory.path().join("runtime.jsonl");
    fixture.run.work.runtime_log_writer = BufferedLogWriter::with_flush_every(&log_path, 1);
    let mut chunks = reply();
    chunks.insert(
        1,
        ProviderChunk::StreamUsage {
            input_tokens: Some(120),
            output_tokens: Some(30),
            cache_read_input_tokens: Some(900),
            cache_creation_input_tokens: Some(0),
        },
    );
    fixture.stream(chunks);
    assert!(matches!(
        fixture.drive().await,
        Ok(WorkerExit::Completed(output)) if output.text == "complete" && output.usage.as_ref().and_then(|usage|usage.output_tokens) == Some(30)
    ));
    let log = std::fs::read_to_string(log_path).unwrap();
    assert!(log.contains("\"kind\":\"runtime.model_usage\""));
    assert!(log.contains("\"request_id\":\"req_tool_stream\""));
    assert!(log.contains("\"cache_read_input_tokens\":900"));
    assert!(log.contains("\"cache_hit_rate\":"));
}

#[tokio::test]
async fn usage_overflow_persists_attempt_and_fails_execution() {
    let mut fixture = Fixture::new().await;
    fixture.run.work.cumulative.output_tokens = Some(u64::MAX);
    let mut chunks = reply();
    chunks.insert(
        1,
        ProviderChunk::StreamUsage {
            input_tokens: None,
            output_tokens: Some(1),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
        },
    );
    fixture.stream(chunks);
    assert!(matches!(
        fixture.drive().await,
        Err(DriveFailure::Execution(Error::InvalidEventStream(message))) if message == "model usage overflow"
    ));
    assert_eq!(
        1,
        fixture
            .events()
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::ModelResponse { .. }))
            .count()
    );
}

#[tokio::test]
async fn async_error_completion_is_counted_exactly_once() {
    let mut fixture = Fixture::new().await;
    fixture.run.work.record_tool_call("run_command");
    fixture.add_slot("tool_error", WorkspaceAccess::Independent);
    fixture.finish_slot(
        "tool_error",
        ToolResultEnvelope::error("command timed out", "timeout output"),
    );
    fixture.advance().await;
    fixture.stream(reply());
    let WorkerExit::Completed(output) = fixture.drive().await.unwrap() else {
        panic!("expected completed execution");
    };
    assert_eq!(1, output.tool_summary.total_calls);
    assert_eq!(1, output.tool_summary.errors);
    assert_eq!(
        1,
        fixture
            .events()
            .iter()
            .filter(|event| matches!(
                &event.payload,
                EventPayload::ToolResult { tool_call_id, status, structured: Some(value), .. }
                    if tool_call_id == "tool_error" && status == "error" && value["kind"] == "error"
            ))
            .count()
    );
}

#[tokio::test]
async fn length_stop_fails_without_completing_the_turn() {
    let mut fixture = Fixture::new().await;
    fixture.stream(vec![
        ProviderChunk::TextDelta {
            text: "partial output".into(),
        },
        ProviderChunk::StopReason {
            reason: ModelStopReason::Length,
        },
        ProviderChunk::StreamEnd,
    ]);
    assert!(matches!(
        fixture.drive().await,
        Err(DriveFailure::Execution(Error::Provider { .. }))
    ));
    fixture.assert_rejected_tool_response(ModelStopReason::Length);
}
