use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::Deserialize;
use serde_json::json;
use tokio::sync::oneshot;

use crate::conversation::address::ConversationAddress;
use crate::event::{EventPayload, EventStore};
use crate::execution::{InstructionDirs, WorkspaceActionReceipt, WorkspaceActionState};
use crate::permission::{DispatchAccess, PermissionReply};
use crate::query::PermissionRequest;
use crate::tool::ToolResultEnvelope;
use crate::tool::run_js::{MAX_SCRIPT_ACTIONS, append_recovery_evidence};
use crate::{Error, Result};
use crate::{
    WorkspaceScriptActionFacts, WorkspaceScriptActionStatus, WorkspaceScriptFacts,
    WorkspaceScriptOperation,
};

use super::record::{AgentState, Record, State};
use super::{AgentStatus, JobResult, JobSnapshot, Receipt, Session, ensure_open};

const MAX_PENDING_SCRIPT_APPROVALS: usize = 64;
pub(super) const RESTARTED_SCRIPT: &str = "The service restarted before the script settled. Verify host effects first. Restart the remaining script steps only if needed.";

pub(crate) struct ScriptOwner {
    pub(crate) agent: ConversationAddress,
    pub(crate) execution_id: u64,
    pub(crate) turn: u64,
    pub(crate) tool_call_id: String,
    pub(crate) skill_names: Vec<String>,
    pub(crate) detached: Arc<AtomicBool>,
    pub(crate) steered: Arc<AtomicBool>,
    pub(crate) stop: Arc<std::sync::OnceLock<crate::StopSource>>,
}

pub(super) struct ScriptWaiter {
    owner: Arc<ScriptOwner>,
    reply: oneshot::Sender<PermissionReply>,
}

/// Temporary, shared by Job and foreground settlement on open. Only interrupted
/// calls need a second look at the journal, including work before Job promotion.
#[derive(Default)]
pub(super) struct InterruptedScripts {
    turns: BTreeMap<(u64, String), ScriptTurn>,
}

#[derive(Default)]
struct ScriptTurn {
    stop_source: Option<crate::StopSource>,
    calls: BTreeMap<String, InterruptedScript>,
}

#[derive(Default)]
struct InterruptedScript {
    workspace: Option<PathBuf>,
    actions: BTreeMap<usize, (WorkspaceActionReceipt, bool)>,
}

impl InterruptedScript {
    fn recover(self, content: &mut String) -> Result<(WorkspaceScriptFacts, InstructionDirs)> {
        let actions = self
            .actions
            .into_values()
            .map(|(receipt, truncated)| {
                recovered_action(receipt, truncated, self.workspace.as_deref())
            })
            .collect::<Result<Vec<_>>>()?;
        if actions
            .iter()
            .any(|action| action.status == WorkspaceScriptActionStatus::Unknown)
        {
            content.push_str(
                "\nInspect the workspace or external service before retrying host actions with an unknown outcome.",
            );
        }
        // Project from the receipts before bounding structured facts. The
        // journal can survive a restart without the referenced output bytes.
        append_recovery_evidence(content, &actions, false);
        WorkspaceScriptFacts::recovered(actions, self.workspace.as_deref())
    }
}

impl InterruptedScripts {
    fn track(&mut self, turn: u64, agent: &str, id: &str) {
        self.turns
            .entry((turn, agent.into()))
            .or_default()
            .calls
            .entry(id.into())
            .or_default();
    }

