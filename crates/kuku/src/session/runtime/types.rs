use std::num::{NonZeroU32, NonZeroU64};
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::{Config, ProviderFormat};
use crate::execution::{CommandExecutionFacts, CommandTermination, OutputReference};
use crate::permission::{PermissionMode, ToolAuthorizer, TrustedLocal};
use crate::tool::ToolResultEnvelope;
use crate::{Error, Result};

/// Origin declared by an authorized host. This never grants authority.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopRequester {
    /// The host is acting for a user who explicitly stopped this work.
    User,
    /// Automation or an unattributed host request.
    #[default]
    Host,
}

/// First known request to stop work, independent of its eventual outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopSource {
    /// An explicit user action reported by the host.
    User,
    /// The owning Agent used its cancellation tool.
    Agent,
    /// The embedding host stopped the work.
    Host,
    /// A new message stopped the script at an action boundary.
    NewInput,
    /// An execution deadline expired.
    Timeout,
    /// The Session shut down while the work was still active.
    SessionClosed,
    /// Work was interrupted without a confirmed source.
    Unknown,
}

impl From<StopRequester> for StopSource {
    fn from(value: StopRequester) -> Self {
        match value {
            StopRequester::User => Self::User,
            StopRequester::Host => Self::Host,
        }
    }
}

impl StopSource {
    /// Stable machine-readable value used in runtime feedback.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
            Self::Host => "host",
            Self::NewInput => "new_input",
            Self::Timeout => "timeout",
            Self::SessionClosed => "session_closed",
            Self::Unknown => "unknown",
        }
    }
}

/// Durable status of a command or workspace script transferred to a Session Job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    /// The original execution is still in progress.
    Running,
    /// The execution reported success.
    Completed,
    /// The execution reported a terminal failure or could not proceed.
    Failed,
    /// The execution exceeded its deadline and cleanup was confirmed.
    TimedOut,
    /// The execution acknowledged cancellation and cleanup.
    Cancelled,
    /// A terminal outcome or cleanup could not be confirmed.
    Interrupted,
}

impl JobStatus {
    pub(super) fn for_result(outcome: &ToolResultEnvelope) -> Self {
        if outcome.faults.cleanup_incomplete {
            return Self::Interrupted;
        }
        if outcome
            .structured
            .as_ref()
            .is_some_and(|facts| facts["timed_out"] == true)
        {
            return Self::TimedOut;
        }
        match outcome.status.as_str() {
            "ok" => {
                let failed_command = outcome
                    .structured
                    .as_ref()
                    .and_then(|value| CommandExecutionFacts::deserialize(value).ok())
                    .is_some_and(|command| {
                        command.termination == CommandTermination::Exited
                            && (command.signal.is_some()
                                || command.exit_code.is_some_and(|code| code != 0))
                    });
                if failed_command {
                    Self::Failed
                } else {
                    Self::Completed
                }
            }
            "cancelled" => Self::Cancelled,
            _ => Self::Failed,
        }
    }
}

/// Observed terminal facts for the original execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobResult {
    /// Attribution of a stop request or unconfirmed interruption, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_source: Option<StopSource>,
    /// Final tool result status.
    pub status: String,
    /// Short result summary.
    pub summary: String,
    /// Typed tool facts, including original retained output references where available.
    pub structured: Option<serde_json::Value>,
    /// Whether the tool omitted part of its model-visible result.
    pub truncated: bool,
    /// Whether capture failed to publish its expected retained output.
    pub output_persistence_failed: bool,
    /// Whether cleanup of owned resources could not be confirmed.
    pub cleanup_incomplete: bool,
}

impl JobResult {
    pub(crate) fn take_instruction_dirs(&mut self) -> Option<crate::execution::InstructionDirs> {
        let facts = self.structured.as_mut()?;
        if facts["kind"] != "workspace_script_result" {
            return None;
        }
        crate::execution::InstructionDirs::deserialize(facts.get_mut("instruction_dirs")?.take())
            .ok()
    }

    pub(crate) fn output_references(
        &self,
    ) -> impl Iterator<Item = (&'static str, OutputReference)> {
        ["output_ref", "console_output_ref"]
            .into_iter()
            .filter_map(|key| {
                let reference =
                    OutputReference::deserialize(self.structured.as_ref()?.get(key)?).ok()?;
                (reference.bytes != 0).then_some((key, reference))
            })
    }

    pub(super) fn output_id(&self) -> Option<&str> {
        self.structured.as_ref().and_then(|value| {
            value["output_ref"]["id"]
                .as_str()
                .or_else(|| value["console_output_ref"]["id"].as_str())
        })
    }
}

/// Bounded host view of the Session's background executions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobPage {
    /// Active Jobs on the first page, then settled Jobs from newest to oldest.
    pub jobs: Vec<JobSnapshot>,
    /// Exclusive registration cursor for the next page of settled Jobs.
    pub next_before: Option<u64>,
}

