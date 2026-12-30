use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;

pub(super) use crate::util::json::fingerprint;
use serde::{Deserialize, Serialize};

use crate::event::{EventPayload, StoredEvent};
use crate::execution::{ModelImage, OutputReference};
use crate::{Error, Result};

use super::TurnIndex;
use super::jobs::{JOB_DELIVERY_PREFIX, JobCompletion, JobIndex};
use super::media::RetainedModelImage;
use super::observe::ReplyPreview;
use super::retention::{CaptureOrigin, OutputStore, output_id};
use super::types::{
    AgentConfig, AgentSnapshot, AgentStatus, AgentView, Input, InputSource, InputStatus,
    PendingInput, QuestionRequest, Receipt, SessionOptions, UsageTotals,
};
use super::usage::{AgentUsage, SummaryRequest};
use super::values::{NamedBinding, ValueState};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Command {
    pub(super) command_id: String,
    pub(super) fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct CreationClaim {
    pub(super) command: Command,
    pub(super) created_at: String,
    pub(super) default_model: Option<crate::config::ModelRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) prompts_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct InterruptedExecution {
    pub(super) execution_id: u64,
    pub(super) turn: Option<u64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) text: String,
    #[serde(default)]
    pub(super) truncated: bool,
    pub(super) usage: UsageTotals,
}

/// A delivered input and the output references selected for its recipient.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputWithValues {
    /// The message, including its origin and delivery identity.
    pub input: Input,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    /// Captured outputs shared with this input, in selection order.
    pub values: Vec<OutputReference>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum StopMode {
    Cancel,
    Interrupt,
    SwitchHistory,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(super) enum Record {
    SessionClaimed {
        claim: CreationClaim,
    },
    AgentCreated {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        external_harness: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        task: Option<Box<InputWithValues>>,
        command_id: String,
        fingerprint: String,
        address: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        config: AgentConfig,
    },
    AgentRenamed {
        command: Command,
        address: String,
        title: String,
    },
    AgentConfigured {
        command_id: String,
        fingerprint: String,
        address: String,
        config: AgentConfig,
    },
    ContextLimitChanged {
        command: Command,
        address: String,
        session: bool,
        tokens: Option<std::num::NonZeroU32>,
    },
    InputDelivered {
        fingerprint: String,
        input: Input,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config: Option<AgentConfig>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        values: Vec<OutputReference>,
    },
    OutputReserved {
        agent: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<CaptureOrigin>,
    },
    NamedValueSaved {
        agent: String,
        binding: NamedBinding,
    },
    ModelImageSaved {
        agent: String,
        turn: Option<u64>,
        digest: String,
        image: ModelImage,
    },
    InputImageRestaged {
        id: String,
        at: std::time::SystemTime,
    },
    OutputsPinned {
        agent: String,
        turn: u64,
        ids: Vec<String>,
    },
    InputWithdrawal {
        command: Command,
        address: String,
        input_command_id: String,
        status: InputStatus,
    },
    InputReplacement {
        command: Command,
        address: String,
        input_command_id: String,
        text: String,
        #[serde(
            default,
            deserialize_with = "Input::deserialize_channel",
            skip_serializing_if = "Option::is_none"
        )]
        channel: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<crate::execution::InputImage>,
    },
    MessageRewind {
        command: Command,
        address: String,
        target_event_id: u64,
        target_turn: u64,
        restore_files: bool,
        #[serde(default)]
        removed_receipt_ids: Vec<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed_result_request_ids: Vec<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        abandoned_turn: Option<u64>,
        #[serde(default)]
        warnings: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replacement: Option<Box<InputWithValues>>,
    },
    HistoryJump {
        command: Command,
        address: String,
        target_event_id: u64,
        target_turn: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        restore_files: bool,
    },
    ExecutionStarted {
        address: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        external_harness: bool,
    },
    ExecutionDeferred {
        address: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    CompactionRequested {
        command: Command,
        address: String,
        turn: u64,
    },
    CompactionSettled {
        address: String,
        execution: u64,
        status: AgentStatus,
        cancelled: bool,
        error: Option<String>,
    },
    CompactionReverted {
        command: Command,
        address: String,
        segment: u64,
    },
    StepConfigured {
        address: String,
        config: AgentConfig,
    },
    McpToolsSelected {
        address: String,
        turn: u64,
        definitions: BTreeMap<String, String>,
    },
    InputsAccepted {
        address: String,
        receipt_ids: Vec<u64>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        message_indices: Vec<usize>,
        // A single stop can deliver several results to the same Agent.
        // In admission order, identify each result by its original request.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        result_request_ids: Vec<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<u64>,
    },
    TurnSettled {
        address: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        delegated_preview: Option<Box<super::delegation::DelegatedPreview>>,
        status: AgentStatus,
        output: Option<String>,
        error: Option<String>,
        #[serde(default)]
        resume_blocked: bool,
        turn: Option<u64>,
        usage: UsageTotals,
    },
    AgentStopped {
        address: String,
        stop_source: crate::StopSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<Command>,
        cleanup_pending: bool,
        mode: StopMode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interruption: Option<InterruptedExecution>,
    },
    AgentResumed {
        address: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<Command>,
        restore: bool,
    },
    PermissionWaiting {
        address: String,
        request: crate::query::PermissionRequest,
    },
    PermissionReplied {
        command_id: String,
        fingerprint: String,
        address: String,
        request_id: String,
        allow: bool,
    },
    ScriptPermissionWaiting {
        address: String,
        request: crate::query::PermissionRequest,
    },
    ScriptPermissionReplied {
        address: String,
        command_id: String,
        fingerprint: String,
        request_id: String,
        allow: bool,
    },
    ScriptPermissionEnded {
        address: String,
        turn: u64,
        request_id: String,
        reason: String,
    },
    CleanupFailed {
        address: String,
        message: String,
    },
    JobOutputPublished {
        agent: String,
        job_id: String,
        output_id: String,
    },
    JobCleanupReviewed {
        command: Command,
        address: String,
        job_id: String,
    },
    JobFinished {
        job_id: String,
        agent: String,
        turn: u64,
        result: super::JobResult,
        status: super::JobStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        elapsed_ms: Option<u64>,
        delivery: Box<Input>,
    },
    QuestionRequested {
        address: String,
        request: QuestionRequest,
        guidance: String,
    },
    DelegationWaiting {
        address: String,
        turn: u64,
        request: String,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        deferred: BTreeSet<u64>,
    },
    QuestionWaiting {
        address: String,
        turn: u64,
        #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
        deferred: BTreeSet<u64>,
    },
    QuestionReplied {
        turn: u64,
        fingerprint: String,
        request_id: String,
        input: Input,
    },
    MemoryPublishing {
        #[serde(flatten)]
        publication: Box<super::memory::Publication>,
    },
    MemoryUpdated {
        address: String,
        turn: u64,
        tool_call_id: Option<String>,
        updates: Vec<crate::memory::MemoryUpdate>,
        command: Option<Command>,
    },
    MemoryModePublishing {
        command_id: String,
    },
    MemoryMode {
        address: String,
        mode: crate::memory::MemoryMode,
        workspace: PathBuf,
        session_default: bool,
        command: Command,
    },
    SessionClosed,
}