    fn observe(&mut self, payload: &EventPayload) -> Result<()> {
        let EventPayload::Unknown(value) = payload else {
            return Ok(());
        };
        if value["kind"] == "runtime.operation" {
            let record = &value["record"];
            if let Some(turn) = record["interruption"]["turn"].as_u64()
                && let Some(agent) = record["address"].as_str()
                && let Some(group) = self.turns.get_mut(&(turn, agent.into()))
            {
                group.stop_source = group
                    .stop_source
                    .or_else(|| payload.explicit_stop(agent, turn));
            }
            return Ok(());
        }
        let Some(kind @ (crate::event::tool::PREPARED | "workspace.action")) =
            value["kind"].as_str()
        else {
            return Ok(());
        };
        let (Some(turn), Some(agent), Some(id)) = (
            value["turn"].as_u64(),
            value["agent"].as_str(),
            value["tool_call_id"].as_str(),
        ) else {
            return Ok(());
        };
        let Some(script) = self
            .turns
            .get_mut(&(turn, agent.into()))
            .and_then(|group| group.calls.get_mut(id))
        else {
            return Ok(());
        };
        if kind == crate::event::tool::PREPARED {
            script.workspace = value["workspace"].as_str().map(PathBuf::from);
            return Ok(());
        }
        let mut action = WorkspaceActionReceipt::deserialize(value)?;
        let ordinal = action
            .action_id
            .strip_prefix(id)
            .and_then(|suffix| suffix.strip_prefix("/action_"))
            .and_then(|number| number.parse::<usize>().ok())
            .filter(|n| (1..=MAX_SCRIPT_ACTIONS).contains(n))
            .ok_or_else(|| Error::InvalidEventStream("invalid script action ID".into()))?;
        action.action_id = format!("action_{ordinal}");
        // A terminal receipt replaces its dispatch marker. Unmatched dispatches
        // stay Unknown regardless of the current contents of the workspace.
        let truncated = value["facts"]["truncated"] == true;
        script.actions.insert(ordinal, (action, truncated));
        Ok(())
    }

    pub(super) fn recover_job(
        &mut self,
        job: &JobSnapshot,
        result: &mut JobResult,
        content: &mut String,
    ) -> Result<()> {
        if job.tool != "run_js" {
            return Ok(());
        }
        let script = self
            .turns
            .get_mut(&(job.turn, job.agent.clone()))
            .and_then(|group| group.calls.remove(&job.tool_call_id))
            .ok_or_else(|| Error::InvalidEventStream("missing interrupted script Job".into()))?;
        // Derive the Job fault from the original receipts before bounding action details.
        result.output_persistence_failed = script
            .actions
            .values()
            .any(|(receipt, _)| receipt.facts.output_persistence_failed == Some(true));
        let (mut facts, dirs) = script.recover(content)?;
        // A command or external action can have a receipt without a file write.
        if facts.actions.is_empty() && dirs.is_empty() {
            return Ok(());
        }
        // Acknowledged writes establish access, never completion of the Job.
        facts.cleanup_incomplete = true;
        result.structured = Some(facts.into_structured(dirs)?);
        Ok(())
    }
}

/// Where the action requiring approval was invoked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// A direct tool call.
    Tool,
    /// An operation inside a script, whether foreground or background.
    Script,
}

/// A live approval and its effect on the originating Turn.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PendingApproval {
    /// Invocation kind, independent of the authorization policy and Job ownership.
    pub kind: ApprovalKind,
    /// Exact request to review and answer.
    pub request: PermissionRequest,
    /// Owning Job, including a tool automatically promoted while its Turn still waits.
    pub job_id: Option<String>,
    /// Whether the originating Turn still depends on this approval.
    pub blocks_turn: bool,
}

impl State {
    pub(super) fn pending_approval(
        &self,
        kind: ApprovalKind,
        request: &PermissionRequest,
    ) -> PendingApproval {
        let (job, blocks_turn) = self.approval_context(request);
        PendingApproval {
            kind,
            request: request.clone(),
            job_id: job.map(str::to_owned),
            blocks_turn,
        }
    }

    // Ownership can change while the request remains pending. Read both from one
    // locked snapshot, without paging through completed Jobs or storing a stale flag.
    pub(super) fn approval_context(&self, request: &PermissionRequest) -> (Option<&str>, bool) {
        let address = request.conversation.as_str();
        let turn = request.turn;
        let Some(job) = self.jobs.active_call(address, turn, &request.tool_call_id) else {
            return (None, true);
        };
        let blocking = self
            .jobs
            .foreground(address, turn)
            .is_some_and(|fg| fg.id == job.id);
        (Some(&job.id), blocking)
    }
}

impl AgentState {
    // Recovery keeps the request bound to its reply until the action settles.
    pub(super) fn pending_permission(&self) -> Option<&PermissionRequest> {
        self.snapshot
            .permission
            .as_ref()
            .filter(|_| self.permission_reply.is_none())
    }
}

impl ScriptOwner {
    fn should_yield(&self, agent: &AgentState) -> bool {
        if !self.detached.load(Ordering::Acquire)
            && agent
                .admissible_step_input(&self.skill_names, super::StepWait::Foreground)
                .is_some()
        {
            self.steered.store(true, Ordering::Release);
        }
        // Returning a Job handle alone does not stop a script. Attribute the
        // stop only when a pending action actually yields to new input.
        if self.steered.load(Ordering::Acquire) {
            let _ = self.stop.set(crate::StopSource::NewInput);
            return true;
        }
        false
    }

