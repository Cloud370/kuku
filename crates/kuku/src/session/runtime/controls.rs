use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::context::revert::RewindVisibility;
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::{Error, Result};

use super::jobs::await_job_cleanup;
use super::receipts::{validate_address, validate_key};
use super::record::{
    AgentState, Command, InterruptedExecution, Record, State, StopMode, fingerprint, timestamp,
};
use super::{AgentStatus, InputStatus, Receipt, Session, Withdrawal, ensure_open};

struct CancelledTurn {
    cancellable: Vec<(String, &'static str)>,
    blocked: Option<(String, String)>,
    started: bool,
    terminal: bool,
    stop_event_id: Option<u64>,
    stop_source: Option<crate::StopSource>,
}

impl CancelledTurn {
    fn check_blocked(&self, address: &str, turn: u64) -> Result<()> {
        if let Some((id, tool)) = &self.blocked {
            return Err(Error::InterruptedOpenTool(format!(
                "agent '{address}' tool {tool} ({id}) from turn {turn} has no confirmed result after cancellation"
            )));
        }
        Ok(())
    }
}

pub(super) fn refresh_cancelled_turn_blocker(
    events_path: &Path,
    address: &str,
    agent: &mut AgentState,
    through: u64,
    recovering_scripts: Option<&BTreeSet<(u64, String, String)>>,
) -> Result<()> {
    if agent.snapshot.status == AgentStatus::Interrupted && agent.permission_reply.is_none() {
        let turn = EventStore::latest_agent_turn(events_path, address)?;
        let blocker = match turn.filter(|turn| *turn <= through) {
            Some(turn) => {
                Session::cancelled_turn(events_path, address, turn, through, recovering_scripts)?
                    .check_blocked(address, turn)
                    .err()
            }
            None => None,
        };
        if let Some(error) = blocker {
            agent.snapshot.resume_blocked = true;
            agent.snapshot.last_error = Some(error.to_string());
        } else if agent.snapshot.resume_blocked {
            // A confirmed result supersedes a recorded blocker on reattach.
            agent.snapshot.resume_blocked = false;
            agent.snapshot.last_error = None;
        }
    }
    Ok(())
}

impl Session {
    /// Hide a committed user message and the following visible history for one Agent.
    ///
    /// Optional file restoration requires verified built-in write_file and edit_file records.
    /// Use a settled Turn preview for explicit review of the file plan before applying it.
    pub fn rewind_message(
        &self,
        command_id: &str,
        address: &str,
        target_event_id: u64,
        expected_text: &str,
        restore_files: bool,
    ) -> Result<(Receipt, Vec<String>)> {
        self.rewind_message_inner(
            command_id,
            address,
            target_event_id,
            Some(expected_text),
            restore_files,
        )
    }

    /// Rewind from a durable user message, pausing the selected execution if needed.
    /// The receipt identifies the branch change. A supplied message must match
    /// the stored text. File restoration requires a settled workspace.
    pub async fn rewind_message_command(
        &self,
        command_id: &str,
        address: &str,
        target_event_id: u64,
        expected_text: Option<&str>,
        restore_files: bool,
    ) -> Result<(Receipt, Vec<String>)> {
        if !restore_files {
            let command = command(
                command_id,
                address,
                &(
                    "rewind_message",
                    address,
                    target_event_id,
                    expected_text,
                    restore_files,
                ),
            )?;
            let execution = {
                let state = self.inner.state.lock().unwrap();
                ensure_open(&state)?;
                if let Some(receipt) = state.retry(command_id, &command.fingerprint)? {
                    return Ok((
                        receipt,
                        state
                            .message_rewind_warnings
                            .get(command_id)
                            .cloned()
                            .unwrap_or_default(),
                    ));
                }
                let store = EventStore::open(self.events_path())?;
                let (_, controls) = store.rewind_facts(address, target_event_id)?;
                rewind_target(
                    &store,
                    address,
                    target_event_id,
                    expected_text,
                    &RewindVisibility::new(&controls),
                )?;
                let agent = state.agent(address)?;
                agent.snapshot.execution_id.filter(|_| {
                    matches!(
                        agent.snapshot.status,
                        AgentStatus::Running | AgentStatus::Waiting
                    )
                })
            };
            self.pause_for_history_switch(address, execution).await?;
        }
        self.rewind_message_inner(
            command_id,
            address,
            target_event_id,
            expected_text,
            restore_files,
        )
    }

    fn rewind_message_inner(
        &self,
        command_id: &str,
        address: &str,
        target_event_id: u64,
        expected_text: Option<&str>,
        restore_files: bool,
    ) -> Result<(Receipt, Vec<String>)> {
        let command = command(
            command_id,
            address,
            &(
                "rewind_message",
                address,
                target_event_id,
                expected_text,
                restore_files,
            ),
        )?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &command.fingerprint)? {
            return Ok((
                receipt,
                state
                    .message_rewind_warnings
                    .get(command_id)
                    .cloned()
                    .unwrap_or_default(),
            ));
        }
        let store = EventStore::open(self.events_path())?;
        let (after, controls) = store.rewind_facts(address, target_event_id)?;
        let visibility = RewindVisibility::new(&controls);
        let turn = rewind_target(&store, address, target_event_id, expected_text, &visibility)?;

