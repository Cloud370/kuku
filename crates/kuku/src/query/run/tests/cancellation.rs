use std::time::Duration;

use super::*;
use crate::permission::PermissionMode;
use crate::tool::builtin::test_helpers::noisy_timeout_command;

#[test]
fn cancelled_tool_result_envelope_has_correct_fields() {
    let result = ToolResultEnvelope::cancelled("test cancel");
    assert_eq!(result.status, "cancelled");
    assert_eq!(result.summary, "test cancel");
    assert!(result.model_content.is_empty());
    assert!(!result.truncated);
    assert_eq!(
        result.structured,
        Some(serde_json::json!({"kind": "cancelled"}))
    );
}

#[tokio::test]
async fn command_slot_preserves_timeout_truncation() {
    let mut fixture = Fixture::with_limits(|limits| limits.job_foreground_wait_ms = 30_000).await;
    let command = noisy_timeout_command(fixture.directory.path());
    let (program, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    fixture
        .queue(
            "tool_timeout",
            "run_command",
            serde_json::json!({
                "program": program, "args": [flag, command], "cwd": ".", "timeout": 1,
            }),
        )
        .await;
    fixture.advance().await;
    assert!(fixture.run.batch.slots.contains_key("tool_timeout"));
    tokio::time::timeout(Duration::from_secs(12), async {
        while !fixture.run.batch.slots.is_empty() {
            fixture.advance().await;
        }
    })
    .await
    .unwrap();
    assert!(fixture.events().iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { tool_call_id, status, truncated, structured: Some(value), .. }
            if tool_call_id == "tool_timeout" && status == "error" && *truncated
                && value["stop_source"] == "timeout"
    )));
}

async fn waiting_for_permission() -> Fixture {
    let mut fixture = Fixture::new().await;
    fixture.session().set_permission_mode(PermissionMode::Ask);
    fixture.queue_command().await;
    assert!(matches!(
        fixture.drive().await,
        Ok(WorkerExit::Permission(request)) if request.tool_call_id == "tool_queued"
    ));
    fixture
}

#[tokio::test]
async fn cleanup_rejects_mismatched_queued_tool() {
    let mut fixture = waiting_for_permission().await;
    let waiting = fixture.run.batch.queue[0].approval.as_mut().unwrap();
    waiting.tool_call_id = "tool_request".into();
    let error = fixture.run.cleanup(StopSource::Host).await.unwrap_err();
    assert!(matches!(error, Error::InvalidEventStream(message)
        if message.contains("tool_request") && message.contains("tool_queued")));
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ToolResult { .. }))
    );
}

#[tokio::test]
async fn failed_permission_cleanup_keeps_the_pending_request() {
    let mut fixture = waiting_for_permission().await;
    crate::event::EventStore::open(fixture.session().events_path())
        .unwrap()
        .fail_next_write_for_test();
    let error = fixture.run.cleanup(StopSource::Host).await.unwrap_err();
    assert!(matches!(error, Error::Io(_)));
    assert!(matches!(
        fixture.run.batch.queue[0].approval.as_ref(),
        Some(waiting) if waiting.tool_call_id == "tool_queued"
    ));
    assert_eq!(
        fixture.run.batch.queue.front().unwrap().tool_call.id,
        "tool_queued"
    );
}

#[tokio::test]
async fn cancellation_before_drive_closes_permission_without_a_decision() {
    let mut fixture = waiting_for_permission().await;
    fixture.stop.send(Some(StopSource::Host)).unwrap();
    assert!(matches!(fixture.drive().await, Ok(WorkerExit::Cancelled)));
    let events = fixture.events();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { tool_call_id, status, structured: Some(value), .. }
            if tool_call_id == "tool_queued" && status == "cancelled" && value["stop_source"] == "host"
    )));
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::PermissionDeny { .. }
            | EventPayload::PermissionAllow { .. }
            | EventPayload::TurnCancelled { .. }
    )));
}

