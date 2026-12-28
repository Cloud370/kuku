use crate::execution::OutputReference;
use crate::tool::builtin::run_command::output::validate_output_id;
use crate::{Error, Result};

use super::jobs::JOB_DELIVERY_PREFIX;
use super::record::{Record, State, fingerprint};
use super::{
    AgentConfig, AgentStatus, Input, InputSource, InputStatus, MAX_INPUT_VALUES, Receipt, Session,
};

/// Progress and result of the Turn that first accepted an input.
/// Several receipts can share a Turn, including inputs admitted between Steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputOutcome {
    /// The delivery has no Turn yet.
    Queued,
    /// The delivery was withdrawn or replaced.
    Withdrawn,
    /// The Turn is open and can continue working.
    Accepted {
        /// Durable Turn identity.
        turn: u64,
    },
    /// The same Turn can resume after a reply or approval.
    Waiting {
        /// Durable Turn identity.
        turn: u64,
    },
    /// The Turn delivered its answer.
    Completed {
        /// Durable Turn identity.
        turn: u64,
        /// Answer committed by this Turn, if any.
        output: Option<String>,
    },
    /// The Turn was stopped.
    Stopped {
        /// Durable Turn identity.
        turn: u64,
    },
    /// The Turn failed or was interrupted before settlement.
    Interrupted {
        /// Durable Turn identity.
        turn: u64,
        /// Failure reported for this Turn, when available.
        error: Option<String>,
    },
}

impl Session {
    /// Resolve a delivery receipt in this Session without advancing any work.
    /// Rewinding a message preserves the first Turn's committed outcome.
    ///
    /// Returns an error for a mismatched or non-input receipt, or if the
    /// indexed settlement cannot be read from the journal.
    pub fn input_outcome(&self, receipt: &Receipt) -> Result<InputOutcome> {
        self.input_progress(receipt).map(|(outcome, _)| outcome)
    }

    // Read the worker epoch with the admission so a waiter cannot attach to a later Turn.
    fn input_progress(&self, receipt: &Receipt) -> Result<(InputOutcome, Option<u64>)> {
        let state = self.inner.state.lock().unwrap();
        let id = &receipt.command_id;
        let &status = state
            .commands
            .get(id)
            .filter(|(_, committed)| committed == receipt)
            .and_then(|_| state.deliveries.get(id))
            .ok_or_else(|| Error::InvalidArgument(format!("invalid input receipt for '{id}'")))?;
        if status == InputStatus::Queued {
            return Ok((InputOutcome::Queued, None));
        }
        // A rewind can retire an interrupted input from the retry queue after settlement.
        let turn = state.input_turns.get(id).copied();
        let end = turn.and_then(|turn| state.turns.end_event_id(&receipt.agent, turn));
        if status == InputStatus::Withdrawn && end.is_none() {
            return Ok((InputOutcome::Withdrawn, None));
        }
        let turn = turn.ok_or_else(|| {
            Error::InvalidEventStream(format!("accepted input '{id}' has no Turn"))
        })?;
        let Some(end) = end else {
            return state.open_input_outcome(&receipt.agent, turn);
        };
        drop(state);

        // The index keeps only the cursor. Read the answer once, outside the state lock.
        let invalid =
            || Error::InvalidEventStream(format!("invalid settlement {end} for Turn {turn}"));
        let event = self
            .events(end.saturating_sub(1), 1)?
            .pop()
            .filter(|event| event.id == end)
            .ok_or_else(invalid)?;
        let outcome = match Record::from_event(&event)? {
            Some(Record::TurnSettled {
                address,
                turn: Some(settled),
                status,
                output,
                error,
                ..
            }) if address == receipt.agent && settled == turn => match status {
                AgentStatus::Idle => InputOutcome::Completed { turn, output },
                AgentStatus::Stopped => InputOutcome::Stopped { turn },
                AgentStatus::Interrupted => InputOutcome::Interrupted { turn, error },
                AgentStatus::Running | AgentStatus::Waiting => return Err(invalid()),
            },
            Some(Record::AgentStopped {
                address,
                interruption: Some(stop),
                ..
            }) if address == receipt.agent && stop.turn == Some(turn) => {
                InputOutcome::Stopped { turn }
            }
            _ => return Err(invalid()),
        };
        Ok((outcome, None))
    }

