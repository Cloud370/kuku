use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::config::Config;
use crate::conversation::address::ConversationAddress;
use crate::error::Result;
use crate::log::LogRecord;
use crate::provider::chunk::ProviderChunk;
use crate::provider::types::ResolvedProvider;
use crate::tool::ToolDefinition;

/// The Session selects one route and tool registry for the admitted work.
pub(crate) struct TurnSetup {
    pub(crate) session: crate::Session,
    pub(crate) conversation: ConversationAddress,
    pub(crate) workspace: PathBuf,
    pub(crate) config: Arc<Config>,
    pub(crate) selection: crate::AgentConfig,
    pub(crate) resolved: ResolvedRuntime,
    pub(crate) input_sources: Arc<[crate::InputSource]>,
    pub(crate) input_skills: Vec<String>,
    pub(crate) feedback_before_wait: bool,
    pub(crate) resume_turn: bool,
    pub(crate) resume_input_turn: Option<u64>,
}

/// Final output from a completed Turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutput {
    pub session_id: String,
    pub conversation: ConversationAddress,
    pub text: String,
    pub usage: Option<crate::provider::types::ProviderUsage>,
    pub turn: u64,
    pub model_request_count: u64,
    pub thinking_duration_ms: u64,
    pub tool_summary: ToolSummary,
}

/// A pending permission request for a tool call.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PermissionRequest {
    pub id: String,
    pub conversation: ConversationAddress,
    pub turn: u64,
    pub tool_call_id: String,
    pub tool: String,
    /// Destination of a remote action requiring approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<crate::McpBinding>,
    pub risk: String,
    pub summary: String,
    pub candidate: String,
    pub source: String,
    /// Final working directory of the prepared action.
    #[serde(default)]
    pub workspace: Option<std::path::PathBuf>,
    /// Final arguments available for reviewing the prepared action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<serde_json::Value>,
}

impl PermissionRequest {
    pub(super) fn tool_request_id(address: &str, turn: u64, tool_call_id: &str) -> String {
        format!("permission:{address}:{turn}:{tool_call_id}")
    }
}

/// Identifies the kind of tool execution.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Simple,
    Command { pid: Option<u32> },
}

/// Events produced during a tool execution phase.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEvent {
    Stdout { text: String },
    Stderr { text: String },
}

/// Activity observed in the current model response stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPhase {
    /// The provider has emitted reasoning activity.
    Thinking,
    /// Visible response text is arriving.
    Streaming,
    /// The provider is preparing a tool call.
    ToolArguments,
}

/// Observed progress of a workspace or retained-output I/O operation.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ToolIoPhase {
    /// The operation does not hold a permit for its I/O capacity yet.
    WaitingForCapacity,
    /// The operation has a permit and is queued for a blocking worker.
    WaitingForWorker,
    /// A worker has entered the I/O operation.
    Executing,
    /// The operation passed its deadline and the worker has not confirmed the outcome yet.
    ConfirmingAfterTimeout,
}

/// Host-facing runtime event stream.
///
/// This enum is non-exhaustive; hosts must keep a fallback arm when matching it.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiEvent {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        text: String,
    },
    ModelProgress {
        phase: ModelPhase,
        preparing_file_contents: bool,
    },
    ModelOutputUsage {
        output_tokens: u64,
    },
    ToolStart {
        id: String,
        tool: String,
        summary: String,
        kind: ToolKind,
    },
    ToolOutput {
        id: String,
        event: ToolEvent,
    },
    ToolIo {
        id: String,
        phase: ToolIoPhase,
    },
    ToolEnd {
        id: String,
        status: String,
        summary: String,
        model_content: Option<String>,
        result: Option<serde_json::Value>,
    },
    PermissionRequested {
        request: PermissionRequest,
    },
    ModelRequest {
        model: String,
        provider: String,
        conversation: ConversationAddress,
        turn: u64,
        request_id: String,
        request_ordinal: u64,
    },
    Log {
        record: LogRecord,
    },
    TurnStart {
        turn: u64,
    },
    Done {
        output: TurnOutput,
    },
    Cancelled {
        turn: u64,
    },
}

