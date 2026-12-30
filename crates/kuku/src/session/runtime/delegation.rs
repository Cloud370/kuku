//! A request is admitted by one worker. Its terminal record also delivers its reply.
//! Reducing that record on replay rebuilds the same inbox without scheduling a worker.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::record::{AgentState, Record, State, StopMode};
use super::{
    Activation, AgentAssignment, AgentStatus, DelegationStatus, Input, InputSource, InputStatus,
    InputTiming, Receipt, Session,
};
use crate::execution::OutputReference;
use crate::{Error, Result};

pub(super) const RESULT_PREFIX: &str = "delegation-result:";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct DelegatedPreview {
    text: String,
    output: Option<OutputReference>,
}

impl AgentState {
    pub(super) fn head_delegation(&self) -> Option<(&str, &str)> {
        match &self.inbox.front()?.input.source {
            InputSource::Delegation { agent, request } => Some((agent, request)),
            _ => None,
        }
    }

    // Only a worker awaiting first admission can share its head delivery's slot.
    pub(super) fn scheduled_delegation(&self) -> Option<(&str, &str)> {
        if self.active_epoch.is_none()
            || self.snapshot.status != AgentStatus::Running
            || self.manual_compaction.is_some()
            || self.continuing_turn()
        {
            return None;
        }
        self.head_delegation()
    }
}

impl Session {
    /// Return the Agent addresses in each live delegation tree with at least
    /// one active worker. Hosts can share one execution slot within a group.
    /// An assignment counts only while both ends identify the same request.
    /// A queued task behind other work never joins the current group.
    /// A stopped sender cannot reuse the slot retained by its workers.
    pub fn active_execution_groups(&self) -> Vec<Vec<String>> {
        let state = self.inner.state.lock().unwrap();
        let mut children = std::collections::HashMap::<&str, Vec<&str>>::new();
        let mut roots = Vec::new();
        for (address, agent) in &state.agents {
            let parent = agent
                .snapshot
                .assignment
                .as_ref()
                .map(|task| (task.sender.as_str(), task.request.as_str()))
                .or_else(|| agent.scheduled_delegation())
                .and_then(|request| state.delegation_sender(request, address));
            if let Some(parent) = parent {
                children
                    .entry(&parent.snapshot.address)
                    .or_default()
                    .push(address);
            } else {
                roots.push(address.as_str());
            }
        }
        let mut groups = Vec::new();
        for root in roots {
            let mut group = vec![root];
            let mut running = false;
            let mut index = 0;
            while index < group.len() {
                let address = group[index];
                running |= state.agents[address].active_epoch.is_some();
                if let Some(children) = children.remove(address) {
                    group.extend(children);
                }
                index += 1;
            }
            if running {
                // Cancel retains outstanding requests for late replies, but
                // resuming the sender starts unrelated work and retires them.
                if group.len() > 1 && state.agents[root].stopped_at.is_some() {
                    group.remove(0);
                }
                groups.push(group.into_iter().map(str::to_owned).collect());
            }
        }
        groups
    }

    pub(crate) fn delegate_from_tool(
        &self,
        input: Input,
        values: &[OutputReference],
        turn: u64,
        create: Option<super::AgentConfig>,
        title: Option<String>,
    ) -> Result<Receipt> {
        if let Some(title) = &title {
            if create.is_none() {
                return Err(Error::InvalidArgument(
                    "a delegation can only title a new Agent".into(),
                ));
            }
            super::validate_agent_title(title)?;
        }
        self.send_input(input, create, values, None, Some((turn, title)))
    }

