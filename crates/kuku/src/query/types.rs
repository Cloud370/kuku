use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::config::Config;
use crate::context::HostResponseContract;
use crate::conversation::address::ConversationAddress;
use crate::error::{Error, Result};
use crate::log::LogRecord;
use crate::provider::chunk::ProviderChunk;
use crate::provider::types::{ProviderFailure, ProviderToolCall, ResolvedProvider};
use crate::tool::ToolDefinition;

/// Builder for configuring and executing a model query.
#[derive(Debug, Clone)]
pub struct Query {
    pub(super) prompt: String,
    pub(super) session_id: Option<String>,
    pub(super) conversation: ConversationAddress,
    pub(super) provider: Option<crate::provider::Provider>,
    pub(super) model: Option<String>,
    pub(super) config_path: Option<PathBuf>,
    pub(super) config_obj: Option<Config>,
    pub(super) base_url: Option<String>,
    pub(super) api_key: Option<String>,
    pub(super) max_output_tokens: Option<u32>,
    pub(super) temperature: Option<f32>,
    pub(super) workspace_path: Option<PathBuf>,
    pub(crate) captured_kuku_home: Option<PathBuf>,
    pub(super) prompts_dir: Option<PathBuf>,
    pub(super) disable_agents: bool,
    pub(super) disable_skills: bool,
    pub(super) bootstrap_skill: Option<BootstrapSkill>,
    pub(crate) response_contract: Option<HostResponseContract>,
    pub(crate) agent_instructions: Option<String>,
    pub(crate) tool_registry_override: Option<Vec<crate::tool::ToolDefinition>>,
    pub(crate) connection: Option<String>,
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) output: Option<crate::config::RequestedOutput>,
    pub(crate) service_tier: Option<String>,
    pub(super) permission_mode: crate::permission::PermissionMode,
    pub(crate) authorizer: Option<Arc<dyn crate::permission::ToolAuthorizer>>,
    pub(crate) model_adapter: Option<Arc<dyn crate::ModelAdapter>>,
    pub(crate) provider_trace: crate::ProviderTraceMode,
    pub(crate) tool_adapters:
        Arc<std::collections::BTreeMap<String, crate::adapter::RegisteredTool>>,
    pub(crate) input_source: crate::session::InputSource,
    pub(crate) input_skills: Vec<String>,
    pub(crate) runtime_limits: crate::session::RuntimeLimits,
    pub(crate) model_capacity: Option<Arc<tokio::sync::Semaphore>>,
    pub(crate) runtime: Option<std::sync::Weak<crate::session::runtime::SessionInner>>,
    pub(crate) runtime_execution: Option<u64>,
    pub(crate) turn_override: Option<u64>,
    pub(crate) resume_turn: bool,
    pub(crate) events_path_override: Option<PathBuf>,
    pub(crate) skip_user_message: bool,
    pub(crate) input_delivery: Option<crate::event::types::MessageDelivery>,
    pub(crate) input_images: Vec<crate::execution::InputImage>,
    pub(crate) resume_input_turn: Option<u64>,
    pub(crate) model_request_budget: Option<Arc<std::sync::atomic::AtomicU64>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BootstrapSkill {
    pub(crate) name: Option<String>,
    pub(crate) body: String,
}

/// Final output from a completed query run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    pub session_id: String,
    pub conversation: ConversationAddress,
    pub text: String,
    pub usage: Option<crate::provider::types::ProviderUsage>,
    pub turn: u64,
    pub model_request_count: u64,
    pub thinking_duration_ms: u64,
    pub tool_summary: ToolSummary,
    pub(super) plugin_registry: Option<Arc<crate::plugin::PluginRegistry>>,
    pub(super) session_dir: std::path::PathBuf,
    pub(super) workspace: std::path::PathBuf,
}

/// A pending permission request for a tool call.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PermissionRequest {
    pub id: String,
    pub conversation: ConversationAddress,
    pub turn: u64,
    pub tool_call_id: String,
    pub tool: String,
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