/// Session-scoped handle and status for an execution's background lifetime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobSnapshot {
    /// Stable Job identifier.
    pub id: String,
    /// Address of the Agent that owns the Job.
    pub agent: String,
    /// Turn where the original tool call was dispatched.
    pub turn: u64,
    /// Identity of the original tool call.
    pub tool_call_id: String,
    /// Tool that owns the execution.
    pub tool: String,
    /// Current durable Job status.
    pub status: JobStatus,
    /// Display title captured when the execution moved into the background.
    #[serde(default)]
    pub title: String,
    /// Original invocation for the host, absent for scripts or large inputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<crate::execution::CommandInvocation>,
    /// Monotonic time since dispatch when queried live, or measured time through settlement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    /// Age of the last observed output frame while running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_output_age_ms: Option<u64>,
    /// Captured bytes observed at that frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_bytes: Option<u64>,
    /// Total lifetime assigned to the original execution, including admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Short description of the running Job or its terminal result.
    pub summary: String,
    /// Retained output available for this Job, including command or script console output while running.
    pub output_id: Option<String>,
    /// Durable cursor of the original tool result that registered the Job.
    pub started_at: u64,
    /// Durable cursor of the terminal Job event.
    pub finished_at: Option<u64>,
    /// Terminal facts loaded by a targeted lookup or cancellation.
    pub result: Option<JobResult>,
}

/// Configuration and resource ownership for opening a persistent session.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    /// Directory containing the files the agents work on.
    pub workspace: PathBuf,
    /// Root directory containing session state and retained output.
    pub data_dir: PathBuf,
    /// Stable session identity, generated when omitted.
    pub session_id: Option<String>,
    /// Host configuration containing named connections and registered models.
    pub config: Config,
    /// Optional host-published route updates for later preparation boundaries.
    pub model_config_updates: Option<Arc<arc_swap::ArcSwap<Config>>>,
    /// Exact CLI executable on the execution host, if one is provided by that host.
    pub managed_cli: Option<PathBuf>,
    /// Optional external prompt asset directory.
    pub prompts_dir: Option<PathBuf>,
    /// Short host-specific interaction guidance for this open. Supplied to the model and
    /// recorded in the journal. Never include credentials or untrusted client messages.
    pub host_guidance: Option<String>,
    /// Session resource limits.
    pub limits: RuntimeLimits,
    /// Capacity shared by disposable script workers on this host.
    pub workspace_host: crate::WorkspaceExecutionHost,
    /// Allow the main Agent to propose and save memory through an authorized tool.
    /// Defaults to false. Direct human decisions remain available independently.
    pub allow_memory_writes: bool,
    /// Host authority consulted before every tool dispatch.
    pub authorizer: Arc<dyn ToolAuthorizer>,
    /// Initial mode applied to the tools of every Agent in this Session.
    pub permission_mode: PermissionMode,
    /// In Ask mode, describe approvals as handled by the client for this open.
    /// This only informs the model. The host must still resolve pending approvals.
    pub client_handles_approvals: bool,
    /// Optional host model transport; preparation and dispatch limits remain owned by the SDK.
    pub model_adapter: Option<Arc<dyn crate::ModelAdapter>>,
    /// Provider diagnostics policy. Auto follows the build and process environment.
    pub provider_trace: crate::ProviderTraceMode,
    /// Additional finite tool definitions captured when this runtime opens.
    pub tools: Vec<Arc<dyn crate::ToolAdapter>>,
    /// Trusted, already connected MCP servers. Each Turn sees a fixed catalog.
    pub mcp_servers: Vec<crate::mcp::Server>,
    /// Host-supplied behavior for specific Agent addresses on this open.
    pub harnesses: std::collections::BTreeMap<String, Arc<dyn crate::Harness>>,
    /// Whether ordinary messages from another Agent may start a worker directly.
    /// Defaults to [`Activation::Wake`]. Hosts using [`Activation::Enqueue`] admit
    /// requested wakes through `Session::pending_wakes` and `Session::wake_input`.
    /// An active Agent can still accept a message at its next Step.
    pub message_activation: Activation,
    /// Whether Job completions, matching delegation results and independent work
    /// queued behind a delegation may start a worker directly.
    /// Defaults to [`Activation::Wake`]. Hosts using [`Activation::Enqueue`] reserve
    /// capacity for `Session::pending_wakes` before calling `Session::wake_input`.
    /// An active worker can still consume these results at its next boundary.
    pub background_activation: Activation,
}

impl SessionOptions {
    /// Bind an external Harness when creating an Agent or reopening its Session.
    /// Work requiring this Harness remains inactive when the binding is absent.
    #[must_use]
    pub fn with_harness(
        mut self,
        address: impl Into<String>,
        harness: Arc<dyn crate::Harness>,
    ) -> Self {
        self.harnesses.insert(address.into(), harness);
        self
    }

    pub(crate) fn model_config(&self) -> std::borrow::Cow<'_, Config> {
        let Some(updates) = &self.model_config_updates else {
            return std::borrow::Cow::Borrowed(&self.config);
        };
        let mut current = (**updates.load()).clone();
        current.default_model.clone_from(&self.config.default_model);
        std::borrow::Cow::Owned(current)
    }

    /// Configure a session without changing process directories or environment.
    pub fn new(
        workspace: impl Into<PathBuf>,
        data_dir: impl Into<PathBuf>,
        config: Config,
    ) -> Self {
        Self {
            workspace: workspace.into(),
            data_dir: data_dir.into(),
            session_id: None,
            config,
            model_config_updates: None,
            managed_cli: None,
            prompts_dir: None,
            host_guidance: None,
            limits: RuntimeLimits::default(),
            workspace_host: crate::WorkspaceExecutionHost::default(),
            allow_memory_writes: false,
            authorizer: Arc::new(TrustedLocal),
            permission_mode: PermissionMode::Full,
            client_handles_approvals: false,
            model_adapter: None,
            provider_trace: crate::ProviderTraceMode::Auto,
            tools: Vec::new(),
            mcp_servers: Vec::new(),
            harnesses: Default::default(),
            message_activation: Activation::Wake,
            background_activation: Activation::Wake,
        }
    }
}