    /// Wait through queueing and admission until this input is withdrawn, its
    /// Turn waits or ends, or the Session closes. Closing returns the last known
    /// outcome. Call again after a reply to follow the same Turn.
    ///
    /// This never activates the recipient. Dropping the future only stops
    /// waiting. Receipt and journal errors propagate as in [`Self::input_outcome`].
    /// An active worker exiting without pausing or settling the Turn is an error.
    pub async fn wait_for_input(&self, receipt: &Receipt) -> Result<InputOutcome> {
        let mut worker = None;
        let mut exited = None;
        loop {
            let notified = self
                .inner
                .writer
                .lock()
                .unwrap()
                .as_ref()
                .map(|writer| writer.changed().notified_owned());
            let Some(notified) = notified else {
                return self.input_outcome(receipt);
            };
            // Register before reading state so a racing commit or close wakes us.
            tokio::pin!(notified);
            notified.as_mut().enable();
            self.ensure_journal_healthy()?;
            let epoch = match self.input_progress(receipt)? {
                (InputOutcome::Accepted { .. }, Some(epoch)) => epoch,
                (InputOutcome::Queued | InputOutcome::Accepted { .. }, None) => {
                    notified.await;
                    continue;
                }
                (outcome, _) => return Ok(outcome),
            };
            // A pause, resume or settlement may race the worker's exit. Only report
            // failure if this receipt still needs the same worker after rereading state.
            if let Some((finished, error)) = exited.take()
                && finished == epoch
            {
                return Err(error);
            }
            if worker.as_ref().is_none_or(|(tracked, _)| *tracked != epoch) {
                worker = self
                    .inner
                    .workers
                    .lock()
                    .unwrap()
                    .get(&epoch)
                    .map(|worker| (epoch, worker.done.clone()));
            }
            let failure = if let Some((_, done)) = &mut worker {
                tokio::select! {
                    biased;
                    () = &mut notified => continue,
                    _ = done.changed() => done.borrow().clone().and_then(std::result::Result::err),
                }
            } else {
                None
            };
            let message = failure.unwrap_or_else(|| {
                format!("agent worker {epoch} ended without pausing or settling its Turn")
            });
            exited = Some((epoch, Error::InvalidEventStream(message)));
        }
    }

    /// Find a committed command receipt without accepting or activating work.
    pub fn receipt(&self, command_id: &str) -> Result<Option<Receipt>> {
        validate_receipt_key(command_id)?;
        Ok(self
            .inner
            .state
            .lock()
            .unwrap()
            .commands
            .get(command_id)
            .map(|(_, receipt)| receipt.clone()))
    }

    /// Verify an agent creation receipt against the original requested configuration.
    pub fn create_agent_receipt(
        &self,
        command_id: &str,
        address: &str,
        config: &AgentConfig,
    ) -> Result<Option<Receipt>> {
        validate_key(command_id)?;
        validate_address(address)?;
        let digest = fingerprint(&("create_agent", address, config))?;
        self.inner.state.lock().unwrap().retry(command_id, &digest)
    }

    /// Verify an agent configuration receipt against the original requested configuration.
    pub fn configure_agent_receipt(
        &self,
        command_id: &str,
        address: &str,
        config: &AgentConfig,
    ) -> Result<Option<Receipt>> {
        validate_key(command_id)?;
        validate_address(address)?;
        let digest = fingerprint(&("configure_agent", address, config))?;
        self.inner.state.lock().unwrap().retry(command_id, &digest)
    }

    /// Verify a delivered input's receipt without committing or activating work.
    pub fn input_receipt(&self, input: &Input) -> Result<Option<Receipt>> {
        self.input_receipt_with_values(input, &[])
    }

    /// Verify a delivered input and its exact output references against a committed receipt.
    pub fn input_receipt_with_values(
        &self,
        input: &Input,
        values: &[OutputReference],
    ) -> Result<Option<Receipt>> {
        let digest = input_fingerprint_with_values(input, values)?;
        self.inner
            .state
            .lock()
            .unwrap()
            .retry(&input.command_id, &digest)
    }

    /// Verify a replacement input and its original message against a committed receipt.
    pub fn edited_input_receipt(
        &self,
        input: &Input,
        values: &[OutputReference],
        original_message: u64,
    ) -> Result<Option<Receipt>> {
        let digest = edited_input_fingerprint(input, values, original_message)?;
        self.inner
            .state
            .lock()
            .unwrap()
            .retry(&input.command_id, &digest)
    }

    /// Verify an authorization reply receipt without committing or resuming its action.
    pub fn reply_permission_receipt(
        &self,
        command_id: &str,
        address: &str,
        request_id: &str,
        allow: bool,
    ) -> Result<Option<Receipt>> {
        let digest = permission_fingerprint(command_id, address, request_id, allow)?;
        self.inner.state.lock().unwrap().retry(command_id, &digest)
    }

    /// Verify a question reply receipt without committing or activating input.
    pub fn reply_question_receipt(
        &self,
        command_id: &str,
        address: &str,
        request_id: &str,
        text: &str,
    ) -> Result<Option<Receipt>> {
        let digest = question_fingerprint(command_id, address, request_id, text)?;
        self.inner.state.lock().unwrap().retry(command_id, &digest)
    }
}

