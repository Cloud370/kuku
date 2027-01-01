use crate::execution::OutputReference;
use crate::tool::builtin::run_command::output::validate_output_id;
use crate::{Error, Result};

use super::jobs::JOB_DELIVERY_PREFIX;
use super::record::{InputWait, Record, State, fingerprint};
use super::{
    AgentConfig, AgentStatus, ApprovalKind, Input, InputSource, InputStatus, MAX_AGENT_TITLE_CHARS,
    MAX_INPUT_VALUES, Receipt, Session,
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

/// One action available to the host on the current foreground dependency chain.
/// A snapshot only. Replies and wakeups are checked again against their exact IDs.
#[derive(Debug)]
pub enum ForegroundWait {
    /// Review the precise tool action, including a foreground script's inner action.
    Permission(Box<super::PendingApproval>),
    /// A required question blocking the current execution.
    Question {
        /// Reply to this request even when an earlier Turn asked it.
        request: super::QuestionRequest,
        /// Target this execution if the user declines and the host cancels the wait.
        execution_id: u64,
    },
    /// A matching delivery can start after the host reserves capacity.
    Wake(Receipt),
    /// Manual recovery or an unrelated assignment is blocking progress.
    Blocked,
}

impl Session {
    /// Find the next actionable wait without activating anything. Use this when
    /// a user follows one Agent, not to service unrelated Agents or detached Jobs.
    /// If no decision is due, wait for a new committed event before checking again.
    pub fn foreground_wait(&self, address: &str) -> Result<Option<ForegroundWait>> {
        let state = self.inner.state.lock().unwrap();
        let options = &self.inner.options;
        let mut agent = state.agent(address)?;
        // Only follow the request the sender actually awaits. A target can be
        // processing an unrelated request, even one from the same sender.
        for _ in 0..state.agents.len() {
            let snapshot = &agent.snapshot;
            if snapshot.resume_blocked
                || snapshot.job_needing_review().is_some()
                || agent.external_harness && !options.harnesses.contains_key(&snapshot.address)
            {
                return Ok(Some(ForegroundWait::Blocked));
            }
            let approval = agent
                .pending_permission()
                .map(|request| state.pending_approval(ApprovalKind::Tool, request))
                .or_else(|| {
                    let request =
                        state.foreground_script_permission(&snapshot.address, snapshot.turn?)?;
                    Some(state.pending_approval(ApprovalKind::Script, request))
                });
            if let Some(approval) = approval {
                return Ok(Some(ForegroundWait::Permission(Box::new(approval))));
            }
            if snapshot.status != AgentStatus::Waiting {
                return Ok(None);
            }
            if let Some(receipt) = agent.pending_wake(&state, Some(options), None) {
                if agent.blocked_input(&state, &options.limits).is_some() {
                    return Ok(Some(ForegroundWait::Blocked));
                }
                return Ok(Some(ForegroundWait::Wake(receipt.clone())));
            }
            match agent.waiting_for.as_ref().map(|wait| &wait.reason) {
                Some(InputWait::Delegation(request)) => {
                    let Some(target) = snapshot.pending_delegations.get(request) else {
                        return Ok(None);
                    };
                    agent = state.agent(target)?;
                    // A crash can leave a matching assignment interrupted or
                    // idle just after an approval was saved. Both need explicit
                    // recovery before a worker can produce another event.
                    if !matches!(
                        agent.snapshot.status,
                        AgentStatus::Running | AgentStatus::Waiting
                    ) {
                        return Ok(Some(ForegroundWait::Blocked));
                    }
                    if !agent
                        .snapshot
                        .assignment
                        .as_ref()
                        .is_some_and(|assignment| {
                            assignment.sender == snapshot.address && &assignment.request == request
                        })
                    {
                        return Ok((agent.snapshot.status != AgentStatus::Running)
                            .then_some(ForegroundWait::Blocked));
                    }
                }
                Some(InputWait::Question) => {
                    let Some(request) = agent.required_question() else {
                        return Ok(None);
                    };
                    let execution_id = snapshot.execution_id.ok_or_else(|| {
                        Error::InvalidEventStream("question wait has no execution".into())
                    })?;
                    return Ok(Some(ForegroundWait::Question {
                        request: request.clone(),
                        execution_id,
                    }));
                }
                None => return Ok(None),
            }
        }
        Ok(Some(ForegroundWait::Blocked))
    }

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

    /// Verify a [`Self::create_agent`] receipt against the original requested configuration.
    pub fn create_agent_receipt(
        &self,
        command_id: &str,
        address: &str,
        config: &AgentConfig,
    ) -> Result<Option<Receipt>> {
        self.create_agent_receipt_with_title(command_id, address, config, None)
    }

    /// Verify creation against the original configuration and title, independent of later changes.
    pub fn create_agent_receipt_with_title(
        &self,
        command_id: &str,
        address: &str,
        config: &AgentConfig,
        title: Option<&str>,
    ) -> Result<Option<Receipt>> {
        let digest = create_agent_fingerprint(command_id, address, config, title)?;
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
        reply: impl Into<crate::permission::PermissionReply>,
    ) -> Result<Option<Receipt>> {
        let digest = permission_fingerprint(command_id, address, request_id, reply.into())?;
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
        self.reply_question_receipt_with_channel(command_id, address, request_id, text, None)
    }

    /// Verify the exact reply, including the submitting client, without resuming the Agent.
    pub fn reply_question_receipt_with_channel(
        &self,
        command_id: &str,
        address: &str,
        request_id: &str,
        text: &str,
        channel: Option<&str>,
    ) -> Result<Option<Receipt>> {
        let digest = question_fingerprint(command_id, address, request_id, text, channel)?;
        self.inner.state.lock().unwrap().retry(command_id, &digest)
    }
}

impl State {
    fn foreground_script_permission(
        &self,
        address: &str,
        turn: u64,
    ) -> Option<&crate::PermissionRequest> {
        self.script_permissions.values().find(|request| {
            request.turn == turn
                && request.conversation.as_str() == address
                && self.approval_context(request).1
        })
    }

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
            AgentStatus::Running if self.foreground_script_permission(address, turn).is_some() => {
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

pub(super) fn create_agent_fingerprint(
    command_id: &str,
    address: &str,
    config: &AgentConfig,
    title: Option<&str>,
) -> Result<String> {
    validate_key(command_id)?;
    validate_address(address)?;
    if let Some(title) = title {
        validate_agent_title(title)?;
    }
    fingerprint(&("create_agent", address, config, title))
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
    validate_input_channel(&input.source, input.channel.as_deref())?;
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
        InputSource::User | InputSource::QuestionReply { .. } => "",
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
    // The binding is a Session fact, not part of the caller's original
    // delivery. A draft read from the journal can already carry one.
    let mut original;
    let input = if input
        .images
        .iter()
        .any(|image| image.source_workspace_hash.is_some())
    {
        original = input.clone();
        for image in &mut original.images {
            image.source_workspace_hash = None;
        }
        &original
    } else {
        input
    };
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

pub(super) fn validate_input_channel(source: &InputSource, channel: Option<&str>) -> Result<()> {
    if let Some(channel) = channel {
        if !matches!(
            source,
            InputSource::User | InputSource::QuestionReply { .. }
        ) {
            return Err(Error::InvalidArgument(
                "only user messages and question replies may specify an input channel".into(),
            ));
        }
        Input::validate_channel(channel)?;
    }
    Ok(())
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
    reply: crate::permission::PermissionReply,
) -> Result<String> {
    validate_reply(command_id, address, request_id)?;
    match reply.approval_issue {
        None => fingerprint(&("reply_permission", address, request_id, reply.allow)),
        Some(issue) => fingerprint(&("reply_permission", address, request_id, issue)),
    }
}

pub(super) fn question_fingerprint(
    command_id: &str,
    address: &str,
    request_id: &str,
    text: &str,
    channel: Option<&str>,
) -> Result<String> {
    validate_reply(command_id, address, request_id)?;
    if let Some(channel) = channel {
        Input::validate_channel(channel)?;
    }
    if text.len() > 262_144 {
        return Err(Error::InvalidArgument(
            "question reply exceeds the supported byte limit".into(),
        ));
    }
    fingerprint(&("reply_question", address, request_id, text, channel))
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

pub(crate) fn validate_agent_title(title: &str) -> Result<()> {
    if title.chars().nth(MAX_AGENT_TITLE_CHARS).is_some()
        || title.trim().is_empty()
        || title
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        return Err(Error::InvalidArgument(format!(
            "Agent title must be a nonblank single line of at most {MAX_AGENT_TITLE_CHARS} characters without control characters"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SessionOptions;

    #[tokio::test]
    async fn agent_titles_are_validated_and_bound_to_the_original_receipts() {
        let root = tempfile::tempdir().unwrap();
        let mut options = SessionOptions::new(
            root.path(),
            root.path().join("data"),
            crate::config::test_config(),
        );
        let session = Session::open(options.clone()).await.unwrap();
        options.session_id = Some(session.id().into());
        let config = AgentConfig::default();
        session
            .create_agent("plain", "main", config.clone())
            .unwrap();
        assert_eq!(session.agent("main").unwrap().title, None);
        let create = |session: &Session, title: &str| {
            session.create_agent_with_title("new", "review", config.clone(), Some(title.into()))
        };
        let limit = "审".repeat(MAX_AGENT_TITLE_CHARS);
        for invalid in [
            "",
            " \u{3000}",
            "\nheading",
            "line\u{2028}break",
            "trailing\t",
            "escape\u{1b}",
            &format!("{limit}查"),
        ] {
            assert!(matches!(
                create(&session, invalid),
                Err(Error::InvalidArgument(_))
            ));
            assert!(matches!(
                session.rename_agent("invalid", "main", invalid),
                Err(Error::InvalidArgument(_))
            ));
        }
        assert!(session.receipt("invalid").unwrap().is_none());
        assert!(session.receipt("new").unwrap().is_none());

        let created = create(&session, &limit).unwrap();
        let mut expected = session.agent("review").unwrap();
        assert_eq!(expected.title.as_deref(), Some(limit.as_str()));
        let renamed = session
            .rename_agent("rename", "review", "代码审查")
            .unwrap();
        let latest = session
            .rename_agent("latest", "review", "审查 SDK")
            .unwrap();
        expected.title = Some("审查 SDK".into());
        assert_eq!(
            session.agent_with_cursor("review").unwrap(),
            (expected, latest.event_id)
        );
        drop(session);

        let session = Session::open(options).await.unwrap();
        let before = session.agent_with_cursor("review").unwrap();
        assert_eq!(before.0.title.as_deref(), Some("审查 SDK"));
        assert_eq!(create(&session, &limit).unwrap(), created);
        assert_eq!(
            session
                .create_agent_receipt_with_title("new", "review", &config, Some(&limit))
                .unwrap(),
            Some(created)
        );
        assert_eq!(
            session
                .rename_agent("rename", "review", "代码审查")
                .unwrap(),
            renamed
        );
        assert!(matches!(
            session.create_agent_receipt("new", "review", &config),
            Err(Error::CommandConflict(_))
        ));
        assert!(matches!(
            create(&session, "审查 SDK"),
            Err(Error::CommandConflict(_))
        ));
        assert!(matches!(
            session.rename_agent("rename", "review", "审查 SDK"),
            Err(Error::CommandConflict(_))
        ));
        assert!(matches!(
            session.rename_agent("rename", "main", "代码审查"),
            Err(Error::CommandConflict(_))
        ));
        assert_eq!(before, session.agent_with_cursor("review").unwrap());
        session.close().await.unwrap();
    }
}