/// Per-operation budgets for native workspace I/O.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceIoLimits {
    /// Maximum time to acquire capacity and start a blocking workspace I/O operation.
    pub queue_timeout_ms: std::num::NonZeroU64,
    /// When a started native file operation is asked to stop at its next safe boundary.
    pub file_timeout_ms: std::num::NonZeroU64,
    /// Maximum time for a retained output read or search, including capacity admission.
    pub output_timeout_ms: std::num::NonZeroU64,
    /// Total source bytes read by one workspace scan.
    pub scan_bytes: u64,
    /// Directory entries examined by one traversal, including filtered entries.
    pub scan_entries: usize,
    /// Elapsed time available to a search or recursive listing, including traversal.
    pub scan_timeout_ms: Option<std::num::NonZeroU64>,
    /// Maximum resident bytes occupied by the candidate paths of one search.
    pub search_path_bytes: usize,
    /// Maximum source bytes buffered for a single line in a text search.
    pub search_line_bytes: usize,
    /// Maximum input and output bytes of a native text transformation.
    pub text_bytes: usize,
    /// Maximum bytes in one project instruction or memory file.
    pub context_file_bytes: usize,
}

impl Default for WorkspaceIoLimits {
    fn default() -> Self {
        Self {
            queue_timeout_ms: std::num::NonZeroU64::new(30_000).unwrap(),
            file_timeout_ms: std::num::NonZeroU64::new(30_000).unwrap(),
            output_timeout_ms: std::num::NonZeroU64::new(10_000).unwrap(),
            scan_bytes: 2 * 1024 * 1024 * 1024,
            scan_entries: 1_000_000,
            scan_timeout_ms: std::num::NonZeroU64::new(30_000),
            search_path_bytes: 64 * 1024 * 1024,
            search_line_bytes: 1024 * 1024,
            text_bytes: 8 * 1024 * 1024,
            context_file_bytes: 256 * 1024,
        }
    }
}

/// Hard bounds for input, model execution, tools, and observations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeLimits {
    /// Limits applied to each embedded workspace script.
    #[serde(default)]
    pub workspace_script: crate::WorkspaceScriptLimits,
    /// Budgets shared by direct workspace tools and workspace script actions.
    #[serde(default)]
    pub workspace_io: WorkspaceIoLimits,
    /// Maximum agents retained by this session.
    pub max_agents: usize,
    /// Per-Agent limit applied separately to queued submissions, open required questions
    /// and open optional questions. Question replies and other runtime outcomes
    /// do not consume submission slots.
    pub max_pending_inputs: usize,
    /// Maximum UTF-8 bytes in one input.
    pub max_input_bytes: usize,
    /// Optional host limit for serialized bytes in one prepared model request.
    #[serde(default)]
    pub max_request_bytes: Option<usize>,
    /// Maximum simultaneous model streams across the session.
    pub max_model_requests: usize,
    /// Optional total model attempts shared by all agents and turns until this runtime closes.
    pub max_requests_per_open: Option<u64>,
    /// Whether to retry transient provider failures and regenerate malformed tool responses.
    #[serde(default = "default_provider_retry")]
    pub retry_transient_provider_errors: bool,
    /// Optional host output-token ceiling applied to every agent's resolved request.
    pub max_output_tokens_per_request: Option<u32>,
    /// Maximum simultaneous tools within one agent's step.
    pub max_tools_per_agent: usize,
    /// Foreground wait in milliseconds before a top-level command or script becomes a Job.
    #[serde(default = "default_job_foreground_wait_ms")]
    pub job_foreground_wait_ms: u64,
    /// Maximum admission time for a command process or script worker.
    #[serde(default = "default_job_admission_timeout_ms")]
    pub job_admission_timeout_ms: NonZeroU64,
    /// Upper bound for the total lifetime requested for one command or script.
    #[serde(default = "default_max_job_seconds")]
    pub max_job_seconds: NonZeroU32,
    /// Optional process deadline in seconds for direct commands and commands run by scripts.
    pub max_command_seconds: Option<std::num::NonZeroU32>,
    /// Optional OS memory limit for commands and their descendants.
    #[serde(default)]
    pub max_command_memory_bytes: Option<std::num::NonZeroU64>,
    /// Maximum retained bytes for one command or host-tool output.
    pub max_output_bytes: u64,
    /// Maximum total physical bytes retained in this session, including capture framing.
    #[serde(default = "default_retained_output_bytes")]
    pub max_retained_output_bytes: u64,
    /// Minimum age, in seconds, before unreferenced ordinary output can be reclaimed.
    #[serde(default = "default_output_retention_secs")]
    pub output_retention_secs: u64,
    /// Maximum number of active named bindings across the session's agents.
    #[serde(default = "default_named_values")]
    pub max_named_values: usize,
    /// Maximum bytes in a model-facing direct `read_file` page.
    #[serde(default = "default_read_file_bytes")]
    pub max_read_file_bytes: usize,
    /// Maximum bytes in a search page or first retained-output preview.
    pub max_preview_bytes: usize,
    /// Shared UTF-8 text budget for new tool, Job and delegation results at first admission.
    /// Required receipts and references may exceed this target. Request limits still apply.
    #[serde(default = "default_batch_evidence_bytes")]
    pub max_batch_evidence_bytes: usize,
    /// Maximum transient observations retained for slow subscribers.
    pub observation_capacity: usize,
}