/// The host's response to a permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionChoice {
    Once,
    Deny,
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

/// Identifies an automatic bounded retry for a model request.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ModelRecoveryInfo {
    pub conversation: ConversationAddress,
    pub turn: u64,
    pub from_request_id: String,
    pub to_request_id: String,
    pub reason: crate::event::ModelStopReason,
    pub attempt: u8,
    pub max_attempts: u8,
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
    Error {
        code: String,
        message: String,
    },
    ModelRequest {
        model: String,
        provider: String,
        conversation: ConversationAddress,
        turn: u64,
        request_id: String,
        request_ordinal: u64,
    },
    ModelRecovery {
        info: ModelRecoveryInfo,
    },
    Log {
        record: LogRecord,
    },
    TurnStart {
        turn: u64,
    },
    Done {
        output: RunOutput,
        usage: Option<crate::provider::types::ProviderUsage>,
        turn: u64,
    },
    Cancelled {
        turn: u64,
    },
}

/// An active query execution that yields UI events via `next()`.
#[derive(Debug)]
pub struct Run {
    pub(crate) agent: ConversationAddress,
    pub(crate) cleanup_context: Option<(PathBuf, u64)>,
    pub(super) session_id: String,
    pub(super) state: RunState,
    pub(crate) slots: std::collections::HashMap<String, ExecSlot>,
    pub(crate) slot_event_tx: tokio::sync::mpsc::Sender<(String, SlotEvent)>,
    pub(crate) slot_event_rx: tokio::sync::mpsc::Receiver<(String, SlotEvent)>,
    pub(crate) cancel_token: Arc<tokio::sync::Notify>,
    pub(crate) lock_path: PathBuf,
    pub(crate) deferred_runtime_logs: VecDeque<LogRecord>,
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
    pub(crate) conversation: Option<ConversationAddress>,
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
#[allow(
    clippy::large_enum_variant,
    reason = "the boxed variants dominate active runs and the final result is moved out"
)]
pub(super) enum RunState {
    Pending(Box<PendingRun>),
    Streaming(Box<StreamingChunkState>),
    WaitingForPermission(Box<PendingPermission>),
    Cancelled {
        stop_source: crate::StopSource,
        events_path: std::path::PathBuf,
        turn: u64,
    },
    Done(
        Option<(
            RunOutput,
            Option<crate::provider::types::ProviderUsage>,
            u64,
        )>,
    ),
}

