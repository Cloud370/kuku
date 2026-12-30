use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::Path;

use crate::event::history::hidden_range;
use crate::event::tool::{ToolFact, ToolPhase};
use crate::event::{EventPayload, EventStore};
use crate::{Error, Result};

use super::jobs::{JobControl, JobIndex, JobReplay, await_job_cleanup};
use super::receipts::{validate_address, validate_key};
use super::record::{
    AgentState, Command, InterruptedExecution, Record, State, StopMode, fingerprint, timestamp,
};
use super::{AgentStatus, InputStatus, Receipt, Session, Withdrawal, ensure_open};

pub(super) struct RewindSelection {
    pub(super) target_turn: u64,
    pub(super) removed_receipt_ids: Vec<u64>,
    pub(super) removed_result_request_ids: Vec<u64>,
    pub(super) abandoned_turn: Option<u64>,
}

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
                "agent '{address}' tool {tool} ({id}) from turn {turn} was dispatched without a confirmed result"
            )));
        }
        Ok(())
    }

    fn can_resume_batch(&self, agent: &AgentState, address: &str, turn: u64) -> Result<bool> {
        self.check_blocked(address, turn)?;
        if self.stop_source.is_some() || agent.stopped_at.is_some() {
            return Ok(false);
        }
        if agent.has_resumable_batch() && agent.snapshot.turn == Some(turn) {
            return Ok(true);
        }
        if let Some((id, _)) = self.cancellable.first() {
            return Err(Error::InterruptedOpenTool(format!(
                "agent '{address}' tool call {id} from turn {turn} has no Harness batch decision"
            )));
        }
        Ok(false)
    }
}

pub(super) struct ReopenPreview<'a> {
    pub(super) scripts: &'a BTreeSet<(u64, String, String)>,
    pub(super) jobs: &'a JobIndex,
    pub(super) replay: &'a JobReplay,
}

impl ReopenPreview<'_> {
    fn settles(&self, address: &str, turn: u64, id: &str, tool: &str) -> bool {
        match tool {
            "update_memory" | "ask_user" => true,
            "run_js" => self.scripts.contains(&(turn, address.into(), id.into())),
            _ => {
                JobControl::for_tool(tool).is_some()
                    && self.replay.can_settle_control(self.jobs, address, turn, id)
            }
        }
    }
}