        let (removed_input_ids, abandoned_turn) =
            self.validate_message_rewind(&state, address, after, target_event_id, &visibility)?;
        if restore_files
            && (state.jobs.has_active()
                || state.agents.iter().any(|(candidate, agent)| {
                    if candidate == address {
                        rewind_blocked_except(agent, &removed_input_ids)
                    } else {
                        rewind_blocked(agent)
                    }
                }))
        {
            return Err(Error::InvalidArgument(
                "Wait for Session Agents and jobs to settle before restoring files".into(),
            ));
        }
        let mut warnings = Vec::new();
        let mut file_revert = None;
        if restore_files {
            let workspace = &self.inner.options.workspace;
            let files = crate::context::revert::plan_file_rewind(
                self.events_path(),
                workspace,
                address,
                target_event_id,
            )?;
            let session_dir = self.inner.events_path.parent().ok_or_else(|| {
                Error::InvalidArgument("events path has no session directory".into())
            })?;
            file_revert = Some(crate::context::revert::apply_verified_file_rewind(
                &files.plan,
                workspace,
                session_dir,
                store.next_id(),
                &files.expected,
            )?);
            warnings.extend(
                files
                    .preview
                    .skipped
                    .into_iter()
                    .map(|path| format!("Skipped {path}: file version could not be verified")),
            );
        }
        commit_with_file_revert(file_revert, || {
            self.commit(
                &mut state,
                Record::MessageRewind {
                    command,
                    address: address.into(),
                    target_event_id,
                    target_turn: turn,
                    restore_files,
                    removed_input_ids: removed_input_ids.into_iter().collect(),
                    abandoned_turn,
                    warnings: warnings.clone(),
                    replacement: None,
                },
            )
        })?;
        refresh_cancelled_turn_blocker(
            self.events_path(),
            address,
            state.agent_mut(address)?,
            u64::MAX,
            None,
        )?;
        Ok((state.commands[command_id].1.clone(), warnings))
    }

    pub(super) fn validate_message_rewind(
        &self,
        state: &State,
        address: &str,
        after: u64,
        target_event_id: u64,
        visibility: &RewindVisibility,
    ) -> Result<(BTreeSet<String>, Option<u64>)> {
        let agent = state.agent(address)?;
        let mut inputs = RewindInputs::default();
        if !agent.accepted.is_empty() {
            EventStore::visit_after_path(self.events_path(), after, |event| {
                inputs.observe(&event, address, target_event_id, visibility);
                Ok(())
            })?;
        }
        let removed_input_ids: BTreeSet<_> = agent
            .accepted
            .iter()
            .map(|entry| &entry.input.command_id)
            .filter(|id| inputs.removed.contains(*id))
            .cloned()
            .collect();
        if agent.active_epoch.is_some()
            || matches!(
                agent.snapshot.status,
                AgentStatus::Running | AgentStatus::Waiting
            )
        {
            return Err(Error::InvalidArgument(
                "cannot rewind while this Agent is executing or stopping".into(),
            ));
        }
        let abandoned_turn = agent.snapshot.turn.filter(|_| {
            agent.snapshot.status == AgentStatus::Interrupted
                && !removed_input_ids.is_empty()
                && agent.snapshot.permission.is_none()
                && agent.permission_reply.is_none()
                && agent.stopped_at.is_none()
                && !state.cleanup_failures.contains_key(address)
        });
        Ok((removed_input_ids, abandoned_turn))
    }

    /// Explicitly authorize advancement of pending or interrupted work.
    pub fn advance(&self, address: &str) -> Result<()> {
        self.advance_with_command(address, None).map(|_| ())
    }

    /// Authorize advancement once for a caller-selected command identity.
    pub fn advance_command(&self, command_id: &str, address: &str) -> Result<Receipt> {
        let command = command(command_id, address, &("advance", address))?;
        let receipt = self.advance_with_command(address, Some(command))?;
        Ok(receipt.expect("advancement commits its caller-selected command"))
    }

    /// Stop the selected agent. Cancel its incoming assignments and retain ordinary queued inputs.
    pub async fn cancel(&self, address: &str) -> Result<()> {
        self.stop(address, None, StopMode::Cancel, crate::StopSource::Host)
            .await
            .map(|_| ())
    }

    /// Stop only the observed execution and await cleanup of its owned work.
    pub async fn cancel_execution(
        &self,
        command_id: &str,
        address: &str,
        execution_id: u64,
        requester: crate::StopRequester,
    ) -> Result<Receipt> {
        let command = command(
            command_id,
            address,
            &("cancel_execution", address, execution_id, requester),
        )?;
        let receipt = self
            .stop(
                address,
                Some((Some(command), execution_id)),
                StopMode::Cancel,
                requester.into(),
            )
            .await?;
        Ok(receipt.expect("execution cancellation commits its caller-selected command"))
    }