impl RuntimeLimits {
    pub(super) fn validate(&self) -> Result<()> {
        self.workspace_script
            .validate()
            .map_err(Error::InvalidArgument)?;
        let io = self.workspace_io;
        if io.scan_bytes == 0
            || io.scan_entries == 0
            || io.search_path_bytes == 0
            || io.search_line_bytes == 0
            || io.text_bytes == 0
            || io.context_file_bytes == 0
        {
            return Err(Error::InvalidArgument(
                "workspace I/O limits must be positive".into(),
            ));
        }
        if self.max_requests_per_open == Some(0) || self.max_output_tokens_per_request == Some(0) {
            return Err(Error::InvalidArgument(
                "optional model request and output-token limits must be positive".into(),
            ));
        }
        if self
            .max_request_bytes
            .is_some_and(|bytes| !(4096..=16 * 1024 * 1024).contains(&bytes))
            || self.max_preview_bytes < 1024
        {
            return Err(Error::InvalidArgument("model request byte limit must be 4096..=16777216 and output preview must retain at least 1024 bytes".into()));
        }
        if !(1024..=65_536).contains(&self.max_read_file_bytes) {
            return Err(Error::InvalidArgument(
                "direct file read byte limit must be 1024..=65536".into(),
            ));
        }
        if !(1024..=16 * 1024 * 1024).contains(&self.max_batch_evidence_bytes) {
            return Err(Error::InvalidArgument(
                "batch evidence byte limit must be 1024..=16777216".into(),
            ));
        }
        if self.max_agents == 0
            || self.max_agents > 4096
            || self.max_pending_inputs == 0
            || self.max_pending_inputs > 4096
            || self.max_input_bytes == 0
            || self.max_input_bytes > 262_144
            || self.max_model_requests == 0
            || self.max_model_requests > 256
            || self.max_tools_per_agent == 0
            || self.max_tools_per_agent > 128
            || self.max_output_bytes < 4096
            || self.max_output_bytes > 1024 * 1024 * 1024
            || self.max_retained_output_bytes < 4096
            || self.max_named_values > 4096
            || self.max_preview_bytes == 0
            || self.max_preview_bytes > 65_536
            || self.observation_capacity == 0
            || self.observation_capacity > 4096
        {
            return Err(Error::InvalidArgument(
                "runtime limits are zero or outside the supported bounds".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn context_replay_bytes(&self) -> usize {
        self.max_request_bytes.unwrap_or(16 * 1024 * 1024)
    }
}

impl Default for RuntimeLimits {
    fn default() -> Self {
        Self {
            workspace_script: crate::WorkspaceScriptLimits::default(),
            workspace_io: WorkspaceIoLimits::default(),
            max_agents: 64,
            max_pending_inputs: 128,
            max_input_bytes: 65_536,
            max_request_bytes: None,
            max_model_requests: 4,
            max_requests_per_open: None,
            retry_transient_provider_errors: default_provider_retry(),
            max_output_tokens_per_request: None,
            max_tools_per_agent: 8,
            job_foreground_wait_ms: default_job_foreground_wait_ms(),
            job_admission_timeout_ms: default_job_admission_timeout_ms(),
            max_job_seconds: default_max_job_seconds(),
            max_command_seconds: None,
            max_command_memory_bytes: None,
            max_output_bytes: 8 * 1024 * 1024,
            max_retained_output_bytes: default_retained_output_bytes(),
            output_retention_secs: default_output_retention_secs(),
            max_named_values: default_named_values(),
            max_read_file_bytes: default_read_file_bytes(),
            max_preview_bytes: 8 * 1024,
            max_batch_evidence_bytes: default_batch_evidence_bytes(),
            observation_capacity: 128,
        }
    }
}

fn default_read_file_bytes() -> usize {
    32 * 1024
}

fn default_batch_evidence_bytes() -> usize {
    64 * 1024
}

fn default_provider_retry() -> bool {
    true
}

fn default_job_foreground_wait_ms() -> u64 {
    10_000
}

fn default_job_admission_timeout_ms() -> NonZeroU64 {
    NonZeroU64::new(30_000).unwrap()
}

fn default_max_job_seconds() -> NonZeroU32 {
    NonZeroU32::new(3600).unwrap()
}

fn default_retained_output_bytes() -> u64 {
    128 * 1024 * 1024
}

fn default_output_retention_secs() -> u64 {
    24 * 60 * 60
}

fn default_named_values() -> usize {
    64
}

/// Agent-local behavior and explicit model selection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    /// Optional contact card supplying behavior and initial defaults.
    pub preset: Option<String>,
    /// Named connection. Provide together with [`Self::model`] to select an exact pair.
    pub connection: Option<String>,
    /// Exact model ID on the named connection. Omit both fields to use the preset or Session default.
    pub model: Option<String>,
    /// Explicit provider-supported reasoning setting.
    pub reasoning_effort: Option<String>,
    /// Media output overriding the route default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<crate::config::RequestedOutput>,
    /// Explicit provider-supported service setting.
    pub service_tier: Option<String>,
    /// Maximum tokens returned by one model request.
    pub max_output_tokens: Option<u32>,
    /// Behavior instructions for this agent only.
    pub instructions: Option<String>,
    /// Optional working directory overriding the session default. The Session
    /// stores its canonical absolute path when accepting the configuration.
    pub workspace: Option<PathBuf>,
    /// Disable native skill discovery and loading for this agent.
    pub no_skills: bool,
    /// Disable the default session agent collaboration tools.
    pub no_agents: bool,
    /// Optional native skill loaded at this agent's first accepted turn.
    pub bootstrap_skill: Option<String>,
    /// Optional final tool selection overriding preset defaults.
    pub tools: Option<Vec<String>>,
}

/// Terminal outcome of a delegated request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationStatus {
    /// The recipient finished its turn normally.
    Completed,
    /// The recipient could not complete its turn.
    Failed,
    /// Execution was cancelled.
    Cancelled,
    /// The request was withdrawn before acceptance.
    Withdrawn,
}

impl std::fmt::Display for DelegationStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Withdrawn => "withdrawn",
        })
    }
}