    // Promotion and Job settlement both hold the Session state lock. A stopped
    // worker can still report an outstanding result until it releases ownership.
    fn owns_result(&self, state: &State) -> Result<bool> {
        if state.closed {
            return Ok(false);
        }
        let address = self.agent.as_str();
        if self.detached.load(Ordering::Acquire) {
            return Ok(state
                .jobs
                .active_call(address, self.turn, &self.tool_call_id)
                .is_some());
        }
        let agent = state.agent(address)?;
        Ok(agent.active_epoch.is_some()
            && agent.snapshot.execution_id == Some(self.execution_id)
            && agent.snapshot.turn == Some(self.turn)
            && matches!(
                agent.snapshot.status,
                AgentStatus::Running | AgentStatus::Stopped
            ))
    }

    fn can_dispatch(&self, state: &State) -> Result<bool> {
        let agent = state.agent(self.agent.as_str())?;
        Ok(!state.closing
            && self.stop.get().is_none()
            && self.owns_result(state)?
            && (self.detached.load(Ordering::Acquire)
                || agent.snapshot.status == AgentStatus::Running)
            && !self.should_yield(agent))
    }
}

impl Session {
    pub(crate) fn script_can_dispatch(&self, owner: &ScriptOwner) -> Result<bool> {
        owner.can_dispatch(&self.inner.state.lock().unwrap())
    }

    pub(crate) fn mark_script_action_dispatched(
        &self,
        owner: &ScriptOwner,
        access: DispatchAccess,
        payload: Option<EventPayload>,
    ) -> Result<bool> {
        let mut state = self.inner.state.lock().unwrap();
        self.ensure_journal_healthy()?;
        if !owner.can_dispatch(&state)? {
            return Ok(false);
        }
        let read_only = access == DispatchAccess::Read;
        // Adapter reads carry a receipt and observe the same Job review
        // barrier as direct host tools. Native reads remain available.
        if (!read_only || payload.is_some())
            && let Some(job_id) = state
                .agent(owner.agent.as_str())?
                .snapshot
                .job_needing_review()
        {
            return Err(Error::JobCleanupReviewRequired(job_id.to_owned()));
        }
        if !access.allowed(state.permission_mode) {
            return Err(Error::InvalidArgument(DispatchAccess::REVOKED.into()));
        }
        if let Some(payload) = payload {
            self.append_execution_fact(&mut state, payload)?;
        } else if !read_only {
            return Err(Error::InvalidEventStream(
                "script mutation has no dispatch receipt".into(),
            ));
        }
        Ok(true)
    }