    /// Interrupt only the observed execution; after successful cleanup, advance pending work
    /// if an already-submitted host input requests a wake.
    ///
    /// This does not retry the interrupted Turn. Replaying the command returns the same receipt
    /// and cannot interrupt a replacement execution or authorize advancement a second time.
    pub async fn interrupt_execution(
        &self,
        command_id: &str,
        address: &str,
        execution_id: u64,
        requester: crate::StopRequester,
    ) -> Result<Receipt> {
        let command = command(
            command_id,
            address,
            &("interrupt_execution", address, execution_id, requester),
        )?;
        let receipt = self
            .stop(
                address,
                Some((Some(command), execution_id)),
                StopMode::Interrupt,
                requester.into(),
            )
            .await?;
        Ok(receipt.expect("execution interruption commits its caller-selected command"))
    }

    /// Withdraw a still-queued input or return its durable state at the time of the command.
    pub fn withdraw_input(
        &self,
        command_id: &str,
        address: &str,
        input_command_id: &str,
    ) -> Result<Withdrawal> {
        validate_key(input_command_id)?;
        let command = command(
            command_id,
            address,
            &("withdraw_input", address, input_command_id),
        )?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &command.fingerprint)? {
            return Ok(Withdrawal {
                receipt,
                status: state.withdrawals[command_id],
            });
        }
        let status = match state.input_status(address, input_command_id)? {
            InputStatus::Queued => {
                let agent = state.agent(address)?;
                let index = agent
                    .queued_message_position(input_command_id)
                    .ok_or_else(|| Error::InputNotQueued(input_command_id.into()))?;
                if agent.inbox[index].input.source.is_outcome() {
                    return Err(Error::InvalidArgument(
                        "runtime outcomes cannot be withdrawn".into(),
                    ));
                }
                InputStatus::Withdrawn
            }
            InputStatus::Withdrawn => InputStatus::Withdrawn,
            InputStatus::Accepted => InputStatus::Accepted,
        };
        self.commit(
            &mut state,
            Record::InputWithdrawal {
                command,
                address: address.into(),
                input_command_id: input_command_id.into(),
                status,
            },
        )?;
        Ok(Withdrawal {
            receipt: state.commands[command_id].1.clone(),
            status,
        })
    }

    /// Replace an unadmitted message from the trusted source in its original queue position.
    /// The replacement is text-only. Use the marker-aware variant to retain selected images.
    pub fn replace_queued(
        &self,
        command_id: &str,
        address: &str,
        input_command_id: &str,
        text: &str,
        source: &super::InputSource,
    ) -> Result<Receipt> {
        self.replace_queued_with_images(command_id, address, input_command_id, text, source, &[])
    }

    /// Replace queued text and retain exactly the original images identified by the new markers.
    /// Repeating the same command returns its committed receipt without waking the agent.
    pub fn replace_queued_with_images(
        &self,
        command_id: &str,
        address: &str,
        input_command_id: &str,
        text: &str,
        source: &super::InputSource,
        markers: &[crate::execution::ImageMarker],
    ) -> Result<Receipt> {
        validate_key(input_command_id)?;
        let command = command(
            command_id,
            address,
            &(
                "replace_queued",
                address,
                input_command_id,
                text,
                source,
                markers,
            ),
        )?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &command.fingerprint)? {
            return Ok(receipt);
        }
        if text.trim().is_empty() || text.len() > self.inner.options.limits.max_input_bytes {
            return Err(Error::InvalidArgument(
                "replacement text is empty or exceeds the configured byte limit".into(),
            ));
        }
        if !matches!(
            state.input_status(address, input_command_id),
            Ok(InputStatus::Queued)
        ) {
            return Err(Error::InputNotQueued(input_command_id.into()));
        }
        let old = state
            .agents
            .get(address)
            .and_then(|agent| {
                agent
                    .queued_message_position(input_command_id)
                    .map(|index| &agent.inbox[index])
            })
            .ok_or_else(|| Error::InputNotQueued(input_command_id.into()))?;
        if !matches!(
            source,
            crate::InputSource::User | crate::InputSource::Host(_)
        ) || &old.input.source != source
        {
            return Err(Error::InvalidArgument(format!(
                "input '{input_command_id}' belongs to a different source"
            )));
        }
        if super::boundary::input_model_text(text, &old.values).len()
            > self.inner.options.limits.max_input_bytes
        {
            return Err(Error::InvalidArgument(
                "replacement text and references exceed the configured byte limit".into(),
            ));
        }
        if markers.len() > old.input.images.len() {
            return Err(Error::InvalidArgument(
                "too many retained image markers".into(),
            ));
        }
        crate::execution::ImageMarker::validate_all(text, markers)?;
        let mut images = markers
            .iter()
            .map(|marker| {
                old.input
                    .images
                    .iter()
                    .find(|image| image.marker().is_some_and(|old| old.label == marker.label))
                    .cloned()
                    .map(|image| image.with_marker(marker.clone()))
                    .ok_or_else(|| {
                        Error::InvalidArgument(
                            "image marker does not belong to the queued input".into(),
                        )
                    })
            })
            .collect::<Result<Vec<_>>>()?;
        images.sort_unstable_by_key(|image| image.marker().expect("retained marker").offset);
        self.commit(
            &mut state,
            Record::InputReplacement {
                command,
                address: address.into(),
                input_command_id: input_command_id.into(),
                text: text.into(),
                images,
            },
        )?;
        Ok(state.commands[command_id].1.clone())
    }

    pub(super) fn resume(
        &self,
        state: &mut State,
        address: &str,
        command: Option<Command>,
    ) -> Result<()> {
        let agent = state.agent(address)?;
        if command.is_some()
            && let Some(job_id) = agent.snapshot.job_needing_review()
        {
            return Err(Error::JobCleanupReviewRequired(job_id.to_owned()));
        }
        let paused = matches!(
            agent.snapshot.status,
            AgentStatus::Stopped | AgentStatus::Interrupted
        );
        if paused && agent.active_epoch.is_some() {
            return Err(Error::InvalidArgument(format!(
                "agent '{address}' cleanup is still in progress"
            )));
        }
        if paused && agent.permission_reply.is_none() {
            let latest = EventStore::latest_agent_turn(self.events_path(), address)?;
            let discarded = agent
                .snapshot
                .turn
                .filter(|_| agent.discard_on_resume() && !agent.accepted.is_empty());
            if let Some(turn) = discarded {
                self.settle_cancelled_turn(address, turn, None)?;
            }
            if let Some(turn) = latest.filter(|turn| Some(*turn) != discarded) {
                // Check the same visible execution that query startup will use,
                // before consuming an input or publishing an advance receipt.
                let cancellation =
                    Self::cancelled_turn(self.events_path(), address, turn, u64::MAX, None)?;
                cancellation.check_blocked(address, turn)?;
                self.settle_cancelled_calls(address, turn, &cancellation)?;
            }
        }
        if paused || command.is_some() {
            self.commit(
                state,
                Record::AgentResumed {
                    address: address.into(),
                    command,
                    restore: paused,
                },
            )?;
        }
        Ok(())
    }

    pub(super) fn settle_cancelled_turn(
        &self,
        address: &str,
        turn: u64,
        fallback: Option<crate::StopSource>,
    ) -> Result<()> {
        let mut cancellation =
            Self::cancelled_turn(self.events_path(), address, turn, u64::MAX, None)?;
        cancellation.stop_source = cancellation.stop_source.or(fallback);
        self.settle_cancelled_calls(address, turn, &cancellation)?;
        cancellation.check_blocked(address, turn)?;
        if cancellation.started && !cancellation.terminal {
            EventStore::open(self.events_path())?.append(EventPayload::TurnCancelled {
                turn,
                ts: timestamp()?,
                conversation: address.into(),
                stop_source: cancellation
                    .stop_source
                    .unwrap_or(crate::StopSource::Unknown),
                stop_event_id: cancellation.stop_event_id,
            })?;
        }
        Ok(())
    }

    fn settle_cancelled_calls(
        &self,
        address: &str,
        turn: u64,
        cancellation: &CancelledTurn,
    ) -> Result<()> {
        if !cancellation.cancellable.is_empty() {
            let mut writer = EventStore::open(self.events_path())?;
            for (id, reason) in &cancellation.cancellable {
                let result = crate::tool::ToolResultEnvelope::cancelled(*reason);
                writer.append(cancelled_tool_result(
                    address,
                    turn,
                    id,
                    result,
                    cancellation.stop_source,
                )?)?;
            }
        }
        Ok(())
    }

    fn cancelled_turn(
        events_path: &Path,
        address: &str,
        turn: u64,
        through: u64,
        recovering_scripts: Option<&BTreeSet<(u64, String, String)>>,
    ) -> Result<CancelledTurn> {
        let mut cursor = turn;
        let mut open = BTreeMap::new();
        let mut dispatched = BTreeMap::<String, String>::new();
        let mut started = false;
        let mut terminal = false;
        let mut stop_event_id = None;
        let mut stop_source = None;
        let hidden = EventStore::agent_rewind_ranges(events_path, address, through)?;
        'scan: loop {
            let page = EventStore::read_page(events_path, cursor, 128)?;
            if page.is_empty() {
                break;
            }
            for event in page {
                if event.id > through {
                    break 'scan;
                }
                cursor = event.id;
                if let Some(source) = event.payload.explicit_stop(address, turn) {
                    stop_event_id.get_or_insert(event.id);
                    stop_source.get_or_insert(source);
                }
                match event.payload {
                    EventPayload::ToolCall {
                        turn: target,
                        conversation,
                        tool_call_id,
                        tool,
                        ..
                    } if target == turn
                        && crate::event::history::hidden_range(&hidden, event.id).is_none()
                        && conversation.as_deref().is_none_or(|agent| agent == address) =>
                    {
                        let reason = match tool.as_str() {
                            "list_agents" => {
                                Some("read-only agent listing cancelled after dispatch")
                            }
                            "read_output" | "search_output" => {
                                Some("retained output lookup cancelled after dispatch")
                            }
                            _ => None,
                        };
                        open.insert(tool_call_id, (tool, reason));
                    }
                    EventPayload::ToolResult {
                        turn: target,
                        conversation,
                        tool_call_id,
                        ..
                    } if target == turn
                        && conversation.as_deref().is_none_or(|agent| agent == address) =>
                    {
                        open.remove(&tool_call_id);
                    }
                    EventPayload::Unknown(value)
                        if value["kind"] == "runtime.tool_dispatched"
                            && value["turn"] == turn
                            && value["agent"] == address =>
                    {
                        if let Some(id) = value["tool_call_id"].as_str() {
                            let tool = value["tool"].as_str().unwrap_or_default();
                            dispatched
                                .entry(id.to_owned())
                                .and_modify(|known| {
                                    if known != tool {
                                        known.clear();
                                    }
                                })
                                .or_insert_with(|| tool.to_owned());
                        }
                    }
                    EventPayload::TurnStarted {
                        conversation,
                        turn: target,
                        ..
                    } if conversation == address && target == turn => started = true,
                    EventPayload::TurnCompleted {
                        conversation,
                        turn: target,
                        ..
                    }
                    | EventPayload::TurnCancelled {
                        conversation,
                        turn: target,
                        ..
                    }
                    | EventPayload::TurnInterrupted {
                        conversation,
                        turn: target,
                        ..
                    } if conversation == address && target == turn => terminal = true,
                    _ => {}
                }
            }
        }
        let mut cancellable = Vec::new();
        let mut blocked = None;
        for (id, (tool, harmless)) in open {
            match dispatched.get(&id) {
                None => cancellable.push((id, "pending action cancelled before dispatch")),
                // Writable reopen settles these calls before advance checks the Turn again.
                Some(dispatched)
                    if dispatched == &tool
                        && recovering_scripts.is_some_and(|scripts| {
                            matches!(tool.as_str(), "update_memory" | "ask_user")
                                || tool == "run_js"
                                    && scripts.contains(&(turn, address.to_owned(), id.clone()))
                        }) => {}
                Some(dispatched) => match harmless.filter(|_| dispatched == &tool) {
                    Some(reason) => cancellable.push((id, reason)),
                    None => {
                        blocked.get_or_insert((id, tool));
                    }
                },
            }
        }
        Ok(CancelledTurn {
            cancellable,
            blocked,
            started,
            terminal,
            stop_event_id,
            stop_source,
        })
    }

    fn advance_with_command(
        &self,
        address: &str,
        command: Option<Command>,
    ) -> Result<Option<Receipt>> {
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(command) = &command {
            if let Some(receipt) = state.retry(&command.command_id, &command.fingerprint)? {
                return Ok(Some(receipt));
            }
        }
        let key = command.as_ref().map(|command| command.command_id.clone());
        self.resume(&mut state, address, command)?;
        self.schedule_locked(&mut state, address)?;
        Ok(key.map(|key| state.commands[&key].1.clone()))
    }

    pub(super) async fn stop(
        &self,
        address: &str,
        expected: Option<(Option<Command>, u64)>,
        mode: StopMode,
        stop_source: crate::StopSource,
    ) -> Result<Option<Receipt>> {
        let (done, jobs, failure, receipt) = {
            let mut state = self.inner.state.lock().unwrap();
            ensure_open(&state)?;
            if let Some((command, execution)) = &expected {
                if let Some(command) = command
                    && let Some(receipt) = state.retry(&command.command_id, &command.fingerprint)?
                {
                    return Ok(Some(receipt));
                }
                let agent = state.agent(address)?;
                if agent.snapshot.execution_id != Some(*execution)
                    || agent.snapshot.status == AgentStatus::Stopped
                    || mode == StopMode::Interrupt && agent.active_epoch.is_none()
                {
                    return Err(Error::ExecutionNotActive(*execution));
                }
            }
            let agent = state.agent(address)?;
            let epoch = agent.active_epoch;
            let waiting_turn = agent
                .snapshot
                .turn
                .filter(|_| epoch.is_none() && agent.snapshot.status == AgentStatus::Waiting);
            let interruption = agent
                .snapshot
                .execution_id
                .filter(|_| agent.snapshot.status != AgentStatus::Stopped)
                .map(|execution_id| {
                    let turn = agent.snapshot.turn.filter(|_| !agent.accepted.is_empty());
                    let preview = agent.reply_preview.as_ref().filter(|preview| {
                        preview.execution_id == execution_id && Some(preview.turn) == turn
                    });
                    InterruptedExecution {
                        execution_id,
                        turn,
                        text: preview.map_or_else(String::new, |preview| preview.text.clone()),
                        truncated: preview.is_some_and(|preview| preview.truncated),
                        usage: agent.pending_usage(),
                    }
                });
            let stop_jobs = expected.is_none();
            let command = expected.and_then(|(command, _)| command);
            let key = command.as_ref().map(|command| command.command_id.clone());
            let stopped = self
                .commit(
                    &mut state,
                    Record::AgentStopped {
                        stop_source,
                        address: address.into(),
                        command,
                        cleanup_pending: epoch.is_some(),
                        mode,
                        interruption,
                    },
                )
                .err();
            if stopped.is_some() {
                state.agent_mut(address)?.snapshot.status = AgentStatus::Stopped;
            }
            let failed_cleanup = waiting_turn.and_then(|turn| {
                self.settle_cancelled_turn(address, turn, Some(stop_source))
                    .err()
            });
            let failure = stopped.or(failed_cleanup);
            let jobs = if stop_jobs {
                self.cancel_owned_jobs(address, stop_source)
            } else {
                Vec::new()
            };
            let workers = self.inner.workers.lock().unwrap();
            let done = epoch.and_then(|epoch| workers.get(&epoch)).map(|worker| {
                worker.stop(stop_source);
                worker.done.clone()
            });
            let receipt = key
                .and_then(|key| state.commands.get(&key))
                .map(|(_, receipt)| receipt.clone());
            (done, jobs, failure, receipt)
        };
        let mut cleanup = self.await_cleanup(address, done).await;
        for job in jobs {
            cleanup = cleanup.and(await_job_cleanup(job).await);
        }
        if let Some(error) = failure {
            return Err(error);
        }
        cleanup?;
        Ok(receipt)
    }

    async fn await_cleanup(
        &self,
        address: &str,
        done: Option<tokio::sync::watch::Receiver<super::CleanupOutcome>>,
    ) -> Result<()> {
        if let Some(mut done) = done {
            loop {
                if let Some(result) = done.borrow().clone() {
                    result.map_err(Error::InvalidEventStream)?;
                    break;
                }
                done.changed().await.map_err(|_| {
                    Error::InvalidEventStream(format!(
                        "agent '{address}' cleanup task ended without a result"
                    ))
                })?;
            }
        }
        if let Some(message) = self
            .inner
            .state
            .lock()
            .unwrap()
            .cleanup_failures
            .get(address)
        {
            return Err(Error::InvalidEventStream(message.clone()));
        }
        Ok(())
    }
}

