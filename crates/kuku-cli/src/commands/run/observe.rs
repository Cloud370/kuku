//! Follow the receipt's admission and its Turn through the resumable Session stream.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use kuku::session::runtime::ModelRequestRoute;
use kuku_client::{
    Acknowledgement, Action, AgentConfig, AgentSnapshot, AgentStatus, Command, Connection,
    HistoryKind, InputDelivery, InputStatus, JobSnapshot, JobStatus, Observation, PendingApproval,
    PermissionRequest, QuestionRequest, Receipt, Snapshot, UsageTotals, new_id,
};
use serde::Serialize;
use serde_json::json;

use super::render::{RunRenderer, write_json};
use super::{RunOutcome, execution_not_active, request_cancel, submit};
use crate::commands::CliResult;

type Error = Box<dyn std::error::Error>;
type ReceiptLookup = Result<Option<Acknowledgement>, kuku_client::Error>;

#[derive(Serialize)]
pub(super) struct RunResult {
    pub(super) agent_status: AgentStatus,
    #[serde(rename = "turns")]
    turn: Option<u64>,
    pub(super) response: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting_reason: Option<String>,
    pub(super) permission: Option<PermissionRequest>,
    pub(super) questions: Vec<QuestionRequest>,
    config: Option<AgentConfig>,
    pub(super) last_model_route: Option<ModelRequestRoute>,
    usage: Option<UsageTotals>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input_status: Option<InputStatus>,
    #[serde(skip)]
    job: Option<JobSnapshot>,
    #[serde(skip)]
    current_agent_state: bool,
    #[serde(skip)]
    blocked_by_worker: bool,
}

impl RunResult {
    pub(super) fn outcome(&self) -> RunOutcome {
        match self.agent_status {
            _ if self.permission.is_some() || self.blocked_by_worker => RunOutcome::Waiting,
            AgentStatus::Waiting => RunOutcome::Waiting,
            _ if self.error.is_some() => RunOutcome::Failed,
            AgentStatus::Idle => RunOutcome::Completed,
            AgentStatus::Stopped => RunOutcome::Cancelled,
            AgentStatus::Interrupted | AgentStatus::Running => RunOutcome::Failed,
        }
    }

    fn new(agent_status: AgentStatus, turn: Option<u64>) -> Self {
        Self {
            agent_status,
            turn,
            response: None,
            error: None,
            waiting_reason: None,
            questions: Vec::new(),
            permission: None,
            config: None,
            last_model_route: None,
            usage: None,
            input_status: None,
            job: None,
            current_agent_state: false,
            blocked_by_worker: false,
        }
    }

    pub(super) fn waiting(agent: &AgentSnapshot) -> Self {
        Self {
            questions: agent
                .questions
                .iter()
                .filter(|q| q.agent == agent.address)
                .cloned()
                .collect(),
            permission: agent
                .permission
                .as_ref()
                .filter(|_| agent.status == AgentStatus::Waiting)
                .cloned(),
            ..Self::new(agent.status, agent.turn)
        }
    }

    pub(super) fn finish_reply(self, agent: &AgentSnapshot) -> CliResult {
        let outcome = self.outcome();
        let mut record = if self.current_agent_state && self.agent_status == agent.status {
            serde_json::to_value(agent)?
        } else {
            json!({"address":agent.address,"config":self.config,"usage":self.usage,"last_model_route":self.last_model_route})
        };
        record["status"] = json!(self.agent_status);
        record["turn"] = json!(self.turn);
        record["last_output"] = json!(self.response);
        record["last_error"] = json!(self.error);
        record["questions"] = json!(self.questions);
        record["permission"] = json!(self.permission);
        if let Some(reason) = self.waiting_reason {
            record["waiting_reason"] = json!(reason);
        }
        if let Some(job) = self.job {
            record["job"] = json!(job);
        }
        write_json(&record)?;
        match outcome {
            RunOutcome::Completed | RunOutcome::Waiting => Ok(()),
            _ => Err(self.error.unwrap_or_else(|| outcome.to_string()).into()),
        }
    }

    fn from_job(job: JobSnapshot, permission: Option<PermissionRequest>) -> Self {
        let status = match job.status {
            JobStatus::Running => AgentStatus::Waiting,
            JobStatus::Completed => AgentStatus::Idle,
            JobStatus::Cancelled => AgentStatus::Stopped,
            JobStatus::Failed | JobStatus::TimedOut | JobStatus::Interrupted => {
                AgentStatus::Interrupted
            }
        };
        let mut result = Self::new(status, Some(job.turn));
        result.error = (status == AgentStatus::Interrupted).then(|| job.summary.clone());
        result.permission = permission;
        result.job = Some(job);
        result
    }
}

struct InputObservation<'a> {
    receipt: &'a Receipt,
    /// First admission wins, including a steering admission into an older Turn.
    turn: Option<u64>,
    /// Lower bound for previews, even after the Turn resumes.
    start: Option<u64>,
    /// A new execution can continue this Turn by admitting a delegation result.
    last_admission: Option<u64>,
    /// The first committed stop, native approval or settlement for this observer.
    boundary: Option<(u64, RunResult)>,
    later_agent_change: bool,
    config_changed: bool,
    dispatched: bool,
}