impl RunState {
    pub(super) fn record_tool_completion(&mut self, status: &str) {
        if status != "error" {
            return;
        }
        match self {
            Self::Pending(pending) => pending.record_tool_completion_error(),
            Self::Streaming(streaming) => streaming.pending.record_tool_completion_error(),
            Self::WaitingForPermission(waiting) => {
                waiting.pending.record_tool_completion_error();
            }
            Self::Cancelled { .. } | Self::Done(_) => {}
        }
    }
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
pub(super) struct PendingRun {
    pub(super) session_id: String,
    pub(super) conversation: ConversationAddress,
    pub(super) query: Query,
    pub(super) events_path: PathBuf,
    pub(super) kuku_home: PathBuf,
    pub(super) workspace: PathBuf,
    pub(super) turn: u64,
    pub(super) request_num: u64,
    pub(super) cumulative: CumulativeUsage,
    pub(super) resolved: Option<ResolvedRuntime>,
    pub(super) admitted_tool_call_ids: HashSet<String>,
    pub(super) queued_tool_calls: VecDeque<QueuedToolCall>,
    pub(super) resumed_permission_requests: VecDeque<PermissionRequest>,
    pub(super) config: Arc<Config>,
    pub(super) prompts_dir: Option<PathBuf>,
    pub(super) skill_registry: Option<crate::skill::registry::SkillRegistry>,
    pub(super) skill_catalog_id: Option<String>,
    pub(super) bundled_skill_verified: bool,
    pub(super) previous_skill_registry: Option<crate::skill::registry::SkillRegistry>,
    pub(super) bootstrap_skill: Option<BootstrapSkill>,
    pub(super) frozen_turn_prefix: TurnPrefixFreeze,
    pub(super) tool_registry_override: Option<Vec<crate::tool::ToolDefinition>>,
    pub(super) catalog: crate::prompt::PromptCatalog,
    pub(super) pending_events: std::collections::VecDeque<UiEvent>,
    pub(super) pending_error: Option<Error>,
    pub(super) waiting_for_job_input: Option<String>,
    /// Offer a status snapshot on the first silent wait after user or host steering.
    pub(super) feedback_before_wait: bool,
    pub(super) waiting_for_delegation: bool,
    pub(super) cancel_token: Arc<tokio::sync::Notify>,
    pub(super) handoff_triggered: bool,
    pub(super) handoff_keep_turns: usize,
    pub(super) plugin_registry: Option<Arc<crate::plugin::PluginRegistry>>,
    pub(super) hook_context: Vec<String>,
    pub(super) force_continue_count: u64,
    pub(super) model_request_count: u64,
    pub(super) tool_rounds: u64,
    pub(super) tool_calls: u64,
    pub(super) tool_names: Vec<String>,
    pub(super) tool_denied: u64,
    pub(super) tool_errors: u64,
    pub(super) thinking_duration_ms: u64,
    pub(super) runtime_log_writer: crate::log::BufferedLogWriter,
    pub(super) request_base: Option<super::request::OwnedRequestBase>,
    pub(super) recovery_count: u8,
    pub(super) tool_argument_retries: u8,
    pub(super) context_cursor: Option<Box<crate::context::runtime::ContextCursor>>,
    pub(super) failed_compaction: Option<FailedCompaction>,
}

#[derive(Debug)]
pub(super) struct FailedCompaction {
    pub(super) segment: u64,
    pub(super) signature: String,
    pub(super) material_tokens: u32,
}

#[derive(Debug, Clone, Default)]
pub(super) enum TurnPrefixFreeze {
    #[default]
    Unfrozen,
    Frozen(Option<String>),
}

impl TurnPrefixFreeze {
    pub(super) fn freeze_or_reuse(&mut self, dynamic: Option<String>) -> Option<String> {
        match self {
            Self::Unfrozen => {
                *self = Self::Frozen(dynamic.clone());
                dynamic
            }
            Self::Frozen(prefix) => prefix.clone(),
        }
    }

    pub(super) fn replace(&mut self, dynamic: Option<String>) -> Option<String> {
        *self = Self::Frozen(dynamic.clone());
        dynamic
    }
}

impl PendingRun {
    pub(super) async fn verify_bundled_skill(&mut self) -> Result<()> {
        if !self.bundled_skill_verified
            && let Some(registry) = self.skill_registry.as_ref()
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
        self.tool_calls += 1;
        if !self.tool_names.iter().any(|n| n == name) {
            self.tool_names.push(name.to_owned());
        }
    }

    pub(super) fn record_tool_denied(&mut self) {
        self.tool_denied += 1;
    }

    pub(super) fn record_inline_tool(&mut self, name: &str, status: &str) {
        self.record_tool_call(name);
        self.tool_errors += u64::from(status == "error");
    }

    pub(super) fn take_resumed_permission_request(
        &mut self,
        tool_call_id: &str,
    ) -> Option<PermissionRequest> {
        self.resumed_permission_requests
            .iter()
            .position(|request| request.tool_call_id == tool_call_id)
            .and_then(|index| self.resumed_permission_requests.remove(index))
    }

