//! Session-owned execution, durable input delivery, and resumable observations.

mod boundary;
mod compaction;
mod controls;
mod creation;
mod delegation;
mod driver;
mod harness;
mod history;
mod jobs;
mod media;
mod memory;
mod observe;
mod questions;
mod receipts;
mod record;
mod recovery;
mod retention;
mod script_permissions;
mod selection;
mod turns;
mod types;
mod usage;
mod values;
mod workspace_host;

pub(crate) use workspace_host::WorkspaceWorkerPermit;
pub use workspace_host::{WorkspaceExecutionHost, WorkspaceExecutionMetrics};

pub(crate) use boundary::{Admission, StepWait};
pub(crate) use jobs::{JobControl, JobRequest};
pub(crate) use media::require_image_input;
pub(crate) use observe::ToolIoObserver;
pub(crate) use questions::{AskUser, TextBoundary};
pub(crate) use receipts::validate_agent_title;
pub(crate) use record::task_preview;
pub(crate) use retention::{OutputReservation, ScriptOutputPin, ScriptOutputPins};
pub(crate) use script_permissions::ScriptOwner;
pub use script_permissions::{ApprovalKind, PendingApproval};
pub(crate) use selection::resolve_agent_model;
pub(crate) use values::OutputSelector;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::{Semaphore, broadcast, watch};
use tokio::task::JoinHandle;

use crate::context::runtime::ContextCursor;
use crate::event::store::JournalSummary;
use crate::event::{EventStore, StoredEvent};
use crate::execution::OutputReference;
use crate::permission::PermissionMode;
use crate::{Error, Result};

pub use crate::tool::builtin::run_command::output::{
    OutputChunk, OutputRead, OutputSegment, OutputStream,
};
pub use harness::{
    Action, BatchDecision, CompletedCall, DefaultHarness, Delegation, DelegationReply, Harness,
    ProposedCall, Turn,
};
pub use history::{
    FileRewindChange, FileRewindPreview, MessageRewind, SessionHistory, UserMessagePreview,
};
pub use observe::{Observation, ReplyPreview, ReplyPreviews, SessionObserver};
pub use receipts::{ForegroundWait, InputOutcome};
pub use record::InputWithValues;
pub use turns::{HistoryPoint, TurnIndex};
pub use types::{
    Activation, AgentAssignment, AgentConfig, AgentSnapshot, AgentStatus, AgentView, CacheWarning,
    ContextUsage, CostTotals, DelegationStatus, Input, InputSource, InputStatus, InputTiming,
    JobPage, JobResult, JobSnapshot, JobStatus, ModelRequestRoute, ModelUsageSample, PendingInput,
    QuestionRequest, QueuedEdit, Receipt, RuntimeLimits, SessionCostSummary, SessionOptions,
    StopRequester, StopSource, TurnSummary, UsageTotals, Withdrawal, WorkspaceIoLimits,
};
pub use values::{
    MAX_INPUT_VALUES, MAX_VALUE_NAME_BYTES, NamedValue, NamedValueKind, NamedValueSource,
};

use receipts::{validate_address, validate_key};
use record::{Command, Record, State, fingerprint};

pub(crate) const MAX_AGENT_TITLE_CHARS: usize = 120;

type WorkerOutcome = std::result::Result<(), String>;
type CleanupOutcome = Option<WorkerOutcome>;
type CloseOutcome = Option<std::result::Result<(), CloseFailure>>;

#[derive(Clone)]
enum CloseFailure {
    Shutdown(String),
    JobsNeedingReview(Vec<String>),
}

pub(crate) struct SessionInner {
    id: String,
    pub(crate) options: SessionOptions,
    script_permission_replies: Mutex<HashMap<String, script_permissions::ScriptWaiter>>,
    events_path: PathBuf,
    writer: Mutex<Option<EventStore>>,
    state: Mutex<State>,
    startup: Mutex<crate::context::runtime::StartupCache>,
    recent_context: Mutex<Option<(u64, Box<ContextCursor>)>>,
    memory: Mutex<()>,
    value_writes: tokio::sync::Mutex<()>,
    workers: Mutex<HashMap<u64, Worker>>,
    worker_outcomes: Mutex<HashMap<String, (u64, WorkerOutcome)>>,
    job_workers: Mutex<HashMap<String, jobs::JobWorker>>,
    foreground_output_failures: Mutex<BTreeMap<String, String>>,
    journal_failure: OnceLock<String>,
    live: broadcast::Sender<observe::LiveObservation>,
    pub(crate) model_capacity: Arc<Semaphore>,
    host_tools: crate::adapter::ToolSnapshot,
    mcp_catalog: Option<Arc<crate::mcp::Catalog>>,
    pub(crate) model_budget: crate::query::ModelBudget,
    lease: Mutex<Option<SessionLease>>,
    close_result: Mutex<Option<watch::Receiver<CloseOutcome>>>,
}

impl SessionInner {
    pub(crate) fn remember_context(&self, turn: u64, cursor: Box<ContextCursor>) {
        if let Some(cursor) = cursor.into_recent(turn) {
            let displaced = self.recent_context.lock().unwrap().replace((turn, cursor));
            drop(displaced);
        }
    }

    pub(crate) fn take_recent_context(
        &self,
        address: &str,
        turn: u64,
    ) -> Option<Box<ContextCursor>> {
        let (previous, cursor) = self.recent_context.lock().unwrap().take()?;
        // Delivery hands the cursor back before the driver settles. Only a
        // successful, immediately preceding Turn of this Agent can supply it.
        let reusable = {
            let state = self.state.lock().unwrap();
            let end = state.turns.end_event_id(address, previous)?;
            state.turns.previous(address, turn) == Some(previous)
                && state.turns.can_continue_after(address, end) == Some(previous)
        };
        reusable.then_some(cursor)
    }
}