impl Record {
    pub(super) fn payload(&self) -> Result<EventPayload> {
        Ok(EventPayload::Unknown(serde_json::json!({
            "kind": "runtime.operation",
            "ts": timestamp()?,
            "record": self,
        })))
    }

    pub(super) fn from_event(event: &StoredEvent) -> Result<Option<Self>> {
        let EventPayload::Unknown(value) = &event.payload else {
            return Ok(None);
        };
        if value["kind"] != "runtime.operation" {
            return Ok(None);
        }
        Ok(Some(serde_json::from_value(value["record"].clone())?))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct QueuedDelivery {
    pub(super) queued_at: u64,
    #[serde(default)]
    pub(super) received_ms: Option<i64>,
    pub(super) receipt: Receipt,
    pub(super) input: Input,
    pub(super) values: Vec<OutputReference>,
    pub(super) accepted_turn: Option<u64>,
    /// Survives re-admission of an interrupted Turn without rewriting its messages.
    pub(super) dispatched_at: Option<u64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct ManualCompaction {
    pub(super) execution: u64,
    pub(super) previous_status: AgentStatus,
    pub(super) finished: bool,
}

/// A committed wait survives scheduling until its input is admitted. A pending
/// question alone does not imply a wait, e.g. while awaiting tool approval.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) enum InputWait {
    Question,
    Delegation(String),
}

/// Only queued Skill selections absent from the frozen catalog need a marker.
/// Queue identities survive draft edits and keep wake checks free of disk I/O.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct PendingWait {
    pub(super) reason: InputWait,
    pub(super) deferred: BTreeSet<u64>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct AgentState {
    pub(super) external_harness: bool,
    pub(super) waiting_for: Option<PendingWait>,
    // Keep the request position until the answer is admitted. A steering
    // message can split questions asked in the same Turn.
    question_events: HashMap<String, u64>,
    // A retry can re-admit the same work under another Turn ID. Only a
    // delivered answer separates its questions from the next task's.
    last_answer_event: u64,
    // Replaying a wait restores its correlation, not a Host activation grant.
    #[serde(skip)]
    pub(super) wake_on_result: bool,
    pub(super) memory_versions: super::memory::Versions,
    pub(super) memory_origin: Option<u64>,
    #[serde(skip)]
    pub(super) pending_memory: Option<(u64, Box<serde_json::Result<super::usage::MemoryPrelude>>)>,
    pub(super) snapshot: AgentSnapshot,
    pub(super) inbox: VecDeque<QueuedDelivery>,
    pub(super) accepted: Vec<QueuedDelivery>,
    #[serde(skip)]
    pub(super) reply_preview: Option<ReplyPreview>,
    #[serde(skip)]
    pub(super) tool_io: HashMap<String, crate::query::ToolIoPhase>,
    pub(super) permission_reply: Option<(String, bool)>,
    // Only the live Session can still have running Jobs on approval resume.
    #[serde(skip)]
    pub(super) paused_job_waits: crate::query::PausedJobWaits,
    // Only the selected names and digests survive a reopen. Live handles
    // stay pinned across worker pauses within this open.
    pub(super) turn_mcp: BTreeMap<String, String>,
    #[serde(skip)]
    pub(super) turn_tools: Option<crate::adapter::ToolSnapshot>,
    pub(super) batch: Option<super::recovery::Batch>,
    // A submitted batch can outlive its worker. Keep the execution ID for
    // cancellation without advertising a live execution to the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deferred_execution: Option<u64>,
    #[serde(skip)]
    pub(super) active_epoch: Option<u64>,
    pub(super) stopped_at: Option<u64>,
    pub(super) continue_queued: bool,
    pub(super) model_usage: AgentUsage,
    pub(super) manual_compaction: Option<ManualCompaction>,
    pub(super) summary_request: Option<SummaryRequest>,
}

impl AgentState {
    fn retain_questions_before(&mut self, cutoff: u64) {
        self.question_events.retain(|_, event| *event < cutoff);
        self.snapshot
            .questions
            .retain(|q| self.question_events.contains_key(&q.id));
    }

    fn clear_pending_actions(&mut self) {
        self.snapshot.permission = None;
        self.permission_reply = None;
        self.paused_job_waits = Default::default();
        self.batch = None;
        self.deferred_execution = None;
    }

    pub(super) fn continuing_turn(&self) -> bool {
        !self.accepted.is_empty()
    }

    pub(super) fn has_resumable_batch(&self) -> bool {
        self.continuing_turn()
            && self.stopped_at.is_none()
            && matches!(self.batch, Some(super::recovery::Batch::Submitted(turn)) if self.snapshot.turn == Some(turn))
    }

    fn suspend_execution(&mut self) {
        // A second crash can land between AgentResumed and ExecutionStarted.
        // The submitted batch still belongs to the last execution until then.
        self.deferred_execution = self
            .snapshot
            .execution_id
            .take()
            .or(self.deferred_execution)
            .filter(|_| self.has_resumable_batch());
    }

    fn defer_execution(&mut self, error: Option<String>) {
        self.suspend_execution();
        self.snapshot.status = if error.is_some() {
            AgentStatus::Interrupted
        } else {
            AgentStatus::Idle
        };
        self.snapshot.last_error = error;
    }

    /// Work that can continue on explicit advance even with an empty inbox.
    pub(super) fn has_resumable_work(&self, turns: &TurnIndex) -> bool {
        if self.permission_reply.is_some() || self.has_resumable_batch() {
            return true;
        }
        // Admission consumes the wait. Keep the task and its reply together
        // until settlement so a restart cannot repeat the delegation.
        let Some(turn) = self.snapshot.turn else {
            return false;
        };
        self.stopped_at.is_none()
            && turns.end_event_id(&self.snapshot.address, turn).is_none()
            && self.accepted.iter().rev().any(|entry| {
                entry.accepted_turn == Some(turn)
                    && matches!(
                        entry.input.source,
                        InputSource::QuestionReply { .. } | InputSource::Result { .. }
                    )
            })
    }

    pub(super) fn can_admit(&self, input: &Input) -> bool {
        self.snapshot.job_needing_review().is_none()
            || input.command_id.starts_with(JOB_DELIVERY_PREFIX) && input.source.is_job_delivery()
    }

    pub(super) fn submitted_inputs(&self) -> usize {
        self.inbox
            .iter()
            .filter(|entry| !entry.input.source.is_outcome())
            .count()
    }

    pub(super) fn pending_usage(&self) -> UsageTotals {
        if self.accepted.is_empty() {
            UsageTotals::default()
        } else {
            self.model_usage.turn_totals(self.snapshot.turn)
        }
    }

    fn set_config(&mut self, config: AgentConfig, mode: crate::memory::MemoryMode) {
        if self.snapshot.active_config.is_none() && self.snapshot.config != config {
            self.snapshot.usage.latest_request = None;
            self.snapshot.usage.latest_context = None;
        }
        if self.snapshot.memory.mode != mode {
            std::sync::Arc::make_mut(&mut self.snapshot.memory).mode = mode;
        }
        self.snapshot.config = config;
    }

    pub(super) fn set_active_config(&mut self, config: Option<AgentConfig>) {
        if config.is_none() {
            self.turn_mcp.clear();
            self.turn_tools = None;
        }
        let requested = &self.snapshot.config;
        if self.snapshot.active_config.as_ref().unwrap_or(requested)
            != config.as_ref().unwrap_or(requested)
        {
            self.snapshot.usage.latest_request = None;
            self.snapshot.usage.latest_context = None;
        }
        self.snapshot.active_config = config;
    }

    pub(super) fn update_inbox(&mut self) {
        self.snapshot.pending_inputs = self.inbox.len();
        self.snapshot.queued_task = self
            .inbox
            .iter()
            .rev()
            .filter(|entry| !entry.input.source.is_outcome())
            .find_map(|entry| task_preview(&entry.input.text));
    }

    pub(super) fn queued_message_position(&self, command_id: &str) -> Option<usize> {
        self.inbox
            .iter()
            .position(|entry| entry.input.command_id == command_id)
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct State {
    /// The current Host supplies policy on each open. It is never replayed.
    #[serde(skip)]
    pub(super) permission_mode: crate::permission::PermissionMode,
    pub(super) memory_modes: super::memory::Modes,
    pub(super) memory_publication: Option<Box<super::memory::Publication>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) unconfirmed_memory_modes: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) memory_rewinds: BTreeSet<String>,
    #[serde(skip)]
    pub(super) memory_command: Option<String>,
    pub(super) agents: BTreeMap<String, AgentState>,
    pub(super) turns: TurnIndex,
    pub(super) commands: HashMap<String, (String, Receipt)>,
    pub(super) message_rewind_warnings: HashMap<String, Vec<String>>,
    pub(super) deliveries: HashMap<String, InputStatus>,
    pub(super) input_turns: HashMap<String, u64>,
    pub(super) withdrawals: HashMap<String, InputStatus>,
    pub(super) creation: Option<CreationClaim>,
    pub(super) default_model: Option<crate::config::ModelRef>,
    pub(super) context_limit: Option<std::num::NonZeroU32>,
    pub(super) agent_context_limits: BTreeMap<String, std::num::NonZeroU32>,
    pub(super) closing: bool,
    pub(super) closed: bool,
    pub(super) closed_cursor: u64,
    pub(super) cleanup_failures: BTreeMap<String, String>,
    pub(super) outputs: OutputStore,
    pub(super) values: ValueState,
    pub(super) model_images: HashMap<String, RetainedModelImage>,
    pub(super) model_image_ids: HashMap<String, String>,
    pub(super) jobs: JobIndex,
    #[serde(default)]
    pub(super) script_permissions: BTreeMap<String, crate::query::PermissionRequest>,
    #[serde(default)]
    pub(super) recoverable_scripts: BTreeSet<(u64, String, String)>,
    #[serde(with = "crate::event::checkpoint_map")]
    pub(super) pending_calls: BTreeMap<(u64, String), super::recovery::PendingCall>,
}

impl State {
    pub(super) fn context_limit_for(&self, address: &str) -> Option<u32> {
        self.agent_context_limits
            .get(address)
            .copied()
            .or(self.context_limit)
            .map(std::num::NonZeroU32::get)
    }

    fn accept_delivery(&mut self, command_id: String, turn: u64) {
        self.deliveries
            .insert(command_id.clone(), InputStatus::Accepted);
        // A retry can admit the same messages again after an interrupted Turn.
        self.input_turns.entry(command_id).or_insert(turn);
    }

    pub(super) fn acknowledge_job_result(
        &mut self,
        agent: &str,
        job_id: &str,
        turn: u64,
    ) -> Result<()> {
        let command_id = format!("{JOB_DELIVERY_PREFIX}{job_id}");
        let agent = self.agent_mut(agent)?;
        if let Some(position) = agent
            .inbox
            .iter()
            .position(|entry| entry.input.command_id == command_id)
        {
            agent.inbox.remove(position);
            agent.update_inbox();
            // The control result consumes the notification in the caller's Turn.
            self.accept_delivery(command_id, turn);
        }
        Ok(())
    }

    pub(super) fn reduce_stored(
        &mut self,
        event: &StoredEvent,
        record: Record,
    ) -> Result<Vec<String>> {
        let ts = match &event.payload {
            EventPayload::Unknown(data) => data["ts"].as_str(),
            _ => None,
        };
        if let Record::MessageRewind { address, .. }
        | Record::HistoryJump { address, .. }
        | Record::CompactionReverted { address, .. } = &record
        {
            self.memory_rewinds.insert(address.clone());
        }
        self.reduce_at(event.id, record, ts)
    }

    #[cfg(test)]
    pub(super) fn reduce(&mut self, event_id: u64, record: Record) -> Result<()> {
        self.reduce_at(event_id, record, None).map(|_| ())
    }

    fn reduce_at(
        &mut self,
        event_id: u64,
        record: Record,
        ts: Option<&str>,
    ) -> Result<Vec<String>> {
        if let Record::TurnSettled {
            status: AgentStatus::Idle,
            turn,
            output,
            ..
        } = &record
            && turn.is_some() != output.is_some()
        {
            return Err(Error::InvalidEventStream(
                "a completed Turn requires both its ID and its answer".into(),
            ));
        }
        let wake = self.settle_delegations(event_id, ts, &record)?;
        match record {
            Record::MemoryModePublishing { command_id } => {
                self.unconfirmed_memory_modes.insert(command_id);
            }
            Record::MemoryMode {
                address,
                workspace,
                session_default,
                mode,
                command,
            } => {
                self.unconfirmed_memory_modes.remove(&command.command_id);
                self.set_memory_mode(workspace, session_default, mode);
                self.remember_command(command, event_id, address);
            }
            Record::MemoryPublishing { publication } => {
                self.memory_publication = Some(publication);
            }
            Record::MemoryUpdated {
                address,
                turn,
                tool_call_id,
                updates,
                command,
            } => {
                if let Some(id) = tool_call_id {
                    self.inline_receipt(event_id, "update_memory", &address, turn, &id);
                }
                let publication = self.memory_publication.take();
                for update in updates {
                    // Only main can submit a subsequent Agent write. Keep peer
                    // changes out of its activity and human undo controls.
                    if let Some(intent) = &publication
                        && let Some(main) = self.agents.get_mut("main")
                    {
                        main.memory_versions.published(event_id, intent, &update);
                    }
                    let agent = self.agent_mut(&address)?;
                    std::sync::Arc::make_mut(&mut agent.snapshot.memory).update(update);
                }
                if let Some(command) = command {
                    self.remember_command(command, event_id, address);
                }
            }
            Record::SessionClaimed { claim } => self.creation = Some(claim),
            Record::ContextLimitChanged {
                command,
                address,
                session,
                tokens,
            } => {
                self.remember_command(command, event_id, address.clone());
                match (session, tokens) {
                    (false, Some(tokens)) => {
                        self.agent_context_limits.insert(address, tokens);
                    }
                    (false, None) => {
                        self.agent_context_limits.remove(&address);
                    }
                    (true, tokens) => self.context_limit = tokens,
                }
            }
            Record::AgentCreated {
                external_harness,
                task,
                command_id,
                fingerprint,
                address,
                title,
                config,
            } => {
                let mode = self.memory_modes.for_agent(&config);
                self.agents.insert(
                    address.clone(),
                    AgentState {
                        external_harness,
                        waiting_for: None,
                        question_events: HashMap::new(),
                        last_answer_event: 0,
                        wake_on_result: false,
                        memory_versions: Default::default(),
                        memory_origin: None,
                        pending_memory: None,
                        snapshot: AgentSnapshot {
                            address: address.clone(),
                            title,
                            creation_event_id: event_id,
                            config,
                            active_config: None,
                            status: AgentStatus::Idle,
                            pending_inputs: 0,
                            assignment: None,
                            assignment_task: None,
                            pending_delegations: BTreeMap::new(),
                            waiting_for_delegation: None,
                            running_jobs: 0,
                            admitted_task: None,
                            queued_task: None,
                            turn: None,
                            turn_started_at_ms: None,
                            turn_elapsed_ms: None,
                            cache_warning: None,
                            last_model_route: None,
                            execution_id: None,
                            last_output: None,
                            last_error: None,
                            resume_blocked: false,
                            job_cleanup_reviews: Vec::new(),
                            memory: std::sync::Arc::new(crate::memory::MemorySnapshot {
                                mode,
                                ..Default::default()
                            }),
                            permission: None,
                            questions: Vec::new(),
                            usage: UsageTotals::default(),
                        },
                        inbox: VecDeque::new(),
                        accepted: Vec::new(),
                        reply_preview: None,
                        tool_io: HashMap::new(),
                        permission_reply: None,
                        paused_job_waits: Default::default(),
                        turn_mcp: BTreeMap::new(),
                        turn_tools: None,
                        batch: None,
                        deferred_execution: None,
                        active_epoch: None,
                        stopped_at: None,
                        continue_queued: false,
                        model_usage: AgentUsage::default(),
                        manual_compaction: None,
                        summary_request: None,
                    },
                );
                if let Some(task) = task {
                    self.deliver(event_id, ts, fingerprint, task.input, task.values)?;
                } else {
                    self.remember(command_id, fingerprint, event_id, address);
                }
            }
            Record::AgentRenamed {
                command,
                address,
                title,
            } => {
                self.agent_mut(&address)?.snapshot.title = Some(title);
                self.remember_command(command, event_id, address);
            }
            Record::AgentConfigured {
                command_id,
                fingerprint,
                address,
                config,
            } => {
                self.remember(command_id, fingerprint, event_id, address.clone());
                let mode = self.memory_modes.for_agent(&config);
                self.agent_mut(&address)?.set_config(config, mode);
            }
            Record::InputDelivered {
                fingerprint,
                input,
                config,
                values,
            } => {
                if let Some(config) = config {
                    let mode = self.memory_modes.for_agent(&config);
                    self.agent_mut(&input.target)?.set_config(config, mode);
                }
                self.deliver(event_id, ts, fingerprint, input, values)?;
            }
            Record::OutputReserved { agent, origin } => {
                let id = output_id(event_id);
                let turn = origin.as_ref().map(|origin| origin.turn);
                self.outputs.claim_capture(&agent, &id, origin);
                if let Some(turn) = turn {
                    self.pin_current_turn(agent, turn, vec![id])?;
                }
            }
            Record::NamedValueSaved { agent, binding } => {
                self.values.save(agent, binding);
            }
            Record::ModelImageSaved {
                agent,
                turn,
                digest,
                image,
            } => {
                let id = image.output.id.clone();
                self.model_image_ids.insert(digest.clone(), id.clone());
                self.model_images.insert(
                    id,
                    RetainedModelImage {
                        agent,
                        turn,
                        digest,
                        image,
                        referenced: false,
                        staged: turn.is_none(),
                    },
                );
            }
            Record::InputImageRestaged { id, at } => {
                if let Some(image) = self.model_images.get_mut(&id) {
                    image.staged = true;
                    self.outputs.refresh_retention(&id, at);
                }
            }
            Record::OutputsPinned { agent, turn, ids } => {
                self.pin_current_turn(agent, turn, ids)?;
            }
            Record::InputWithdrawal {
                command,
                address,
                input_command_id,
                status,
            } => {
                self.withdrawals.insert(command.command_id.clone(), status);
                self.remember_command(command, event_id, address.clone());
                if status == InputStatus::Withdrawn {
                    self.deliveries.insert(input_command_id.clone(), status);
                    let agent = self.agent_mut(&address)?;
                    agent
                        .inbox
                        .retain(|entry| entry.input.command_id != input_command_id);
                    agent.update_inbox();
                }
            }
            Record::InputReplacement {
                command,
                address,
                input_command_id,
                text,
                channel,
                images,
            } => {
                let position = self
                    .agent(&address)?
                    .queued_message_position(&input_command_id)
                    .ok_or_else(|| {
                        Error::InvalidEventStream(format!(
                            "agent {address}: replaced input {input_command_id} was not queued"
                        ))
                    })?;
                let command_id = command.command_id.clone();
                self.remember_command(command, event_id, address.clone());
                self.deliveries
                    .insert(input_command_id, InputStatus::Withdrawn);
                self.deliveries
                    .insert(command_id.clone(), InputStatus::Queued);
                let receipt = self.commands[&command_id].1.clone();
                let agent = self.agent_mut(&address)?;
                let entry = &mut agent.inbox[position];
                entry.receipt = receipt;
                entry.input.command_id = command_id;
                entry.input.text = text;
                entry.input.channel = channel;
                entry.input.images = images;
                agent.update_inbox();
            }
            Record::MessageRewind {
                command,
                address,
                target_event_id,
                removed_receipt_ids,
                removed_result_request_ids,
                abandoned_turn,
                warnings,
                replacement,
                ..
            } => {
                // Admission cannot run during approval. Removing even the last
                // input discards that approval, but a surviving earlier batch
                // (e.g. a completed delegation before steering) can still resume.
                let approval = self
                    .agent(&address)?
                    .snapshot
                    .permission
                    .as_ref()
                    .filter(|_| !removed_receipt_ids.is_empty())
                    .map(|request| request.turn);
                if let Some(turn) = abandoned_turn.or(approval) {
                    self.finish_tool_calls(&address, turn);
                    self.agent_mut(&address)?.clear_pending_actions();
                }
                let removed = {
                    let agent = self
                        .agents
                        .get_mut(&address)
                        .expect("validated rewind target");
                    agent.snapshot.last_output = None;
                    agent.snapshot.usage.latest_context = None;
                    if abandoned_turn.is_some() {
                        agent.snapshot.status = AgentStatus::Idle;
                        agent.snapshot.execution_id = None;
                        agent.snapshot.last_error = None;
                        agent.snapshot.resume_blocked = false;
                        agent.reply_preview = None;
                        agent.set_active_config(None);
                        agent.model_usage.settle(abandoned_turn);
                    }
                    let mut removed = Vec::with_capacity(removed_receipt_ids.len());
                    if !removed_receipt_ids.is_empty() {
                        let ids: HashSet<_> = removed_receipt_ids.into_iter().collect();
                        let requests: HashSet<_> = removed_result_request_ids.into_iter().collect();
                        let mut keep = |delivery: &QueuedDelivery| {
                            if delivery.accepted_turn.is_none()
                                || !ids.contains(&delivery.receipt.event_id)
                            {
                                return true;
                            }
                            if let InputSource::Result { request, .. } = &delivery.input.source
                                && !self.commands.get(request).is_some_and(|(_, receipt)| {
                                    requests.contains(&receipt.event_id)
                                })
                            {
                                return true;
                            }
                            removed.push(delivery.input.command_id.clone());
                            false
                        };
                        agent.accepted.retain(&mut keep);
                        agent.inbox.retain(keep);
                        if !removed.is_empty() {
                            agent.snapshot.admitted_task = None;
                            // A saved approval can leave the worker idle before
                            // its next start. Retry any surviving inputs without it.
                            if approval.is_some()
                                && agent.continuing_turn()
                                && agent.snapshot.status == AgentStatus::Idle
                            {
                                agent.snapshot.status = AgentStatus::Interrupted;
                                agent.snapshot.execution_id = None;
                            }
                        }
                        agent.update_inbox();
                    }
                    removed
                };
                self.rewind_requests(&address, target_event_id);
                self.values.release_turn(&address, abandoned_turn);
                for id in removed {
                    self.deliveries.insert(id, InputStatus::Withdrawn);
                }
                self.message_rewind_warnings
                    .insert(command.command_id.clone(), warnings);
                if let Some(replacement) = replacement {
                    self.deliver(
                        event_id,
                        ts,
                        command.fingerprint,
                        replacement.input,
                        replacement.values,
                    )?;
                } else {
                    self.remember_command(command, event_id, address);
                }
            }
            Record::HistoryJump {
                command,
                address,
                target_event_id,
                target_turn,
                ..
            } => {
                let turn = self.agent(&address)?.snapshot.turn;
                self.values.release_turn(&address, turn);
                if let Some(turn) = turn {
                    self.finish_tool_calls(&address, turn);
                }
                let agent = self.agent_mut(&address)?;
                agent.clear_pending_actions();
                agent.set_active_config(None);
                agent.snapshot.execution_id = None;
                agent.last_answer_event = target_event_id;
                agent.accepted.clear();
                let snapshot = &mut agent.snapshot;
                snapshot.turn = Some(target_turn);
                snapshot.last_output = None;
                snapshot.usage.latest_context = None;
                snapshot.last_error = None;
                snapshot.resume_blocked = false;
                snapshot.admitted_task = None;
                self.retire_unfinished_inputs(&address);
                self.remember_command(command, event_id, address);
            }
            Record::ExecutionStarted {
                address,
                external_harness,
            } => {
                let agent = self.agent_mut(&address)?;
                agent.external_harness |= external_harness;
                agent.deferred_execution = None;
                agent.reply_preview = None;
                agent.tool_io.clear();
                if !agent.continuing_turn() || agent.snapshot.active_config.is_none() {
                    agent.set_active_config(Some(agent.snapshot.config.clone()));
                }
                let snapshot = &mut agent.snapshot;
                snapshot.execution_id = Some(event_id);
                snapshot.status = AgentStatus::Running;
                snapshot.last_error = None;
                snapshot.resume_blocked = false;
            }
            Record::ExecutionDeferred { address, error } => {
                let agent = self.agent_mut(&address)?;
                agent.defer_execution(error);
                if !agent.continuing_turn() {
                    agent.set_active_config(None);
                }
            }
            Record::CompactionRequested {
                command, address, ..
            } => {
                self.compaction_requested(event_id, command, address)?;
            }
            Record::CompactionSettled {
                address,
                status,
                error,
                ..
            } => {
                self.compaction_settled(&address, status, error)?;
            }
            Record::CompactionReverted {
                command, address, ..
            } => {
                let usage = &mut self.agent_mut(&address)?.snapshot.usage;
                usage.latest_request = None;
                usage.latest_context = None;
                self.remember_command(command, event_id, address);
            }
            Record::StepConfigured { address, config } => {
                self.agent_mut(&address)?.set_active_config(Some(config));
            }
            Record::McpToolsSelected {
                address,
                turn,
                definitions,
            } => {
                let agent = self.agent_mut(&address)?;
                if agent.snapshot.turn != Some(turn) || !agent.turn_mcp.is_empty() {
                    return Err(Error::InvalidEventStream(
                        "unexpected MCP selection for this Turn".into(),
                    ));
                }
                agent.turn_mcp = definitions;
            }
            Record::InputsAccepted {
                address,
                receipt_ids,
                message_indices,
                result_request_ids,
                turn,
            } => {
                let admitted_turn = turn.unwrap_or(event_id);
                let previous_turn = self.agent(&address)?.snapshot.turn;
                if previous_turn != Some(admitted_turn) {
                    self.values.release_turn(&address, previous_turn);
                }
                let mut turn_preview = None;
                let mut messages = message_indices.into_iter().peekable();
                let mut requests = result_request_ids.into_iter().peekable();
                for (position, id) in receipt_ids.into_iter().enumerate() {
                    let index = self
                        .agent(&address)?
                        .inbox
                        .iter()
                        .position(|entry| {
                            entry.receipt.event_id == id
                                && match &entry.input.source {
                                    InputSource::Result { request, .. } => {
                                        self.commands.get(request).is_some_and(|(_, receipt)| {
                                            requests.peek() == Some(&receipt.event_id)
                                        })
                                    }
                                    _ => true,
                                }
                        })
                        .ok_or_else(|| {
                            Error::InvalidEventStream(format!(
                                "agent {address}: accepted receipt {id} was not pending"
                            ))
                        })?;
                    let agent = self.agent_mut(&address)?;
                    let mut input = agent.inbox.remove(index).expect("input position exists");
                    let first_admission = input.accepted_turn.is_none();
                    if agent
                        .waiting_for
                        .as_ref()
                        .is_some_and(|wait| wait.accepts(&input))
                    {
                        agent.waiting_for = None;
                    }
                    if messages.next_if_eq(&position).is_some() {
                        input.accepted_turn = Some(admitted_turn);
                    } else {
                        input.accepted_turn.get_or_insert(admitted_turn);
                    }
                    if !input.input.source.is_outcome() {
                        let preview = task_preview(&input.input.text);
                        if let InputSource::Delegation {
                            agent: sender,
                            request,
                        } = &input.input.source
                            && first_admission
                        {
                            agent.snapshot.assignment = Some(super::AgentAssignment {
                                sender: sender.clone(),
                                request: request.clone(),
                            });
                            agent.snapshot.assignment_task = preview.clone();
                        }
                        if let Some(preview) = preview {
                            if turn_preview.is_none() {
                                turn_preview = Some(preview.clone());
                            }
                            agent.snapshot.admitted_task = Some(preview);
                        }
                    }
                    if let InputSource::Result { request, .. } = &input.input.source {
                        requests.next();
                        agent.snapshot.pending_delegations.remove(request);
                    }
                    if let InputSource::QuestionReply { request, .. } = &input.input.source {
                        agent.question_events.remove(request);
                    }
                    let image_keys: Vec<_> = input
                        .input
                        .images
                        .iter()
                        .map(|image| image.key(&address))
                        .collect();
                    let command = input.receipt.command_id.clone();
                    agent.accepted.push(input);
                    self.accept_delivery(command, admitted_turn);
                    for key in image_keys {
                        if let Some(id) = self.model_image_ids.get(&key)
                            && let Some(retained) = self.model_images.get_mut(id)
                        {
                            retained.referenced = true;
                        }
                    }
                }
                if messages.next().is_some() || requests.next().is_some() {
                    return Err(Error::InvalidEventStream(format!(
                        "agent {address}: unmatched admission receipts"
                    )));
                }
                let agent = self.agent_mut(&address)?;
                agent.update_inbox();
                agent.snapshot.status = AgentStatus::Running;
                agent.snapshot.turn = Some(admitted_turn);
                agent.snapshot.execution_id.get_or_insert(event_id);
                if agent.snapshot.active_config.is_none() {
                    agent.snapshot.active_config = Some(agent.snapshot.config.clone());
                }
                agent.snapshot.last_error = None;
                if let Some(preview) = turn_preview {
                    self.turns.preview(&address, admitted_turn, &preview);
                }
            }
            Record::TurnSettled {
                delegated_preview: _,
                address,
                status,
                output,
                error,
                resume_blocked,
                turn,
                usage: _,
            } => {
                if status == AgentStatus::Idle {
                    self.recoverable_scripts.retain(|(script_turn, owner, _)| {
                        owner != &address || Some(*script_turn) != turn
                    });
                }
                if status != AgentStatus::Interrupted {
                    self.values
                        .release_turn(&address, turn.or(self.agent(&address)?.snapshot.turn));
                }
                let agent = self.agent_mut(&address)?;
                agent.reply_preview = None;
                agent.snapshot.status = status;
                agent.snapshot.execution_id = None;
                agent.set_active_config(None);
                if status == AgentStatus::Idle && turn.is_some() {
                    agent.last_answer_event = event_id;
                }
                if output.is_some() {
                    agent.snapshot.last_output = output;
                }
                agent.snapshot.last_error = error;
                agent.snapshot.resume_blocked = resume_blocked;
                if turn.is_some() {
                    agent.snapshot.turn = turn;
                }
                agent.model_usage.settle(agent.snapshot.turn);
                if status != AgentStatus::Interrupted {
                    agent.accepted.clear();
                }
                agent.clear_pending_actions();
                // A close before admission stops only the worker. A retry's
                // requeued task and replies still belong to the next Turn.
                if status == AgentStatus::Stopped && agent.stopped_at.is_none() {
                    agent.stopped_at = Some(event_id);
                    if turn.is_some() {
                        self.retire_unfinished_inputs(&address);
                    }
                }
            }
            Record::AgentStopped {
                address,
                command,
                cleanup_pending,
                mode,
                ..
            } => {
                if let Some(command) = command {
                    self.remember_command(command, event_id, address.clone());
                }
                if !cleanup_pending {
                    self.values
                        .release_turn(&address, self.agent(&address)?.snapshot.turn);
                }
                let agent = self.agent_mut(&address)?;
                agent.reply_preview = None;
                agent.snapshot.status = AgentStatus::Stopped;
                if !cleanup_pending {
                    agent.snapshot.execution_id = None;
                    agent.set_active_config(None);
                    agent.accepted.clear();
                }
                agent.clear_pending_actions();
                agent.stopped_at = Some(event_id);
                agent.continue_queued = mode == StopMode::Interrupt;
                self.retire_unfinished_inputs(&address);
            }
            Record::AgentResumed {
                address,
                command,
                restore,
            } => {
                if let Some(command) = command {
                    self.remember_command(command, event_id, address.clone());
                }
                let agent = self.agent(&address)?;
                if restore {
                    let continuing_turn =
                        agent.waiting_for.is_some() || agent.has_resumable_work(&self.turns);
                    if agent.stopped_at.is_some() {
                        // Every stop cancels the admitted work, even if cleanup
                        // was interrupted. Cancel may still retain a late reply.
                        let turn = agent.snapshot.turn;
                        self.values.release_turn(&address, turn);
                        let agent = self.agent_mut(&address)?;
                        agent.accepted.clear();
                        // A fresh task cannot inherit a stopped request's reply or wake.
                        agent.snapshot.pending_delegations.clear();
                        if agent
                            .inbox
                            .iter()
                            .any(|entry| !entry.input.source.is_outcome())
                        {
                            let mut retired = Vec::new();
                            agent.inbox.retain(|entry| {
                                if entry.accepted_turn.is_none()
                                    && matches!(entry.input.source, InputSource::Result { .. })
                                {
                                    retired.push(entry.input.command_id.clone());
                                    return false;
                                }
                                true
                            });
                            agent.update_inbox();
                            for id in retired {
                                self.deliveries.insert(id, InputStatus::Withdrawn);
                            }
                        }
                    }
                    let agent = self.agent_mut(&address)?;
                    agent.snapshot.status = AgentStatus::Idle;
                    agent.suspend_execution();
                    agent.snapshot.resume_blocked = false;
                    agent.stopped_at = None;
                    agent.continue_queued = false;
                    if !continuing_turn {
                        agent.set_active_config(None);
                        // Admission order wins over original arrival time. A reply can
                        // continue the active assignment ahead of older queued work.
                        for entry in agent.accepted.drain(..).rev() {
                            agent.inbox.push_front(entry);
                        }
                        agent.update_inbox();
                    }
                }
            }
            Record::PermissionWaiting { address, request } => {
                self.validate_permission(&address, &request)?;
                let agent = self.agent_mut(&address)?;
                agent.reply_preview = None;
                agent.snapshot.status = AgentStatus::Waiting;
                agent.snapshot.permission = Some(request);
                agent.permission_reply = None;
            }
            Record::PermissionReplied {
                command_id,
                fingerprint,
                address,
                request_id,
                allow,
            } => {
                let agent = self.agent(&address)?;
                if agent
                    .snapshot
                    .permission
                    .as_ref()
                    .is_none_or(|request| request.id != request_id)
                    || agent.permission_reply.is_some()
                {
                    return Err(Error::InvalidEventStream(format!(
                        "reply does not match a pending approval: {request_id}"
                    )));
                }
                self.remember(command_id, fingerprint, event_id, address.clone());
                let agent = self.agent_mut(&address)?;
                agent.permission_reply = Some((request_id, allow));
                agent.snapshot.status = AgentStatus::Idle;
            }
            Record::ScriptPermissionWaiting { request, .. } => {
                // An approval can arrive after the script has become a Job.
                // Only an unpaired run_js dispatch needs a parent ToolResult.
                self.script_permissions.insert(request.id.clone(), request);
            }
            Record::ScriptPermissionReplied {
                address,
                command_id,
                fingerprint,
                request_id,
                ..
            } => {
                self.remember(command_id, fingerprint, event_id, address);
                self.script_permissions.remove(&request_id);
            }
            Record::ScriptPermissionEnded { request_id, .. } => {
                self.script_permissions.remove(&request_id);
            }
            Record::SessionClosed => {}
            Record::JobFinished {
                job_id,
                agent,
                turn: _,
                result,
                status,
                elapsed_ms,
                delivery,
            } => {
                self.jobs.finish(JobCompletion {
                    event_id,
                    agent: &agent,
                    job_id: &job_id,
                    result: &result,
                    status,
                    elapsed_ms,
                })?;
                if result.cleanup_incomplete {
                    let owner = self.agent_mut(&agent)?;
                    owner.snapshot.job_cleanup_reviews.push(job_id);
                }
                let outputs = result
                    .output_references()
                    .map(|(_, reference)| reference)
                    .collect();
                self.deliver(event_id, ts, String::new(), *delivery, outputs)?;
            }
            Record::JobOutputPublished {
                agent,
                job_id,
                output_id,
            } => self.jobs.attach_output(&agent, &job_id, output_id)?,
            Record::JobCleanupReviewed {
                command,
                address,
                job_id,
            } => {
                let owner = self.agent_mut(&address)?;
                if owner.snapshot.job_needing_review() != Some(job_id.as_str()) {
                    return Err(Error::InvalidEventStream(format!(
                        "invalid cleanup review for job '{job_id}'"
                    )));
                }
                owner.snapshot.job_cleanup_reviews.remove(0);
                self.remember_command(command, event_id, address);
            }
            Record::CleanupFailed { address, message } => {
                self.agent_mut(&address)?.snapshot.last_error = Some(message.clone());
                self.cleanup_failures.insert(address, message);
            }
            Record::QuestionRequested {
                address, request, ..
            } => {
                self.inline_receipt(
                    event_id,
                    "ask_user",
                    &address,
                    request.turn,
                    &request.tool_call_id,
                );
                let agent = self.agent_mut(&address)?;
                agent.question_events.insert(request.id.clone(), event_id);
                agent.snapshot.questions.push(request);
            }
            Record::DelegationWaiting {
                address,
                turn,
                request,
                deferred,
            } => {
                let agent = self.agent_mut(&address)?;
                if agent.snapshot.turn != Some(turn)
                    || !agent.snapshot.pending_delegations.contains_key(&request)
                {
                    return Err(Error::InvalidEventStream(
                        "delegation wait has no matching request in this Turn".into(),
                    ));
                }
                agent.reply_preview = None;
                agent.snapshot.status = AgentStatus::Waiting;
                agent.waiting_for = Some(PendingWait {
                    reason: InputWait::Delegation(request),
                    deferred,
                });
            }
            Record::QuestionWaiting {
                address,
                turn,
                deferred,
            } => {
                let agent = self.agent_mut(&address)?;
                if agent.snapshot.turn != Some(turn) {
                    return Err(Error::InvalidEventStream(
                        "question wait has no matching Turn".into(),
                    ));
                }
                agent.reply_preview = None;
                agent.snapshot.permission = None;
                agent.permission_reply = None;
                agent.batch = None;
                agent.snapshot.status = AgentStatus::Waiting;
                agent.waiting_for = Some(PendingWait {
                    reason: InputWait::Question,
                    deferred,
                });
            }
            Record::QuestionReplied {
                fingerprint,
                request_id,
                turn,
                input,
            } => {
                let questions = &mut self.agent_mut(&input.target)?.snapshot.questions;
                let position = questions
                    .iter()
                    .position(|q| q.id == request_id && q.turn == turn)
                    .ok_or(Error::QuestionRequestNotPending(request_id))?;
                questions.remove(position);
                self.deliver(event_id, ts, fingerprint, input, Vec::new())?;
            }
        }
        Ok(wake)
    }

    fn retire_unfinished_inputs(&mut self, address: &str) {
        let agent = self.agents.get_mut(address).expect("validated Agent");
        // An optional answer can arrive during a later task. Keep it when
        // its question precedes the last delivery on the selected history.
        agent.retain_questions_before(agent.last_answer_event);
        agent.inbox.retain(|entry| {
            // Retire a staged retry without changing the original admission receipt.
            if entry.accepted_turn.is_some() {
                return false;
            }
            if let InputSource::QuestionReply { request, .. } = &entry.input.source
                && !agent.question_events.contains_key(request)
            {
                self.deliveries
                    .insert(entry.input.command_id.clone(), InputStatus::Withdrawn);
                return false;
            }
            true
        });
        agent.update_inbox();
    }

    // A surviving input or incoming assignment keeps the Turn alive, but an
    // outgoing request only survives if it precedes the hidden user message.
    fn rewind_requests(&mut self, address: &str, target: u64) {
        let agent = self
            .agents
            .get_mut(address)
            .expect("validated rewind target");
        let visible_delegation = |id: &str| {
            self.commands
                .get(id)
                .is_some_and(|(_, receipt)| receipt.event_id < target)
        };
        agent
            .snapshot
            .pending_delegations
            .retain(|id, _| visible_delegation(id));
        agent.retain_questions_before(target);

        // An outcome may already be queued when the history changes. Previously
        // admitted deliveries are handled by their own visible message positions.
        let before = agent.inbox.len();
        agent.inbox.retain(|entry| {
            if entry.accepted_turn.is_some() {
                return true;
            }
            let keep = match &entry.input.source {
                InputSource::Result { request, .. } => visible_delegation(request),
                InputSource::QuestionReply { request, .. } => {
                    agent.question_events.contains_key(request)
                }
                _ => true,
            };
            if !keep {
                self.deliveries
                    .insert(entry.input.command_id.clone(), InputStatus::Withdrawn);
            }
            keep
        });
        if agent.inbox.len() != before {
            agent.update_inbox();
        }
        let waiting = match agent.waiting_for.as_ref().map(|wait| &wait.reason) {
            Some(InputWait::Delegation(id)) => agent.snapshot.pending_delegations.contains_key(id),
            Some(InputWait::Question) => agent.has_required_question_or_reply(),
            None => return,
        };
        if !waiting {
            agent.waiting_for = None;
        }
    }

    pub(super) fn agent_mut(&mut self, address: &str) -> Result<&mut AgentState> {
        self.agents.get_mut(address).ok_or_else(|| {
            Error::InvalidArgument(format!("agent '{address}' does not exist in this session"))
        })
    }

    pub(super) fn agent(&self, address: &str) -> Result<&AgentState> {
        self.agents.get(address).ok_or_else(|| {
            Error::InvalidArgument(format!("agent '{address}' does not exist in this session"))
        })
    }

    pub(super) fn input_status(&self, address: &str, command_id: &str) -> Result<InputStatus> {
        self.commands
            .get(command_id)
            .filter(|(_, receipt)| receipt.agent == address)
            .and_then(|_| self.deliveries.get(command_id))
            .copied()
            .ok_or_else(|| {
                Error::InvalidArgument(format!("no input '{command_id}' for agent '{address}'"))
            })
    }

    pub(super) fn pending_inputs(&self, address: &str) -> Result<Vec<PendingInput>> {
        Ok(self
            .agent(address)?
            .inbox
            .iter()
            .filter(|entry| {
                self.deliveries.get(&entry.input.command_id) == Some(&InputStatus::Queued)
            })
            .map(|entry| PendingInput {
                receipt: entry.receipt.clone(),
                input: entry.input.clone(),
            })
            .collect())
    }

    pub(super) fn first_queued_text(&self) -> Option<&str> {
        self.agents.values().find_map(|agent| {
            agent.inbox.iter().find_map(|entry| {
                (self.deliveries.get(&entry.input.command_id) == Some(&InputStatus::Queued))
                    .then_some(entry.input.text.as_str())
            })
        })
    }

    pub(super) fn view(
        &self,
        address: &str,
        cursor: u64,
        options: Option<&SessionOptions>,
    ) -> Result<AgentView> {
        Ok(AgentView {
            session_default_model: self.default_model.clone(),
            session_context_limit: self.context_limit,
            agent_context_limit: self.agent_context_limits.get(address).copied(),
            snapshot: self.snapshot(address)?,
            agents: self.snapshots(),
            cursor,
            pending_inputs: self.pending_inputs(address)?,
            pending_wakes: self.pending_wakes(options),
        })
    }

    pub(super) fn snapshot(&self, address: &str) -> Result<AgentSnapshot> {
        Ok(self.timed_snapshot(self.agent(address)?))
    }

    pub(super) fn snapshots(&self) -> Vec<AgentSnapshot> {
        self.agents
            .values()
            .map(|agent| self.timed_snapshot(agent))
            .collect()
    }

    fn timed_snapshot(&self, agent: &AgentState) -> AgentSnapshot {
        let mut snapshot = agent.snapshot.clone();
        if snapshot.status == AgentStatus::Waiting
            && let Some(InputWait::Delegation(request)) =
                agent.waiting_for.as_ref().map(|wait| &wait.reason)
        {
            snapshot.waiting_for_delegation = Some(request.clone());
        }
        if agent.pending_permission().is_none() {
            snapshot.permission = None;
        }
        self.turns.time_snapshot(&mut snapshot);
        snapshot.running_jobs = self.jobs.running_count(&snapshot.address);
        snapshot
    }

    pub(super) fn mark_interrupted(&mut self) {
        for (address, agent) in &mut self.agents {
            if agent.snapshot.status == AgentStatus::Running
                || agent.snapshot.status == AgentStatus::Stopped
                    && agent.snapshot.execution_id.is_some()
            {
                if agent.waiting_for.is_none() && !agent.has_resumable_work(&self.turns) {
                    agent.set_active_config(None);
                }
                let pending_script = self
                    .recoverable_scripts
                    .iter()
                    .any(|(_, owner, _)| owner == address);
                agent.defer_execution(Some(if pending_script {
                    super::script_permissions::RESTARTED_SCRIPT.into()
                } else {
                    "execution interrupted before a durable settlement; explicitly advance after reconciling side effects".into()
                }));
            }
        }
    }

    pub(super) fn retry(&self, command_id: &str, fingerprint: &str) -> Result<Option<Receipt>> {
        if self.memory_command.as_deref() == Some(command_id)
            || self.unconfirmed_memory_modes.contains(command_id)
        {
            return Err(Error::CommandConflict(command_id.into()));
        }
        match self.commands.get(command_id) {
            Some((original, receipt)) if original == fingerprint => Ok(Some(receipt.clone())),
            Some(_) => Err(Error::CommandConflict(command_id.into())),
            None => Ok(None),
        }
    }

    pub(super) fn deliver(
        &mut self,
        event_id: u64,
        ts: Option<&str>,
        fingerprint: String,
        input: Input,
        values: Vec<OutputReference>,
    ) -> Result<()> {
        self.remember(
            input.command_id.clone(),
            fingerprint,
            event_id,
            input.target.clone(),
        );
        self.deliveries
            .insert(input.command_id.clone(), InputStatus::Queued);
        let receipt = self.commands[&input.command_id].1.clone();
        if let InputSource::Delegation { agent, request } = &input.source {
            self.agent_mut(agent)?
                .snapshot
                .pending_delegations
                .insert(request.clone(), input.target.clone());
        }
        for image in &input.images {
            if let Some(id) = self.model_image_ids.get(&image.key(&input.target))
                && let Some(retained) = self.model_images.get_mut(id)
            {
                retained.staged = false;
            }
        }
        // Jobs return their owner's own captures. A grant would pin them forever.
        if !matches!(input.source, InputSource::Job(_)) {
            self.values.grant(&input.target, &values);
        }
        let agent = self.agent_mut(&input.target)?;
        let delivery = QueuedDelivery {
            queued_at: event_id,
            received_ms: ts
                .and_then(|ts| {
                    time::OffsetDateTime::parse(ts, &time::format_description::well_known::Rfc3339)
                        .ok()
                })
                .map(|time| (time.unix_timestamp_nanos() / 1_000_000) as i64),
            receipt,
            input,
            values,
            accepted_turn: None,
            dispatched_at: None,
        };
        agent.inbox.push_back(delivery);
        agent.update_inbox();
        Ok(())
    }

    pub(super) fn remember_command(&mut self, command: Command, event_id: u64, address: String) {
        self.remember(command.command_id, command.fingerprint, event_id, address);
    }

    fn remember(&mut self, command_id: String, fingerprint: String, event_id: u64, agent: String) {
        self.commands.insert(
            command_id.clone(),
            (
                fingerprint,
                Receipt {
                    command_id,
                    event_id,
                    agent,
                },
            ),
        );
    }
}

pub(crate) fn task_preview(text: &str) -> Option<String> {
    const TASK_PREVIEW_BYTES: usize = 240;
    let text = text.trim();
    (!text.is_empty())
        .then(|| text[..text.floor_char_boundary(text.len().min(TASK_PREVIEW_BYTES))].to_owned())
}

pub(super) fn timestamp() -> Result<String> {
    Ok(time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339)?)
}