    pub(crate) fn commit_script_action(
        &self,
        owner: &ScriptOwner,
        payload: EventPayload,
    ) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        if !owner.owns_result(&state)? {
            return Err(Error::ExecutionNotActive(owner.execution_id));
        }
        self.ensure_journal_healthy()?;
        self.append_execution_fact(&mut state, payload).map(drop)
    }

    pub(super) fn read_interrupted_scripts(&self) -> Result<InterruptedScripts> {
        let mut scripts = InterruptedScripts::default();
        {
            let state = self.inner.state.lock().unwrap();
            for (turn, agent, id) in &state.recoverable_scripts {
                scripts.track(*turn, agent, id);
            }
            for job in state.jobs.running().filter(|job| job.tool == "run_js") {
                scripts.track(job.turn, &job.agent, &job.tool_call_id);
            }
        }
        if let Some((&(first, _), _)) = scripts.turns.first_key_value() {
            EventStore::visit_after_path(self.events_path(), first.saturating_sub(1), |event| {
                scripts.observe(&event.payload)
            })?;
        }
        Ok(scripts)
    }

    pub(super) fn recover_script_permissions(&self, scripts: InterruptedScripts) -> Result<()> {
        // Jobs already have a parent ToolResult. Only unpaired calls remain.
        for ((turn, agent), group) in scripts.turns {
            for (id, script) in group.calls {
                self.recover_paused_script(turn, &agent, &id, script, group.stop_source)?;
            }
        }
        self.expire_script_permissions(RESTARTED_SCRIPT)
    }

    // The VM cannot resume. Other calls in its batch keep their own dispatch
    // and result evidence for the normal interrupted-Turn check.
    fn recover_paused_script(
        &self,
        turn: u64,
        agent: &str,
        id: &str,
        script: InterruptedScript,
        stop_source: Option<crate::StopSource>,
    ) -> Result<()> {
        let mut outcome = ToolResultEnvelope::cancelled("run_js interrupted before settlement");
        outcome.model_content = RESTARTED_SCRIPT.into();
        let (facts, directories) = script.recover(&mut outcome.model_content)?;
        outcome.faults.cleanup_incomplete = facts.cleanup_incomplete;
        outcome.structured = Some(facts.into_structured(directories)?);
        let result = super::controls::cancelled_tool_result(agent, turn, id, outcome, stop_source)?;
        let mut state = self.inner.state.lock().unwrap();
        self.ensure_journal_healthy()?;
        self.append_execution_fact(&mut state, result).map(drop)
    }

    /// Return unresolved tool approvals for all Agents in this Session.
    pub fn pending_approvals(&self) -> Vec<PendingApproval> {
        let state = self.inner.state.lock().unwrap();
        state
            .agents
            .values()
            .filter_map(AgentState::pending_permission)
            .map(|request| state.pending_approval(ApprovalKind::Tool, request))
            .chain(
                state
                    .script_permissions
                    .values()
                    .map(|request| state.pending_approval(ApprovalKind::Script, request)),
            )
            .collect()
    }

    pub(crate) async fn request_script_permission(
        &self,
        request: PermissionRequest,
        owner: &Arc<ScriptOwner>,
    ) -> Result<PermissionReply> {
        let id = request.id.clone();
        let mut reply = match self.register_script_permission(request, owner.clone()) {
            Ok(reply) => reply,
            Err(Error::ExecutionNotActive(_)) => return Ok(PermissionReply::CANCELLED),
            Err(error) => return Err(error),
        };
        // Check the latched steering flag as well as the inbox. Promotion can
        // admit the input before this waiter gets scheduled again.
        loop {
            let wake = {
                let state = self.inner.state.lock().unwrap();
                if !owner.can_dispatch(&state)? {
                    break;
                }
                if owner.detached.load(Ordering::Acquire) {
                    None
                } else {
                    self.inner
                        .writer
                        .lock()
                        .unwrap()
                        .as_ref()
                        .map(|writer| writer.changed().notified_owned())
                }
            };
            let Some(wake) = wake else {
                return Ok(reply.await.unwrap_or(PermissionReply::UNAVAILABLE));
            };
            tokio::select! {
                biased;
                result = &mut reply => return Ok(result.unwrap_or(PermissionReply::UNAVAILABLE)),
                _ = wake => {}
            }
        }
        self.end_script_permission(&id, "the script stopped before the operation was approved")?;
        Ok(PermissionReply::CANCELLED)
    }

    fn register_script_permission(
        &self,
        request: PermissionRequest,
        owner: Arc<ScriptOwner>,
    ) -> Result<oneshot::Receiver<PermissionReply>> {
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if state.script_permissions.len() >= MAX_PENDING_SCRIPT_APPROVALS {
            return Err(Error::InvalidArgument(
                "too many script operations are awaiting approval".into(),
            ));
        }
        let request_id = request.id.clone();
        if state.script_permissions.contains_key(&request_id) {
            return Err(Error::InvalidArgument(
                "script approval request already exists".into(),
            ));
        }
        let address = request.conversation.as_str().to_owned();
        if request.conversation != owner.agent
            || request.turn != owner.turn
            || request.tool_call_id != owner.tool_call_id
            || !owner.can_dispatch(&state)?
        {
            return Err(Error::ExecutionNotActive(owner.execution_id));
        }
        self.commit(
            &mut state,
            Record::ScriptPermissionWaiting { address, request },
        )?;
        let (send, receive) = oneshot::channel();
        self.inner
            .script_permission_replies
            .lock()
            .unwrap()
            .insert(request_id, ScriptWaiter { owner, reply: send });
        Ok(receive)
    }

    pub(super) fn reply_script_permission(
        &self,
        state: &mut State,
        command_id: &str,
        address: &str,
        request_id: &str,
        fingerprint: String,
        decision: PermissionReply,
    ) -> Result<Receipt> {
        let mut replies = self.inner.script_permission_replies.lock().unwrap();
        let Some(waiter) = replies.get(request_id) else {
            return Err(Error::PermissionRequestNotPending(request_id.into()));
        };
        if waiter.reply.is_closed() || !waiter.owner.can_dispatch(state)? {
            return Err(Error::PermissionRequestNotPending(request_id.into()));
        }
        self.commit(
            state,
            Record::ScriptPermissionReplied {
                address: address.into(),
                command_id: command_id.into(),
                fingerprint,
                request_id: request_id.into(),
                reply: decision,
            },
        )?;
        if let Some(reply) = replies.remove(request_id) {
            let _ = reply.reply.send(decision);
        }
        Ok(state.commands[command_id].1.clone())
    }

    pub(crate) fn end_script_permission(&self, request_id: &str, reason: &str) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        if let Some(request) = state.script_permissions.get(request_id) {
            let address = request.conversation.as_str().to_owned();
            let turn = request.turn;
            self.commit(
                &mut state,
                Record::ScriptPermissionEnded {
                    address,
                    turn,
                    request_id: request_id.into(),
                    reason: reason.into(),
                },
            )?;
        }
        self.inner
            .script_permission_replies
            .lock()
            .unwrap()
            .remove(request_id);
        Ok(())
    }

    pub(super) fn expire_script_permissions(&self, reason: &str) -> Result<()> {
        let requests: Vec<_> = self
            .inner
            .state
            .lock()
            .unwrap()
            .script_permissions
            .keys()
            .cloned()
            .collect();
        for id in requests {
            self.end_script_permission(&id, reason)?;
        }
        Ok(())
    }
}