/// Trusted origin and purpose of an input or tool invocation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "identity", rename_all = "snake_case")]
pub enum InputSource {
    /// A person using an interactive client.
    User,
    /// A user's answer to a specific question, possibly from an earlier Turn.
    QuestionReply {
        /// Whether the original task required this answer before delivery.
        required: bool,
        /// Stable identity of the question.
        request: String,
        /// Turn that asked the question.
        turn: u64,
        /// Original wording, retained across context compaction.
        question: String,
    },
    /// Input submitted by the embedding host.
    Host(String),
    /// Input submitted by a host's external event adapter.
    External(String),
    /// An ordinary message from another agent.
    Agent(String),
    /// A runtime notification about a background job.
    Job(String),
    /// A task sent by the delegating agent.
    Delegation {
        /// Address of the delegating agent.
        agent: String,
        /// Stable identifier of this delegation.
        request: String,
    },
    /// The runtime's terminal delivery for a delegated task.
    Result {
        /// Address of the agent that received the task.
        agent: String,
        /// Stable identifier of the original delegation.
        request: String,
        /// How the delegated task ended.
        status: DelegationStatus,
    },
}

impl InputSource {
    /// Whether this is a standalone user message.
    pub fn is_user(&self) -> bool {
        matches!(self, Self::User)
    }

    /// Whether the runtime delivered a background job notification.
    pub fn is_job_delivery(&self) -> bool {
        matches!(self, Self::Job(_))
    }

    pub(super) fn is_outcome(&self) -> bool {
        matches!(
            self,
            Self::QuestionReply { .. } | Self::Job(_) | Self::Result { .. }
        )
    }

    /// Address of the agent that sent the message or produced the result.
    pub fn agent_address(&self) -> Option<&str> {
        match self {
            Self::Agent(agent) | Self::Delegation { agent, .. } | Self::Result { agent, .. } => {
                Some(agent)
            }
            Self::User
            | Self::Host(_)
            | Self::External(_)
            | Self::Job(_)
            | Self::QuestionReply { .. } => None,
        }
    }
}

/// Whether delivery also requests advancement of an idle recipient.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activation {
    /// Persist the input and wake an idle recipient.
    #[default]
    Wake,
    /// Persist the input for explicit advancement by the host.
    Enqueue,
}

/// The earliest execution boundary at which a delivered input may be accepted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputTiming {
    /// Join the next model step in the current turn, or the next turn when idle.
    #[default]
    NextStep,
    /// Wait for the next turn, even when the current turn has more steps.
    NextTurn,
}

impl InputTiming {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Idempotent delivery to one stable address within a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Input {
    /// Caller-selected command identity, unique within this session.
    pub command_id: String,
    /// Trusted origin supplied by the caller boundary.
    pub source: InputSource,
    /// Client name for this user input or question reply. Never grants permissions.
    /// Leave absent when unknown. See [`Self::validate_channel`] for accepted names.
    #[serde(
        default,
        deserialize_with = "Input::deserialize_channel",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel: Option<String>,
    /// Flat, stable agent address.
    pub target: String,
    /// Material selected for this recipient's independent context.
    pub text: String,
    /// Saved user images owned by the recipient.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<crate::execution::InputImage>,
    /// Whether an idle recipient should advance.
    pub activation: Activation,
    /// Optional external work or message association.
    pub correlation: Option<String>,
    /// Earliest safe boundary for acceptance.
    #[serde(default, skip_serializing_if = "InputTiming::is_default")]
    pub timing: InputTiming,
    /// Native skill requested for the model step that accepts this input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap_skill: Option<String>,
}

impl Input {
    /// Create an input from a user.
    pub fn new(
        command_id: impl Into<String>,
        target: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            command_id: command_id.into(),
            source: InputSource::User,
            channel: None,
            target: target.into(),
            text: text.into(),
            images: Vec::new(),
            activation: Activation::Wake,
            correlation: None,
            timing: InputTiming::NextStep,
            bootstrap_skill: None,
        }
    }

    /// Check a client name before submitting it. Names have at most 64 UTF-8 bytes,
    /// contain a letter or number and may include internal spaces and `.-_+`.
    pub fn validate_channel(name: &str) -> Result<()> {
        if name.len() > 64
            || name.trim() != name
            || !name.chars().any(char::is_alphanumeric)
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '+'))
        {
            return Err(Error::InvalidArgument(
                "input channel must be a client name of up to 64 bytes using letters, numbers, internal spaces or .-_+".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn deserialize_channel<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Option<String>, D::Error> {
        let channel = Option::<String>::deserialize(deserializer)?;
        if let Some(name) = &channel {
            Self::validate_channel(name).map_err(serde::de::Error::custom)?;
        }
        Ok(channel)
    }
}

/// Durable acknowledgement of a command, distinct from execution completion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// Original caller command identity.
    pub command_id: String,
    /// Event cursor at which the command became durable.
    pub event_id: u64,
    /// Target agent address.
    pub agent: String,
}

/// Durable state of a delivered input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputStatus {
    /// The input can still be withdrawn before acceptance.
    Queued,
    /// The input crossed an execution boundary.
    Accepted,
    /// The input was withdrawn before execution accepted it.
    Withdrawn,
}