struct SessionLease(PathBuf);

impl SessionLease {
    fn acquire(path: PathBuf) -> Result<Self> {
        let mut leases = session_leases().lock().unwrap();
        if !leases.insert(path.clone()) {
            return Err(Error::SessionLocked {
                session: path,
                holder_pid: std::process::id() as i32,
            });
        }
        Ok(Self(path))
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        session_leases().lock().unwrap().remove(&self.0);
    }
}

pub(super) fn is_open(events_path: &Path) -> bool {
    session_leases().lock().unwrap().contains(events_path)
}

fn session_leases() -> &'static Mutex<HashSet<PathBuf>> {
    static LEASES: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    LEASES.get_or_init(|| Mutex::new(HashSet::new()))
}

struct Worker {
    address: String,
    cancel: watch::Sender<Option<StopSource>>,
    done: watch::Receiver<CleanupOutcome>,
    join: JoinHandle<Result<()>>,
}

impl Worker {
    fn stop(&self, source: StopSource) {
        self.cancel.send_if_modified(|first| {
            if first.is_some() {
                return false;
            }
            *first = Some(source);
            true
        });
    }
}

/// Open runtime resources for one persistent group of independent agents.
#[derive(Clone)]
pub struct Session {
    pub(crate) inner: Arc<SessionInner>,
    // Turn handles pin one selection for discovery, permission checks and execution.
    pub(crate) tool_adapters: crate::adapter::ToolSnapshot,
    defer_input_wakes: bool,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.inner.id)
            .field("events_path", &self.inner.events_path)
            .finish_non_exhaustive()
    }
}

fn page_after<V, T>(
    map: &BTreeMap<String, V>,
    after: &str,
    prefix: &str,
    limit: usize,
    row: impl Fn(&V) -> T,
) -> (Vec<T>, Option<String>) {
    use std::ops::Bound::{Excluded, Included, Unbounded};
    let start = if after < prefix {
        Included(prefix)
    } else {
        Excluded(after)
    };
    let mut entries = map
        .range::<str, _>((start, Unbounded))
        .take_while(|(key, _)| key.starts_with(prefix));
    let mut last = None;
    let page = entries
        .by_ref()
        .take(limit)
        .map(|(key, value)| {
            last = Some(key);
            row(value)
        })
        .collect();
    let next = entries.next().and(last).cloned();
    (page, next)
}

impl Session {
    /// Acquire the session writer and reconstruct committed facts without automatically running agents.
    pub async fn open(options: SessionOptions) -> Result<Self> {
        Self::open_in_background(options, None).await
    }

    async fn open_in_background(
        options: SessionOptions,
        creation: Option<(Command, AgentConfig, bool)>,
    ) -> Result<Self> {
        tokio::task::spawn_blocking(move || Self::open_runtime(options, creation))
            .await
            .map_err(std::io::Error::other)?
    }

    fn open_runtime(
        mut options: SessionOptions,
        creation: Option<(Command, AgentConfig, bool)>,
    ) -> Result<Self> {
        options.limits.validate()?;
        if let Some(hint) = &options.host_guidance
            && (hint.len() > 4096 || hint.trim().is_empty())
        {
            return Err(Error::InvalidArgument(
                "host_guidance must be nonblank and at most 4096 bytes".into(),
            ));
        }
        let host_tools = Arc::new(selection::register_tools(&options)?);
        let mcp_catalog = crate::mcp::Catalog::open(&options.mcp_servers, &host_tools)?;
        options.workspace = std::fs::canonicalize(&options.workspace)
            .map_err(|_| Error::InvalidWorkspacePath(options.workspace.display().to_string()))?;
        crate::util::fs_sync::create_dir_all(&options.data_dir)?;
        options.data_dir = std::fs::canonicalize(&options.data_dir)?;
        let id = options
            .session_id
            .clone()
            .unwrap_or_else(super::new_session_id);
        super::validate_session_id(&id)?;
        let events_path = super::session_events_path(&options.data_dir, &options.workspace, &id)?;
        if let Some((_, config, has_images)) = &creation {
            if EventStore::read_head(&events_path)? == 0 {
                selection::validate_initial_model(&options, config, *has_images)?;
            }
        }
        let lease = SessionLease::acquire(events_path.clone())?;
        let output_dir = retention::output_dir(&events_path)?;
        let (mut writer, checkpoint, pending) = recovery::open(
            &events_path,
            &output_dir,
            &id,
            options.limits.context_replay_bytes(),
        )?;
        let recovery::Projection {
            mut state,
            startup,
            jobs,
            ..
        } = checkpoint;
        creation::prepare_journal(
            &mut writer,
            &mut state,
            &id,
            creation.map(|(command, _, _)| command),
            options.prompts_dir.as_deref(),
            &options.config.default_model,
        )?;
        pending.recover(&events_path, &mut writer, &mut state)?;
        if let Some(default_model) = &state.default_model {
            options.config.default_model.clone_from(default_model);
        }
        if let Some(claim) = &state.creation {
            options.prompts_dir = claim.prompts_dir.clone();
        }
        usage::recover_compaction(&mut writer, &mut state)?;
        state.mark_interrupted();
        if let Some(catalog) = &mcp_catalog {
            for agent in state.agents.values_mut() {
                if agent.snapshot.active_config.is_some() && agent.continuing_turn() {
                    agent.turn_tools = Some(catalog.restore(&agent.turn_mcp));
                }
            }
        }
        state.read_memory_modes(&options);
        state.permission_mode = options.permission_mode;
        state.outputs.collect(
            &output_dir,
            options.limits.output_retention_secs,
            &state.pinned_outputs(),
        )?;
        let (live, _) = broadcast::channel(options.limits.observation_capacity);
        let model_capacity = Arc::new(Semaphore::new(options.limits.max_model_requests));
        let model_budget = crate::query::ModelBudget::new(options.limits.max_requests_per_open);
        let session = Self {
            tool_adapters: Arc::clone(&host_tools),
            defer_input_wakes: false,
            inner: Arc::new(SessionInner {
                id,
                script_permission_replies: Mutex::new(HashMap::new()),
                options,
                events_path,
                writer: Mutex::new(Some(writer)),
                state: Mutex::new(state),
                startup: Mutex::new(startup),
                recent_context: Mutex::new(None),
                memory: Mutex::new(()),
                value_writes: tokio::sync::Mutex::new(()),
                workers: Mutex::new(HashMap::new()),
                worker_outcomes: Mutex::new(HashMap::new()),
                job_workers: Mutex::new(HashMap::new()),
                foreground_output_failures: Mutex::new(BTreeMap::new()),
                journal_failure: OnceLock::new(),
                live,
                model_capacity,
                host_tools,
                mcp_catalog,
                model_budget,
                lease: Mutex::new(Some(lease)),
                close_result: Mutex::new(None),
            }),
        };
        session.recover_memory_publication()?;
        session.recover_inline_results()?;
        let mut scripts = session.read_interrupted_scripts()?;
        session.recover_jobs(&mut scripts)?;
        jobs.settle_unanswered_controls(&session)?;
        session.recover_script_permissions(scripts)?;
        {
            let mut state = session.inner.state.lock().unwrap();
            for (address, agent) in &mut state.agents {
                controls::refresh_cancelled_turn_blocker(
                    session.events_path(),
                    address,
                    agent,
                    u64::MAX,
                    None,
                )?;
            }
        }
        session.recover_terminal_turns()?;
        Ok(session)
    }