pub(super) fn rewind_target(
    store: &EventStore,
    address: &str,
    target_event_id: u64,
    expected_text: Option<&str>,
    visibility: &RewindVisibility,
) -> Result<u64> {
    let target = store
        .read_after(target_event_id.saturating_sub(1), 1)?
        .into_iter()
        .find(|event| event.id == target_event_id)
        .ok_or_else(|| Error::InvalidArgument("rewind target is no longer available".into()))?;
    let EventPayload::MessageUser {
        conversation,
        turn,
        text,
        source: crate::InputSource::User,
        ..
    } = &target.payload
    else {
        return Err(Error::InvalidArgument(
            "rewind target is not a committed user message".into(),
        ));
    };
    if conversation != address
        || expected_text.is_some_and(|expected| text != expected)
        || !visibility.includes(&target, Some(address))
    {
        return Err(Error::InvalidArgument(
            "rewind target belongs to another Agent or is no longer visible".into(),
        ));
    }
    Ok(*turn)
}

pub(super) fn rewind_blocked(agent: &AgentState) -> bool {
    rewind_blocked_except(agent, &BTreeSet::new())
}

#[derive(Default)]
struct RewindInputs {
    last_accepted: BTreeSet<String>,
    removed: BTreeSet<String>,
}

impl RewindInputs {
    fn observe(
        &mut self,
        event: &StoredEvent,
        address: &str,
        target: u64,
        visibility: &RewindVisibility,
    ) {
        match &event.payload {
            EventPayload::MessageUser {
                conversation,
                delivery,
                ..
            } if conversation == address => {
                let visible = event.id >= target && visibility.includes(event, Some(address));
                if let Some(delivery) = delivery {
                    self.last_accepted.remove(&delivery.command_id);
                    if visible {
                        self.removed.insert(delivery.command_id.clone());
                    }
                } else if visible {
                    self.removed.append(&mut self.last_accepted);
                } else {
                    self.last_accepted.clear();
                }
            }
            EventPayload::Unknown(value) => {
                let record = &value["record"];
                if value["kind"] == "runtime.operation"
                    && record["operation"] == "inputs_accepted"
                    && record["address"] == address
                {
                    self.last_accepted = record["message_input_ids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|id| id.as_str().map(str::to_owned))
                        .collect();
                }
            }
            _ => {}
        }
    }
}

fn rewind_blocked_except(agent: &AgentState, allowed_input_ids: &BTreeSet<String>) -> bool {
    agent.active_epoch.is_some()
        || matches!(
            agent.snapshot.status,
            AgentStatus::Running | AgentStatus::Waiting
        )
        || (agent.snapshot.pending_inputs > 0 && agent.inbox.is_empty())
        || agent
            .inbox
            .iter()
            .any(|delivery| !allowed_input_ids.contains(&delivery.input.command_id))
        || agent
            .accepted
            .iter()
            .any(|delivery| !allowed_input_ids.contains(&delivery.input.command_id))
}

pub(super) fn commit_with_file_revert<T>(
    transaction: Option<crate::context::revert::FileRevertTransaction>,
    commit: impl FnOnce() -> Result<T>,
) -> Result<T> {
    match commit() {
        Ok(value) => Ok(value),
        Err(error) => {
            if let Some(transaction) = transaction {
                transaction.rollback().map_err(|rollback_error| {
                    Error::InvalidEventStream(format!(
                        "rewind commit failed ({error}) and workspace rollback failed ({rollback_error})"
                    ))
                })?;
            }
            Err(error)
        }
    }
}

pub(super) fn cancelled_tool_result(
    address: &str,
    turn: u64,
    id: &str,
    mut result: crate::tool::ToolResultEnvelope,
    source: Option<crate::StopSource>,
) -> Result<EventPayload> {
    result.record_stop(source);
    Ok(EventPayload::ToolResult {
        turn,
        ts: timestamp()?,
        conversation: Some(address.into()),
        tool_call_id: id.into(),
        status: result.status,
        summary: result.summary,
        model_content: result.model_content,
        truncated: result.truncated,
        files_read: Vec::new(),
        files_changed: Vec::new(),
        commands_run: Vec::new(),
        structured: result.structured,
    })
}

pub(super) fn command(
    command_id: &str,
    address: &str,
    intent: &impl serde::Serialize,
) -> Result<Command> {
    validate_key(command_id)?;
    validate_address(address)?;
    Ok(Command {
        command_id: command_id.into(),
        fingerprint: fingerprint(intent)?,
    })
}

#[cfg(test)]
mod rewind_guard_tests {
    use super::*;
    use crate::session::runtime::record::QueuedDelivery;