#[tokio::test]
async fn step_cancellation_returns_to_the_session_before_dispatch() {
    let mut fixture = Fixture::new().await;
    fixture.queue_command().await;
    fixture.stop.send(Some(StopSource::Host)).unwrap();
    assert!(matches!(fixture.drive().await, Ok(WorkerExit::Cancelled)));
    assert!(fixture.run.batch.slots.is_empty());
    assert!(!fixture.events().iter().any(|event| matches!(
        &event.payload,
        EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched"
    )));
    fixture.assert_unsettled();
}

#[tokio::test]
async fn blocked_output_lookup_stops_with_its_running_command_and_settles_each_call() {
    use crate::query::batch::{Origin, propose};
    use crate::query::types::ToolCall;
    use serde_json::json;

    for (tool, args) in [
        ("read_output", json!({"name":"log"})),
        ("search_output", json!({"name":"log","text":"needle"})),
    ] {
        let mut fixture = Fixture::with_options(|options| {
            options.workspace_host = crate::WorkspaceExecutionHost::new(1, 1).unwrap();
            options.limits.workspace_io.output_timeout_ms =
                std::num::NonZeroU64::new(30_000).unwrap();
            options.limits.job_foreground_wait_ms = 30_000;
        })
        .await;
        let session = fixture.session().clone();
        session
            .save_named_value(
                "main",
                "log",
                crate::NamedValueSource::Text("needle".into()),
                false,
            )
            .await
            .unwrap();
        let _reader = session
            .workspace_execution_host()
            .output_reads()
            .acquire_owned()
            .await
            .unwrap();
        let command = if cfg!(windows) {
            json!({"program":"cmd.exe","args":["/D","/C","echo ready && ping -n 16 127.0.0.1 >nul"]})
        } else {
            json!({"program":"sh","args":["-c","echo ready; exec sleep 15"]})
        };
        let calls = [
            ("command", "run_command", command),
            ("lookup", tool, args),
            ("queued", "list_jobs", json!({})),
        ]
        .into_iter()
        .enumerate()
        .map(|(index, (id, name, args))| ToolCall {
            id: id.into(),
            name: name.into(),
            args,
            index: index as u64,
        })
        .collect();
        fixture.run.batch.queue =
            propose(&mut fixture.run.work, "tools", calls, Origin::Model, []).unwrap();
        fixture.advance().await;
        // Wait for evidence from the process itself before entering the lookup.
        let (id, event) = tokio::time::timeout(
            Duration::from_secs(5),
            fixture.run.batch.slot_event_rx.recv(),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(id, "command");
        assert!(matches!(event, SlotEvent::Output(_)));
        let stop = fixture.stop.clone();
        let (exit, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(biased; fixture.drive(), async {
                assert!(matches!(&session.events(0, 256).unwrap().last().unwrap().payload,
                    EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched"
                        && value["tool_call_id"] == "lookup"
                ));
                stop.send(Some(StopSource::User)).unwrap();
            })
        })
        .await
        .expect("cancellation waited for output capacity");
        assert!(matches!(exit, Ok(WorkerExit::Cancelled)));
        let events = fixture.events();
        let mut results = Vec::new();
        for event in &events {
            if let EventPayload::ToolResult {
                tool_call_id,
                status,
                structured,
                ..
            } = &event.payload
            {
                let facts = structured.as_ref().unwrap();
                assert_eq!(status, "cancelled", "{event:?}");
                assert_eq!(facts["stop_source"], "user");
                if tool_call_id == "command" {
                    assert_eq!(facts["termination"], "cancelled");
                    assert_eq!(facts["cleanup_incomplete"], false);
                }
                results.push(tool_call_id.as_str());
            }
        }
        results.sort_unstable();
        assert_eq!(results, ["command", "lookup", "queued"]);
    }
}