fn recovered_action(
    receipt: WorkspaceActionReceipt,
    truncated: bool,
    workspace: Option<&Path>,
) -> Result<WorkspaceScriptActionFacts> {
    use WorkspaceScriptOperation as Op;

    let status = match receipt.status {
        _ if receipt.facts.outcome_unknown == Some(true) => WorkspaceScriptActionStatus::Unknown,
        WorkspaceActionState::Dispatched => WorkspaceScriptActionStatus::Unknown,
        WorkspaceActionState::Ok => WorkspaceScriptActionStatus::Ok,
        WorkspaceActionState::Error => WorkspaceScriptActionStatus::Error,
        WorkspaceActionState::Blocked => WorkspaceScriptActionStatus::Blocked,
        WorkspaceActionState::Cancelled => WorkspaceScriptActionStatus::Cancelled,
    };
    let mut result = serde_json::to_value(receipt.facts)?;
    let fields = result
        .as_object_mut()
        .expect("action details are an object");
    fields.retain(|_, value| !value.is_null());
    if status == WorkspaceScriptActionStatus::Unknown {
        fields.insert("outcome_unknown".into(), true.into());
    }
    // Rebuild the SDK fields consumed by Context from the prepared target and
    // durable receipts. The current filesystem cannot establish a past outcome.
    match (&receipt.tool, receipt.target) {
        (Op::SaveValue, Some(name)) => {
            fields.insert("name".into(), name.into());
            if let Some(reference) = fields.remove("output_ref") {
                fields.insert("reference".into(), reference);
            }
        }
        (Op::AppendOutput | Op::FinishOutput, Some(id)) => {
            fields.insert("id".into(), id.into());
        }
        (Op::External(name), _) => {
            if let Some(reference) = fields.get("output_ref") {
                let id = reference["id"].clone();
                fields.insert("kind".into(), "host_tool_result".into());
                fields.insert("tool".into(), json!(name));
                fields.insert("output_id".into(), id);
            }
        }
        (Op::WriteFile | Op::EditFile | Op::RemoveFile, Some(path)) => {
            if let Some(kind) = fields.remove("mutation") {
                let workspace = workspace.ok_or_else(|| {
                    Error::InvalidEventStream(
                        "missing prepared workspace for script mutation".into(),
                    )
                })?;
                fields.insert("kind".into(), kind);
                fields.insert(
                    "canonical_path".into(),
                    serde_json::to_value(workspace.join(&path))?,
                );
            }
            fields.insert("path".into(), path.into());
        }
        _ => {}
    }
    Ok(WorkspaceScriptActionFacts {
        id: receipt.action_id,
        tool: receipt.tool,
        status,
        summary: String::new(),
        truncated,
        result,
    })
}