    fn idle_agent() -> AgentState {
        let mut state = State::default();
        state
            .reduce(
                1,
                Record::AgentCreated {
                    task: None,
                    command_id: "create".into(),
                    fingerprint: "fingerprint".into(),
                    address: "main".into(),
                    config: crate::AgentConfig::default(),
                },
            )
            .unwrap();
        state.agents.remove("main").unwrap()
    }

    #[test]
    fn active_cleanup_epoch_and_pending_inputs_block_rewind() {
        let mut agent = idle_agent();
        agent.active_epoch = Some(7);
        assert!(rewind_blocked(&agent));

        agent.active_epoch = None;
        agent.snapshot.pending_inputs = 1;
        assert!(rewind_blocked(&agent));
    }

    #[test]
    fn failed_rewind_commit_restores_files_and_retry_can_apply() {
        let workspace = tempfile::tempdir().unwrap();
        let session_dir = tempfile::tempdir().unwrap();
        let path = workspace.path().join("file.txt");
        std::fs::write(&path, "after").unwrap();
        let plan = crate::context::revert::RevertPlan {
            restores: vec![crate::context::revert::FileRestore {
                path: path.clone(),
                old_content: "before".into(),
                old_hash: String::new(),
                new_content_on_plan: "after".into(),
            }],
            deletes: Vec::new(),
            unrecoverable: Vec::new(),
            sensitive_files: Vec::new(),
        };
        let (transaction, _) = crate::context::revert::apply_message_rewind_files(
            &plan,
            workspace.path(),
            session_dir.path(),
            3,
        )
        .unwrap();

        let error = commit_with_file_revert(Some(transaction), || {
            Err::<(), _>(Error::InvalidArgument("injected commit failure".into()))
        })
        .unwrap_err();

        assert!(error.to_string().contains("injected commit failure"));
        assert_eq!("after", std::fs::read_to_string(&path).unwrap());
        let (transaction, _) = crate::context::revert::apply_message_rewind_files(
            &plan,
            workspace.path(),
            session_dir.path(),
            4,
        )
        .unwrap();
        commit_with_file_revert(Some(transaction), || Ok(())).unwrap();
        assert_eq!("before", std::fs::read_to_string(path).unwrap());
    }

