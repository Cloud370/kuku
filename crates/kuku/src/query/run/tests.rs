mod authorization;
mod cancellation;
mod lifecycle;
mod run_js;
mod streaming;

use std::sync::Arc;

use super::*;
use crate::Session;
use crate::event::{EventPayload, ModelStopReason, StoredEvent};
use crate::provider::chunk::{ProviderChunk, ReceivedChunk};
use crate::query::types::{ExecSlot, ModelStreamState, ToolKind, WorkspaceAccess};
use crate::tool::ToolResultEnvelope;

pub(super) struct Fixture {
    pub(super) run: TurnWorker,
    stop: watch::Sender<Option<StopSource>>,
    cancel: watch::Receiver<Option<StopSource>>,
    directory: tempfile::TempDir,
}

impl Fixture {
    pub(super) async fn new() -> Self {
        Self::with_limits(|_| {}).await
    }

    async fn with_limits(configure: impl FnOnce(&mut crate::RuntimeLimits)) -> Self {
        Self::with_options(|options| configure(&mut options.limits)).await
    }

    async fn with_options(configure: impl FnOnce(&mut crate::SessionOptions)) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let data = directory.path().join("data");
        let config = crate::config::test_config();
        let mut options = crate::SessionOptions::new(directory.path(), &data, config);
        options.limits.retry_transient_provider_errors = false;
        configure(&mut options);
        let session = Session::open(options).await.unwrap();
        let (execution, turn) = session.begin_test_turn("main");
        let setup = session
            .turn_setup(
                "main",
                crate::AgentConfig {
                    no_skills: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let (stop, cancel) = watch::channel(None);
        let run = setup.start_turn(execution, turn, &cancel).await.unwrap();
        assert!(matches!(run.phase, WorkerPhase::Ready));
        Self {
            run,
            stop,
            cancel,
            directory,
        }
    }

    fn session(&self) -> &Session {
        &self.run.work.session
    }

    fn stream(&mut self, chunks: Vec<ProviderChunk>) -> &mut ModelStreamState {
        assert!(matches!(self.run.phase, WorkerPhase::Ready));
        self.run.phase = WorkerPhase::Streaming(Box::new(tool_stream_state(chunks)));
        let WorkerPhase::Streaming(streaming) = &mut self.run.phase else {
            unreachable!()
        };
        streaming
    }

    async fn finish_tool_stream(&mut self, chunks: Vec<ProviderChunk>) -> Result<StepOutcome> {
        let mut streaming = tool_stream_state(chunks);
        while TurnWorker::poll_stream_chunk(&mut self.run.work, &mut streaming)
            .await
            .map_err(DriveFailure::into_error)?
            .is_some()
        {}
        crate::query::step::finish_streaming(&mut self.run.work, streaming).await
    }

    async fn drive(&mut self) -> std::result::Result<WorkerExit, DriveFailure> {
        self.run.drive().await
    }

    async fn advance(&mut self) {
        assert!(
            self.run
                .advance(&mut self.cancel)
                .await
                .unwrap()
                .is_continue()
        );
    }

    fn events(&self) -> Vec<StoredEvent> {
        self.session().events(0, 256).unwrap()
    }

    fn assert_unsettled(&self) {
        assert!(
            !self
                .events()
                .iter()
                .any(|event| event.payload.completed_turn() == Some(("main", self.run.work.turn)))
        );
    }

    fn assert_rejected_tool_response(&self, expected: ModelStopReason) {
        self.assert_unsettled();
        let events = self.events();
        assert!(events.iter().any(|event| matches!(
            &event.payload,
            EventPayload::ModelResponse { stop_reason: reason, .. } if reason == &expected
        )));
        assert!(!events.iter().any(|event| matches!(
            event.payload,
            EventPayload::ToolCall { .. }
                | EventPayload::PermissionRequested { .. }
                | EventPayload::PermissionAllow { .. }
                | EventPayload::PermissionDeny { .. }
                | EventPayload::ToolResult { .. }
        )));
    }

    async fn queue(&mut self, id: &str, name: &str, args: serde_json::Value) {
        self.stream(vec![
            ProviderChunk::ToolCallStart {
                index: 0,
                id: id.into(),
                name: name.into(),
            },
            ProviderChunk::ToolCallArgDelta {
                index: 0,
                fragment: args.to_string(),
            },
            ProviderChunk::ToolCallStop { index: 0 },
            ProviderChunk::StopReason {
                reason: ModelStopReason::ToolUse,
            },
            ProviderChunk::StreamEnd,
        ]);
        while matches!(self.run.phase, WorkerPhase::Streaming(_)) {
            self.advance().await;
        }
        assert!(matches!(self.run.phase, WorkerPhase::Ready));
        assert_eq!(self.run.batch.queue.len(), 1);
    }

    async fn queue_command(&mut self) {
        self.queue(
            "tool_queued",
            "run_command",
            serde_json::json!({
                "program": "printf", "args": ["hi"], "cwd": ".", "timeout": 60,
            }),
        )
        .await;
    }

    pub(super) fn add_slot(&mut self, id: &str, access: WorkspaceAccess) {
        self.run.batch.slots.insert(
            id.into(),
            ExecSlot {
                tool_call_id: id.into(),
                conversation: self.run.work.conversation.clone(),
                kind: ToolKind::Command { pid: None },
                workspace_access: access,
                stop_source: None,
                job: None,
                label: id.into(),
                cancel: Arc::new(tokio::sync::Notify::new()),
            },
        );
    }

    fn finish_slot(&self, id: &str, result: ToolResultEnvelope) {
        self.run
            .batch
            .slot_event_tx
            .try_send((id.into(), SlotEvent::Done(result)))
            .unwrap();
    }
}

fn tool_stream_state(chunks: Vec<ProviderChunk>) -> ModelStreamState {
    let received_at = std::time::Instant::now();
    let stream = chunks
        .into_iter()
        .map(move |chunk| Ok(ReceivedChunk { chunk, received_at }));
    ModelStreamState {
        model_permit: None,
        retry_step: None,
        request_id: "req_tool_stream".to_string(),
        stream: Box::pin(tokio_stream::iter(stream)),
        provider_attempt: 1,
        accounting: Default::default(),
        accumulated_text: String::new(),
        accumulated_thinking: String::new(),
        model_phase: None,
        provider_replay: Vec::new(),
        stop_reason: None,
        tool_calls: Vec::new(),
        tool_arg_buffers: Vec::new(),
        tool_call_completions: Vec::new(),
        tool_stream_invalid: false,
        terminal_stream_invalid: false,
        stream_ended: false,
        provider_request_id: None,
        usage: None,
        request_timing: None,
        thinking_start: None,
        thinking_duration_ms: 0,
    }
}