    fn record_tool_completion_error(&mut self) {
        self.tool_errors += 1;
    }
}

#[derive(Debug)]
pub(super) struct ResolvedRuntime {
    pub(super) config: ResolvedProvider,
    pub(super) registry: Vec<ToolDefinition>,
}

#[derive(Debug, Clone)]
pub(super) struct QueuedToolCall {
    pub(super) tool_call: ProviderToolCall,
    pub(super) display_summary: String,
    pub(super) preparation: Option<ToolPreparation>,
}

impl QueuedToolCall {
    pub(super) fn new(tool_call: ProviderToolCall, display_summary: String) -> Self {
        Self {
            tool_call,
            display_summary,
            preparation: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ToolPreparation {
    pub(super) args: serde_json::Value,
    pub(super) definition: serde_json::Value,
}

#[derive(Debug)]
pub(super) struct PendingPermission {
    pub(super) pending: PendingRun,
    pub(super) request: PermissionRequest,
}

pub(super) enum PendingStep {
    /// One tool call processed. May carry a spawned slot and/or a UI event.
    /// When both are None, advance_pending has no more queued calls to process.
    Pending {
        pending: Box<PendingRun>,
        slot: Option<ExecSlot>,
        event: Option<UiEvent>,
    },
    QuestionPaused,
    NeedPermission(Box<PendingPermission>),
    Streaming(Box<StreamingChunkState>),
    #[allow(
        clippy::type_complexity,
        reason = "the terminal event carries accounting and diagnostics separately from the user result"
    )]
    Done(
        RunOutput,
        Option<crate::provider::types::ProviderUsage>,
        u64,
    ),
    Failed(Error),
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

pub(super) struct StreamingChunkState {
    pub(super) model_permit: Option<tokio::sync::OwnedSemaphorePermit>,
    pub(super) pending: PendingRun,
    pub(super) conversation: ConversationAddress,
    pub(super) request_id: String,
    pub(super) stream: crate::provider::ProviderChunkStream,
    pub(super) provider_attempt: u8,
    pub(super) stream_failure: Option<ProviderFailure>,
    pub(super) accounting: RequestAccounting,
    pub(super) accumulated_text: String,
    pub(super) accumulated_thinking: String,
    pub(super) model_phase: Option<(ModelPhase, bool)>,
    pub(super) provider_replay: Vec<crate::event::EventPayload>,
    pub(super) stop_reason: Option<crate::event::ModelStopReason>,
    pub(super) tool_calls: Vec<ProviderToolCall>,
    pub(super) tool_arg_buffers: Vec<(u64, String)>,
    pub(super) tool_call_completions: Vec<u64>,
    pub(super) tool_stream_invalid: bool,
    pub(super) terminal_stream_invalid: bool,
    pub(super) stream_ended: bool,
    pub(super) provider_request_id: Option<String>,
    pub(super) usage: Option<crate::provider::types::ProviderUsage>,
    pub(super) request_timing: Option<RequestTiming>,
    pub(super) lead_events: Vec<UiEvent>,
    pub(super) handoff_detector: Option<HandoffDetector>,
    pub(super) thinking_start: Option<std::time::Instant>,
    pub(super) thinking_duration_ms: u64,
}

pub(super) struct RequestTiming {
    pub(super) started: Instant,
    pub(super) elapsed_us: Option<u64>,
    pub(super) generation: StreamGeneration,
}

#[derive(Default)]
pub(super) struct StreamGeneration {
    first: Option<Instant>,
    last: Option<Instant>,
}

impl StreamGeneration {
    pub(super) fn observe(&mut self, chunk: &ProviderChunk, received_at: Instant) {
        let output = match chunk {
            ProviderChunk::TextDelta { text } | ProviderChunk::ThinkingDelta { text } => {
                !text.is_empty()
            }
            ProviderChunk::ToolCallStart { name, .. } => !name.is_empty(),
            ProviderChunk::ToolCallArgDelta { fragment, .. } => !fragment.is_empty(),
            ProviderChunk::Reasoning => true,
            _ => false,
        };
        if output {
            self.first.get_or_insert(received_at);
            self.last = Some(received_at);
        }
    }

    pub(super) fn elapsed_us(&self) -> Option<u64> {
        let elapsed = self.last?.checked_duration_since(self.first?)?;
        u64::try_from(elapsed.as_micros()).ok().filter(|us| *us > 0)
    }
}

impl StreamingChunkState {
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

use super::handoff::HandoffDetector;

#[cfg(test)]
impl RunOutput {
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
            plugin_registry: None,
            session_dir: std::path::PathBuf::new(),
            workspace: std::path::PathBuf::new(),
        }
    }
}

impl std::fmt::Debug for StreamingChunkState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamingChunkState")
            .field("request_id", &self.request_id)
            .field("provider_attempt", &self.provider_attempt)
            .field("accumulated_text", &self.accumulated_text)
            .field("stop_reason", &self.stop_reason)
            .field("tool_calls", &self.tool_calls)
            .finish_non_exhaustive()
    }
}