/// Owned by one Session worker, independent of observers.
#[derive(Debug)]
pub(crate) struct TurnWorker {
    pub(super) work: Box<TurnState>,
    pub(super) phase: WorkerPhase,
    pub(super) batch: super::batch::ToolBatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum WorkspaceAccess {
    Independent,
    Read,
    Exclusive,
}

impl WorkspaceAccess {
    pub(super) fn conflicts_with(self, other: Self) -> bool {
        self != Self::Independent
            && other != Self::Independent
            && self.max(other) == Self::Exclusive
    }
}

pub(crate) struct ExecSlot {
    pub(crate) tool_call_id: String,
    pub(crate) conversation: ConversationAddress,
    pub(crate) kind: ToolKind,
    pub(crate) workspace_access: WorkspaceAccess,
    pub(crate) label: String,
    pub(crate) cancel: Arc<tokio::sync::Notify>,
    pub(super) stop_source: Option<crate::StopSource>,
    pub(super) job: Option<Box<super::job_slots::ForegroundJob>>,
}

impl ExecSlot {
    pub(super) fn request_stop(&mut self, source: crate::StopSource) {
        if let Some(job) = &self.job {
            let _ = job.stop_handle().set(source);
        } else {
            self.stop_source.get_or_insert(source);
        }
        self.cancel.notify_one();
    }
}

impl std::fmt::Debug for ExecSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExecSlot")
            .field("tool_call_id", &self.tool_call_id)
            .field("kind", &self.kind)
            .field("workspace_access", &self.workspace_access)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(crate) enum SlotEvent {
    Output(ToolEvent),
    Done(crate::tool::ToolResultEnvelope),
    JobControlDone(crate::tool::ToolResultEnvelope),
}

#[derive(Debug)]
pub(super) enum WorkerPhase {
    Ready,
    Streaming(Box<ModelStreamState>),
    Finished,
}

pub(super) type CumulativeUsage = crate::provider::types::ProviderUsage;

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct ToolSummary {
    pub total_calls: u64,
    pub names: Vec<String>,
    pub denied: u64,
    pub errors: u64,
    pub rounds: u64,
}

#[derive(Debug)]
pub(super) struct TurnState {
    pub(super) session_id: String,
    pub(super) conversation: ConversationAddress,
    pub(super) session: crate::Session,
    pub(super) execution: u64,
    pub(super) selection: crate::AgentConfig,
    pub(super) input_sources: Arc<[crate::InputSource]>,
    pub(super) source_fingerprint: std::sync::OnceLock<String>,
    pub(super) input_skills: Vec<String>,
    pub(super) resume_input_turn: Option<u64>,
    pub(super) events_path: PathBuf,
    pub(super) kuku_home: PathBuf,
    pub(super) workspace: PathBuf,
    pub(super) turn: u64,
    pub(super) request_num: u64,
    pub(super) cumulative: CumulativeUsage,
    // The worker outlives the futures dropped when Stop wins a select.
    pub(super) unsettled_usage: Option<AttemptUsage>,
    pub(super) resolved: ResolvedRuntime,
    pub(super) admitted_tool_call_ids: HashSet<String>,
    pub(super) config: Arc<Config>,
    pub(super) skill_registry: Option<crate::skill::registry::SkillRegistry>,
    pub(super) skill_catalog_id: Option<String>,
    pub(super) bundled_skill_verified: bool,
    /// Offer snapshots for the first silent batch of waits after user or host steering.
    pub(super) feedback_before_wait: bool,
    pub(super) stop: tokio::sync::watch::Receiver<Option<crate::StopSource>>,
    pub(super) model_request_count: u64,
    pub(super) tools: ToolSummary,
    pub(super) thinking_duration_ms: u64,
    pub(super) runtime_log_writer: crate::log::BufferedLogWriter,
    pub(super) tool_argument_retries: u8,
    pub(super) context_cursor: Option<Box<crate::context::runtime::ContextCursor>>,
    pub(super) failed_compaction: Option<FailedCompaction>,
}

#[derive(Debug)]
pub(super) struct AttemptUsage {
    pub(super) request_id: String,
    pub(super) attempt: u8,
    pub(super) usage: Option<crate::provider::ProviderUsage>,
    pub(super) cost_usd: Option<f64>,
    pub(super) buffered_metadata: usize,
}

impl AttemptUsage {
    pub(super) fn new(request_id: &str, attempt: u8) -> Self {
        Self {
            request_id: request_id.into(),
            attempt,
            usage: None,
            cost_usd: None,
            buffered_metadata: 0,
        }
    }