    #[test]
    fn interrupted_resume_rewind_removes_only_affected_input() {
        let mut state = State::default();
        state
            .reduce(
                1,
                Record::AgentCreated {
                    task: None,
                    command_id: "create".into(),
                    fingerprint: "fp".into(),
                    address: "main".into(),
                    config: crate::AgentConfig::default(),
                },
            )
            .unwrap();
        let make_delivery = |id: &str, text: &str, accepted_turn: Option<u64>| QueuedDelivery {
            queued_at: 1,
            received_ms: None,
            receipt: Receipt {
                command_id: id.into(),
                event_id: 1,
                agent: "main".into(),
            },
            input: crate::session::runtime::Input::new(id, "main", text),
            values: Vec::new(),
            accepted_turn,
        };
        state.agents.get_mut("main").unwrap().accepted = vec![
            make_delivery("rewound", "rewound prompt", Some(1)),
            make_delivery("unrelated", "keep this input", Some(1)),
        ];
        state
            .reduce(
                2,
                Record::AgentResumed {
                    address: "main".into(),
                    command: None,
                    restore: true,
                },
            )
            .unwrap();
        let rewind = Record::MessageRewind {
            command: Command {
                command_id: "rewind".into(),
                fingerprint: "fp".into(),
            },
            address: "main".into(),
            target_event_id: 1,
            target_turn: 1,
            restore_files: false,
            removed_input_ids: vec!["rewound".into()],
            abandoned_turn: None,
            warnings: Vec::new(),
            replacement: None,
        };
        let rewind = Record::from_event(&StoredEvent {
            id: 3,
            payload: rewind.payload().unwrap(),
        })
        .unwrap()
        .unwrap();
        state.reduce(3, rewind).unwrap();

        let agent = state.agent("main").unwrap();
        assert_eq!(
            vec!["unrelated"],
            agent
                .inbox
                .iter()
                .map(|d| d.input.command_id.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(InputStatus::Withdrawn, state.deliveries["rewound"]);
        state
            .agents
            .get_mut("main")
            .unwrap()
            .inbox
            .push_back(make_delivery("new", "new prompt", None));
        state
            .reduce(
                4,
                Record::InputsAccepted {
                    address: "main".into(),
                    input_ids: vec!["new".into()],
                    message_input_ids: Vec::new(),
                    turn: Some(2),
                },
            )
            .unwrap();
        assert!(
            state
                .agent("main")
                .unwrap()
                .accepted
                .iter()
                .any(|d| d.input.command_id == "new")
        );
    }

    #[test]
    fn rewind_does_not_withdraw_an_earlier_input_readmitted_with_new_text() {
        let batch = Record::InputsAccepted {
            address: "main".into(),
            input_ids: vec!["earlier".into(), "new".into()],
            message_input_ids: vec!["new".into()],
            turn: Some(2),
        };
        let events = [
            StoredEvent {
                id: 2,
                payload: batch.payload().unwrap(),
            },
            StoredEvent {
                id: 3,
                payload: EventPayload::MessageUser {
                    ts: "now".into(),
                    conversation: "main".into(),
                    turn: 2,
                    text: "new text, earlier input is already in the journal".into(),
                    source: crate::InputSource::User,
                    images: Vec::new(),
                    delivery: None,
                },
            },
        ];
        let visibility = RewindVisibility::new(&events);
        let mut inputs = RewindInputs::default();
        for event in &events {
            inputs.observe(event, "main", 3, &visibility);
        }
        assert_eq!(BTreeSet::from(["new".into()]), inputs.removed);
    }

    #[test]
    fn rewind_does_not_remove_an_unaccepted_duplicate_prompt() {
        let accepted = Record::InputsAccepted {
            address: "main".into(),
            input_ids: vec!["rewound".into()],
            message_input_ids: vec!["rewound".into()],
            turn: Some(1),
        };
        let events = vec![
            StoredEvent {
                id: 1,
                payload: accepted.payload().unwrap(),
            },
            StoredEvent {
                id: 2,
                payload: EventPayload::MessageUser {
                    ts: "now".into(),
                    conversation: "main".into(),
                    turn: 1,
                    text: "same prompt".into(),
                    source: crate::InputSource::User,
                    delivery: None,
                    images: Vec::new(),
                },
            },
        ];
        let mut inputs = RewindInputs::default();
        let visibility = RewindVisibility::new(&events);
        for event in &events {
            inputs.observe(event, "main", 2, &visibility);
        }
        let removed = inputs.removed;
        assert_eq!(BTreeSet::from(["rewound".into()]), removed);

        let make_delivery = |id: &str, accepted_turn: Option<u64>| QueuedDelivery {
            queued_at: 3,
            received_ms: None,
            receipt: Receipt {
                command_id: id.into(),
                event_id: 3,
                agent: "main".into(),
            },
            input: crate::session::runtime::Input::new(id, "main", "same prompt"),
            values: Vec::new(),
            accepted_turn,
        };
        let mut agent = idle_agent();
        agent.accepted.push(make_delivery("rewound", Some(1)));
        agent.inbox.push_back(make_delivery("unrelated", None));
        assert!(rewind_blocked_except(&agent, &removed));
        assert_eq!("unrelated", agent.inbox.front().unwrap().input.command_id);
    }
}