// ---------- Query builder ----------

impl Query {
    /// Select the provider diagnostics policy for this query.
    pub fn provider_trace(mut self, mode: crate::ProviderTraceMode) -> Self {
        self.provider_trace = mode;
        self
    }

    /// Create a new query builder for the given prompt.
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            session_id: None,
            conversation: ConversationAddress::MAIN,
            provider: None,
            model: None,
            config_path: None,
            config_obj: None,
            base_url: None,
            api_key: None,
            max_output_tokens: None,
            temperature: None,
            workspace_path: None,
            captured_kuku_home: None,
            prompts_dir: None,
            disable_agents: false,
            disable_skills: false,
            bootstrap_skill: None,
            response_contract: None,
            agent_instructions: None,
            tool_registry_override: None,
            connection: None,
            reasoning_effort: None,
            output: None,
            service_tier: None,
            permission_mode: crate::permission::PermissionMode::default(),
            authorizer: None,
            model_adapter: None,
            provider_trace: crate::ProviderTraceMode::Auto,
            tool_adapters: Arc::new(std::collections::BTreeMap::new()),
            input_source: crate::session::InputSource::User,
            input_skills: Vec::new(),
            runtime_limits: crate::session::RuntimeLimits::default(),
            model_capacity: None,
            runtime: None,
            runtime_execution: None,
            turn_override: None,
            resume_turn: false,
            events_path_override: None,
            skip_user_message: false,
            input_delivery: None,
            input_images: Vec::new(),
            resume_input_turn: None,
            model_request_budget: None,
        }
    }

    /// Disable Session Agent collaboration tools.
    pub(crate) fn no_agents(mut self) -> Self {
        self.disable_agents = true;
        self
    }

    /// Disable the use_skill tool.
    pub fn no_skills(mut self) -> Self {
        self.disable_skills = true;
        self
    }

    /// Attach a skill body to be injected as a separate block before user input.
    pub fn skill_body(mut self, body: String) -> Self {
        self.bootstrap_skill = Some(BootstrapSkill { name: None, body });
        self
    }

    /// Attach a named bootstrap skill body to be injected before user input.
    pub fn bootstrap_skill(mut self, name: impl Into<String>, body: String) -> Self {
        self.bootstrap_skill = Some(BootstrapSkill {
            name: Some(name.into()),
            body,
        });
        self
    }

    /// Set or resume a session by ID.
    pub fn session(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// Select the target conversation within the session.
    pub(crate) fn conversation(mut self, conversation: impl AsRef<str>) -> Self {
        self.conversation = ConversationAddress::parse(conversation.as_ref())
            .expect("conversation address must be valid");
        self
    }

    /// Specify the wire protocol when supplying the model, endpoint, and credential directly.
    pub fn provider(mut self, provider: crate::provider::Provider) -> Self {
        self.provider = Some(provider);
        self
    }

    /// Set the exact model ID. Specify its named connection when using a configuration.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    /// Attach a host response contract (surface, locale, preferences) for prompt assembly.
    pub fn response_contract(mut self, contract: crate::context::HostResponseContract) -> Self {
        self.response_contract = Some(contract);
        self
    }

    /// Override the provider base URL.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Supply the API key directly for this query.
    pub fn api_key(mut self, api_key: impl Into<String>) -> Self {
        self.api_key = Some(api_key.into());
        self
    }

    /// Set the maximum output token budget.
    pub fn max_output_tokens(mut self, max_output_tokens: u32) -> Self {
        self.max_output_tokens = Some(max_output_tokens);
        self
    }

    /// Set the sampling temperature.
    pub fn temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    /// Select a configured connection together with [`Self::model`].
    pub fn connection(mut self, connection: impl Into<String>) -> Self {
        self.connection = Some(connection.into());
        self
    }

    /// Load config from the given path.
    pub fn config_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.config_path = Some(path.into());
        self
    }

    /// Use an in-memory config (bypasses file loading).
    pub fn config(mut self, cfg: Config) -> Self {
        self.config_obj = Some(cfg);
        self
    }

    /// Set the authorization mode for a standalone query.
    pub fn permission_mode(mut self, mode: crate::permission::PermissionMode) -> Self {
        self.permission_mode = mode;
        self
    }

    /// Set the host authority for a standalone query's prepared tool calls.
    pub fn tool_authorizer(
        mut self,
        authorizer: Arc<dyn crate::permission::ToolAuthorizer>,
    ) -> Self {
        self.authorizer = Some(authorizer);
        self
    }

    /// Set the workspace directory (defaults to cwd).
    pub fn workspace(mut self, path: impl Into<PathBuf>) -> Self {
        self.workspace_path = Some(path.into());
        self
    }

    /// Override the kuku home directory used for session and config side effects.
    pub fn kuku_home(mut self, path: impl Into<PathBuf>) -> Self {
        self.captured_kuku_home = Some(path.into());
        self
    }

    /// Directory containing prompt files to override embedded defaults.
    pub fn prompts_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.prompts_dir = Some(path.into());
        self
    }

    pub(super) fn validate(&self) -> Result<()> {
        if self.max_output_tokens == Some(0) {
            return Err(Error::InvalidArgument(
                ".max_output_tokens() must be a positive integer".to_string(),
            ));
        }
        Ok(())
    }

    /// The prompt text.
    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    /// The session ID, if set.
    pub fn session_id(&self) -> Option<&str> {
        self.session_id.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn generation_timing_uses_output_arrivals_and_ignores_metadata() {
        let started = Instant::now();
        let first = started + Duration::from_secs(2);
        let mut generation = StreamGeneration::default();
        generation.observe(
            &ProviderChunk::StreamStart {
                request_id: "id".into(),
            },
            started,
        );
        generation.observe(&ProviderChunk::Reasoning, first);
        generation.observe(
            &ProviderChunk::ThinkingDelta {
                text: "reasoning".into(),
            },
            first,
        );
        assert_eq!(None, generation.elapsed_us());

        generation.observe(
            &ProviderChunk::ToolCallArgDelta {
                index: 0,
                fragment: "{}".into(),
            },
            first + Duration::from_millis(500),
        );
        assert_eq!(Some(500_000), generation.elapsed_us());
        generation.observe(
            &ProviderChunk::TextDelta {
                text: "answer".into(),
            },
            first + Duration::from_secs(1),
        );
        generation.observe(&ProviderChunk::StreamEnd, first + Duration::from_secs(10));
        assert_eq!(Some(1_000_000), generation.elapsed_us());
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
    fn query_rejects_zero_max_output_tokens() {
        let error = Query::new("test")
            .max_output_tokens(0)
            .validate()
            .unwrap_err();

        assert!(
            matches!(error, Error::InvalidArgument(message) if message.contains("max_output_tokens"))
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
    fn run_output_new_has_zero_counters() {
        let output = RunOutput::new("sid".into(), "text".into(), None, 1);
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