    pub(super) fn validate_delegation(
        &self,
        state: &State,
        input: &Input,
        turn: u64,
        creating: bool,
    ) -> Result<()> {
        let InputSource::Delegation { agent, request } = &input.source else {
            return Err(Error::InvalidArgument("missing delegation source".into()));
        };
        let sender = &state.agent(agent)?.snapshot;
        if sender.status != AgentStatus::Running || sender.turn != Some(turn) {
            return Err(Error::InvalidArgument(
                "the delegating turn is no longer running".into(),
            ));
        }
        if request != &input.command_id
            || input.timing != InputTiming::NextTurn
            || input.activation != Activation::Wake
        {
            return Err(Error::InvalidArgument("invalid delegation delivery".into()));
        }
        if sender.pending_delegations.len() >= self.inner.options.limits.max_pending_inputs {
            return Err(Error::InvalidArgument(
                "too many outstanding delegations".into(),
            ));
        }
        if creating {
            return Ok(());
        }
        let recipient = &state.agent(&input.target)?.snapshot;
        if matches!(
            recipient.status,
            AgentStatus::Stopped | AgentStatus::Interrupted
        ) || recipient.job_needing_review().is_some()
        {
            return Err(Error::InvalidArgument(format!(
                "agent '{}' must be resumed before delegation",
                input.target
            )));
        }
        // A worker cannot begin a queued assignment while its own turn is waiting on us.
        let mut seen = HashSet::new();
        let mut stack = vec![input.target.as_str()];
        while let Some(next) = stack.pop() {
            if next == agent {
                return Err(Error::InvalidArgument(
                    "this delegation would create a cycle".into(),
                ));
            }
            if seen.insert(next) {
                stack.extend(
                    state
                        .agent(next)?
                        .snapshot
                        .pending_delegations
                        .values()
                        .map(String::as_str),
                );
            }
        }
        Ok(())
    }

    fn delegation_limit(&self) -> usize {
        let limits = &self.inner.options.limits;
        limits.max_input_bytes.min(limits.max_preview_bytes)
    }

    pub(super) fn failure_preview(&self, text: &str) -> Option<Box<DelegatedPreview>> {
        let limit = self.delegation_limit();
        (text.len() > limit).then(|| DelegatedPreview::bounded(text, None, limit))
    }

    pub(super) async fn delegated_preview(
        &self,
        address: &str,
        text: &str,
    ) -> Result<(
        Option<Box<DelegatedPreview>>,
        Option<super::OutputReservation>,
    )> {
        let limit = self.delegation_limit();
        if text.len() <= limit {
            return Ok((None, None));
        }
        {
            let state = self.inner.state.lock().unwrap();
            let agent = state.agent(address)?;
            if agent.snapshot.assignment.is_none() {
                return Ok((None, None));
            }
        }
        // Reserve the output until its grant is committed. Dropping the reservation
        // acquires the state lock, so the caller obtains its guard after this step.
        match self.capture_value_bytes(address, text.as_bytes()).await {
            Ok((reservation, reference)) => Ok((
                Some(DelegatedPreview::bounded(text, Some(reference), limit)),
                Some(reservation),
            )),
            Err(_) => {
                self.ensure_journal_healthy()?;
                Ok((Some(DelegatedPreview::bounded(text, None, limit)), None))
            }
        }
    }
}

impl DelegatedPreview {
    fn bounded(text: &str, output: Option<OutputReference>, limit: usize) -> Box<Self> {
        let hint = if output.is_some() {
            "\n[Truncated. Read the attached output with read_output.]"
        } else {
            "\n[Truncated. Full output unavailable.]"
        };
        let overhead = if output.is_some() {
            super::boundary::input_model_text("", output.as_slice()).len() + 2
        } else {
            0
        };
        let available = limit.saturating_sub(overhead);
        let hint = &hint[..hint.len().min(available)];
        let end = text.floor_char_boundary(available - hint.len());
        Box::new(Self {
            text: format!("{}{hint}", &text[..end]),
            output,
        })
    }
}

impl State {
    pub(super) fn delegation_sender(
        &self,
        (sender, request): (&str, &str),
        recipient: &str,
    ) -> Option<&AgentState> {
        self.agents.get(sender).filter(|agent| {
            agent
                .snapshot
                .pending_delegations
                .get(request)
                .is_some_and(|target| target == recipient)
        })
    }

    fn awaits_result(&self, assignment: &AgentAssignment, recipient: &str) -> bool {
        self.delegation_sender((&assignment.sender, &assignment.request), recipient)
            .is_some()
    }