#[tokio::test]
async fn stopping_during_an_inline_write_records_the_actual_result_once() {
    let mut fixture = Fixture::new().await;
    fixture
        .queue(
            "save",
            "save_value",
            serde_json::json!({
                "name":"report", "value":"written once"
            }),
        )
        .await;
    let session = fixture.session().clone();
    let writer = session.hold_value_writer().await;
    fixture.add_slot("peer", WorkspaceAccess::Exclusive);
    let peer = fixture.run.batch.slots["peer"].cancel.clone();
    let tx = fixture.run.batch.slot_event_tx.clone();
    let stop = fixture.stop.clone();
    let (exit, ()) = tokio::join!(
        biased;
        fixture.drive(),
        async {
            let events = session.events(0, 256).unwrap();
            assert!(matches!(&events.last().unwrap().payload,
                EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched"
                    && value["tool_call_id"] == "save"
            ));
            stop.send(Some(StopSource::Host)).unwrap();
            tokio::time::timeout(Duration::from_secs(2), peer.notified()).await
                .expect("peer cancellation waited for the inline write");
            tx.send(("peer".into(), SlotEvent::Done(ToolResultEnvelope::cancelled("stopped"))))
                .await.unwrap();
            drop(writer);
        }
    );
    assert!(matches!(exit, Ok(WorkerExit::Cancelled)));
    assert_eq!(session.named_values("main").unwrap().len(), 1);
    let events = fixture.events();
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                ..
            } if tool_call_id == "save" => Some(status.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(results, ["ok"]);
    fixture.assert_unsettled();
}

#[tokio::test]
async fn cancelled_stream_drops_model_capacity_without_finishing_the_response() {
    let mut fixture = Fixture::new().await;
    let capacity = Arc::new(tokio::sync::Semaphore::new(1));
    let stream = fixture.stream(Vec::new());
    stream.model_permit = Some(capacity.clone().acquire_owned().await.unwrap());
    stream.stream = Box::pin(tokio_stream::pending());
    let stop = fixture.stop.clone();
    let cancel = async {
        tokio::task::yield_now().await;
        stop.send(Some(StopSource::User)).unwrap();
    };
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(fixture.drive(), cancel).0
    })
    .await
    .unwrap();
    assert!(matches!(result, Ok(WorkerExit::Cancelled)));
    assert_eq!(capacity.available_permits(), 1);
    fixture.assert_unsettled();
    assert!(
        !fixture
            .events()
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ModelResponse { .. }))
    );
}

#[tokio::test]
async fn cancel_keeps_output_the_actual_result_and_the_first_stop_source() {
    let mut fixture = Fixture::new().await;
    fixture.add_slot("tool_cancelled", WorkspaceAccess::Independent);
    fixture
        .run
        .batch
        .slots
        .get_mut("tool_cancelled")
        .unwrap()
        .request_stop(StopSource::Host);
    fixture
        .run
        .batch
        .slot_event_tx
        .try_send((
            "tool_cancelled".into(),
            SlotEvent::Output(crate::ToolEvent::Stdout {
                text: "last chunk".into(),
            }),
        ))
        .unwrap();
    fixture.finish_slot(
        "tool_cancelled",
        ToolResultEnvelope::ok_truncated(
            "finished after cancellation",
            "",
            serde_json::json!({"kind": "command_result"}),
        ),
    );
    let expected = (fixture.run.work.execution, fixture.run.work.turn);
    let mut observer = fixture.session().observe(0);
    fixture.stop.send(Some(StopSource::SessionClosed)).unwrap();
    assert!(matches!(fixture.drive().await, Ok(WorkerExit::Cancelled)));
    assert!(fixture.run.batch.slots.is_empty());
    assert!(fixture.events().iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { tool_call_id, status, summary, truncated, structured: Some(facts), .. }
            if tool_call_id == "tool_cancelled" && facts["stop_source"] == "host"
                && status == "ok" && summary == "finished after cancellation" && *truncated
    )));
    let mut progress = Vec::new();
    while let Some(observation) = observer.try_next().unwrap() {
        if let crate::Observation::Live {
            event,
            execution_id,
            turn,
            ..
        } = observation
        {
            assert_eq!(expected, (execution_id, turn));
            progress.push(*event);
        }
    }
    assert!(matches!(
        progress.as_slice(),
        [UiEvent::ToolOutput { event: crate::ToolEvent::Stdout { text }, .. }, UiEvent::ToolEnd { status, .. }]
            if text == "last chunk" && status == "ok"
    ));
}