    pub(crate) fn read_agent_events(&self, address: &str) -> Result<Vec<StoredEvent>> {
        self.inner
            .startup
            .lock()
            .unwrap()
            .read(self.events_path(), address)
    }

    pub(crate) fn read_workspace_events(
        &self,
        agent: &str,
        cursor: &ContextCursor,
        call_id: &str,
    ) -> Result<Vec<StoredEvent>> {
        self.inner.startup.lock().unwrap().read_for_workspace(
            self.events_path(),
            agent,
            cursor,
            call_id,
        )
    }

    pub(crate) fn persist_skill_catalog(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        ts: String,
        registry: &crate::skill::registry::SkillRegistry,
    ) -> Result<String> {
        let data = serde_json::to_string(registry)?;
        let catalog_id = crate::skill::session::catalog_id(&data);
        // Serialize the lookup and publication with every Agent's other commits.
        let mut state = self.inner.state.lock().unwrap();
        self.executing_agent(&state, address, execution)?;
        let known = self
            .inner
            .writer
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|writer| writer.has_skill_catalog(&catalog_id));
        let mut facts = if known {
            Vec::new()
        } else {
            crate::skill::session::catalog_chunks(&data)
        };
        drop(data);
        facts.push(crate::event::EventPayload::ContextSkills {
            conversation: address.into(),
            turn,
            ts,
            catalog_id: catalog_id.clone(),
        });
        self.append_execution_facts(&mut state, |_| Ok(facts))?;
        Ok(catalog_id)
    }

    pub(crate) fn workspace_execution_host(&self) -> WorkspaceExecutionHost {
        self.inner.options.workspace_host.clone()
    }

    /// Return the permission mode used for the next tool action.
    pub fn permission_mode(&self) -> PermissionMode {
        self.inner.state.lock().unwrap().permission_mode
    }

    /// Apply a mode to future tool actions in the open Session.
    pub fn set_permission_mode(&self, mode: PermissionMode) {
        self.inner.state.lock().unwrap().permission_mode = mode;
    }

    /// Return the stable identity used when reopening this session.
    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// Return the default connection and model captured when this Session was created.
    pub fn default_model(&self) -> &crate::config::ModelRef {
        self.inner.options.config.default_model()
    }

    /// Return the authoritative append-only session journal.
    pub fn events_path(&self) -> &Path {
        &self.inner.events_path
    }

    /// Create one stable address with independent context and an idempotent receipt.
    pub fn create_agent(
        &self,
        command_id: &str,
        address: &str,
        config: AgentConfig,
    ) -> Result<Receipt> {
        self.create_agent_with_title(command_id, address, config, None)
    }

    /// Create an Agent with an optional conversation title. A title must be a nonblank
    /// single line of at most 120 Unicode scalar values without control characters.
    /// Retrying creation verifies the original title even after a rename.
    pub fn create_agent_with_title(
        &self,
        command_id: &str,
        address: &str,
        config: AgentConfig,
        title: Option<String>,
    ) -> Result<Receipt> {
        let digest =
            receipts::create_agent_fingerprint(command_id, address, &config, title.as_deref())?;
        let mut state = self.state_for_config(Some(&config));
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            return Ok(receipt);
        }
        let config = self.prepare_agent(&state, address, config)?;
        self.commit(
            &mut state,
            Record::AgentCreated {
                external_harness: self.inner.options.harnesses.contains_key(address),
                task: None,
                command_id: command_id.into(),
                fingerprint: digest,
                address: address.into(),
                title,
                config,
            },
        )?;
        Ok(state.commands[command_id].1.clone())
    }

    /// Change only the conversation title, without activating the Agent or changing its context.
    /// Titles follow [`Self::create_agent_with_title`]. Retrying returns the original receipt
    /// and leaves subsequent renames intact.
    pub fn rename_agent(&self, command_id: &str, address: &str, title: &str) -> Result<Receipt> {
        validate_key(command_id)?;
        validate_address(address)?;
        validate_agent_title(title)?;
        let digest = fingerprint(&("rename_agent", address, title))?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            return Ok(receipt);
        }
        state.agent(address)?;
        self.commit(
            &mut state,
            Record::AgentRenamed {
                command: Command {
                    command_id: command_id.into(),
                    fingerprint: digest,
                },
                address: address.into(),
                title: title.into(),
            },
        )?;
        Ok(state.commands[command_id].1.clone())
    }

    fn prepare_agent(
        &self,
        state: &State,
        address: &str,
        config: AgentConfig,
    ) -> Result<AgentConfig> {
        if state.agents.contains_key(address) {
            return Err(Error::InvalidArgument(format!(
                "agent address '{address}' is already retained by this session"
            )));
        }
        if state.agents.len() >= self.inner.options.limits.max_agents {
            return Err(Error::InvalidArgument("session agent limit reached".into()));
        }
        let config = self.resolve_agent_preset(address, config)?;
        self.validate_config(address, config)
    }

    fn prepare_config_update(
        &self,
        state: &State,
        address: &str,
        config: AgentConfig,
    ) -> Result<AgentConfig> {
        let agent = state.agent(address)?;
        // A patch can carry all the resolved fields of the previous preset.
        // Look up a newly selected name even when no defaults are missing.
        let config = if config.preset != agent.snapshot.config.preset {
            self.resolve_agent_preset(address, config)?
        } else {
            self.resolve_defaults(address, config)?
        };
        let config = self.validate_config(address, config)?;
        self.validate_queued_image_route(agent, &config)?;
        Ok(config)
    }

    /// Change only the selected agent's defaults at its next safe boundary.
    pub fn configure_agent(
        &self,
        command_id: &str,
        address: &str,
        config: AgentConfig,
    ) -> Result<Receipt> {
        validate_key(command_id)?;
        let digest = fingerprint(&("configure_agent", address, &config))?;
        let mut state = self.state_for_config(Some(&config));
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            return Ok(receipt);
        }
        let config = self.prepare_config_update(&state, address, config)?;
        self.commit(
            &mut state,
            Record::AgentConfigured {
                command_id: command_id.into(),
                fingerprint: digest,
                address: address.into(),
                config,
            },
        )?;
        Ok(state.commands[command_id].1.clone())
    }

    /// Change this Session's input limit or the selected Agent's override for future requests.
    /// An omitted limit restores inheritance, or the installation default at Session scope.
    pub fn set_context_limit(
        &self,
        command_id: &str,
        address: &str,
        session: bool,
        tokens: Option<std::num::NonZeroU32>,
    ) -> Result<Receipt> {
        validate_key(command_id)?;
        let digest = fingerprint(&("context_limit", address, session, tokens))?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            return Ok(receipt);
        }
        state.agent(address)?;
        self.commit(
            &mut state,
            Record::ContextLimitChanged {
                command: Command {
                    command_id: command_id.into(),
                    fingerprint: digest,
                },
                address: address.into(),
                session,
                tokens,
            },
        )?;
        Ok(state.commands[command_id].1.clone())
    }

    pub(crate) fn request_context_limit(&self, address: &str) -> Option<u32> {
        self.inner.state.lock().unwrap().context_limit_for(address)
    }

    /// Persist delivery before acknowledging it and optionally wake an idle recipient.
    pub fn send(&self, input: Input) -> Result<Receipt> {
        self.send_input(input, None, &[], None, None)
    }

    /// Deliver exact retained references to the recipient with the input's durable receipt.
    pub fn send_with_values(&self, input: Input, values: &[OutputReference]) -> Result<Receipt> {
        self.send_input(input, None, values, None, None)
    }

    /// Commit a configuration and input together, using the input correlation to identify the configuration intent.
    pub fn send_configured(&self, input: Input, config: AgentConfig) -> Result<Receipt> {
        self.send_configured_with_values(input, config, &[])
    }

    /// Commit configuration, input and retained reference grants in one delivery.
    pub fn send_configured_with_values(
        &self,
        input: Input,
        config: AgentConfig,
        values: &[OutputReference],
    ) -> Result<Receipt> {
        if input.correlation.as_deref().is_none_or(str::is_empty) {
            return Err(Error::InvalidArgument(
                "configured delivery requires an input correlation for its configuration intent"
                    .into(),
            ));
        }
        self.send_input(input, Some(config), values, None, None)
    }

    /// Rewind to a recorded user message and deliver its replacement in one durable operation.
    pub fn send_edited(
        &self,
        input: Input,
        values: &[OutputReference],
        original_message: u64,
    ) -> Result<Receipt> {
        self.send_input(input, None, values, Some(original_message), None)
    }

    pub(crate) fn validate_input_size(&self, text: &str, values: &[OutputReference]) -> Result<()> {
        if boundary::input_model_text(text, values).len()
            > self.inner.options.limits.max_input_bytes
        {
            return Err(Error::InvalidArgument(
                "input exceeds the configured byte limit".into(),
            ));
        }
        Ok(())
    }

    fn send_input(
        &self,
        mut input: Input,
        config: Option<AgentConfig>,
        values: &[OutputReference],
        original_message: Option<u64>,
        delegation: Option<(u64, Option<String>)>,
    ) -> Result<Receipt> {
        if input.source.is_outcome()
            || matches!(input.source, InputSource::Delegation { .. }) != delegation.is_some()
        {
            return Err(Error::InvalidArgument(
                "this message source is reserved for runtime delivery".into(),
            ));
        }
        let digest = match original_message {
            Some(event_id) => receipts::edited_input_fingerprint(&input, values, event_id)?,
            None => receipts::input_fingerprint_with_values(&input, values)?,
        };
        let digest = if let Some((_, title)) = &delegation {
            fingerprint(&("delegate", &digest, &config, title))?
        } else {
            digest
        };
        let size_check = self.validate_input_size(&input.text, values);
        let target = input.target.clone();
        let mut state = self.state_for_config(config.as_ref());
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(&input.command_id, &digest)? {
            self.activate_delivery(&mut state, &receipt, false)?;
            return Ok(receipt);
        }
        size_check?;
        if let Some((turn, title)) = delegation {
            self.validate_delegation(&state, &input, turn, config.is_some())?;
            if let Some(config) = config {
                self.validate_input_values(&state, &input, values)?;
                // Agent creation resolves the directory again. Never commit a
                // different target if the path changed since the dispatch check.
                let approved_workspace = config.workspace.clone();
                let config = self.prepare_agent(&state, &target, config)?;
                if config.workspace != approved_workspace {
                    return Err(Error::InvalidArgument(
                        "The delegation workspace changed. No Agent was created. Verify the directory and submit a new delegation.".into(),
                    ));
                }
                let command_id = input.command_id.clone();
                self.commit(
                    &mut state,
                    Record::AgentCreated {
                        external_harness: self.inner.options.harnesses.contains_key(&target),
                        command_id: command_id.clone(),
                        fingerprint: digest,
                        address: target.clone(),
                        title,
                        config,
                        task: Some(Box::new(record::InputWithValues {
                            input,
                            values: values.to_vec(),
                        })),
                    },
                )?;
                let receipt = state.commands[&command_id].1.clone();
                self.activate_delivery(&mut state, &receipt, true)?;
                return Ok(receipt);
            }
        }
        if state.agent(&target)?.submitted_inputs() >= self.inner.options.limits.max_pending_inputs
        {
            return Err(Error::InvalidArgument(format!(
                "agent '{target}' inbox limit reached"
            )));
        }
        self.validate_input_values(&state, &input, values)?;
        let config = config
            .map(|config| self.prepare_config_update(&state, &target, config))
            .transpose()?;
        if input.bootstrap_skill.is_some()
            && config
                .as_ref()
                .unwrap_or(&state.agent(&target)?.snapshot.config)
                .no_skills
        {
            return Err(Error::InvalidArgument(format!(
                "skills are disabled for agent '{target}'"
            )));
        }
        self.prepare_input_images(
            &state,
            &mut input,
            config
                .as_ref()
                .unwrap_or(&state.agent(&target)?.snapshot.config),
        )?;
        self.validate_steering_skill(state.agent(&target)?, &input)?;
        let key = input.command_id.clone();
        let record = if let Some(target_event_id) = original_message {
            let selection = self.validate_message_rewind(&state, &target, target_event_id, None)?;
            Record::MessageRewind {
                command: record::Command {
                    command_id: key.clone(),
                    fingerprint: digest,
                },
                address: target.clone(),
                target_event_id,
                target_turn: selection.target_turn,
                restore_files: false,
                removed_receipt_ids: selection.removed_receipt_ids,
                removed_result_request_ids: selection.removed_result_request_ids,
                abandoned_turn: selection.abandoned_turn,
                warnings: Vec::new(),
                replacement: Some(Box::new(record::InputWithValues {
                    input,
                    values: values.to_vec(),
                })),
            }
        } else {
            Record::InputDelivered {
                fingerprint: digest,
                input,
                config,
                values: values.to_vec(),
            }
        };
        self.commit(&mut state, record)?;
        let receipt = state.commands[&key].1.clone();
        if original_message.is_some() {
            controls::refresh_cancelled_turn_blocker(
                self.events_path(),
                &target,
                state.agent_mut(&target)?,
                u64::MAX,
                None,
            )?;
        }
        self.activate_delivery(&mut state, &receipt, true)?;
        Ok(receipt)
    }

    fn activate_delivery(
        &self,
        state: &mut State,
        receipt: &Receipt,
        new_input: bool,
    ) -> Result<()> {
        let address = &receipt.agent;
        if !self.wakes_on_delivery(state, receipt)? {
            return Ok(());
        }
        if state
            .agent(address)?
            .resumes_on_delivery(receipt, new_input)
        {
            if let Err(error) = self.resume(state, address, None) {
                if matches!(error, Error::InterruptedOpenTool(_)) {
                    // The input already has a durable receipt. Leave it queued.
                    let snapshot = &mut state.agent_mut(address)?.snapshot;
                    snapshot.resume_blocked = true;
                    snapshot.last_error = Some(error.to_string());
                    return Ok(());
                }
                return Err(error);
            }
        }
        self.start_ready(state, address, driver::Trigger::Delivery(receipt))
    }

    /// Return an agent's derived state without affecting execution or observations.
    pub fn agent(&self, address: &str) -> Result<AgentSnapshot> {
        self.inner.state.lock().unwrap().snapshot(address)
    }

    /// Wait for the active worker, or the latest retained worker when no epoch is active.
    ///
    /// A worker's execution or cleanup error is returned even after its state has settled. Its
    /// latest outcome remains available after worker pruning. If there is no active epoch, no
    /// retained worker, and no recorded outcome, the current snapshot is returned.
    ///
    /// # Errors
    ///
    /// Returns an error if the agent does not exist, an active worker is missing or ends without
    /// publishing a result, a worker reports an execution or cleanup failure, or a worker does
    /// not finish within 30 seconds. A wait timeout is returned as [`Error::AgentWaitTimeout`].
    pub async fn wait_for_agent(&self, address: &str) -> Result<AgentSnapshot> {
        self.wait_for_agent_with_timeout(address, std::time::Duration::from_secs(30))
            .await
    }

    pub(crate) async fn wait_for_agent_with_timeout(
        &self,
        address: &str,
        timeout: std::time::Duration,
    ) -> Result<AgentSnapshot> {
        let (snapshot, active_epoch, worker) = {
            let state = self.inner.state.lock().unwrap();
            let agent = state.agent(address)?;
            let active_epoch = agent.active_epoch;
            let workers = self.inner.workers.lock().unwrap();
            let worker = match active_epoch {
                Some(epoch) => workers
                    .get(&epoch)
                    .filter(|worker| worker.address == address)
                    .map(|worker| (epoch, worker.done.clone())),
                None => workers
                    .iter()
                    .filter(|(_, worker)| worker.address == address)
                    .max_by_key(|(epoch, _)| *epoch)
                    .map(|(epoch, worker)| (*epoch, worker.done.clone())),
            };
            (state.snapshot(address)?, active_epoch, worker)
        };
        let completed = self
            .inner
            .worker_outcomes
            .lock()
            .unwrap()
            .get(address)
            .cloned();
        let outcome = match active_epoch {
            Some(epoch) => {
                if let Some((completed_epoch, outcome)) = completed {
                    if completed_epoch == epoch {
                        outcome
                    } else {
                        self.wait_for_worker(epoch, worker, timeout).await?
                    }
                } else {
                    self.wait_for_worker(epoch, worker, timeout).await?
                }
            }
            None => match (worker, completed) {
                (Some((worker_epoch, _)), Some((completed_epoch, outcome)))
                    if completed_epoch >= worker_epoch =>
                {
                    outcome
                }
                (Some((worker_epoch, done)), _) => {
                    self.wait_for_worker(worker_epoch, Some((worker_epoch, done)), timeout)
                        .await?
                }
                (None, Some((_, outcome))) => outcome,
                (None, None) => return Ok(snapshot),
            },
        };
        outcome.map_err(Error::InvalidEventStream)?;
        self.agent(address)
    }

    async fn wait_for_worker(
        &self,
        epoch: u64,
        worker: Option<(u64, watch::Receiver<CleanupOutcome>)>,
        timeout: std::time::Duration,
    ) -> Result<WorkerOutcome> {
        let Some((worker_epoch, mut done)) =
            worker.filter(|(worker_epoch, _)| *worker_epoch == epoch)
        else {
            return Err(Error::InvalidEventStream(
                "running agent has no active worker".into(),
            ));
        };
        debug_assert_eq!(worker_epoch, epoch);
        tokio::time::timeout(timeout, async {
            loop {
                if let Some(outcome) = done.borrow().clone() {
                    return Ok(outcome);
                }
                done.changed().await.map_err(|_| {
                    Error::InvalidEventStream(
                        "agent worker ended without publishing a completion result".into(),
                    )
                })?;
            }
        })
        .await
        .map_err(|_| Error::AgentWaitTimeout)?
    }

    pub(crate) fn record_worker_outcome(&self, address: &str, epoch: u64, outcome: WorkerOutcome) {
        let mut outcomes = self.inner.worker_outcomes.lock().unwrap();
        if outcomes
            .get(address)
            .is_none_or(|(previous_epoch, _)| epoch > *previous_epoch)
        {
            outcomes.insert(address.into(), (epoch, outcome));
        }
    }

    /// Return all retained agents in stable address order.
    pub fn agents(&self) -> Vec<AgentSnapshot> {
        self.inner.state.lock().unwrap().snapshots()
    }

    // A page of status rows should never clone every Agent's outputs or configuration.
    pub(crate) fn agent_page<T>(
        &self,
        after: &str,
        limit: usize,
        row: impl Fn(&AgentSnapshot, bool) -> T,
    ) -> (Vec<T>, Option<String>) {
        page_after(
            &self.inner.state.lock().unwrap().agents,
            after,
            "",
            limit,
            |agent| row(&agent.snapshot, agent.pending_permission().is_some()),
        )
    }

    /// Reconstruct retained agent snapshots without opening model or runtime resources.
    pub fn read_agents(events_path: &Path) -> Result<Vec<AgentSnapshot>> {
        Self::read_agents_with_cursor(events_path).map(|(agents, _)| agents)
    }

    /// Read retained Agent snapshots and their committed cursor in one pass.
    pub fn read_agents_with_cursor(events_path: &Path) -> Result<(Vec<AgentSnapshot>, u64)> {
        let (state, cursor) = load_state(events_path)?;
        Ok((state.snapshots(), cursor))
    }

    pub(super) fn listing(
        events_path: &Path,
        open: Option<&Session>,
    ) -> Result<(JournalSummary, Vec<AgentSnapshot>, Option<String>)> {
        fn details(
            state: &State,
            summary: JournalSummary,
        ) -> (JournalSummary, Vec<AgentSnapshot>, Option<String>) {
            let pending_title = summary
                .title
                .as_ref()
                .is_none_or(String::is_empty)
                .then(|| state.first_queued_text().map(str::to_owned))
                .flatten();
            (summary, state.snapshots(), pending_title)
        }

        if let Some(session) = open.filter(|session| session.inner.events_path == events_path) {
            let state = session.inner.state.lock().unwrap();
            return Ok(details(&state, EventStore::journal_summary(events_path)?));
        }
        let (state, summary) = recovery::read_listing(events_path)?;
        Ok(details(&state, summary))
    }

    /// Read retained output as a trusted host by bounded range, search, or incremental cursor.
    pub fn read_output(&self, output_id: &str, request: &OutputRead) -> Result<OutputChunk> {
        Self::read_saved_output(&self.inner.events_path, output_id, request)
    }

    /// Read saved output without opening model or runtime resources.
    pub fn read_saved_output(
        events_path: &Path,
        output_id: &str,
        request: &OutputRead,
    ) -> Result<OutputChunk> {
        Ok(crate::tool::builtin::run_command::output::read_open_output(
            retention::open_retained_output(&retention::output_dir(events_path)?, output_id)?,
            output_id,
            request.clone(),
        )?)
    }

    /// Read a bounded page of durable events after a reconnectable cursor.
    pub fn events(&self, after: u64, limit: usize) -> Result<Vec<StoredEvent>> {
        let writer = self.inner.writer.lock().unwrap();
        match writer.as_ref() {
            Some(writer) => writer.read_after(after, limit),
            None => EventStore::read_page(&self.inner.events_path, after, limit),
        }
    }

    /// Read a bounded chronological page strictly before a cursor, or the latest page.
    pub fn events_before(&self, before: Option<u64>, limit: usize) -> Result<Vec<StoredEvent>> {
        EventStore::read_page_before(&self.inner.events_path, before, limit)
    }

    /// Subscribe with a durable cursor and a bounded transient streaming channel.
    pub fn observe(&self, after: u64) -> SessionObserver {
        SessionObserver::new(self.clone(), after, None)
    }

    /// Follow the Session with the selected Agent's current reply prefix, if it is streaming.
    pub fn observe_agent(&self, after: u64, address: &str) -> SessionObserver {
        SessionObserver::new(self.clone(), after, Some(address.to_owned()))
    }

    /// Reply once to the exact pending authorization and resume its bound action.
    /// A retry only verifies and returns the receipt. After reopening, use
    /// [`Self::advance`] to continue a decision committed before execution started.
    pub fn reply_permission(
        &self,
        command_id: &str,
        address: &str,
        request_id: &str,
        allow: bool,
    ) -> Result<Receipt> {
        let digest = receipts::permission_fingerprint(command_id, address, request_id, allow)?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            return Ok(receipt);
        }
        let agent = state.agent(address)?;
        if let Some(request) = state.script_permissions.get(request_id) {
            if request.conversation.as_str() != address {
                return Err(Error::PermissionRequestNotPending(request_id.into()));
            }
            return self.reply_script_permission(
                &mut state, command_id, address, request_id, digest, allow,
            );
        }
        if agent.snapshot.status != AgentStatus::Waiting
            || agent
                .snapshot
                .permission
                .as_ref()
                .is_none_or(|pending| pending.id != request_id)
        {
            return Err(Error::PermissionRequestNotPending(request_id.into()));
        }
        self.commit(
            &mut state,
            Record::PermissionReplied {
                command_id: command_id.into(),
                fingerprint: digest,
                address: address.into(),
                request_id: request_id.into(),
                allow,
            },
        )?;
        self.schedule_locked(&mut state, address)?;
        Ok(state.commands[command_id].1.clone())
    }

    /// Await all cleanup and durable writes before releasing the session writer.
    pub async fn close(&self) -> Result<()> {
        let mut result = {
            let mut close = self.inner.close_result.lock().unwrap();
            match &*close {
                Some(result) => result.clone(),
                None => {
                    let (jobs, closing_jobs) = {
                        let mut state = self.inner.state.lock().unwrap();
                        state.closing = true;
                        let jobs = std::mem::take(&mut *self.inner.job_workers.lock().unwrap());
                        let closing_jobs = jobs
                            .iter()
                            .filter(|(id, job)| {
                                state
                                    .jobs
                                    .get(&job.agent, id)
                                    .is_ok_and(|snapshot| snapshot.status == JobStatus::Running)
                            })
                            .map(|(id, job)| (id.clone(), job.agent.clone()))
                            .collect::<Vec<_>>();
                        (jobs, closing_jobs)
                    };
                    let (complete, result) = watch::channel(None);
                    *close = Some(result.clone());
                    let session = self.clone();
                    tokio::spawn(async move {
                        let outcome = session.finish_close(jobs, closing_jobs).await;
                        let _ = complete.send(Some(outcome));
                    });
                    result
                }
            }
        };
        loop {
            if let Some(outcome) = result.borrow().clone() {
                return outcome.map_err(|failure| match failure {
                    CloseFailure::Shutdown(error) => Error::InvalidEventStream(error),
                    CloseFailure::JobsNeedingReview(jobs) => {
                        Error::SessionJobCleanupIncomplete(jobs.join(", "))
                    }
                });
            }
            result.changed().await.map_err(|_| {
                Error::InvalidEventStream("session cleanup task ended without a result".into())
            })?;
        }
    }

    async fn finish_close(
        &self,
        jobs: HashMap<String, jobs::JobWorker>,
        closing_jobs: Vec<(String, String)>,
    ) -> std::result::Result<(), CloseFailure> {
        let workers = std::mem::take(&mut *self.inner.workers.lock().unwrap());
        for worker in workers.values() {
            worker.stop(StopSource::SessionClosed);
        }
        for (id, _) in &closing_jobs {
            jobs[id].cancel(StopSource::SessionClosed);
        }
        let mut failure = None;
        for (_, worker) in workers {
            let address = worker.address;
            match worker.join.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    failure.get_or_insert(error);
                }
                Err(error) => {
                    failure.get_or_insert(Error::InvalidEventStream(format!(
                        "agent '{address}' close failed: {error}"
                    )));
                }
            }
        }
        // A cancelled client may still own a blocking publication. Closing stops
        // new decisions and must let the outstanding one commit before the writer leaves.
        let session = self.clone();
        if let Err(error) =
            tokio::task::spawn_blocking(move || drop(session.inner.memory.lock().unwrap())).await
        {
            failure.get_or_insert(Error::InvalidEventStream(format!(
                "memory decision stopped: {error}"
            )));
        }
        for (id, job) in jobs {
            match job.join.await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    failure.get_or_insert(error);
                }
                Err(error) => {
                    failure.get_or_insert(Error::InvalidEventStream(format!(
                        "job '{id}' close failed: {error}"
                    )));
                }
            }
        }
        if let Err(error) = self
            .expire_script_permissions("the session closed while the script was awaiting approval")
        {
            failure.get_or_insert(error);
        }
        let (writer, jobs_needing_review) = {
            let _values = self.inner.value_writes.lock().await;
            let mut state = self.inner.state.lock().unwrap();
            if let Some(message) = state.cleanup_failures.values().next() {
                failure.get_or_insert_with(|| Error::InvalidEventStream(message.clone()));
            }
            if let Err(error) = self.commit(&mut state, Record::SessionClosed) {
                failure = Some(error);
            }
            state.closed = true;
            let writer = self.inner.writer.lock().unwrap().take();
            if let Some(writer) = &writer {
                state.closed_cursor = writer.last_id();
                writer.changed().notify_waiters();
            }
            self.inner.startup.lock().unwrap().clear();
            let mut reviews: Vec<_> = closing_jobs
                .into_iter()
                .filter_map(|(id, agent)| {
                    state
                        .agents
                        .get(&agent)?
                        .snapshot
                        .job_cleanup_reviews
                        .contains(&id)
                        .then_some(id)
                })
                .collect();
            reviews.sort_unstable();
            (writer, reviews)
        };
        self.inner.recent_context.lock().unwrap().take();
        if failure.is_none() {
            let output_failures = self.inner.foreground_output_failures.lock().unwrap();
            if let Some(error) = output_failures.values().next() {
                failure = Some(Error::InvalidEventStream(error.clone()));
            }
        }
        if let Some(writer) = writer {
            if failure.is_none()
                && self.inner.journal_failure.get().is_none()
                && writer.needs_packing()
            {
                let id = self.id().to_owned();
                let max_bytes = self.inner.options.limits.context_replay_bytes();
                let events = self.events_path().to_owned();
                let pack = tokio::task::spawn_blocking(move || {
                    recovery::pack(writer, &events, &id, max_bytes)
                })
                .await;
                match pack {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => recovery::report_pack_failure(
                        &self.inner.options.data_dir,
                        self.id(),
                        error,
                    ),
                    Err(error) => recovery::report_pack_failure(
                        &self.inner.options.data_dir,
                        self.id(),
                        error,
                    ),
                }
            } else {
                drop(writer);
            }
        }
        self.inner.lease.lock().unwrap().take();
        match (
            self.inner.journal_failure.get(),
            failure.map(|error| error.to_string()),
        ) {
            (Some(settlement), Some(other)) if settlement != &other => {
                Err(CloseFailure::Shutdown(format!("{settlement}\n{other}")))
            }
            (Some(settlement), _) => Err(CloseFailure::Shutdown(settlement.clone())),
            (None, Some(error)) => Err(CloseFailure::Shutdown(error)),
            (None, None) if !jobs_needing_review.is_empty() => {
                Err(CloseFailure::JobsNeedingReview(jobs_needing_review))
            }
            (None, None) => Ok(()),
        }
    }

    fn ensure_journal_healthy(&self) -> Result<()> {
        if let Some(error) = self.inner.journal_failure.get() {
            return Err(Error::InvalidEventStream(error.clone()));
        }
        if let Some(writer) = self.inner.writer.lock().unwrap().as_ref() {
            writer.check_write_health()?;
        }
        Ok(())
    }

    fn remember_journal_failure(&self, error: Error) -> Error {
        self.inner.journal_failure.get_or_init(|| error.to_string());
        error
    }

    fn commit(&self, state: &mut State, record: Record) -> Result<u64> {
        let (id, wake) = self.append_record(state, record)?;
        for recipient in wake {
            if state.agent(&recipient)?.wake_on_result {
                self.activate_background_result(state, &recipient, id)?;
            }
        }
        Ok(id)
    }

    // A settlement may only activate a result it just delivered. A host that
    // owns execution slots will recheck the queued receipt through wake_input.
    fn activate_background_result(
        &self,
        state: &mut State,
        address: &str,
        event: u64,
    ) -> Result<()> {
        let options = &self.inner.options;
        if options.background_activation == Activation::Wake
            && !state.closing
            && !state.closed
            && let Some(receipt) = state
                .agent(address)?
                .pending_wake(state, Some(options), Some(event))
                .cloned()
        {
            self.start_ready(state, address, driver::Trigger::Delivery(&receipt))?;
        }
        Ok(())
    }

    // Opening a journal uses the same reducer without scheduling the recipients.
    fn append_record(&self, state: &mut State, record: Record) -> Result<(u64, Vec<String>)> {
        self.ensure_journal_healthy()?;
        let mut guard = self.inner.writer.lock().unwrap();
        let writer = guard
            .as_mut()
            .ok_or_else(|| Error::InvalidArgument("session resources are closed".into()))?;
        let event = writer.append(record.payload()?)?;
        state.turns.observe(&event, Some(&record));
        let wake = state
            .reduce_stored(&event, record)
            .and_then(|wake| {
                if !state.memory_rewinds.is_empty() {
                    state.restore_memory_views(self.events_path())?;
                }
                Ok(wake)
            })
            .map_err(|error| {
                let failure = self.remember_journal_failure(error);
                writer.changed().notify_waiters();
                failure
            })?;
        Ok((event.id, wake))
    }
}

fn ensure_open(state: &State) -> Result<()> {
    if state.closing || state.closed {
        return Err(Error::InvalidArgument(
            "session resources are closing or closed".into(),
        ));
    }
    Ok(())
}

fn load_state(events_path: &Path) -> Result<(State, u64)> {
    recovery::read_state(events_path, State::default()).map(|(state, cursor, _)| (state, cursor))
}

fn reduce_event(
    state: &mut State,
    job_replay: &mut jobs::JobReplay,
    event: &StoredEvent,
) -> Result<()> {
    if let crate::event::EventPayload::SessionCreated { default_model, .. } = &event.payload {
        state.default_model.clone_from(default_model);
    }
    let record = Record::from_event(event)?;
    state.turns.observe(event, record.as_ref());
    if let Some(record) = record {
        state.reduce_stored(event, record)?;
    }
    usage::reduce_execution_fact(state, event)?;
    job_replay.observe(state, event)
}