    // Keep only cumulative counters and explicit charges, never raw reports or text.
    pub(super) fn observe(&mut self, chunk: &ProviderChunk) {
        match chunk {
            ProviderChunk::Report { report } => {
                self.cost_usd = report.cost_usd.or(self.cost_usd);
            }
            ProviderChunk::StreamUsage {
                input_tokens,
                output_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
            } => self
                .usage
                .get_or_insert_default()
                .update(crate::provider::ProviderUsage {
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                    cache_read_input_tokens: *cache_read_input_tokens,
                    cache_creation_input_tokens: *cache_creation_input_tokens,
                }),
            _ => {}
        }
    }
}

#[derive(Debug)]
pub(super) struct FailedCompaction {
    pub(super) segment: u64,
    pub(super) signature: String,
    pub(super) material_tokens: u32,
}

impl TurnState {
    pub(super) fn observe_attempt(&mut self, chunk: &ProviderChunk) {
        let Some(attempt) = &mut self.unsettled_usage else {
            return;
        };
        attempt.observe(chunk);
        if matches!(chunk, ProviderChunk::StreamUsage { .. })
            && let Some(report) = &attempt.usage
        {
            self.session.preview_attempt_usage(
                self.conversation.as_str(),
                self.execution,
                &attempt.request_id,
                attempt.attempt,
                report,
            );
        }
    }

    pub(super) fn admitted(&mut self, input: crate::session::runtime::Admission) {
        self.feedback_before_wait |= input.has_feedback;
        self.input_sources = input.sources;
        self.source_fingerprint.take();
        for name in input.skills {
            if !self.input_skills.contains(&name) {
                self.input_skills.push(name);
            }
        }
    }

    pub(super) async fn verify_bundled_skill(&mut self) -> Result<()> {
        if !self.bundled_skill_verified
            && let Some(registry) = self.skill_registry.as_mut()
            && registry.docs_bundle().is_some()
        {
            registry.verify_docs_references(&self.kuku_home).await?;
            self.bundled_skill_verified = true;
        }
        Ok(())
    }

    pub(super) fn flush_runtime_logs(&mut self) {
        let _ = self.runtime_log_writer.flush();
    }

    pub(super) fn record_tool_call(&mut self, name: &str) {
        self.tools.total_calls += 1;
        if !self.tools.names.iter().any(|n| n == name) {
            self.tools.names.push(name.to_owned());
        }
    }

    pub(super) fn record_tool_denied(&mut self) {
        self.tools.denied += 1;
    }