/// A delivered input awaiting acceptance and its original receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingInput {
    /// Durable delivery acknowledgement.
    pub receipt: Receipt,
    /// Original input and requested timing.
    pub input: Input,
}

/// Replacement content for an unaccepted message at its existing queue position.
#[derive(Debug, Clone, Copy)]
pub struct QueuedEdit<'a> {
    /// Must match the trusted author of the original input.
    pub source: &'a InputSource,
    /// Client submitting this edit, if known. Independent of the original client.
    pub channel: Option<&'a str>,
    /// Replacement message body.
    pub text: &'a str,
    /// Original images to retain at the indicated positions in the replacement.
    pub image_markers: &'a [crate::execution::ImageMarker],
}

/// The durable outcome of attempting to withdraw one delivered input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Withdrawal {
    /// Durable acknowledgement of the withdrawal command.
    pub receipt: Receipt,
    /// Actual state of the referenced input at the time of this command.
    pub status: InputStatus,
}

/// Current execution state reconstructed from committed session facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    /// No execution is advancing.
    Idle,
    /// The agent owns one active execution chain.
    Running,
    /// A matching host reply or authorization is required.
    Waiting,
    /// Explicitly stopped until an authorized advance operation.
    Stopped,
    /// An interrupted execution needs an explicit host decision.
    Interrupted,
}

/// Cumulative token usage and the latest request measurement for one agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageTotals {
    /// Sum of reported total input tokens, including cached input.
    pub input_tokens: Option<u64>,
    /// Output tokens when reported.
    pub output_tokens: Option<u64>,
    /// Input tokens read from provider caches when reported.
    pub cache_read_input_tokens: Option<u64>,
    /// Input tokens written to provider caches when reported.
    pub cache_creation_input_tokens: Option<u64>,
    /// Prepared model request attempts, including missing responses.
    pub model_requests: u64,
    /// Responses missing either input or output usage, so reported totals may be partial.
    pub unreported_requests: u64,
    /// USD amounts and evidence counts for this agent's requests.
    #[serde(default)]
    pub costs: CostTotals,
    /// Requests that reported their total input tokens.
    #[serde(default)]
    pub input_reported_requests: u64,
    /// Requests that reported their total output tokens.
    #[serde(default)]
    pub output_reported_requests: u64,
    /// Total input tokens from requests reporting both input and cache reads.
    #[serde(default)]
    pub cache_measured_input_tokens: u64,
    /// Cache-read input tokens from those same requests.
    #[serde(default)]
    pub cache_measured_read_tokens: u64,
    /// Output tokens summed from requests with a known output count and positive duration.
    #[serde(default)]
    pub measured_output_tokens: u64,
    /// Total microseconds spent on the requests counted in measured output tokens.
    #[serde(default)]
    pub measured_elapsed_us: u64,
    /// Sum of observed waits for first output, in microseconds.
    #[serde(default)]
    pub ttft_total_us: u64,
    /// Completed requests with a measured first output, even if token usage is unknown.
    #[serde(default)]
    pub ttft_requests: u64,
    /// Provider measurement for the most recently prepared request, once available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_request: Option<ModelUsageSample>,
    /// Most recent reported input measurement in the current context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_context: Option<ContextUsage>,
}

/// A provider-reported input count and the limit for the same request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextUsage {
    pub input_tokens: u64,
    pub input_limit_tokens: Option<u32>,
}

impl ContextUsage {
    /// Return the percentage of the request's input limit used.
    pub fn percent(&self) -> Option<f64> {
        let limit = self.input_limit_tokens.filter(|limit| *limit > 0)?;
        Some(self.input_tokens as f64 / f64::from(limit) * 100.0)
    }
}

/// Request amounts rounded to billionths of a US dollar.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CostTotals {
    pub reported_nanodollars: u64,
    pub estimated_nanodollars: u64,
    pub reported_requests: u64,
    pub estimated_requests: u64,
}

impl UsageTotals {
    /// Requests with unavailable monetary amounts, including unsettled attempts.
    pub fn unknown_cost_requests(&self) -> u64 {
        self.model_requests
            .saturating_sub(self.costs.reported_requests)
            .saturating_sub(self.costs.estimated_requests)
    }

    /// Return whether every counted request reported its input tokens.
    pub fn input_tokens_complete(&self) -> bool {
        self.complete(self.input_tokens, self.input_reported_requests)
    }

    /// Return whether every counted request reported its output tokens.
    pub fn output_tokens_complete(&self) -> bool {
        self.complete(self.output_tokens, self.output_reported_requests)
    }

    /// Return the most recent measured context percentage for this agent.
    pub fn context_percent(&self) -> Option<f64> {
        self.latest_context.as_ref()?.percent()
    }

    /// Return the token-weighted cache-read percentage over requests with paired counts.
    pub fn cache_hit_percent(&self) -> Option<f64> {
        let input = self.cache_measured_input_tokens;
        let read = self.cache_measured_read_tokens;
        if input == 0 || read > input {
            return None;
        }
        Some(read as f64 / input as f64 * 100.0)
    }