#[tokio::test]
async fn execution_error_stops_active_tools_and_reports_late_cleanup_faults() {
    let mut fixture = Fixture::new().await;
    fixture
        .queue("invalid", "unknown", serde_json::json!({}))
        .await;
    fixture.run.batch.queue[0].origin = crate::query::batch::Origin::Harness;
    fixture.add_slot("running", WorkspaceAccess::Independent);
    let cancelled = fixture.run.batch.slots["running"].cancel.clone();
    let tx = fixture.run.batch.slot_event_tx.clone();
    let tool = async move {
        cancelled.notified().await;
        let mut result = ToolResultEnvelope::cancelled("cleanup failed");
        result.faults.cleanup_incomplete = true;
        tx.send(("running".into(), SlotEvent::Done(result)))
            .await
            .unwrap();
    };
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(fixture.drive(), tool).0
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(DriveFailure::Cleanup(error))
        if error.to_string().contains("tool cleanup did not finish")));
    assert!(fixture.run.batch.slots.is_empty());
    assert!(fixture.events().iter().any(|event| matches!(
        &event.payload, EventPayload::ToolResult { tool_call_id, status, .. }
            if tool_call_id == "running" && status == "cancelled"
    )));
}

#[tokio::test]
async fn a_failure_during_drain_still_settles_the_queued_call_once() {
    let mut fixture = Fixture::new().await;
    fixture.queue_command().await;
    fixture.add_slot("capture", WorkspaceAccess::Exclusive);
    fixture.finish_slot(
        "capture",
        ToolResultEnvelope::output_failure("capture failed", "missing output", "error", false),
    );
    let error = fixture.run.cleanup(StopSource::User).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("tool output could not be durably captured")
    );
    fixture.run.cleanup(StopSource::User).await.unwrap();
    let events = fixture.events();
    let cancelled = events.iter().filter(|event| matches!(
        &event.payload, EventPayload::ToolResult { tool_call_id, status, structured: Some(value), .. }
            if tool_call_id == "tool_queued" && status == "cancelled" && value["stop_source"] == "user"
    )).count();
    assert_eq!(cancelled, 1);
}

#[tokio::test]
async fn output_failure_stops_dispatch_and_drains_peers_before_returning() {
    let mut fixture = Fixture::with_limits(|limits| limits.max_tools_per_agent = 2).await;
    fixture.queue_command().await;
    fixture.add_slot("capture", WorkspaceAccess::Independent);
    fixture.add_slot("peer", WorkspaceAccess::Independent);
    fixture.finish_slot(
        "capture",
        ToolResultEnvelope::output_failure("capture failed", "missing output", "error", false),
    );
    let stop = fixture.run.batch.slots["peer"].cancel.clone();
    let tx = fixture.run.batch.slot_event_tx.clone();
    let peer = async move {
        stop.notified().await;
        tx.send((
            "peer".into(),
            SlotEvent::Done(ToolResultEnvelope::cancelled("stopped")),
        ))
        .await
        .unwrap();
    };
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        tokio::join!(fixture.drive(), peer).0
    })
    .await
    .unwrap();
    assert!(matches!(result, Err(DriveFailure::Cleanup(error))
        if error.to_string().contains("tool output could not be durably captured")));
    assert!(fixture.run.batch.slots.is_empty());
    assert!(fixture.run.batch.queue.is_empty());
    let events = fixture.events();
    assert!(!events.iter().any(|event| matches!(
        &event.payload, EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched"
    )));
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
    assert_eq!(
        results,
        [
            ("capture", "error"),
            ("peer", "cancelled"),
            ("tool_queued", "cancelled"),
        ]
    );
    assert!(events.iter().any(|event| matches!(
        &event.payload, EventPayload::ToolResult { tool_call_id, status, structured: Some(value), .. }
            if tool_call_id == "capture" && status == "error" && value["output_persistence_failed"] == true
    )));
    assert!(
        fixture
            .session()
            .close()
            .await
            .unwrap_err()
            .to_string()
            .contains("tool output could not be durably captured")
    );
}