impl<'a> InputObservation<'a> {
    fn new(receipt: &'a Receipt, replied_to: Option<&PendingApproval>) -> Self {
        // A permission reply continues an existing Turn. Only a native approval
        // starts a new execution. Script approvals resume the in-flight call.
        Self {
            receipt,
            turn: replied_to.map(|approval| approval.request.turn),
            start: replied_to
                .filter(|approval| approval.request.id.starts_with("script:"))
                .map(|_| receipt.event_id),
            last_admission: None,
            boundary: None,
            later_agent_change: false,
            config_changed: false,
            dispatched: false,
        }
    }

    fn owns(&self, turn: Option<u64>) -> bool {
        self.turn.is_some() && self.turn == turn
    }

    fn cancellable_execution(&self, snapshot: &Snapshot) -> Option<u64> {
        let through = self.last_admission.or(self.start)?;
        snapshot.execution_id().filter(|execution| {
            self.boundary.is_none() && self.owns(snapshot.agent.turn) && *execution <= through
        })
    }

    fn observe(&mut self, frame: Observation, renderer: Option<&mut RunRenderer>) -> CliResult {
        match frame {
            Observation::Committed {
                id,
                agent,
                kind,
                turn,
                delivery,
                settlement,
                entry,
                state_changed,
                operation,
                ..
            } if agent.as_deref() == Some(&self.receipt.agent) => {
                if self.turn.is_none() {
                    let input = &self.receipt.command_id;
                    match delivery.as_deref() {
                        Some(InputDelivery::Accepted { input_ids })
                            if input_ids.contains(input) =>
                        {
                            self.turn = Some(turn.ok_or("input admission has no Turn")?);
                            self.start = Some(id);
                        }
                        Some(
                            InputDelivery::Withdrawn { input_id }
                            | InputDelivery::Replaced { input_id, .. },
                        ) if input_id == input => {
                            return Err(RunOutcome::InputWithdrawn.into());
                        }
                        _ => return Ok(()),
                    }
                }
                let operation = operation.as_deref();
                let end = settlement.filter(|end| self.owns(end.turn));
                if let Some((_, result)) = &mut self.boundary {
                    // An explicit stop can be followed by a cleanup report for
                    // this same Turn. Keep its measurements and any failure.
                    if result.agent_status == AgentStatus::Stopped
                        && result.usage.is_none()
                        && let Some(end) = end
                        && matches!(end.status, AgentStatus::Stopped | AgentStatus::Interrupted)
                    {
                        result.agent_status = end.status;
                        result.error = end.error;
                        result.usage = end.usage;
                    } else {
                        self.later_agent_change |= state_changed
                            && !matches!(operation, Some("memory_updated" | "memory_mode"));
                    }
                    return Ok(());
                }
                match operation {
                    Some("execution_started") if self.start.is_none() => self.start = Some(id),
                    Some("agent_configured" | "input_delivered") => self.config_changed = true,
                    Some("step_configured") => self.config_changed = false,
                    _ => {}
                }
                if self.owns(turn) {
                    if matches!(delivery.as_deref(), Some(InputDelivery::Accepted { .. })) {
                        self.last_admission = Some(id);
                    }
                    if matches!(kind.as_str(), "runtime.model_dispatched" | "model.response") {
                        self.dispatched = true;
                    }
                }
                if let Some(end) = end {
                    let mut result = RunResult::new(end.status, self.turn);
                    if end.status == AgentStatus::Idle {
                        result.response = end.output;
                    }
                    result.error = end.error;
                    result.usage = end.usage;
                    self.boundary = Some((id, result));
                } else if let Some(entry) = entry.filter(|entry| self.owns(entry.turn)) {
                    if let Some(renderer) = renderer {
                        renderer.committed(&entry)?;
                    }
                    match (operation, entry.kind) {
                        (Some("permission_waiting"), HistoryKind::Permission) => {
                            // A delayed reply observer must still report its own wait,
                            // even after another client has resumed this Turn.
                            let mut result = RunResult::new(AgentStatus::Waiting, self.turn);
                            result.permission =
                                Some(serde_json::from_value(entry.details["request"].clone())?);
                            self.boundary = Some((id, result));
                        }
                        (Some("agent_stopped"), HistoryKind::Status) => {
                            self.boundary =
                                Some((id, RunResult::new(AgentStatus::Stopped, self.turn)));
                        }
                        _ => {}
                    }
                }
            }
            Observation::Live {
                agent,
                turn,
                cursor,
                event,
                ..
            } if agent == self.receipt.agent
                && self.owns(turn)
                && self.start.is_some_and(|start| cursor >= start)
                && self.boundary.as_ref().is_none_or(|(end, _)| cursor <= *end)
                && let Some(renderer) = renderer =>
            {
                renderer.event(event)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Called only after replay through the snapshot cursor. A newer Agent
    /// state can describe a blocker or supply metadata, never the answer.
    async fn result(
        &mut self,
        snapshot: &Snapshot,
        approvals: &[PendingApproval],
        receipt: impl AsyncFn(&str) -> ReceiptLookup,
    ) -> Result<Option<RunResult>, kuku_client::Error> {
        let agent = &snapshot.agent;
        let queued = self.turn.is_none();
        let current = self.owns(agent.turn) && !self.later_agent_change;
        let mut result = match self.boundary.take() {
            Some((_, mut result)) => {
                if current {
                    result.questions.clone_from(&agent.questions);
                    if !self.config_changed {
                        result.config = Some(
                            agent
                                .active_config
                                .as_ref()
                                .unwrap_or(&agent.config)
                                .clone(),
                        );
                    }
                    if self.dispatched {
                        result.last_model_route.clone_from(&agent.last_model_route);
                    }
                }
                result
            }
            None if !queued && !current => {
                // Recovery can supersede an interrupted Turn without a settlement.
                RunResult::new(AgentStatus::Interrupted, self.turn)
            }
            _ => {
                let mut result = RunResult::waiting(agent);
                result.turn = self.turn;
                if let Some(job_id) = agent.job_needing_review().filter(|_| queued) {
                    result.error = Some(format!(
                        "Input saved in the queue. Review the unconfirmed cleanup of {job_id} in /jobs."
                    ));
                } else if let Some(permission) =
                    blocking_script_approval(approvals, &agent.address, agent.turn)
                {
                    result.permission = Some(permission.clone());
                } else if matches!(
                    agent.status,
                    AgentStatus::Stopped | AgentStatus::Interrupted
                ) {
                    if queued {
                        result.agent_status = AgentStatus::Interrupted;
                        result.error = Some(
                            "The input remains queued. Continue the Agent to admit it.".into(),
                        );
                    } else {
                        result.error.clone_from(&agent.last_error);
                    }
                } else if !result.needs_reply(snapshot, approvals, receipt).await? {
                    return Ok(None);
                }
                result
            }
        };
        result.current_agent_state =
            current && !self.config_changed && self.dispatched && !result.blocked_by_worker;
        result.input_status = Some(if queued {
            InputStatus::Queued
        } else {
            InputStatus::Accepted
        });
        if result.outcome() == RunOutcome::Failed && result.error.is_none() {
            result.error = Some(RunOutcome::Failed.to_string());
        }
        Ok(Some(result))
    }
}

// A promoted Job can still hold the foreground. Only an explicit reply to
// that Job follows its approvals after it stops blocking the Turn.
fn blocking_script_approval<'a>(
    approvals: &'a [PendingApproval],
    address: &str,
    turn: Option<u64>,
) -> Option<&'a PermissionRequest> {
    approvals
        .iter()
        .find(|approval| {
            let request = &approval.request;
            approval.blocks_turn
                && request.conversation.as_str() == address
                && request.id.starts_with("script:")
                && Some(request.turn) == turn
        })
        .map(|approval| &approval.request)
}

fn approvals_changed(
    operation: Option<&str>,
    agent: Option<&str>,
    approvals: &[PendingApproval],
) -> bool {
    match operation {
        Some(
            "script_permission_waiting" | "script_permission_replied" | "script_permission_ended",
        ) => true,
        // Steering can release a foreground Job without resolving its approval.
        Some("inputs_accepted") => approvals.iter().any(|approval| {
            approval.blocks_turn
                && approval.request.id.starts_with("script:")
                && agent == Some(approval.request.conversation.as_str())
        }),
        _ => false,
    }
}

impl RunResult {
    async fn needs_reply(
        &mut self,
        snapshot: &Snapshot,
        approvals: &[PendingApproval],
        receipt: impl AsyncFn(&str) -> ReceiptLookup,
    ) -> Result<bool, kuku_client::Error> {
        // A delegation can put its sender in Waiting while its worker is still running.
        let agent = &snapshot.agent;
        let mut pending: Vec<_> = agent
            .pending_delegations
            .iter()
            .map(|(request, target)| (&agent.address, request, target))
            .collect();
        let mut seen = std::collections::HashSet::new();
        let mut check_queue = Vec::new();
        while let Some((sender, request, address)) = pending.pop() {
            let Some(worker) = snapshot.agents.iter().find(|item| &item.address == address) else {
                continue;
            };
            let assigned = worker.assignment.as_ref().is_some_and(|assignment| {
                &assignment.sender == sender && &assignment.request == request
            });
            if !assigned && (agent.status != AgentStatus::Waiting || worker.pending_inputs == 0) {
                continue;
            }
            let permission = worker
                .permission
                .as_ref()
                .filter(|_| worker.status == AgentStatus::Waiting)
                .or_else(|| blocking_script_approval(approvals, address, worker.turn));
            // Required questions follow a retry. Older optional questions can
            // belong to a different assignment.
            let questions = worker.questions.iter().filter(|q| {
                q.agent == worker.address && (q.required || Some(q.turn) == worker.turn)
            });
            let blocked = permission.is_some()
                || (worker.status == AgentStatus::Waiting && questions.clone().any(|q| q.required));
            if !assigned {
                if blocked {
                    check_queue.push((request, address));
                }
                continue;
            }
            if !seen.insert(address) {
                continue;
            }
            if blocked {
                self.questions.extend(questions.cloned());
                if self.permission.is_none() {
                    self.permission = permission.cloned();
                }
                self.blocked_by_worker = true;
            }
            pending.extend(
                worker
                    .pending_delegations
                    .iter()
                    .map(|(request, target)| (&worker.address, request, target)),
            );
        }
        self.questions.sort_by_key(|q| !q.required);
        if self.blocked_by_worker
            || self.permission.is_some()
            || (agent.status == AgentStatus::Waiting && self.questions.iter().any(|q| q.required))
        {
            return Ok(true);
        }
        // An unmatched assignment can precede our task or follow its result.
        // Only a queued receipt proves that the unrelated wait blocks us.
        for (request, address) in check_queue {
            if let Some(ack) = receipt(request).await?
                && ack.receipt.command_id == *request
                && ack.receipt.agent == *address
                && ack.status == Some(InputStatus::Queued)
            {
                self.blocked_by_worker = true;
                self.waiting_reason = Some(format!(
                    "The task for Agent '{address}' is queued. Check that Agent for a pending question or approval on earlier work."
                ));
                return Ok(true);
            }
        }
        Ok(false)
    }
}

pub(super) async fn observe_command(
    connection: &Connection,
    command: &Command,
    acknowledgement: &Acknowledgement,
    replied_to: Option<&PendingApproval>,
    mut renderer: Option<&mut RunRenderer>,
    mut interrupt: Pin<&mut impl Future<Output = ()>>,
) -> Result<(RunResult, AgentSnapshot), Error> {
    let target = &command.target;
    if acknowledgement.status == Some(InputStatus::Withdrawn) {
        return Err(RunOutcome::InputWithdrawn.into());
    }
    let receipt = &acknowledgement.receipt;
    let mut observer = connection.client.subscribe(target, receipt.event_id);
    let mut snapshot = connection.client.snapshot(target).await?;
    let mut approvals = connection.client.pending_approvals(target).await?;
    let mut approvals_through = snapshot.cursor;
    let script = replied_to.filter(|approval| approval.request.id.starts_with("script:"));
    let mut job = match script.and_then(|approval| approval.job_id.as_deref()) {
        Some(id) => Some(connection.client.job(target, id).await?),
        None => None,
    };
    let mut checked_jobs = None;
    let mut checked_snapshot = None;
    let mut observed = InputObservation::new(receipt, replied_to);
    let mut interrupted = false;
    let mut cancel_sent = false;
    let mut stale_execution = None;
    'follow: loop {
        let caught_up = observer.cursor() >= snapshot.cursor;
        let cleaning_up =
            snapshot.cleaning_up && (observed.turn.is_none() || observed.owns(snapshot.agent.turn));
        if job.is_none()
            && checked_jobs != Some(snapshot.cursor)
            && let Some(approval) = script
            && (snapshot.agent.running_jobs > 0
                || observed.boundary.is_some()
                || interrupted
                || snapshot.agent.turn != Some(approval.request.turn))
        {
            // A foreground script can become a Job after the request was inspected.
            job = connection
                .client
                .jobs(
                    &target.workspace,
                    &target.session_id,
                    Some(&target.agent),
                    None,
                )
                .await?
                .jobs
                .into_iter()
                .find(|job| {
                    job.turn == approval.request.turn
                        && job.tool_call_id == approval.request.tool_call_id
                });
            checked_jobs = Some(snapshot.cursor);
        }
        if let Some(current) = &job {
            let permission = approvals.iter().find(|approval| {
                approval.request.conversation.as_str() == target.agent
                    && approval.request.turn == current.turn
                    && approval.request.tool_call_id == current.tool_call_id
            });
            if permission.is_some() || current.status != JobStatus::Running {
                let result = RunResult::from_job(
                    current.clone(),
                    permission.map(|approval| approval.request.clone()),
                );
                return Ok((result, snapshot.agent));
            }
            if interrupted && !cancel_sent {
                job = Some(
                    connection
                        .client
                        .cancel_job(target, &current.id, kuku_client::StopRequester::User)
                        .await?,
                );
                cancel_sent = true;
                continue;
            }
        } else if caught_up && !cleaning_up && checked_snapshot != Some(snapshot.cursor) {
            // A heartbeat or redundant reconnect cannot change a queue blocker.
            checked_snapshot = Some(snapshot.cursor);
            if observed.boundary.is_some()
                && let Some(renderer) = renderer.as_deref_mut().filter(|r| r.needs_preview())
            {
                let drain = async {
                    for _ in 0..256 {
                        let Ok(frame) = observer.next().await else {
                            break;
                        };
                        if let Observation::Live { .. } = frame {
                            observed.observe(frame, Some(renderer))?;
                        }
                    }
                    CliResult::Ok(())
                };
                if let Ok(result) = tokio::time::timeout(Duration::from_millis(20), drain).await {
                    result?;
                }
            }
            if let Some(result) = observed
                .result(&snapshot, &approvals, async |request| {
                    connection.client.receipt(target, request).await
                })
                .await?
            {
                if let Some(reason) = &result.waiting_reason
                    && renderer
                        .as_ref()
                        .is_some_and(|r| r.needs_preview() && !r.streaming())
                {
                    eprintln!("{reason}");
                }
                return Ok((result, snapshot.agent));
            }
        }
        if interrupted
            && !cancel_sent
            && job.is_none()
            && let Some(execution) = observed.cancellable_execution(&snapshot)
            && stale_execution != Some(execution)
        {
            match request_cancel(connection, target, execution).await {
                Ok(()) => cancel_sent = true,
                // A result can resume this Turn while the stop is in flight.
                Err(error) if execution_not_active(error.as_ref()) => {
                    stale_execution = Some(execution)
                }
                Err(error) => return Err(error),
            }
            snapshot = connection.client.snapshot(target).await?;
            continue;
        }
        // Preview deltas never change a receipt or its blockers. Process them
        // without scanning the queue or the delegation tree again.
        let frame = loop {
            tokio::select! {
                biased;
                () = &mut interrupt, if !interrupted => {
                    interrupted = true;
                    if observed.turn.is_none() && matches!(&command.action, Action::Send { .. }) {
                        let withdrawal = submit(connection, &Command {
                            target: target.clone(),
                            command_id: new_id(),
                            action: Action::Withdraw { input_command_id: receipt.command_id.clone(), draft: None },
                        }).await?;
                        match withdrawal.status {
                            Some(InputStatus::Withdrawn) => return Err(RunOutcome::InputWithdrawn.into()),
                            Some(InputStatus::Accepted) => {}
                            _ => return Err("service did not report the disposition of the submitted input".into()),
                        }
                    }
                    snapshot = connection.client.snapshot(target).await?;
                    continue 'follow;
                }
                frame = observer.next() => match frame? {
                    preview @ Observation::Live { .. } => observed.observe(preview, renderer.as_deref_mut())?,
                    other => break other,
                },
            }
        };
        match &frame {
            Observation::Committed {
                id,
                agent,
                state_changed: true,
                operation,
                ..
            } => {
                // A rewind can retire an input, and stopping withdraws queued
                // question replies. Neither has a separate delivery frame.
                let operation = operation.as_deref();
                let may_withdraw = match operation {
                    Some("message_rewind") => replied_to.is_none(),
                    Some("agent_stopped") => {
                        observed.turn.is_none()
                            && matches!(&command.action, Action::ReplyQuestion { .. })
                    }
                    _ => false,
                };
                if may_withdraw
                    && observed.boundary.is_none()
                    && agent.as_deref() == Some(&receipt.agent)
                    && let Some(ack) = connection
                        .client
                        .receipt(target, &receipt.command_id)
                        .await?
                    && ack.receipt == *receipt
                    && ack.status == Some(InputStatus::Withdrawn)
                {
                    return Err(RunOutcome::InputWithdrawn.into());
                }
                if *id > snapshot.cursor {
                    snapshot = connection.client.snapshot(target).await?;
                }
                if operation == Some("job_finished")
                    && let Some(current) = &mut job
                {
                    *current = connection.client.job(target, &current.id).await?;
                }
                // A permission read already covers the snapshot preceding it.
                if *id > approvals_through
                    && approvals_changed(operation, agent.as_deref(), &approvals)
                {
                    approvals = connection.client.pending_approvals(target).await?;
                    approvals_through = snapshot.cursor;
                }
            }
            Observation::Lagged { skipped } => {
                if renderer.as_ref().is_some_and(|r| r.streaming()) {
                    write_json(&json!({"type":"lagged","skipped":skipped}))?;
                }
                snapshot = connection.client.snapshot(target).await?;
                approvals = connection.client.pending_approvals(target).await?;
                approvals_through = snapshot.cursor;
                if let Some(current) = &mut job {
                    *current = connection.client.job(target, &current.id).await?;
                }
            }
            _ => {}
        }
        observed.observe(frame, renderer.as_deref_mut())?;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    fn receipt(id: &str, event_id: u64) -> Receipt {
        Receipt {
            command_id: id.into(),
            event_id,
            agent: "main".into(),
        }
    }

    fn snapshot(turn: u64, status: AgentStatus) -> Snapshot {
        serde_json::from_value(json!({
            "workspace":"/work","session_id":"session","cursor":32,"pending":[],"agents":[],
            "session_costs":kuku_client::SessionCostSummary::default(),
            "agent":{"address":"main","creation_event_id":1,"config":{},"pending_inputs":0,
                "turn":turn,"status":status,"last_output":"unrelated answer"}
        }))
        .unwrap()
    }

    fn committed(id: u64, mut data: Value) -> Observation {
        data["id"] = json!(id);
        data["type"] = json!("committed");
        data["state_changed"] = json!(true);
        data["kind"] = json!("runtime.operation");
        if data.get("agent").is_none() {
            data["agent"] = json!("main");
        }
        serde_json::from_value(data).unwrap()
    }

    fn admission(id: u64, turn: u64, inputs: &[&str]) -> Observation {
        committed(
            id,
            json!({"operation":"inputs_accepted","turn":turn,
            "delivery":{"status":"accepted","input_ids":inputs}}),
        )
    }

    async fn result_without_lookup(
        observed: &mut InputObservation<'_>,
        snapshot: &Snapshot,
    ) -> Option<RunResult> {
        result_with_approvals(observed, snapshot, &[]).await
    }

    async fn result_with_approvals(
        observed: &mut InputObservation<'_>,
        snapshot: &Snapshot,
        approvals: &[PendingApproval],
    ) -> Option<RunResult> {
        observed
            .result(snapshot, approvals, async |id| {
                panic!("unexpected receipt lookup for {id}")
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn delayed_observers_follow_their_first_admission_across_reconnect_and_later_turns() {
        let original = receipt("original", 4);
        let queued = receipt("queued", 9);
        let steering = receipt("steering", 10);
        let mut original = InputObservation::new(&original, None);
        let mut queued = InputObservation::new(&queued, None);
        let mut steering = InputObservation::new(&steering, None);
        original
            .observe(admission(6, 6, &["other", "original"]), None)
            .unwrap();
        for frame in [
            admission(11, 6, &["steering"]),
            Observation::Lagged { skipped: 0 },
            committed(
                12,
                json!({"agent":"peer","settlement":{"turn":6,"status":"idle","output":"peer"}}),
            ),
            committed(13, json!({"settlement":{"turn":null,"status":"idle"}})),
            committed(
                14,
                json!({"settlement":{"turn":6,"status":"idle","output":"combined",
                "usage":{"model_requests":2,"unreported_requests":0}}}),
            ),
            admission(16, 16, &["queued"]),
            committed(
                18,
                json!({"settlement":{"turn":16,"status":"idle","output":"second"}}),
            ),
        ] {
            for observer in [&mut original, &mut queued, &mut steering] {
                observer.observe(frame.clone(), None).unwrap();
            }
        }
        let snapshot = snapshot(16, AgentStatus::Idle);
        for observer in [&mut original, &mut steering] {
            let result = result_without_lookup(observer, &snapshot).await.unwrap();
            assert_eq!(Some(6), result.turn);
            assert_eq!(Some("combined"), result.response.as_deref());
            assert_eq!(2, result.usage.unwrap().model_requests);
            assert!(result.config.is_none());
        }
        let result = result_without_lookup(&mut queued, &snapshot).await.unwrap();
        assert_eq!(Some(16), result.turn);
        assert_eq!(Some("second"), result.response.as_deref());
    }

    #[test]
    fn only_withdrawal_or_replacement_of_this_queued_receipt_cancels_it() {
        let receipt = receipt("queued", 8);
        for delivery in [
            json!({"status":"withdrawn","input_id":"queued"}),
            json!({"status":"replaced","input_id":"queued","replacement_id":"new"}),
        ] {
            let mut observed = InputObservation::new(&receipt, None);
            observed
                .observe(
                    committed(
                        9,
                        json!({"delivery":{
                            "status":"withdrawn","input_id":"unrelated"
                        }}),
                    ),
                    None,
                )
                .unwrap();
            let mut snapshot = snapshot(6, AgentStatus::Running);
            snapshot.agent.execution_id = Some(5);
            assert_eq!(None, observed.cancellable_execution(&snapshot));
            let error = observed
                .observe(committed(10, json!({"delivery":delivery})), None)
                .unwrap_err();
            assert_eq!(
                Some(&RunOutcome::InputWithdrawn),
                error.downcast_ref::<RunOutcome>()
            );
        }
    }

    #[tokio::test]
    async fn a_retried_input_cannot_claim_a_later_turn_after_a_stop_or_interruption() {
        let receipt = receipt("input", 4);
        for (end, expected) in [
            (
                json!({"operation":"agent_stopped","entry":{
                    "id":8,"agent":"main","type":"status","turn":6,"status":"interrupted"
                }}),
                RunOutcome::Cancelled,
            ),
            (
                json!({"settlement":{"status":"interrupted","turn":6,"error":"failed"}}),
                RunOutcome::Failed,
            ),
            (json!({"operation":"agent_resumed"}), RunOutcome::Failed),
        ] {
            let mut observed = InputObservation::new(&receipt, None);
            observed.observe(admission(6, 6, &["input"]), None).unwrap();
            observed.observe(committed(8, end), None).unwrap();
            observed
                .observe(admission(10, 10, &["input", "new"]), None)
                .unwrap();
            observed
                .observe(
                    committed(
                        12,
                        json!({"settlement":{
                            "status":"idle","turn":10,"output":"new answer"
                        }}),
                    ),
                    None,
                )
                .unwrap();
            let result = result_without_lookup(&mut observed, &snapshot(10, AgentStatus::Idle))
                .await
                .unwrap();
            assert_eq!(expected, result.outcome());
            assert_eq!(Some(6), result.turn);
            assert!(result.response.is_none());
        }
    }

    #[test]
    fn ctrl_c_follows_the_resumed_turn_only_after_its_next_admission() {
        let receipt = receipt("input", 4);
        let mut observed = InputObservation::new(&receipt, None);
        let mut snapshot = snapshot(6, AgentStatus::Running);
        observed.observe(admission(6, 6, &["input"]), None).unwrap();
        snapshot.agent.execution_id = Some(5);
        assert_eq!(Some(5), observed.cancellable_execution(&snapshot));
        observed
            .observe(
                committed(8, json!({"operation":"delegation_waiting"})),
                None,
            )
            .unwrap();
        observed
            .observe(
                committed(10, json!({"operation":"execution_started"})),
                None,
            )
            .unwrap();
        snapshot.agent.execution_id = Some(10);
        assert_eq!(None, observed.cancellable_execution(&snapshot));
        observed
            .observe(Observation::Lagged { skipped: 0 }, None)
            .unwrap();
        observed
            .observe(admission(11, 6, &["result"]), None)
            .unwrap();
        assert_eq!(Some(10), observed.cancellable_execution(&snapshot));
        assert_eq!(Some(6), observed.start);

        // A new execution may start while the snapshot still shows the previous Turn.
        snapshot.agent.execution_id = Some(12);
        assert_eq!(None, observed.cancellable_execution(&snapshot));
        observed.observe(admission(13, 13, &["new"]), None).unwrap();
        snapshot.agent.turn = Some(13);
        assert_eq!(None, observed.cancellable_execution(&snapshot));
    }

    #[tokio::test]
    async fn a_delayed_permission_reply_stops_at_the_next_approval_before_another_execution() {
        let receipt = receipt("reply", 10);
        let permission = |id| {
            json!({"id":id,"conversation":"main","turn":6,"tool_call_id":id,
            "tool":"write_file","risk":"write","summary":"write","candidate":"file","source":"ask"})
        };
        let first = PendingApproval {
            request: serde_json::from_value(permission("first")).unwrap(),
            job_id: None,
            blocks_turn: true,
        };
        let mut observed = InputObservation::new(&receipt, Some(&first));
        let mut snapshot = snapshot(6, AgentStatus::Running);
        snapshot.agent.execution_id = Some(11);
        assert_eq!(None, observed.cancellable_execution(&snapshot));
        observed
            .observe(
                committed(11, json!({"operation":"execution_started"})),
                None,
            )
            .unwrap();
        assert_eq!(Some(11), observed.cancellable_execution(&snapshot));
        observed.observe(committed(12, json!({"operation":"permission_waiting","entry":{
            "id":12,"agent":"main","type":"permission","turn":6,"request":permission("second")
        }})), None).unwrap();
        observed
            .observe(
                committed(14, json!({"operation":"execution_started"})),
                None,
            )
            .unwrap();
        observed
            .observe(admission(15, 6, &["steer"]), None)
            .unwrap();
        snapshot.agent.execution_id = Some(14);
        assert_eq!(None, observed.cancellable_execution(&snapshot));
        let result = result_without_lookup(&mut observed, &snapshot)
            .await
            .unwrap();
        assert_eq!(RunOutcome::Waiting, result.outcome());
        assert_eq!("second", result.permission.unwrap().id);
        assert!(result.response.is_none() && result.usage.is_none());
    }

    #[tokio::test]
    async fn only_user_input_for_the_matching_assignment_ends_a_delegation_wait() {
        let receipt = receipt("input", 4);
        let mut observed = InputObservation::new(&receipt, None);
        observed.observe(admission(6, 6, &["input"]), None).unwrap();
        let mut snapshot = snapshot(6, AgentStatus::Waiting);
        snapshot
            .agent
            .pending_delegations
            .insert("review".into(), "worker".into());
        snapshot.agents = serde_json::from_value(json!([{
            "address":"worker","creation_event_id":7,"turn":9,"status":"waiting","pending_inputs":0,
            "assignment":{"sender":"main","request":"unrelated"},
            "questions":[{"agent":"worker","turn":8,"tool_call_id":"old","id":"previous",
                "text":"Private question","options":["secret"],"required":false},
                {"agent":"other","turn":9,"tool_call_id":"foreign","id":"foreign",
                "text":"Other Agent","options":["private"],"required":true},
                {"agent":"worker","turn":9,"tool_call_id":"ask","id":"question",
                "text":"Proceed?","options":["yes","no"],"required":true}]
        }]))
        .unwrap();
        snapshot
            .agent
            .questions
            .push(snapshot.agents[0].questions[1].clone());
        assert!(
            result_without_lookup(&mut observed, &snapshot)
                .await
                .is_none()
        );
        let worker = &mut snapshot.agents[0];
        worker.assignment.as_mut().unwrap().request = "review".into();
        worker.status = AgentStatus::Running;
        assert!(
            result_without_lookup(&mut observed, &snapshot)
                .await
                .is_none()
        );
        snapshot.agents[0].status = AgentStatus::Waiting;
        snapshot.agents[0].questions[2].required = false;
        assert!(
            result_without_lookup(&mut observed, &snapshot)
                .await
                .is_none()
        );
        snapshot.agents[0].questions[2].required = true;
        let waiting = result_without_lookup(&mut observed, &snapshot)
            .await
            .unwrap();
        assert_eq!(RunOutcome::Waiting, waiting.outcome());
        assert_eq!(1, waiting.questions.len());
        assert_eq!("worker", waiting.questions[0].agent);
        assert_eq!("question", waiting.questions[0].id);
        // A retry can change the Turn without replacing the required question.
        snapshot.agents[0].turn = Some(10);
        let retried = result_without_lookup(&mut observed, &snapshot)
            .await
            .unwrap();
        assert_eq!(RunOutcome::Waiting, retried.outcome());
        assert_eq!(waiting.questions, retried.questions);
        snapshot.agents[0].questions[2].required = false;
        assert!(
            result_without_lookup(&mut observed, &snapshot)
                .await
                .is_none()
        );
    }

    fn script_permission(agent: &str, turn: u64, job: &str, blocks_turn: bool) -> PendingApproval {
        serde_json::from_value(json!({
            "request":{
                "id":format!("script:{agent}:{turn}:{job}/action_1"),
                "conversation":agent,"turn":turn,"tool_call_id":job,
                "tool":"write_file","risk":"write","summary":"write","candidate":"file","source":"ask"
            },
            "job_id":job,"blocks_turn":blocks_turn
        })).unwrap()
    }

    #[tokio::test]
    async fn delegated_script_approval_follows_the_foreground_job_only() {
        let receipt = receipt("input", 4);
        let mut observed = InputObservation::new(&receipt, None);
        observed.observe(admission(6, 6, &["input"]), None).unwrap();
        let mut snapshot = snapshot(6, AgentStatus::Waiting);
        snapshot
            .agent
            .pending_delegations
            .insert("review".into(), "worker".into());
        snapshot.agents = serde_json::from_value(json!([{
            "address":"worker","creation_event_id":7,"turn":9,"status":"running","pending_inputs":0,
            "assignment":{"sender":"main","request":"review"}
        }]))
        .unwrap();
        let mut approvals = vec![
            script_permission("other", 9, "job-1", true),
            script_permission("worker", 8, "job-2", true),
            script_permission("worker", 9, "job-3", false),
        ];
        assert!(
            result_with_approvals(&mut observed, &snapshot, &approvals)
                .await
                .is_none()
        );
        approvals.push(script_permission("worker", 9, "job-4", true));
        let waiting = result_with_approvals(&mut observed, &snapshot, &approvals)
            .await
            .unwrap();
        assert_eq!(3, waiting.outcome().exit_status());
        assert_eq!(Some(InputStatus::Accepted), waiting.input_status);
        assert_eq!(Some(&approvals[3].request), waiting.permission.as_ref());

        // Steering can release the foreground wait without ending the Job.
        approvals[3].blocks_turn = false;
        assert!(
            result_with_approvals(&mut observed, &snapshot, &approvals)
                .await
                .is_none()
        );
        approvals[3].blocks_turn = true;
        snapshot.agents[0].assignment.as_mut().unwrap().request = "another".into();
        assert!(
            result_with_approvals(&mut observed, &snapshot, &approvals)
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn queued_and_admitted_inputs_ignore_detached_script_approvals() {
        let receipt = receipt("input", 4);
        let mut observed = InputObservation::new(&receipt, None);
        let snapshot = snapshot(6, AgentStatus::Running);
        let mut approvals = [script_permission("main", 6, "job-1", true)];
        let waiting = result_with_approvals(&mut observed, &snapshot, &approvals)
            .await
            .unwrap();
        assert_eq!(Some(InputStatus::Queued), waiting.input_status);
        assert_eq!(3, waiting.outcome().exit_status());
        let admission_event = Some("inputs_accepted");
        assert!(!approvals_changed(
            admission_event,
            Some("other"),
            &approvals
        ));
        assert!(approvals_changed(admission_event, Some("main"), &approvals));
        approvals[0].blocks_turn = false;
        assert!(!approvals_changed(
            admission_event,
            Some("main"),
            &approvals
        ));
        assert!(
            result_with_approvals(&mut observed, &snapshot, &approvals)
                .await
                .is_none()
        );
        observed
            .observe(admission(10, 6, &["input"]), None)
            .unwrap();
        assert!(
            result_with_approvals(&mut observed, &snapshot, &approvals)
                .await
                .is_none()
        );
        observed
            .observe(
                committed(
                    11,
                    json!({"settlement":{
                        "turn":6,"status":"idle","output":"done"
                    }}),
                ),
                None,
            )
            .unwrap();
        let done = result_with_approvals(&mut observed, &snapshot, &approvals)
            .await
            .unwrap();
        assert_eq!(RunOutcome::Completed, done.outcome());
        assert!(done.permission.is_none());
        assert_eq!(Some("done"), done.response.as_deref());
    }

    #[tokio::test]
    async fn a_queued_delegation_reports_the_blocker_without_disclosing_the_other_task() {
        let receipt = receipt("input", 4);
        let mut observed = InputObservation::new(&receipt, None);
        observed.observe(admission(6, 6, &["input"]), None).unwrap();
        let mut snapshot = snapshot(6, AgentStatus::Waiting);
        snapshot
            .agent
            .pending_delegations
            .insert("review".into(), "worker".into());
        snapshot.agents = serde_json::from_value(json!([{
            "address":"worker","creation_event_id":7,"turn":9,"status":"waiting","pending_inputs":1,
            "assignment":{"sender":"other","request":"private-task"},
            "questions":[{"agent":"worker","turn":8,"tool_call_id":"ask","id":"private-question",
                "text":"Private choice","options":["private"],"required":true}]
        }]))
        .unwrap();
        let ack = Acknowledgement {
            receipt: Receipt {
                command_id: "review".into(),
                event_id: 11,
                agent: "worker".into(),
            },
            replayed: false,
            status: Some(InputStatus::Queued),
            warnings: Vec::new(),
        };
        snapshot.agent.status = AgentStatus::Running;
        assert!(
            result_without_lookup(&mut observed, &snapshot)
                .await
                .is_none()
        );
        snapshot.agent.status = AgentStatus::Waiting;
        // The previous result may already be in the sender's inbox.
        for (status, agent, request) in [
            (InputStatus::Accepted, "worker", "review"),
            (InputStatus::Withdrawn, "worker", "review"),
            (InputStatus::Queued, "other", "review"),
            (InputStatus::Queued, "worker", "unrelated"),
        ] {
            let mut other = ack.clone();
            other.status = Some(status);
            other.receipt.agent = agent.into();
            other.receipt.command_id = request.into();
            assert!(
                observed
                    .result(&snapshot, &[], async |_| Ok(Some(other.clone())))
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        for approval in [false, true] {
            if approval {
                snapshot.agents[0].questions.clear();
                snapshot.agents[0].permission = Some(serde_json::from_value(json!({
                    "id":"private-approval","conversation":"worker","turn":9,"tool_call_id":"write",
                    "tool":"write_file","risk":"write","summary":"private","candidate":"file","source":"ask"
                })).unwrap());
            }
            let waiting = observed
                .result(&snapshot, &[], async |request| {
                    assert_eq!("review", request);
                    Ok(Some(ack.clone()))
                })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(RunOutcome::Waiting, waiting.outcome());
            assert_eq!(Some(InputStatus::Accepted), waiting.input_status);
            assert!(waiting.questions.is_empty() && waiting.permission.is_none());
            assert!(
                waiting
                    .waiting_reason
                    .as_deref()
                    .unwrap()
                    .contains("worker")
            );
            assert!(!serde_json::to_string(&waiting).unwrap().contains("private"));
        }
        snapshot.agents[0].status = AgentStatus::Running;
        assert!(
            result_without_lookup(&mut observed, &snapshot)
                .await
                .is_none()
        );
    }
}