    pub(super) fn record_inline_tool(&mut self, name: &str, status: &str) {
        self.record_tool_call(name);
        self.tools.errors += u64::from(status == "error");
    }
}

#[derive(Debug)]
pub(crate) struct ResolvedRuntime {
    pub(crate) config: ResolvedProvider,
    pub(crate) registry: Arc<[ToolDefinition]>,
    pub(crate) directory: Option<crate::context::CanonicalMessage>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ToolCall {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) args: serde_json::Value,
    pub(super) index: u64,
}

#[derive(Debug, Clone)]
pub(super) struct QueuedToolCall {
    pub(super) history_before: Option<u64>,
    pub(super) wrapped: bool,
    pub(super) origin: super::batch::Origin,
    pub(super) tool_call: ToolCall,
    pub(super) display_summary: String,
    pub(super) reviewed_definition: Option<String>,
    pub(super) preparation: Option<ToolPreparation>,
    pub(super) approval: Option<Box<PermissionRequest>>,
}

impl QueuedToolCall {
    pub(super) fn new(tool_call: ToolCall, display_summary: String) -> Self {
        Self {
            history_before: None,
            wrapped: false,
            origin: super::batch::Origin::Model,
            tool_call,
            display_summary,
            reviewed_definition: None,
            preparation: None,
            approval: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ToolPreparation {
    pub(super) source_fingerprint: String,
    pub(super) workspace: PathBuf,
    pub(super) args: serde_json::Value,
}

pub(super) enum StepOutcome {
    Batch(VecDeque<QueuedToolCall>),
    Ready,
    Paused,
    Cancelled,
    Streaming(Box<ModelStreamState>),
    Done(TurnOutput),
}

#[derive(Default)]
pub(super) struct RequestAccounting {
    pub(super) pricing: crate::provider::cost::RequestPricing,
    pub(super) report: Option<crate::provider::ProviderReport>,
}

impl RequestAccounting {
    pub(super) fn cost(
        &self,
        usage: Option<&crate::provider::ProviderUsage>,
    ) -> crate::provider::RequestCost {
        self.pricing.cost(usage, self.report.as_ref())
    }
}

pub(super) struct ModelStreamState {
    pub(super) model_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    pub(super) retry_step: Option<super::provider::PreparedStep>,
    pub(super) request_id: String,
    pub(super) stream: crate::provider::ProviderChunkStream,
    pub(super) provider_attempt: u8,
    pub(super) accounting: RequestAccounting,
    pub(super) accumulated_text: String,
    pub(super) accumulated_thinking: String,
    pub(super) model_phase: Option<(ModelPhase, bool)>,
    pub(super) provider_replay: Vec<crate::event::EventPayload>,
    pub(super) stop_reason: Option<crate::event::ModelStopReason>,
    pub(super) tool_calls: Vec<ToolCall>,
    pub(super) tool_arg_buffers: Vec<(u64, String)>,
    pub(super) tool_call_completions: Vec<u64>,
    pub(super) tool_stream_invalid: bool,
    pub(super) terminal_stream_invalid: bool,
    pub(super) stream_ended: bool,
    pub(super) provider_request_id: Option<String>,
    pub(super) usage: Option<crate::provider::types::ProviderUsage>,
    pub(super) request_timing: Option<RequestTiming>,
    pub(super) thinking_start: Option<std::time::Instant>,
    pub(super) thinking_duration_ms: u64,
}

pub(super) struct RequestTiming {
    started: Instant,
    pub(super) ttft_us: Option<u64>,
    pub(super) elapsed_us: Option<u64>,
}

impl RequestTiming {
    pub(super) fn new(started: Instant) -> Self {
        Self {
            started,
            ttft_us: None,
            elapsed_us: None,
        }
    }

    pub(super) fn observe(&mut self, chunk: &ProviderChunk, received_at: Instant) {
        // Use arrival time even if the consumer is delayed. Multiple SSE events
        // can arrive in one read, including the first output and terminal marker.
        let since_dispatch = || {
            u64::try_from(
                received_at
                    .checked_duration_since(self.started)?
                    .as_micros(),
            )
            .ok()
        };
        if matches!(chunk, ProviderChunk::StreamEnd) {
            self.elapsed_us = since_dispatch();
            return;
        }
        if self.ttft_us.is_some() {
            return;
        }
        // Reasoning alone can be an empty item announcement, before any token.
        let output = match chunk {
            ProviderChunk::TextDelta { text } | ProviderChunk::ThinkingDelta { text } => text,
            ProviderChunk::ToolCallStart { name, .. } => name,
            ProviderChunk::ToolCallArgDelta { fragment, .. } => fragment,
            _ => return,
        };
        if !output.is_empty() {
            self.ttft_us = since_dispatch();
        }
    }
}

impl ModelStreamState {
    pub(super) fn model_progress(
        &mut self,
        phase: ModelPhase,
        preparing_file_contents: bool,
    ) -> Option<UiEvent> {
        let observed = (phase, preparing_file_contents);
        (self.model_phase.replace(observed) != Some(observed)).then_some(UiEvent::ModelProgress {
            phase,
            preparing_file_contents,
        })
    }

    pub(super) fn tool_argument_progress(&mut self) -> Option<UiEvent> {
        // Do not claim file content preparation for a mixed set of open calls.
        let mut open = self
            .tool_calls
            .iter()
            .filter(|call| !self.tool_call_completions.contains(&call.index));
        let preparing_file = open
            .next()
            .is_some_and(|call| matches!(call.name.as_str(), "write_file" | "edit_file"))
            && open.all(|call| matches!(call.name.as_str(), "write_file" | "edit_file"));
        self.model_progress(ModelPhase::ToolArguments, preparing_file)
    }
}

#[cfg(test)]
impl TurnOutput {
    pub(crate) fn new(
        session_id: String,
        text: String,
        usage: Option<crate::provider::types::ProviderUsage>,
        turn: u64,
    ) -> Self {
        Self {
            session_id,
            conversation: ConversationAddress::MAIN,
            text,
            usage,
            turn,
            model_request_count: 0,
            thinking_duration_ms: 0,
            tool_summary: ToolSummary::default(),
        }
    }
}

impl std::fmt::Debug for ModelStreamState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModelStreamState")
            .field("request_id", &self.request_id)
            .field("provider_attempt", &self.provider_attempt)
            .field("accumulated_text", &self.accumulated_text)
            .field("stop_reason", &self.stop_reason)
            .field("tool_calls", &self.tool_calls)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn first_output_ignores_empty_content_and_progress_signals() {
        let started = Instant::now();
        let mut timing = RequestTiming::new(started);
        for chunk in [
            ProviderChunk::StreamStart {
                request_id: "id".into(),
            },
            ProviderChunk::Reasoning,
            ProviderChunk::ThinkingDelta {
                text: String::new(),
            },
            ProviderChunk::TextDelta {
                text: String::new(),
            },
            ProviderChunk::ToolCallStart {
                id: "a".into(),
                index: 0,
                name: String::new(),
            },
            ProviderChunk::ToolCallArgDelta {
                index: 0,
                fragment: String::new(),
            },
        ] {
            timing.observe(&chunk, started + Duration::from_millis(17));
        }
        timing.observe(
            &ProviderChunk::StreamEnd,
            started + Duration::from_millis(80),
        );
        assert_eq!(timing.ttft_us, None);
        assert_eq!(timing.elapsed_us, Some(80_000));
    }

    #[test]
    fn one_response_burst_counts_the_wait_and_keeps_the_first_output() {
        let started = Instant::now();
        for chunk in [
            ProviderChunk::ThinkingDelta {
                text: "reasoning".into(),
            },
            ProviderChunk::TextDelta {
                text: "answer".into(),
            },
            ProviderChunk::ToolCallStart {
                id: "a".into(),
                index: 0,
                name: "read_file".into(),
            },
            ProviderChunk::ToolCallArgDelta {
                index: 0,
                fragment: "{}".into(),
            },
        ] {
            let mut timing = RequestTiming::new(started);
            let first = started + Duration::from_micros(9_964_576);
            timing.observe(&chunk, first);
            timing.observe(&chunk, first + Duration::from_micros(2_330));
            timing.observe(
                &ProviderChunk::StreamEnd,
                first + Duration::from_micros(2_330),
            );
            assert_eq!(timing.ttft_us, Some(9_964_576));
            assert_eq!(timing.elapsed_us, Some(9_966_906));
        }
    }

    #[test]
    fn tool_kind_serialization() {
        assert_eq!(
            serde_json::to_string(&ToolKind::Simple).unwrap(),
            r#""simple""#
        );
        let cmd = ToolKind::Command { pid: None };
        assert_eq!(
            serde_json::to_string(&cmd).unwrap(),
            r#"{"command":{"pid":null}}"#
        );
    }

    #[test]
    fn tool_event_stdout_stderr_struct_variants() {
        let out = ToolEvent::Stdout {
            text: "hello".into(),
        };
        let json = serde_json::to_string(&out).unwrap();
        assert!(json.contains("stdout"));
        assert!(json.contains("hello"));
        let back: ToolEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, out);
    }

    #[test]
    fn tool_summary_default_is_all_zeros() {
        let s = ToolSummary::default();
        assert_eq!(s.total_calls, 0);
        assert!(s.names.is_empty());
        assert_eq!(s.denied, 0);
        assert_eq!(s.errors, 0);
        assert_eq!(s.rounds, 0);
    }

    #[test]
    fn turn_output_new_has_zero_counters() {
        let output = TurnOutput::new("sid".into(), "text".into(), None, 1);
        assert_eq!(output.model_request_count, 0);
        assert_eq!(output.thinking_duration_ms, 0);
        assert_eq!(output.tool_summary, ToolSummary::default());
    }

    #[test]
    fn tool_summary_serializes_flat() {
        let s = ToolSummary {
            total_calls: 3,
            names: vec!["read_file".into(), "bash".into()],
            denied: 0,
            errors: 1,
            rounds: 2,
        };
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["total_calls"], 3);
        assert_eq!(json["names"], serde_json::json!(["read_file", "bash"]));
        assert_eq!(json["denied"], 0);
        assert_eq!(json["errors"], 1);
        assert_eq!(json["rounds"], 2);
    }
}
