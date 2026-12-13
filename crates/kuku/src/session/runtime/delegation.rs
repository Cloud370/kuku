//! A request is admitted by one worker. Its terminal record also delivers its reply.
//! Reducing that record on replay rebuilds the same inbox without scheduling a worker.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::record::{Record, State, StopMode};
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

impl Session {
    pub(crate) fn delegate_from_tool(
        &self,
        input: Input,
        values: &[OutputReference],
        turn: u64,
        create: Option<super::AgentConfig>,
    ) -> Result<Receipt> {
        self.send_input(input, create, values, None, Some(turn))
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

    pub(crate) fn has_pending_delegations(&self, address: &str) -> Result<bool> {
        let state = self.inner.state.lock().unwrap();
        Ok(!state
            .agent(address)?
            .snapshot
            .pending_delegations
            .is_empty())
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
            if agent.snapshot.assignment.is_none() || agent.snapshot.question.is_some() {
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
                // A prompt answer may already be queued when the question's turn settles.
                if *status == AgentStatus::Idle
                    && (turn.is_none() || self.agent(address)?.last_question_turn == *turn)
                {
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
            Record::HistoryJump { address, .. }
            | Record::MessageRewind {
                address,
                abandoned_turn: Some(_),
                ..
            } => (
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
        if status != DelegationStatus::Completed {
            owner.snapshot.pending_delegations.clear();
        }
        let assignment = owner.snapshot.assignment.take();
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
        if let Some(assignment) = assignment {
            let input = assignment.result(address, status, text);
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
            let input = queued.result(
                address,
                DelegationStatus::Cancelled,
                "Recipient stopped before accepting the task.",
            );
            wake.push(input.target.clone());
            self.deliver(event, ts, String::new(), input, vec![])?;
        }
        Ok(wake)
    }
}

impl AgentAssignment {
    fn result(self, address: &str, status: DelegationStatus, text: &str) -> Input {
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
