//! Session-owned execution, durable input delivery, and resumable observations.

mod boundary;
mod compaction;
mod controls;
mod creation;
mod delegation;
mod driver;
mod history;
mod jobs;
mod media;
mod observe;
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

pub(crate) use jobs::{JobControl, JobRequest};
pub(crate) use observe::ToolIoObserver;
pub(crate) use retention::OutputReservation;
pub(crate) use script_permissions::ScriptOwner;
pub(crate) use selection::resolve_agent_model;
pub(crate) use values::OutputSelector;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use tokio::sync::{Semaphore, broadcast, watch};
use tokio::task::JoinHandle;

use crate::event::store::JournalSummary;
use crate::event::{EventStore, StoredEvent};
use crate::execution::OutputReference;
use crate::permission::PermissionMode;
use crate::{Error, Result};

pub use crate::tool::builtin::run_command::output::{
    OutputChunk, OutputRead, OutputSegment, OutputStream,
};
pub use history::{
    FileRewindChange, FileRewindPreview, MessageRewind, SessionHistory, UserMessagePreview,
};
pub use observe::{Observation, ReplyPreview, ReplyPreviews, SessionObserver};
pub use turns::{HistoryPoint, TurnIndex};
pub use types::{
    Activation, AgentConfig, AgentSnapshot, AgentStatus, AgentView, CacheWarning, ContextUsage,
    CostTotals, DelegationStatus, Input, InputSource, InputStatus, InputTiming, JobResult,
    JobSnapshot, JobStatus, ModelRequestRoute, ModelUsageSample, PendingInput, QuestionRequest,
    Receipt, RuntimeLimits, SessionCostSummary, SessionOptions, TurnSummary, UsageTotals,
    Withdrawal, WorkspaceIoLimits,
};
pub use values::{
    MAX_INPUT_VALUES, MAX_VALUE_NAME_BYTES, NamedValue, NamedValueKind, NamedValueSource,
};

use receipts::{validate_address, validate_key};
use record::{Command, Record, State, fingerprint};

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
    options: SessionOptions,
    permission_mode: RwLock<PermissionMode>,
    script_permission_replies: Mutex<HashMap<String, script_permissions::ScriptWaiter>>,
    events_path: PathBuf,
    writer: Mutex<Option<EventStore>>,
    state: Mutex<State>,
    startup: Mutex<crate::context::runtime::StartupCache>,
    last_durable_skill_catalog: Mutex<Option<String>>,
    value_writes: tokio::sync::Mutex<()>,
    workers: Mutex<HashMap<u64, Worker>>,
    worker_outcomes: Mutex<HashMap<String, (u64, WorkerOutcome)>>,
    job_workers: Mutex<HashMap<String, jobs::JobWorker>>,
    foreground_output_failures: Mutex<BTreeMap<String, String>>,
    journal_failure: OnceLock<String>,
    live: broadcast::Sender<observe::LiveObservation>,
    model_capacity: Arc<Semaphore>,
    tool_adapters: Arc<std::collections::BTreeMap<String, crate::adapter::RegisteredTool>>,
    model_request_budget: Option<Arc<std::sync::atomic::AtomicU64>>,
    lease: Mutex<Option<SessionLease>>,
    close_result: Mutex<Option<watch::Receiver<CloseOutcome>>>,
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

fn session_leases() -> &'static Mutex<HashSet<PathBuf>> {
    static LEASES: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    LEASES.get_or_init(|| Mutex::new(HashSet::new()))
}

struct Worker {
    address: String,
    cancel: watch::Sender<bool>,
    done: watch::Receiver<CleanupOutcome>,
    join: JoinHandle<Result<()>>,
}