impl State {
    fn open_input_outcome(&self, address: &str, turn: u64) -> Result<(InputOutcome, Option<u64>)> {
        let agent = self.agent(address)?;
        // Recovery can leave a Turn without a settlement. Never borrow a later
        // Turn's wait or failure when the original work has been superseded.
        if agent.snapshot.turn != Some(turn) || !agent.continuing_turn() {
            return Ok((InputOutcome::Interrupted { turn, error: None }, None));
        }
        let outcome = match agent.snapshot.status {
            AgentStatus::Interrupted => InputOutcome::Interrupted {
                turn,
                error: agent.snapshot.last_error.clone(),
            },
            AgentStatus::Stopped => InputOutcome::Stopped { turn },
            AgentStatus::Waiting => InputOutcome::Waiting { turn },
            AgentStatus::Running
                if self.script_permissions.values().any(|request| {
                    request.turn == turn
                        && request.conversation.as_str() == address
                        && (self
                            .jobs
                            .foreground(address, turn)
                            .is_some_and(|job| job.tool_call_id == request.tool_call_id)
                            || !self
                                .jobs
                                .capture_active(address, turn, &request.tool_call_id))
                }) =>
            {
                InputOutcome::Waiting { turn }
            }
            AgentStatus::Idle | AgentStatus::Running => InputOutcome::Accepted { turn },
        };
        let epoch = if self.closing {
            None
        } else {
            agent.active_epoch
        };
        Ok((outcome, epoch))
    }
}

pub(super) fn input_fingerprint(input: &Input) -> Result<String> {
    input_fingerprint_with_values(input, &[])
}

pub(super) fn input_fingerprint_with_values(
    input: &Input,
    values: &[OutputReference],
) -> Result<String> {
    validate_key(&input.command_id)?;
    validate_address(&input.target)?;
    if let Some(skill) = &input.bootstrap_skill {
        if !crate::skill::loader::is_valid_skill_name(skill) {
            return Err(Error::InvalidArgument(format!(
                "invalid skill name '{skill}'"
            )));
        }
    }
    if input.text.len() > 262_144 {
        return Err(Error::InvalidArgument(
            "input exceeds the supported byte limit".into(),
        ));
    }
    let identity = match &input.source {
        InputSource::User
        | InputSource::QuestionReply { .. }
        | InputSource::QuestionDefault { .. } => "",
        InputSource::Host(identity)
        | InputSource::Agent(identity)
        | InputSource::Job(identity)
        | InputSource::Delegation {
            agent: identity, ..
        }
        | InputSource::Result {
            agent: identity, ..
        }
        | InputSource::External(identity) => identity.as_str(),
    };
    if identity.len() > 256
        || input
            .correlation
            .as_ref()
            .is_some_and(|value| value.len() > 256)
    {
        return Err(Error::InvalidArgument(
            "input source or correlation exceeds 256 bytes".into(),
        ));
    }
    if values.is_empty() {
        return fingerprint(&("send", input));
    }
    if values.len() > MAX_INPUT_VALUES {
        return Err(Error::InvalidArgument(format!(
            "input can attach at most {MAX_INPUT_VALUES} outputs"
        )));
    }
    for reference in values {
        validate_output_id(&reference.id)
            .map_err(|error| Error::InvalidArgument(error.to_string()))?;
    }
    fingerprint(&("send", input, values))
}

pub(super) fn edited_input_fingerprint(
    input: &Input,
    values: &[OutputReference],
    original_message: u64,
) -> Result<String> {
    let delivery = input_fingerprint_with_values(input, values)?;
    fingerprint(&("send_edited", original_message, delivery))
}

pub(super) fn permission_fingerprint(
    command_id: &str,
    address: &str,
    request_id: &str,
    allow: bool,
) -> Result<String> {
    validate_reply(command_id, address, request_id)?;
    fingerprint(&("reply_permission", address, request_id, allow))
}

pub(super) fn question_fingerprint(
    command_id: &str,
    address: &str,
    request_id: &str,
    text: &str,
) -> Result<String> {
    validate_reply(command_id, address, request_id)?;
    if text.len() > 262_144 {
        return Err(Error::InvalidArgument(
            "question reply exceeds the supported byte limit".into(),
        ));
    }
    fingerprint(&("reply_question", address, request_id, text))
}

fn validate_reply(command_id: &str, address: &str, request_id: &str) -> Result<()> {
    validate_key(command_id)?;
    validate_address(address)?;
    if request_id.is_empty() || request_id.len() > 262_144 {
        return Err(Error::InvalidArgument(
            "request identity is empty or exceeds its supported byte limit".into(),
        ));
    }
    Ok(())
}

// A reader can look up Runtime deliveries. Only writers must avoid reserved IDs.
pub(super) fn validate_receipt_key(key: &str) -> Result<()> {
    if key.is_empty() || key.len() > 128 {
        return Err(Error::InvalidArgument(
            "command identity must contain 1..=128 bytes".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_key(key: &str) -> Result<()> {
    validate_receipt_key(key)?;
    if key.starts_with(super::questions::DEFAULT_PREFIX) {
        return Err(Error::InvalidArgument(
            "command identity is reserved for question defaults".into(),
        ));
    }
    if key.starts_with(super::delegation::RESULT_PREFIX) {
        return Err(Error::InvalidArgument(
            "command identity is reserved for delegation results".into(),
        ));
    }
    if key.starts_with(JOB_DELIVERY_PREFIX) {
        return Err(Error::InvalidArgument(
            "command identity is reserved for Job completion".into(),
        ));
    }
    Ok(())
}

pub(super) fn validate_address(address: &str) -> Result<()> {
    crate::conversation::address::validate_address(address).map_err(Error::InvalidArgument)
}