    /// Return the latest provider output tokens per second from dispatch to stream completion.
    pub fn output_tokens_per_second(&self) -> Option<f64> {
        let latest = self.latest_request.as_ref()?;
        output_rate(latest.output_tokens?, latest.elapsed_us?)
    }

    /// Effective output speed, including the wait for first output. Divide the
    /// total reported tokens by the total duration of those same requests.
    pub fn average_output_tokens_per_second(&self) -> Option<f64> {
        output_rate(self.measured_output_tokens, self.measured_elapsed_us)
    }

    /// Mean time from dispatch to the first observed output of a successful
    /// model request. Requests without an observable first output are omitted.
    pub fn average_ttft(&self) -> Option<std::time::Duration> {
        self.ttft_total_us
            .checked_div(self.ttft_requests)
            .map(std::time::Duration::from_micros)
    }

    fn complete(&self, tokens: Option<u64>, reported: u64) -> bool {
        self.model_requests > 0
            && tokens.is_some()
            && (reported == self.model_requests || self.unreported_requests == 0)
    }
}

fn output_rate(output_tokens: u64, elapsed_us: u64) -> Option<f64> {
    if elapsed_us == 0 {
        return None;
    }
    Some(output_tokens as f64 * 1_000_000.0 / elapsed_us as f64)
}

/// Provider usage and timing bound to one prepared model request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUsageSample {
    /// Total input tokens in this request, including cached input.
    pub input_tokens: Option<u64>,
    /// Total output tokens reported by the provider for this request.
    pub output_tokens: Option<u64>,
    /// Total route context window known when this request was prepared.
    pub context_window_tokens: Option<u32>,
    /// Effective input limit bound to this request at preparation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_limit_tokens: Option<u32>,
    /// Microseconds from dispatch of the serving attempt to its terminal stream marker.
    pub elapsed_us: Option<u64>,
    /// Microseconds to the first nonempty text, reasoning text or tool output fragment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttft_us: Option<u64>,
}

/// Statistics for one completed or interrupted Agent Turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TurnSummary {
    /// Wall-clock milliseconds from first admission to terminal settlement, if recorded.
    pub elapsed_ms: Option<u64>,
    /// Total input tokens when all attempts reported them.
    pub input_tokens: Option<u64>,
    /// Total output tokens when all attempts reported them.
    pub output_tokens: Option<u64>,
    /// Token-weighted cache-read percentage over attempts with paired counts.
    pub cache_hit_percent: Option<f64>,
    /// The Turn reused a comparable prefix and had a low cache-read rate.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub low_cache_hit: bool,
    /// Number of committed tool calls, including calls waiting for authorization.
    pub tool_calls: u64,
}

/// Two or more consecutive comparable Turns with low measured cache reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheWarning {
    /// The first Turn that raised this warning episode.
    pub since_turn: u64,
    /// Whole percent shown in the footer for the latest comparable Turn.
    pub latest_percent: u8,
    /// Cache reads and input tokens from the last two comparable Turns.
    pub read_tokens: u64,
    pub input_tokens: u64,
}

/// Model route of an observed request, with the endpoint represented by a digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRequestRoute {
    /// Named connection used for the request.
    pub connection: String,
    /// Provider model identifier sent in the request.
    pub model: String,
    protocol: ProviderFormat,
    endpoint_hash: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_known_service_tier"
    )]
    service_tier: Option<Option<String>>,
}

fn deserialize_known_service_tier<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // A recorded null means provider default. An absent field means the tier is unknown.
    Option::<String>::deserialize(deserializer).map(Some)
}

impl ModelRequestRoute {
    /// Return the request route of an effective model selection when its endpoint is known.
    pub fn from_selection(selection: &crate::AgentSelection) -> Option<Self> {
        if selection.request_url.is_empty() {
            return None;
        }
        Self::from_endpoint_hash(
            &selection.connection,
            &selection.model,
            selection.protocol,
            crate::config::request_url_hash(&selection.request_url),
            Some(selection.settings.service_tier.as_deref()),
        )
    }

    /// Whether both requests use the same connection, model, protocol and endpoint.
    pub fn same_route(&self, other: &Self) -> bool {
        self.connection == other.connection
            && self.model == other.model
            && self.protocol == other.protocol
            && self.endpoint_hash == other.endpoint_hash
    }

    /// The known encoded tier, with `Some(None)` for a request that used the provider default.
    pub fn service_tier(&self) -> Option<Option<&str>> {
        self.service_tier.as_ref().map(|tier| tier.as_deref())
    }

    pub(super) fn from_endpoint_hash(
        connection: &str,
        model: &str,
        protocol: ProviderFormat,
        endpoint_hash: String,
        service_tier: Option<Option<&str>>,
    ) -> Option<Self> {
        (!connection.is_empty() && !model.is_empty() && !endpoint_hash.is_empty()).then(|| Self {
            connection: connection.into(),
            model: model.into(),
            protocol,
            endpoint_hash,
            service_tier: service_tier.map(|tier| tier.map(str::to_owned)),
        })
    }
}

/// The one delegated request currently assigned to a recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAssignment {
    /// Address that must receive the result.
    pub sender: String,
    /// Stable identifier of this request.
    pub request: String,
}