/// Open runtime resources for one persistent group of independent agents.
#[derive(Clone)]
pub struct Session {
    pub(crate) inner: Arc<SessionInner>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.inner.id)
            .field("events_path", &self.inner.events_path)
            .finish_non_exhaustive()
    }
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
        let tool_adapters = Arc::new(selection::register_tools(&options)?);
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
        let (mut writer, checkpoint) = recovery::open(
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
        if let Some(default_model) = &state.default_model {
            options.config.default_model.clone_from(default_model);
        }
        if let Some(claim) = &state.creation {
            options.prompts_dir = claim.prompts_dir.clone();
        }
        usage::recover_compaction(&mut writer, &mut state)?;
        state.mark_interrupted();
        state.outputs.collect(
            &output_dir,
            options.limits.output_retention_secs,
            &state.pinned_outputs(),
        )?;
        let (live, _) = broadcast::channel(options.limits.observation_capacity);
        let model_capacity = Arc::new(Semaphore::new(options.limits.max_model_requests));
        let model_request_budget = options
            .limits
            .max_requests_per_open
            .map(|limit| Arc::new(std::sync::atomic::AtomicU64::new(limit)));
        let session = Self {
            inner: Arc::new(SessionInner {
                id,
                permission_mode: RwLock::new(options.permission_mode),
                script_permission_replies: Mutex::new(HashMap::new()),
                options,
                events_path,
                writer: Mutex::new(Some(writer)),
                state: Mutex::new(state),
                startup: Mutex::new(startup),
                last_durable_skill_catalog: Mutex::new(None),
                value_writes: tokio::sync::Mutex::new(()),
                workers: Mutex::new(HashMap::new()),
                worker_outcomes: Mutex::new(HashMap::new()),
                job_workers: Mutex::new(HashMap::new()),
                foreground_output_failures: Mutex::new(BTreeMap::new()),
                journal_failure: OnceLock::new(),
                live,
                model_capacity,
                tool_adapters,
                model_request_budget,
                lease: Mutex::new(Some(lease)),
                close_result: Mutex::new(None),
            }),
        };
        session.recover_jobs()?;
        jobs.settle_unanswered_controls(&session)?;
        session.recover_script_permissions()?;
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
        Ok(session)
    }

    pub(crate) fn read_agent_events(&self, address: &str) -> Result<Vec<StoredEvent>> {
        self.inner
            .startup
            .lock()
            .unwrap()
            .read(self.events_path(), address)
    }

    pub(crate) fn persist_skill_catalog(
        &self,
        registry: &crate::skill::registry::SkillRegistry,
    ) -> Result<String> {
        crate::skill::session::persist_catalog(
            &self.inner.options.data_dir,
            registry,
            Some(&self.inner.last_durable_skill_catalog),
        )
    }

    pub(crate) fn workspace_execution_host(&self) -> WorkspaceExecutionHost {
        self.inner.options.workspace_host.clone()
    }

    /// Return the permission mode used for the next tool action.
    pub fn permission_mode(&self) -> PermissionMode {
        *self.inner.permission_mode.read().unwrap()
    }

    /// Apply a mode to future tool actions in the open Session.
    pub fn set_permission_mode(&self, mode: PermissionMode) {
        *self.inner.permission_mode.write().unwrap() = mode;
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
        validate_key(command_id)?;
        validate_address(address)?;
        let digest = fingerprint(&("create_agent", address, &config))?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            return Ok(receipt);
        }
        let config = self.prepare_agent(&state, address, config)?;
        self.commit(
            &mut state,
            Record::AgentCreated {
                task: None,
                command_id: command_id.into(),
                fingerprint: digest,
                address: address.into(),
                config,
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
        self.validate_config(&config)?;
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
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            return Ok(receipt);
        }
        state.agent_mut(address)?;
        let config = self.resolve_defaults(address, config)?;
        self.validate_config(&config)?;
        self.validate_queued_image_route(state.agent(address)?, &config)?;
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
        input: Input,
        config: Option<AgentConfig>,
        values: &[OutputReference],
        original_message: Option<u64>,
        delegation_turn: Option<u64>,
    ) -> Result<Receipt> {
        if input.source.is_outcome()
            || matches!(input.source, InputSource::Delegation { .. }) != delegation_turn.is_some()
        {
            return Err(Error::InvalidArgument(
                "this message source is reserved for runtime delivery".into(),
            ));
        }
        let digest = match original_message {
            Some(event_id) => receipts::edited_input_fingerprint(&input, values, event_id)?,
            None => receipts::input_fingerprint_with_values(&input, values)?,
        };
        let digest = if delegation_turn.is_some() {
            fingerprint(&("delegate", &digest, &config))?
        } else {
            digest
        };
        self.validate_input_size(&input.text, values)?;
        let target = input.target.clone();
        let wake = input.activation == Activation::Wake;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(&input.command_id, &digest)? {
            if wake {
                self.activate_delivery(&mut state, &target, &receipt, false)?;
            }
            return Ok(receipt);
        }
        if let Some(turn) = delegation_turn {
            self.validate_delegation(&state, &input, turn, config.is_some())?;
            if let Some(config) = config {
                self.validate_input_values(&state, &input, values)?;
                let config = self.prepare_agent(&state, &target, config)?;
                let command_id = input.command_id.clone();
                self.commit(
                    &mut state,
                    Record::AgentCreated {
                        command_id: command_id.clone(),
                        fingerprint: digest,
                        address: target.clone(),
                        config,
                        task: Some(Box::new(record::InputWithValues {
                            input,
                            values: values.to_vec(),
                        })),
                    },
                )?;
                let receipt = state.commands[&command_id].1.clone();
                self.activate_delivery(&mut state, &target, &receipt, true)?;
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
            .map(|config| {
                let config = self.resolve_defaults(&target, config)?;
                self.validate_config(&config)?;
                self.validate_queued_image_route(state.agent(&target)?, &config)?;
                Ok::<_, Error>(config)
            })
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
        self.validate_input_images(
            &state,
            &input,
            config
                .as_ref()
                .unwrap_or(&state.agent(&target)?.snapshot.config),
        )?;
        self.validate_steering_skill(state.agent(&target)?, &input)?;
        let key = input.command_id.clone();
        let record = if let Some(target_event_id) = original_message {
            let store = EventStore::open(self.events_path())?;
            let (after, controls) = store.rewind_facts(&target, target_event_id)?;
            let visible = crate::context::revert::RewindVisibility::new(&controls);
            let target_turn =
                controls::rewind_target(&store, &target, target_event_id, None, &visible)?;
            let (removed_input_ids, abandoned_turn) =
                self.validate_message_rewind(&state, &target, after, target_event_id, &visible)?;
            Record::MessageRewind {
                command: record::Command {
                    command_id: key.clone(),
                    fingerprint: digest,
                },
                address: target.clone(),
                target_event_id,
                target_turn,
                restore_files: false,
                removed_input_ids: removed_input_ids.into_iter().collect(),
                abandoned_turn,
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
        if wake {
            self.activate_delivery(&mut state, &target, &receipt, true)?;
        }
        Ok(receipt)
    }

    fn activate_delivery(
        &self,
        state: &mut State,
        address: &str,
        receipt: &Receipt,
        new_input: bool,
    ) -> Result<()> {
        if state.input_status(address, &receipt.command_id)? != InputStatus::Queued {
            return Ok(());
        }
        let agent = state.agent(address)?;
        if (agent.snapshot.status == AgentStatus::Stopped
            || new_input && agent.snapshot.status == AgentStatus::Interrupted)
            && agent.active_epoch.is_none()
            && !agent.snapshot.resume_blocked
            && agent.snapshot.job_needing_review().is_none()
            && agent.stopped_at.is_none_or(|stop| receipt.event_id > stop)
            && agent.inbox.iter().any(|entry| {
                entry.receipt.event_id == receipt.event_id
                    && matches!(entry.input.source, InputSource::User | InputSource::Host(_))
            })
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
        self.schedule_locked(state, address)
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
            if state
                .agent(address)?
                .permission_reply
                .as_ref()
                .is_some_and(|(pending, _)| pending == request_id)
            {
                self.schedule_locked(&mut state, address)?;
            }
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

    /// Deliver a reply only to the matching still-pending question.
    pub fn reply_question(
        &self,
        command_id: &str,
        address: &str,
        request_id: &str,
        text: impl Into<String>,
    ) -> Result<Receipt> {
        let text = text.into();
        if text.len() > self.inner.options.limits.max_input_bytes {
            return Err(Error::InvalidArgument(
                "question reply exceeds the configured input byte limit".into(),
            ));
        }
        let digest = receipts::question_fingerprint(command_id, address, request_id, &text)?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            self.activate_delivery(&mut state, address, &receipt, false)?;
            return Ok(receipt);
        }
        let agent = state.agent(address)?;
        if !matches!(
            agent.snapshot.status,
            AgentStatus::Running | AgentStatus::Waiting
        ) || agent
            .snapshot
            .question
            .as_ref()
            .is_none_or(|question| question.id != request_id)
        {
            return Err(Error::QuestionRequestNotPending(request_id.into()));
        }
        if agent.submitted_inputs() >= self.inner.options.limits.max_pending_inputs {
            return Err(Error::InvalidArgument(format!(
                "agent '{address}' inbox limit reached"
            )));
        }
        let mut input = Input::new(command_id, address, text);
        input.correlation = Some(request_id.into());
        input.timing = InputTiming::NextTurn;
        self.commit(
            &mut state,
            Record::QuestionReplied {
                fingerprint: digest,
                request_id: request_id.into(),
                input,
            },
        )?;
        self.schedule_locked(&mut state, address)?;
        Ok(state.commands[command_id].1.clone())
    }

    pub(crate) fn request_question(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        tool_call_id: &str,
        text: &str,
    ) -> Result<QuestionRequest> {
        let mut state = self.inner.state.lock().unwrap();
        let agent = self.executing_agent(&state, address, execution)?;
        if text.is_empty() || text.len() > self.inner.options.limits.max_input_bytes {
            return Err(Error::InvalidArgument(
                "question must be nonempty and within the input byte limit".into(),
            ));
        }
        if agent.snapshot.question.is_some() {
            return Err(Error::InvalidArgument(format!(
                "agent '{address}' already has a pending question"
            )));
        }
        let request = QuestionRequest {
            id: format!("question:{address}:{turn}:{tool_call_id}"),
            agent: address.into(),
            turn,
            tool_call_id: tool_call_id.into(),
            text: text.into(),
        };
        self.commit(
            &mut state,
            Record::QuestionRequested {
                address: address.into(),
                request: request.clone(),
            },
        )?;
        Ok(request)
    }

    pub(crate) fn question_requested_in_turn(&self, address: &str, turn: u64) -> Result<bool> {
        let state = self.inner.state.lock().unwrap();
        Ok(state.agent(address)?.last_question_turn == Some(turn))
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
            let _ = worker.cancel.send(true);
        }
        for (id, _) in &closing_jobs {
            jobs[id].cancel();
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
        self.ensure_journal_healthy()?;
        let mut guard = self.inner.writer.lock().unwrap();
        let writer = guard
            .as_mut()
            .ok_or_else(|| Error::InvalidArgument("session resources are closed".into()))?;
        let event = writer.append(record.payload()?)?;
        state.turns.observe(&event, Some(&record));
        let wake = state.reduce_stored(&event, record).map_err(|error| {
            let failure = self.remember_journal_failure(error);
            writer.changed().notify_waiters();
            failure
        })?;
        drop(guard);
        if !state.closing && !state.closed {
            for recipient in wake {
                self.schedule_locked(state, &recipient)?;
            }
        }
        Ok(event.id)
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
    replay_state(events_path, State::default())
}

fn replay_state(events_path: &Path, state: State) -> Result<(State, u64)> {
    recovery::read_state(events_path, state)
}

fn reduce_event(
    state: &mut State,
    job_replay: &mut jobs::JobReplay,
    event: StoredEvent,
) -> Result<()> {
    if let crate::event::EventPayload::SessionCreated { default_model, .. } = &event.payload {
        state.default_model.clone_from(default_model);
    }
    let record = Record::from_event(&event)?;
    state.turns.observe(&event, record.as_ref());
    if let Some(record) = record {
        state.reduce_stored(&event, record)?;
    }
    state.observe_script_dispatch(&event.payload);
    job_replay.observe(state, &event)?;
    usage::reduce_model_fact(state, &event.payload)
}