    pub(super) fn settle_delegations(
        &mut self,
        event: u64,
        ts: Option<&str>,
        record: &Record,
    ) -> Result<Vec<String>> {
        let mut wake = Vec::new();
        let (address, status, text, output, cancel_queue) = match record {
            Record::TurnSettled {
                address,
                status,
                output,
                error,
                delegated_preview,
                turn,
                ..
            } => {
                if *status == AgentStatus::Idle && turn.is_none() {
                    return Ok(wake);
                }
                let (outcome, text) = match status {
                    AgentStatus::Idle => (
                        DelegationStatus::Completed,
                        output.as_deref().unwrap_or_default(),
                    ),
                    AgentStatus::Interrupted => (
                        DelegationStatus::Failed,
                        error.as_deref().unwrap_or("Execution failed."),
                    ),
                    AgentStatus::Stopped => (DelegationStatus::Cancelled, "Execution cancelled."),
                    _ => return Ok(wake),
                };
                let (text, reference) =
                    delegated_preview.as_ref().map_or((text, None), |preview| {
                        (preview.text.as_str(), preview.output.clone())
                    });
                (
                    address,
                    outcome,
                    text,
                    reference,
                    *status == AgentStatus::Interrupted,
                )
            }
            // Steering can be rewound without ending the assignment. Removing
            // the request itself ends it even if a torn admission has survivors.
            Record::MessageRewind {
                address,
                removed_receipt_ids,
                abandoned_turn: None,
                ..
            } if self
                .agent(address)?
                .snapshot
                .assignment
                .as_ref()
                .is_none_or(|assignment| {
                    self.commands
                        .get(&assignment.request)
                        .is_none_or(|(_, receipt)| !removed_receipt_ids.contains(&receipt.event_id))
                }) =>
            {
                return Ok(wake);
            }
            Record::HistoryJump { address, .. } | Record::MessageRewind { address, .. } => (
                address,
                DelegationStatus::Cancelled,
                "Execution abandoned by a history change.",
                None,
                false,
            ),
            Record::AgentStopped { address, mode, .. } => (
                address,
                DelegationStatus::Cancelled,
                "Execution cancelled.",
                None,
                *mode == StopMode::Cancel,
            ),
            Record::InputWithdrawal {
                address,
                input_command_id,
                status: InputStatus::Withdrawn,
                ..
            } => {
                if let Some(InputSource::Delegation { agent, request }) = self
                    .agent(address)?
                    .inbox
                    .iter()
                    .find(|entry| &entry.input.command_id == input_command_id)
                    .map(|entry| &entry.input.source)
                {
                    let assignment = AgentAssignment {
                        sender: agent.clone(),
                        request: request.clone(),
                    };
                    if !self.awaits_result(&assignment, address) {
                        return Ok(wake);
                    }
                    let input = assignment.result(
                        address,
                        DelegationStatus::Withdrawn,
                        "Request withdrawn.",
                    );
                    wake.push(input.target.clone());
                    self.deliver(event, ts, String::new(), input, vec![])?;
                }
                return Ok(wake);
            }
            _ => return Ok(wake),
        };
        let owner = self.agent_mut(address)?;
        // Closing the originating Turn releases optional dependencies. A child
        // keeps its own durable result even when its sender has already moved on.
        owner.waiting_for = None;
        // An interrupt or history switch retires requests here. A later
        // cancellation or settlement cannot recreate a cleared dependency.
        let keep_stopped = matches!(
            record,
            Record::AgentStopped {
                mode: StopMode::Cancel,
                ..
            } | Record::TurnSettled {
                status: AgentStatus::Stopped,
                ..
            }
        );
        if !keep_stopped {
            owner.snapshot.pending_delegations.clear();
        }
        let mut released = Vec::new();
        owner.inbox.retain(|entry| {
            if !keep_stopped
                && entry.accepted_turn.is_none()
                && matches!(entry.input.source, InputSource::Result { .. })
            {
                released.push(entry.input.command_id.clone());
                return false;
            }
            true
        });
        if !released.is_empty() {
            owner.update_inbox();
        }
        let assignment = owner.snapshot.assignment.take();
        owner.snapshot.assignment_task = None;
        let mut cancelled = Vec::new();
        if cancel_queue {
            owner.inbox.retain(|entry| {
                if let InputSource::Delegation { agent, request } = &entry.input.source {
                    // A retry stages previously admitted work in the inbox too.
                    // Its assignment either settles above or already has a result.
                    if entry.accepted_turn.is_none() {
                        cancelled.push(AgentAssignment {
                            sender: agent.clone(),
                            request: request.clone(),
                        });
                    }
                    false
                } else {
                    true
                }
            });
            owner.update_inbox();
        }
        let stopped = |text: &str| match record {
            Record::AgentStopped { stop_source, .. } => {
                format!("{text} Stop source: {}.", stop_source.as_str())
            }
            _ => text.to_string(),
        };
        for id in released {
            self.deliveries.insert(id, InputStatus::Withdrawn);
        }
        if let Some(assignment) =
            assignment.filter(|assignment| self.awaits_result(assignment, address))
        {
            let input = assignment.result(address, status, stopped(text));
            wake.push(input.target.clone());
            self.deliver(
                event,
                ts,
                String::new(),
                input,
                output.into_iter().collect(),
            )?;
        }
        for queued in cancelled {
            self.deliveries
                .insert(queued.request.clone(), InputStatus::Withdrawn);
            if !self.awaits_result(&queued, address) {
                continue;
            }
            let input = queued.result(
                address,
                DelegationStatus::Cancelled,
                stopped("Recipient stopped before accepting the task."),
            );
            wake.push(input.target.clone());
            self.deliver(event, ts, String::new(), input, vec![])?;
        }
        Ok(wake)
    }
}