/// Queryable state of an agent without consuming its output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentSnapshot {
    /// Stable session-local address.
    pub address: String,
    /// Optional conversation title, independent of the address and Agent configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Durable journal event identity of the Agent's creation.
    pub creation_event_id: u64,
    /// The agent's current local configuration.
    pub config: AgentConfig,
    /// Configuration bound to the current execution, until the next safe boundary applies changes.
    #[serde(default)]
    pub active_config: Option<AgentConfig>,
    /// Current execution state.
    pub status: AgentStatus,
    /// Number of delivered inputs awaiting acceptance.
    pub pending_inputs: usize,
    /// Incoming delegation being handled, including waits for a decision.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignment: Option<AgentAssignment>,
    /// Bounded excerpt of the current assignment's original task, unchanged by steering.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignment_task: Option<String>,
    /// Outstanding request IDs and their recipients, until each result is admitted.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub pending_delegations: std::collections::BTreeMap<String, String>,
    /// The request this Agent is waiting for, even when other results arrive first.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_for_delegation: Option<String>,
    /// Number of background Jobs still running for this Agent.
    #[serde(default)]
    pub running_jobs: usize,
    /// Bounded excerpt of the most recent admitted task input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_task: Option<String>,
    /// Bounded excerpt of the most recent task input still queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_task: Option<String>,
    /// Latest turn number, when any work was accepted.
    pub turn: Option<u64>,
    /// Unix time in milliseconds at the latest Turn's first admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started_at_ms: Option<u64>,
    /// Final wall time for the latest Turn, present only after terminal settlement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_elapsed_ms: Option<u64>,
    /// Measured low cache reads on the current route, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_warning: Option<CacheWarning>,
    /// Most recent dispatched request route through the selected Turn, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_model_route: Option<ModelRequestRoute>,
    /// Durable identity of the observed execution, including a pending wait or cleanup.
    #[serde(default)]
    pub execution_id: Option<u64>,
    /// Last durable assistant response, independent of task success.
    pub last_output: Option<String>,
    /// Last execution failure, if any.
    pub last_error: Option<String>,
    /// An unresolved tool call prevents normal advance until its outcome is reconciled.
    #[serde(default)]
    pub resume_blocked: bool,
    /// Jobs whose unconfirmed cleanup requires explicit review, oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub job_cleanup_reviews: Vec<String>,
    /// Pending authorization requiring a matching reply.
    pub permission: Option<crate::query::PermissionRequest>,
    /// Entries actually supplied and recent memory changes for this agent.
    #[serde(default)]
    pub memory: std::sync::Arc<crate::memory::MemorySnapshot>,
    /// Unresolved questions in creation order, including optional questions from previous Turns.
    #[serde(default)]
    pub questions: Vec<QuestionRequest>,
    /// Cumulative reported usage.
    #[serde(default)]
    pub usage: UsageTotals,
}

impl AgentSnapshot {
    /// Oldest Job whose unconfirmed cleanup requires review, if any.
    pub fn job_needing_review(&self) -> Option<&str> {
        self.job_cleanup_reviews.first().map(String::as_str)
    }
}

/// Consistent session state and journal cursor for a selected agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentView {
    /// The default connection and model captured when this Session was created.
    #[serde(default)]
    pub session_default_model: Option<crate::config::ModelRef>,
    /// Explicit Session-wide input limit inherited by all Agents without an override.
    pub session_context_limit: Option<std::num::NonZeroU32>,
    /// Explicit override for this Agent's input limit.
    pub agent_context_limit: Option<std::num::NonZeroU32>,
    /// Selected agent's current state.
    pub snapshot: AgentSnapshot,
    /// Retained agent states in stable address order.
    pub agents: Vec<AgentSnapshot>,
    /// Latest committed event covered by this view.
    pub cursor: u64,
    /// Selected agent's queued deliveries in receipt order, including question replies.
    pub pending_inputs: Vec<PendingInput>,
    /// Queued inputs eligible for activation, including work left after a delegation.
    /// Includes at most one receipt per Agent across this Session.
    /// Offline views use the default input byte limit and have no external Harness bindings.
    pub pending_wakes: Vec<Receipt>,
}

/// Monetary usage across all retained Agents at one Session snapshot cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionCostSummary {
    pub reported_nanodollars: u64,
    pub estimated_nanodollars: u64,
    pub unknown_requests: u64,
}

impl AgentView {
    pub fn session_costs(&self) -> SessionCostSummary {
        self.agents
            .iter()
            .fold(SessionCostSummary::default(), |mut total, agent| {
                let usage = &agent.usage;
                total.reported_nanodollars = total
                    .reported_nanodollars
                    .saturating_add(usage.costs.reported_nanodollars);
                total.estimated_nanodollars = total
                    .estimated_nanodollars
                    .saturating_add(usage.costs.estimated_nanodollars);
                total.unknown_requests = total
                    .unknown_requests
                    .saturating_add(usage.unknown_cost_requests());
                total
            })
    }
}

/// A durable question addressed to the user, independent of the agent's current activity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionRequest {
    /// Exact identity required by a later reply.
    pub id: String,
    /// Recipient agent address.
    pub agent: String,
    /// Turn that requested the information.
    pub turn: u64,
    /// Original tool call returning the waiting handle.
    pub tool_call_id: String,
    /// Question presented to the host.
    pub text: String,
    /// One to four choices, recommended choice first. Free-form replies remain valid.
    pub options: Vec<String>,
    /// Whether delivery requires an answer. Independent work can continue while
    /// waiting, and optional questions remain open after delivery.
    pub required: bool,
}