pub(super) fn refresh_cancelled_turn_blocker(
    events_path: &Path,
    address: &str,
    agent: &mut AgentState,
    through: u64,
    preview: Option<ReopenPreview<'_>>,
) -> Result<()> {
    if agent.snapshot.status == AgentStatus::Interrupted {
        let turn = EventStore::latest_agent_turn(events_path, address)?;
        let blocker = match turn.filter(|turn| *turn <= through) {
            Some(turn) => Session::cancelled_turn(events_path, address, turn, through, preview)?
                .can_resume_batch(agent, address, turn)
                .err(),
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
                rewind_target(self.events_path(), address, target_event_id, expected_text)?;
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
        let selection =
            self.validate_message_rewind(&state, address, target_event_id, expected_text)?;
        if restore_files
            && (state.jobs.has_active()
                || state.agents.iter().any(|(candidate, agent)| {
                    if candidate == address {
                        rewind_blocked_except(agent, selection.removed_receipt_ids.len())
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
            let store = EventStore::open(self.events_path())?;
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
                    target_turn: selection.target_turn,
                    restore_files,
                    removed_receipt_ids: selection.removed_receipt_ids,
                    removed_result_request_ids: selection.removed_result_request_ids,
                    abandoned_turn: selection.abandoned_turn,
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
        target_event_id: u64,
        expected_text: Option<&str>,
    ) -> Result<RewindSelection> {
        let (target_turn, hidden) =
            rewind_target(self.events_path(), address, target_event_id, expected_text)?;
        let agent = state.agent(address)?;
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
        // Between AgentResumed and the next admission, retries are back in
        // the inbox alongside new deliveries that have never had a Turn.
        let mut remaining: BTreeMap<_, _> = agent
            .accepted
            .iter()
            .chain(
                agent
                    .inbox
                    .iter()
                    .filter(|entry| entry.accepted_turn.is_some()),
            )
            .map(|entry| (entry.input.command_id.as_str(), entry))
            .collect();
        let mut removed_receipt_ids = Vec::new();
        let mut removed_result_request_ids = Vec::new();
        if !remaining.is_empty() {
            // A torn admission can include inputs with no committed message yet.
            EventStore::visit_committed(
                self.events_path(),
                target_event_id.saturating_sub(1),
                |event| {
                    if let EventPayload::MessageUser {
                        conversation,
                        delivery,
                        ..
                    } = event.payload
                        && conversation == address
                        && hidden_range(&hidden, event.id).is_none()
                        && let Some(entry) = remaining.remove(delivery.command_id.as_str())
                    {
                        removed_receipt_ids.push(entry.receipt.event_id);
                        if let super::InputSource::Result { request, .. } = &entry.input.source {
                            removed_result_request_ids
                                .push(state.delegation_receipt(request)?.event_id);
                        }
                    }
                    Ok(!remaining.is_empty())
                },
            )?;
        }
        // A partial rewind keeps the surviving inputs, including any messages
        // missing from a torn batch. A saved approval belongs to the discarded
        // work even if the process stopped before starting its next execution.
        let abandoned_turn = agent.snapshot.turn.filter(|_| {
            matches!(
                agent.snapshot.status,
                AgentStatus::Interrupted | AgentStatus::Idle
            ) && !removed_receipt_ids.is_empty()
                && remaining.is_empty()
                && agent.stopped_at.is_none()
                && !state.cleanup_failures.contains_key(address)
        });
        Ok(RewindSelection {
            target_turn,
            removed_receipt_ids,
            removed_result_request_ids,
            abandoned_turn,
        })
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
        let mut withdrew_assignment = false;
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
                withdrew_assignment = index == 0 && agent.scheduled_delegation().is_some();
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
        // Recheck the new head under the same lock. Revoke the scheduled
        // worker's epoch before it can admit unrelated work on a shared slot.
        if withdrew_assignment && self.needs_host_wake(&state, state.agent(address)?) {
            self.defer_execution(&mut state, address, None)?;
        }
        Ok(Withdrawal {
            receipt: state.commands[command_id].1.clone(),
            status,
        })
    }

    /// Replace an unadmitted message from the trusted source in its original queue position.
    /// Use [`Self::replace_queued_input`] to specify a client or retain selected images.
    pub fn replace_queued(
        &self,
        command_id: &str,
        address: &str,
        input_command_id: &str,
        text: &str,
        source: &super::InputSource,
    ) -> Result<Receipt> {
        self.replace_queued_input(
            command_id,
            address,
            input_command_id,
            super::QueuedEdit {
                text,
                source,
                channel: None,
                image_markers: &[],
            },
        )
    }

    /// Replace queued text and retain exactly the original images identified by the new markers.
    /// Repeating the same command returns its committed receipt without waking the agent.
    pub fn replace_queued_input(
        &self,
        command_id: &str,
        address: &str,
        input_command_id: &str,
        edit: super::QueuedEdit<'_>,
    ) -> Result<Receipt> {
        let super::QueuedEdit {
            text,
            source,
            channel,
            image_markers: markers,
        } = edit;
        validate_key(input_command_id)?;
        super::receipts::validate_input_channel(source, channel)?;
        let command = command(
            command_id,
            address,
            &(
                "replace_queued",
                address,
                input_command_id,
                text,
                source,
                channel,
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
                channel: channel.map(str::to_owned),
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
        if paused {
            let latest = EventStore::latest_agent_turn(self.events_path(), address)?;
            let stopped = agent
                .snapshot
                .turn
                .filter(|_| agent.stopped_at.is_some() && agent.continuing_turn());
            if let Some(turn) = stopped {
                // Cleanup may have ended between the stop and either terminal record.
                // Resolve outstanding calls before closing the original Turn.
                self.settle_cancelled_turn(state, address, turn, None)?;
                if let Some(record) = self.terminal_settlement(state, state.agent(address)?) {
                    self.append_record(state, record)?;
                }
            }
            if let Some(turn) = latest.filter(|turn| Some(*turn) != stopped) {
                // Check the same visible execution that query startup will use,
                // before consuming an input or publishing an advance receipt.
                let cancellation =
                    Self::cancelled_turn(self.events_path(), address, turn, u64::MAX, None)?;
                // Only the interrupted, submitted batch keeps the original Turn.
                // Its undispatched calls still need Runtime admission on advance.
                if !cancellation.can_resume_batch(state.agent(address)?, address, turn)? {
                    self.settle_cancelled_calls(state, address, turn, &cancellation)?;
                }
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
        state: &mut State,
        address: &str,
        turn: u64,
        fallback: Option<crate::StopSource>,
    ) -> Result<()> {
        let mut cancellation =
            Self::cancelled_turn(self.events_path(), address, turn, u64::MAX, None)?;
        cancellation.stop_source = cancellation.stop_source.or(fallback);
        self.settle_cancelled_calls(state, address, turn, &cancellation)?;
        cancellation.check_blocked(address, turn)?;
        if cancellation.started && !cancellation.terminal {
            self.append_execution_fact(
                state,
                EventPayload::TurnCancelled {
                    turn,
                    ts: timestamp()?,
                    conversation: address.into(),
                    stop_source: cancellation
                        .stop_source
                        .unwrap_or(crate::StopSource::Unknown),
                    stop_event_id: cancellation.stop_event_id,
                },
            )?;
        }
        Ok(())
    }

    fn settle_cancelled_calls(
        &self,
        state: &mut State,
        address: &str,
        turn: u64,
        cancellation: &CancelledTurn,
    ) -> Result<()> {
        if !cancellation.cancellable.is_empty() {
            self.append_execution_facts(state, |_| {
                cancellation
                    .cancellable
                    .iter()
                    .map(|(id, reason)| {
                        let result = crate::tool::ToolResultEnvelope::cancelled(*reason);
                        cancelled_tool_result(address, turn, id, result, cancellation.stop_source)
                    })
                    .collect()
            })?;
        }
        Ok(())
    }

    fn cancelled_turn(
        events_path: &Path,
        address: &str,
        turn: u64,
        through: u64,
        preview: Option<ReopenPreview<'_>>,
    ) -> Result<CancelledTurn> {
        let mut open = BTreeMap::new();
        let mut started = false;
        let mut terminal = false;
        let mut stop_event_id = None;
        let mut stop_source = None;
        let hidden = EventStore::agent_rewind_ranges(events_path, address, through)?;
        // A closed plain journal has no sparse offsets. Keep one reader for
        // the whole committed span, including interleaved Agents.
        EventStore::visit_committed(events_path, turn, |event| {
            if event.id > through {
                return Ok(false);
            }
            if hidden_range(&hidden, event.id).is_some() {
                return Ok(true);
            }
            if let Some(source) = event.payload.explicit_stop(address, turn) {
                stop_event_id.get_or_insert(event.id);
                stop_source.get_or_insert(source);
            }
            if event.payload.terminal_turn() == Some((address, turn)) {
                terminal = true;
                return Ok(true);
            }
            match event.payload {
                EventPayload::ToolCall {
                    turn: target,
                    conversation,
                    tool_call_id,
                    tool,
                    args,
                    ..
                } if target == turn && conversation == address => {
                    let (action, _) = crate::tool::registry::action(&tool, &args);
                    open.entry(tool_call_id)
                        .or_insert_with(|| (action.to_owned(), false));
                }
                EventPayload::ToolResult {
                    turn: target,
                    conversation,
                    tool_call_id,
                    ..
                } if target == turn && conversation == address => {
                    open.remove(&tool_call_id);
                }
                EventPayload::Unknown(ref value)
                    if let Some(ToolFact {
                        agent,
                        turn: target,
                        phase: ToolPhase::Dispatched { id, tool },
                    }) = ToolFact::read(value)
                        && target == turn
                        && agent == address =>
                {
                    let Some((_, dispatched)) = open.get_mut(id).filter(|(name, _)| name == tool)
                    else {
                        return Err(Error::InvalidEventStream(format!(
                            "dispatch does not match a pending tool call in turn {turn}: {id}"
                        )));
                    };
                    *dispatched = true;
                }
                EventPayload::TurnStarted {
                    conversation,
                    turn: target,
                    ..
                } if conversation == address && target == turn => started = true,
                _ => {}
            }
            Ok(event.id < through)
        })?;
        let mut cancellable = Vec::new();
        let mut blocked = None;
        for (id, (tool, dispatched)) in open {
            if !dispatched {
                cancellable.push((id, "pending action cancelled before dispatch"));
                continue;
            }
            // Writable reopen settles these calls before advance checks the Turn again.
            if preview
                .as_ref()
                .is_some_and(|view| view.settles(address, turn, &id, &tool))
            {
                continue;
            }
            match (stop_source.is_some(), tool.as_str()) {
                (true, "list_agents") => {
                    cancellable.push((id, "read-only agent listing cancelled after dispatch"))
                }
                (true, "read_output" | "search_output") => {
                    cancellable.push((id, "retained output lookup cancelled after dispatch"));
                }
                _ => {
                    blocked.get_or_insert((id, tool));
                }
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
        if state.agent(address)?.external_harness
            && !self.inner.options.harnesses.contains_key(address)
        {
            return Err(Error::InvalidArgument(format!(
                "agent '{address}' requires its external Harness"
            )));
        }
        self.check_advance(&state, address)?;
        let key = command.as_ref().map(|command| command.command_id.clone());
        self.resume(&mut state, address, command)?;
        state.agent_mut(address)?.wake_on_result = true;
        self.start_ready(&mut state, address, super::driver::Trigger::Advance)?;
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
            // A committed reply can be idle before scheduling or interrupted
            // before dispatch. Leave unconfirmed dispatches for reconciliation.
            let paused_batch = agent.has_resumable_batch() && !agent.snapshot.resume_blocked;
            let paused_turn = agent.snapshot.turn.filter(|_| {
                epoch.is_none() && (agent.snapshot.status == AgentStatus::Waiting || paused_batch)
            });
            let interruption = agent
                .snapshot
                .execution_id
                .or(agent.deferred_execution.filter(|_| paused_batch))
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
                        usage: agent.model_usage.stop_totals(turn),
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
            let failed_cleanup = paused_turn.and_then(|turn| {
                self.settle_cancelled_turn(&mut state, address, turn, Some(stop_source))
                    .err()
            });
            let failure = stopped.or(failed_cleanup);
            let jobs = if stop_jobs {
                self.cancel_owned_jobs(&state.jobs, address, stop_source)
            } else {
                BTreeMap::new()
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
        for job in jobs.values() {
            cleanup = cleanup.and(await_job_cleanup(job.clone()).await);
        }
        if let Some(error) = failure {
            return Err(error);
        }
        cleanup?;
        // A successful worker notification confirms the journal write. The
        // committed result can still require review of this stop's cleanup.
        if !jobs.is_empty() {
            let state = self.inner.state.lock().unwrap();
            if let Some(id) = state
                .agent(address)?
                .snapshot
                .job_cleanup_reviews
                .iter()
                .find(|id| jobs.contains_key(*id))
            {
                return Err(Error::JobCleanupReviewRequired(id.clone()));
            }
        }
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

fn rewind_target(
    path: &Path,
    address: &str,
    target_event_id: u64,
    expected_text: Option<&str>,
) -> Result<(u64, Vec<Range<u64>>)> {
    let target = EventStore::read_page(path, target_event_id.saturating_sub(1), 1)?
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
    let hidden = EventStore::agent_rewind_ranges(path, address, u64::MAX)?;
    if conversation != address
        || expected_text.is_some_and(|expected| text != expected)
        || hidden_range(&hidden, target.id).is_some()
    {
        return Err(Error::InvalidArgument(
            "rewind target belongs to another Agent or is no longer visible".into(),
        ));
    }
    Ok((*turn, hidden))
}

pub(super) fn rewind_blocked(agent: &AgentState) -> bool {
    rewind_blocked_except(agent, 0)
}

fn rewind_blocked_except(agent: &AgentState, removed: usize) -> bool {
    agent.active_epoch.is_some()
        || matches!(
            agent.snapshot.status,
            AgentStatus::Running | AgentStatus::Waiting
        )
        || (agent.snapshot.pending_inputs > 0 && agent.inbox.is_empty())
        // Each removed entry was matched once against this Agent's live queue.
        || agent.accepted.len() + agent.inbox.len() != removed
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
        conversation: address.into(),
        tool_call_id: id.into(),
        status: result.status,
        summary: result.summary,
        model_content: result.model_content,
        truncated: result.truncated,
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

    fn idle_agent() -> AgentState {
        let mut state = State::default();
        state
            .reduce(
                1,
                Record::AgentCreated {
                    external_harness: false,
                    task: None,
                    title: None,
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
    fn closed_turn_scan_respects_the_cursor_across_interleaved_pages() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        let mut writer = EventStore::open(&path).unwrap();
        let call = |owner: &str, turn| EventPayload::ToolCall {
            turn,
            conversation: owner.into(),
            ts: String::new(),
            request_id: "request".into(),
            tool_call_id: "call".into(),
            index: 0,
            tool: "write_file".into(),
            args: serde_json::json!({}),
        };
        writer
            .append(EventPayload::TurnStarted {
                turn: 1,
                conversation: "main".into(),
                ts: String::new(),
            })
            .unwrap();
        writer.append(call("main", 1)).unwrap();
        writer
            .append_batch(|_| Ok((3..300).map(|turn| call("other", turn)).collect()))
            .unwrap();
        let through = writer.last_id();
        writer
            .append(
                cancelled_tool_result(
                    "main",
                    1,
                    "call",
                    crate::tool::ToolResultEnvelope::cancelled("cancelled"),
                    None,
                )
                .unwrap(),
            )
            .unwrap();
        drop(writer);
        let before = Session::cancelled_turn(&path, "main", 1, through, None).unwrap();
        assert_eq!(before.cancellable.len(), 1);
        assert_eq!(before.cancellable[0].0, "call");
        let after = Session::cancelled_turn(&path, "main", 1, u64::MAX, None).unwrap();
        assert!(after.cancellable.is_empty());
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
}