impl AgentAssignment {
    fn result(self, address: &str, status: DelegationStatus, text: impl Into<String>) -> Input {
        let mut input = Input::new(
            format!("{RESULT_PREFIX}{}", self.request),
            self.sender,
            text,
        );
        input.source = InputSource::Result {
            agent: address.into(),
            request: self.request,
            status,
        };
        input.timing = InputTiming::NextStep;
        input
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{Action, AgentConfig, Harness, SessionOptions, Turn};

    #[tokio::test]
    async fn delegation_only_titles_a_new_agent_and_binds_the_title_to_its_receipt() {
        #[derive(Debug)]
        struct Answer;

        impl Harness for Answer {
            fn next(&self, _: &Turn<'_>) -> Result<Action> {
                Ok(Action::Deliver("done".into()))
            }
        }

        let root = tempfile::tempdir().unwrap();
        let mut options =
            SessionOptions::new(root.path(), root.path(), crate::config::test_config())
                .with_harness("worker", Arc::new(Answer));
        let session = Session::open(options.clone()).await.unwrap();
        options.session_id = Some(session.id().into());
        let (_, turn) = session.begin_test_turn("sender");
        let task = |id: &str, text: &str| Input {
            source: InputSource::Delegation {
                agent: "sender".into(),
                request: id.into(),
            },
            timing: InputTiming::NextTurn,
            ..Input::new(id, "worker", text)
        };
        let create = |session: &Session, title: &str| {
            session.delegate_from_tool(
                task("first", "find the cause"),
                &[],
                turn,
                Some(AgentConfig::default()),
                Some(title.into()),
            )
        };
        assert!(matches!(
            create(&session, " "),
            Err(Error::InvalidArgument(_))
        ));
        let receipt = create(&session, "故障排查").unwrap();
        let first = session.wait_for_agent("worker").await.unwrap();
        assert_eq!(first.status, AgentStatus::Idle);
        assert_eq!(first.creation_event_id, receipt.event_id);
        assert_eq!(first.title.as_deref(), Some("故障排查"));
        assert_eq!(first.assignment_task, None);

        let next = task("next", "verify the fix");
        assert!(matches!(
            session.delegate_from_tool(next.clone(), &[], turn, None, Some("other".into())),
            Err(Error::InvalidArgument(_))
        ));
        session
            .delegate_from_tool(next, &[], turn, None, None)
            .unwrap();
        let second = session.wait_for_agent("worker").await.unwrap();
        assert_eq!(second.status, AgentStatus::Idle);
        assert_eq!(second.title, first.title);
        assert_eq!(second.admitted_task.as_deref(), Some("verify the fix"));
        assert_eq!(second.assignment_task, None);
        session.close().await.unwrap();

        let session = Session::open(options).await.unwrap();
        assert_eq!(session.agent("worker").unwrap().title, first.title);
        session
            .rename_agent("rename", "worker", "检查修复")
            .unwrap();
        let before = session.agent_with_cursor("worker").unwrap();
        assert_eq!(create(&session, "故障排查").unwrap(), receipt);
        assert!(matches!(
            create(&session, "检查修复"),
            Err(Error::CommandConflict(_))
        ));
        assert_eq!(before, session.agent_with_cursor("worker").unwrap());
        session.close().await.unwrap();
    }
}
