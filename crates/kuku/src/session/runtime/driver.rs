use std::sync::Arc;

use tokio::sync::watch;

use crate::event::EventPayload;
use crate::query::{DriveFailure, ResolvedRuntime, TurnSetup, UiEvent, WorkerExit};
use crate::{Error, Result};

use super::record::{AgentState, Record, State, timestamp};
use super::turns::TurnProgress;
use super::usage::UnfinishedSummary;
use super::{
    Activation, AgentStatus, Input, InputSource, InputStatus, Receipt, RuntimeLimits, Session,
    Worker, ensure_open,
};

pub(super) enum Trigger<'a> {
    // A control operation released the worker or cleared a blocker.
    Released,
    Delivery(&'a Receipt),
    Advance,
}

pub(super) enum Work {
    Turn,
    Compaction(Box<TurnSetup>, AgentStatus, u64),
}

// Leave room for escaping, usage and a possible delegation preview in the record.
fn bounded_failure(mut message: String) -> String {
    const MAX_FAILURE_BYTES: usize = 16 * 1024;
    if message.len() > MAX_FAILURE_BYTES {
        message.truncate(message.floor_char_boundary(MAX_FAILURE_BYTES));
        message.push('…');
    }
    message
}

impl AgentState {
    fn queued_wake(&self, receipt: &Receipt) -> Option<&super::record::QueuedDelivery> {
        self.inbox
            .iter()
            .rev()
            .find(|entry| entry.receipt == *receipt && entry.input.activation == Activation::Wake)
    }

    pub(super) fn resumes_on_delivery(&self, receipt: &Receipt, new_input: bool) -> bool {
        (self.snapshot.status == AgentStatus::Stopped
            || new_input && self.snapshot.status == AgentStatus::Interrupted)
            && self.active_epoch.is_none()
            && !self.snapshot.resume_blocked
            && self.snapshot.job_needing_review().is_none()
            && self.stopped_at.is_none_or(|stop| receipt.event_id > stop)
            && self.queued_wake(receipt).is_some_and(|entry| {
                matches!(entry.input.source, InputSource::User | InputSource::Host(_))
            })
    }

    fn ready(&self, state: &State, trigger: Trigger<'_>, limits: &RuntimeLimits) -> bool {
        match (self.snapshot.status, trigger) {
            (AgentStatus::Stopped | AgentStatus::Interrupted, _) => false,
            (AgentStatus::Waiting, trigger) => {
                let Some(wait) = &self.waiting_for else {
                    return false;
                };
                let wait = wait.admission(self, limits);
                // A delivery can only wake its own wait. Another queued reply
                // may still be waiting for the host to reserve capacity.
                self.snapshot.permission.is_none()
                    && match trigger {
                        Trigger::Delivery(receipt) => self
                            .queued_wake(receipt)
                            .is_some_and(|entry| wait.accepts(entry)),
                        Trigger::Released | Trigger::Advance => self.inbox.iter().any(|entry| {
                            (matches!(trigger, Trigger::Advance)
                                || entry.input.activation == Activation::Wake)
                                && wait.accepts(entry)
                        }),
                    }
            }
            (_, Trigger::Delivery(receipt)) => self.queued_wake(receipt).is_some(),
            (AgentStatus::Idle, _) => {
                // After a crash the triggering delivery may have been withdrawn.
                // Let admission restore the original wait and its execution ID.
                !self.inbox.is_empty()
                    || self.waiting_for.is_some()
                    || self.has_resumable_work(&state.turns)
            }
            (AgentStatus::Running, _) => !self.inbox.is_empty(),
        }
    }
}

impl Session {
    /// Return a handle that records messages and question replies without starting
    /// a worker. The recorded activation still allows the host to admit a
    /// requested wake via [`Self::wake_input`].
    /// A running worker can still accept the input at its next safe boundary.
    #[must_use]
    pub fn with_deferred_input_wakes(&self) -> Self {
        Self {
            defer_input_wakes: true,
            ..self.clone()
        }
    }

    // A message can steer an active recipient at the next Step. Starting a
    // worker for it, including after settling an assignment, may need a new slot.
    fn wakes_inline(&self, input: &Input) -> bool {
        input.activation == Activation::Wake
            && (self.inner.options.message_activation == Activation::Wake
                || !matches!(input.source, InputSource::Agent(_)))
    }

    // The previous delegation tree cannot cover a new independent Turn. A
    // delegation at the head can still join its own running sender's group.
    pub(super) fn needs_host_wake(&self, state: &State, agent: &AgentState) -> bool {
        self.inner.options.background_activation == Activation::Enqueue
            && agent
                .head_delegation()
                .and_then(|request| state.delegation_sender(request, &agent.snapshot.address))
                .is_none_or(|sender| sender.active_epoch.is_none())
    }

    // Check the committed queue for both new and retried deliveries. A new
    // delegation cannot activate independent work already ahead of it.
    pub(super) fn wakes_on_delivery(&self, state: &State, receipt: &Receipt) -> Result<bool> {
        if self.defer_input_wakes
            || state.input_status(&receipt.agent, &receipt.command_id)? != InputStatus::Queued
        {
            return Ok(false);
        }
        let agent = state.agent(&receipt.agent)?;
        Ok(agent.queued_wake(receipt).is_some_and(|entry| {
            self.wakes_inline(&entry.input)
                && (!matches!(entry.input.source, InputSource::Delegation { .. })
                    || !self.needs_host_wake(state, agent))
        }))
    }

    fn execution_started(&self, address: &str) -> Record {
        Record::ExecutionStarted {
            address: address.into(),
            external_harness: self.inner.options.harnesses.contains_key(address),
        }
    }

    pub(super) fn defer_execution(
        &self,
        state: &mut State,
        address: &str,
        error: Option<String>,
    ) -> Result<()> {
        self.commit(
            state,
            Record::ExecutionDeferred {
                address: address.into(),
                error: error.map(bounded_failure),
            },
        )?;
        state.agent_mut(address)?.active_epoch = None;
        Ok(())
    }

    pub(super) fn schedule_locked(&self, state: &mut State, address: &str) -> Result<()> {
        self.start_ready(state, address, Trigger::Released)
    }

    /// Whether retrying this delivery may start a worker. Verify the original
    /// payload first. A host can return the receipt directly if no wake is due.
    pub fn input_retry_needs_capacity(&self, receipt: &Receipt) -> Result<bool> {
        let state = self.inner.state.lock().unwrap();
        let agent = state.agent(&receipt.agent)?;
        let ready = self.wakes_on_delivery(&state, receipt)?
            && (agent.resumes_on_delivery(receipt, false)
                || self.ready_to_start(&state, agent, Trigger::Delivery(receipt)));
        // The receipt is already durable. A blocked queue needs no execution slot.
        Ok(ready
            && agent
                .blocked_input(&state, &self.inner.options.limits)
                .is_none())
    }

    /// Whether an explicit advance may start a worker, assuming the caller
    /// has resolved any outstanding cleanup or side-effect review.
    /// This is a scheduling hint. Advance rechecks all admission conditions.
    pub fn advance_needs_capacity(&self, address: &str) -> Result<bool> {
        let state = self.inner.state.lock().unwrap();
        self.check_advance(&state, address)
    }

    pub(super) fn check_advance(&self, state: &State, address: &str) -> Result<bool> {
        let agent = state.agent(address)?;
        let ready = agent.active_epoch.is_none()
            && match agent.snapshot.status {
                AgentStatus::Interrupted | AgentStatus::Stopped => {
                    !agent.inbox.is_empty() || agent.continuing_turn()
                }
                _ => agent.ready(state, Trigger::Advance, &self.inner.options.limits),
            };
        if ready && agent.snapshot.job_needing_review().is_none() {
            self.check_next_input(state, agent)?;
        }
        Ok(ready)
    }

    // A blocked next Turn cannot undo the delivery or settlement that woke it.
    fn can_activate(&self, state: &mut State, address: &str) -> Result<bool> {
        if let Err(error) = self.check_next_input(state, state.agent(address)?) {
            state.agent_mut(address)?.snapshot.last_error = Some(error.to_string());
            return Ok(false);
        }
        Ok(true)
    }

    fn ready_to_start(&self, state: &State, agent: &AgentState, trigger: Trigger<'_>) -> bool {
        agent.active_epoch.is_none()
            && agent.snapshot.job_needing_review().is_none()
            && (!agent.external_harness
                || self
                    .inner
                    .options
                    .harnesses
                    .contains_key(&agent.snapshot.address))
            && agent.ready(state, trigger, &self.inner.options.limits)
    }

    pub(super) fn start_ready(
        &self,
        state: &mut State,
        address: &str,
        trigger: Trigger<'_>,
    ) -> Result<()> {
        ensure_open(state)?;
        self.ensure_journal_healthy()?;
        let agent = state.agent(address)?;
        if !self.ready_to_start(state, agent, trigger) || !self.can_activate(state, address)? {
            return Ok(());
        }
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            Error::InvalidArgument("activating a session requires a Tokio runtime".into())
        })?;
        let epoch = self.commit(state, self.execution_started(address))?;
        self.spawn_worker(state, address, epoch, runtime, Work::Turn)
    }

    pub(super) fn spawn_worker(
        &self,
        state: &mut State,
        address: &str,
        epoch: u64,
        runtime: tokio::runtime::Handle,
        work: Work,
    ) -> Result<()> {
        let agent = state.agent_mut(address)?;
        agent.active_epoch = Some(epoch);
        let mut workers = self.inner.workers.lock().unwrap();
        workers.retain(|_, worker| !worker.join.is_finished());
        let (cancel, receive_cancel) = watch::channel(None);
        let (complete, done) = watch::channel(None);
        // The host's delivery policy is local to that submission. The worker
        // uses the Session's normal delegation and background wake policies.
        let mut session = self.clone();
        session.defer_input_wakes = false;
        let target = address.to_string();
        let join = runtime.spawn(async move {
            let result = match work {
                Work::Turn => match session.drive_agent(&target, epoch, receive_cancel).await {
                    Ok(()) => Ok(()),
                    Err(failure) => session.settle_worker_failure(&target, epoch, failure),
                },
                Work::Compaction(setup, status, turn) => {
                    session
                        .drive_compaction(&target, epoch, *setup, status, turn, receive_cancel)
                        .await
                }
            };
            let outcome = result.as_ref().map(|_| ()).map_err(ToString::to_string);
            session.record_worker_outcome(&target, epoch, outcome.clone());
            let _ = complete.send(Some(outcome));
            result
        });
        workers.insert(
            epoch,
            Worker {
                address: address.into(),
                cancel,
                done,
                join,
            },
        );
        Ok(())
    }

    async fn drive_agent(
        &self,
        address: &str,
        epoch: u64,
        cancel: watch::Receiver<Option<crate::StopSource>>,
    ) -> std::result::Result<(), DriveFailure> {
        let settle_cancelled = || {
            self.settle_cancelled(address, epoch)
                .map_err(DriveFailure::Cleanup)
        };
        loop {
            if cancel.borrow().is_some() || self.inner.state.lock().unwrap().closing {
                return settle_cancelled();
            }
            #[cfg(feature = "test_support")]
            crate::test_support::wait_before_turn_admission(self.events_path()).await;
            let Some(mut work) = self.accept_turn(address, epoch)? else {
                return settle_cancelled();
            };
            #[cfg(feature = "test_support")]
            crate::test_support::wait_after_turn_start(self.events_path()).await;
            let execution = work.execution;
            let turn = work.turn;
            let reply = work.reply.take();
            let prepare = async {
                let selection = self.resolve_defaults(address, work.config)?;
                let mut setup = self
                    .with_turn_tools(address, execution, turn, &selection)?
                    .setup_with_tools(address, selection)?;
                setup.input_sources = work.sources;
                setup.input_skills = work.skills;
                setup.feedback_before_wait = work.feedback_before_wait;
                if !setup.selection.no_skills {
                    setup
                        .input_skills
                        .extend(setup.selection.bootstrap_skill.clone());
                }
                setup.resume_turn = work.resume_turn;
                setup.resume_input_turn = work.resume_input_turn;
                setup.start_turn(execution, turn, &cancel).await
            };
            let mut run = match prepare.await {
                Ok(run) => run,
                Err(error) => return self.settle_start_failure(address, epoch, turn, error),
            };
            let source = *cancel.borrow();
            if source.is_some() || self.inner.state.lock().unwrap().closing {
                run.cleanup(source.unwrap_or(crate::StopSource::SessionClosed))
                    .await
                    .map_err(DriveFailure::Cleanup)?;
                return settle_cancelled();
            }
            if let Some((request_id, decision)) = reply {
                let waits = {
                    let mut state = self.inner.state.lock().unwrap();
                    std::mem::take(&mut state.agent_mut(address)?.paused_job_waits)
                };
                run.restore_job_waits(waits);
                if let Err(error) = run.reply_permission(&request_id, decision).await {
                    run.cleanup(crate::StopSource::Unknown)
                        .await
                        .map_err(DriveFailure::Cleanup)?;
                    return Err(error.into());
                }
            }
            let output = match run.drive().await {
                Ok(WorkerExit::Completed(output)) => output,
                Ok(WorkerExit::Paused) => {
                    #[cfg(feature = "test_support")]
                    crate::test_support::wait_after_question_pause(self.events_path()).await;
                    return Ok(());
                }
                Ok(WorkerExit::Permission(request)) => {
                    let pause =
                        self.wait_for_permission(address, epoch, request, run.take_job_waits());
                    if matches!(pause, Ok(true)) {
                        return Ok(());
                    }
                    let source = cancel.borrow().unwrap_or(crate::StopSource::Unknown);
                    run.cleanup(source).await.map_err(DriveFailure::Cleanup)?;
                    pause?;
                    return settle_cancelled();
                }
                Ok(WorkerExit::Cancelled) => return settle_cancelled(),
                Err(error) => return Err(error),
            };

            let (delegated_preview, mut retained) =
                self.delegated_preview(address, &output.text).await?;
            let mut state = self.inner.state.lock().unwrap();
            let agent = state.agent(address)?;
            if agent.active_epoch != Some(epoch) {
                return Ok(());
            }
            if agent.snapshot.status == AgentStatus::Stopped
                || state.closing
                || cancel.borrow().is_some()
            {
                drop(state);
                return settle_cancelled();
            }
            if agent.snapshot.execution_id != Some(execution)
                || agent.snapshot.turn != Some(turn)
                || output.turn != turn
            {
                return Err(Error::ExecutionNotActive(execution).into());
            }
            let shared = agent.snapshot.assignment.is_some()
                || !agent.snapshot.pending_delegations.is_empty();
            let usage = agent.model_usage.turn_totals(Some(turn));
            self.commit(
                &mut state,
                Record::TurnSettled {
                    delegated_preview,
                    address: address.into(),
                    status: AgentStatus::Idle,
                    output: Some(output.text.clone()),
                    error: None,
                    resume_blocked: false,
                    turn: Some(turn),
                    usage,
                },
            )?;
            if let Some(reservation) = &mut retained {
                reservation.keep();
            }
            self.publish_locked(
                &mut state,
                address,
                execution,
                turn,
                UiEvent::Done { output },
            );
            let agent = state.agent(address)?;
            if agent.snapshot.job_needing_review().is_some()
                || shared && self.needs_host_wake(&state, agent)
                || !agent
                    .inbox
                    .iter()
                    .any(|entry| self.wakes_inline(&entry.input))
                || !self.can_activate(&mut state, address)?
            {
                state.agent_mut(address)?.active_epoch = None;
                return Ok(());
            }
            self.commit(&mut state, self.execution_started(address))?;
        }
    }

    fn settle_start_failure(
        &self,
        address: &str,
        epoch: u64,
        turn: u64,
        error: Error,
    ) -> std::result::Result<(), DriveFailure> {
        let mut state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        if agent.active_epoch != Some(epoch) {
            return Ok(());
        }
        // Close fences execution under the state lock before signalling workers.
        if state.closing || agent.snapshot.status == AgentStatus::Stopped {
            drop(state);
            return self
                .settle_cancelled(address, epoch)
                .map_err(DriveFailure::Cleanup);
        }
        // Preparation never dispatches tools. End only this execution so advance
        // can restore the submitted queue and its exact decision on the same Turn.
        if !agent.has_resumable_batch()
            || !state.has_undispatched_calls(turn)
            || matches!(error, Error::InterruptedOpenTool(_))
        {
            return Err(error.into());
        }
        self.defer_execution(&mut state, address, Some(error.to_string()))?;
        Ok(())
    }

    fn settle_worker_failure(
        &self,
        address: &str,
        epoch: u64,
        failure: DriveFailure,
    ) -> Result<()> {
        self.settle_failure(address, epoch, &failure)?;
        match failure {
            DriveFailure::Execution(_) | DriveFailure::PartialReply(..) => Ok(()),
            DriveFailure::Cleanup(error) => Err(error),
        }
    }

    fn wait_for_permission(
        &self,
        address: &str,
        epoch: u64,
        request: crate::query::PermissionRequest,
        waits: crate::query::PausedJobWaits,
    ) -> Result<bool> {
        let mut state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        if state.closing
            || agent.active_epoch != Some(epoch)
            || agent.snapshot.status != AgentStatus::Running
        {
            return Ok(false);
        }
        self.commit(
            &mut state,
            Record::PermissionWaiting {
                address: address.into(),
                request,
            },
        )?;
        let agent = state.agent_mut(address)?;
        agent.paused_job_waits = waits;
        agent.active_epoch = None;
        Ok(true)
    }

    pub(crate) fn turn_setup(
        &self,
        address: &str,
        selection: super::AgentConfig,
    ) -> Result<TurnSetup> {
        let selection = self.resolve_defaults(address, selection)?;
        self.with_current_tools()
            .setup_with_tools(address, selection)
    }

    fn setup_with_tools(&self, address: &str, selection: super::AgentConfig) -> Result<TurnSetup> {
        let config = Arc::new(self.current_model_config().into_owned());
        let resolved = self.resolve_runtime(address, &selection, &config)?;
        Ok(TurnSetup {
            session: self.clone(),
            conversation: crate::conversation::address::ConversationAddress::parse(address)
                .map_err(Error::InvalidArgument)?,
            workspace: self.workspace_for(&selection).to_owned(),
            selection,
            config,
            resolved,
            input_sources: Arc::from([InputSource::User]),
            input_skills: Vec::new(),
            feedback_before_wait: false,
            resume_turn: false,
            resume_input_turn: None,
        })
    }

    pub(crate) fn resolve_runtime(
        &self,
        address: &str,
        selection: &super::AgentConfig,
        routes: &crate::config::Config,
    ) -> Result<ResolvedRuntime> {
        let config = super::resolve_agent_model(
            routes,
            selection,
            self.inner.options.limits.max_output_tokens_per_request,
        )?;
        let registry = self.selected_tools(address, selection, &config, true)?;
        let directory = crate::query::discovery::directory(self, &registry)?;
        Ok(ResolvedRuntime {
            config,
            registry: registry.into(),
            directory,
        })
    }

    fn settle_cancelled(&self, address: &str, epoch: u64) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        if state.agent_mut(address)?.active_epoch != Some(epoch) {
            return Ok(());
        }
        self.settle_open_summary(&mut state, address, UnfinishedSummary::Cancelled)?;
        let agent = state.agent(address)?;
        let turn = agent.snapshot.turn.filter(|_| !agent.accepted.is_empty());
        let fallback = state.closing.then_some(crate::StopSource::SessionClosed);
        let cancellation_error = turn.and_then(|turn| {
            self.settle_cancelled_turn(&mut state, address, turn, fallback)
                .err()
        });
        let resume_blocked = matches!(cancellation_error, Some(Error::InterruptedOpenTool(_)));
        let cleanup = if resume_blocked {
            cancellation_error.as_ref().map(ToString::to_string)
        } else {
            state
                .cleanup_failures
                .get(address)
                .cloned()
                .or_else(|| cancellation_error.as_ref().map(ToString::to_string))
        };
        let record = self.unfinished_settlement(state.agent(address)?, cleanup, resume_blocked);
        self.commit(&mut state, record)?;
        state.agent_mut(address)?.active_epoch = None;
        self.resume_after_stop(&mut state, address)?;
        cancellation_error.map_or(Ok(()), Err)
    }

    pub(super) fn resume_after_stop(&self, state: &mut State, address: &str) -> Result<()> {
        let agent = state.agent(address)?;
        if !state.closing
            && agent.snapshot.status == AgentStatus::Stopped
            && !state.cleanup_failures.contains_key(address)
            && agent.inbox.iter().any(|entry| {
                entry.input.activation == Activation::Wake
                    && match entry.input.source {
                        InputSource::Delegation { .. }
                        | InputSource::QuestionReply {
                            required: false, ..
                        } => agent.continue_queued,
                        InputSource::User | InputSource::Host(_) => {
                            agent.continue_queued
                                || agent
                                    .stopped_at
                                    .is_some_and(|stopped| entry.queued_at > stopped)
                        }
                        _ => false,
                    }
            })
        {
            self.resume(state, address, None)?;
            if !self.needs_host_wake(state, state.agent(address)?) {
                self.schedule_locked(state, address)?;
            }
        }
        Ok(())
    }

    fn settle_failure(&self, address: &str, epoch: u64, failure: &DriveFailure) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        if agent.active_epoch != Some(epoch) {
            return Ok(());
        }
        if state.closing
            && matches!(
                failure,
                DriveFailure::Execution(Error::ExecutionNotActive(_))
            )
            || agent.snapshot.status == AgentStatus::Stopped
                && matches!(
                    failure,
                    DriveFailure::Execution(_) | DriveFailure::PartialReply(..)
                )
        {
            drop(state);
            return self.settle_cancelled(address, epoch);
        }
        let (error, partial_reply) = match failure {
            DriveFailure::PartialReply(error, reply) => (error, Some(reply.clone())),
            DriveFailure::Execution(error) | DriveFailure::Cleanup(error) => (error, None),
        };
        let reason = match error {
            Error::Provider { kind, .. } => kind.as_event_kind(),
            Error::InvalidEventStream(message) if message == "model usage overflow" => {
                "usage_overflow"
            }
            _ => error.code(),
        };
        if let Some(turn) = agent.snapshot.turn.filter(|_| agent.continuing_turn())
            && let Some(TurnProgress::Started { model_interruption }) =
                state.turns.progress(address, turn)
        {
            let reason = model_interruption.as_deref().unwrap_or(reason).to_owned();
            self.append_execution_fact(
                &mut state,
                EventPayload::TurnInterrupted {
                    ts: timestamp()?,
                    conversation: address.into(),
                    turn,
                    partial_reply,
                    reason,
                },
            )?;
        }
        self.settle_open_summary(
            &mut state,
            address,
            UnfinishedSummary::Interrupted("Execution ended before compaction settled"),
        )?;
        let record = self.unfinished_settlement(
            state.agent(address)?,
            Some(error.to_string()),
            matches!(error, Error::InterruptedOpenTool(_)),
        );
        self.commit(&mut state, record)?;
        state.agent_mut(address)?.active_epoch = None;
        Ok(())
    }

    pub(super) fn unfinished_settlement(
        &self,
        agent: &AgentState,
        error: Option<String>,
        resume_blocked: bool,
    ) -> Record {
        let error = error.map(bounded_failure);
        let delegated_preview = error
            .as_deref()
            .filter(|_| agent.snapshot.assignment.is_some())
            .and_then(|message| self.failure_preview(message));
        Record::TurnSettled {
            delegated_preview,
            address: agent.snapshot.address.clone(),
            status: if error.is_some() {
                AgentStatus::Interrupted
            } else {
                AgentStatus::Stopped
            },
            output: None,
            error,
            resume_blocked,
            turn: agent.snapshot.turn.filter(|_| agent.continuing_turn()),
            usage: agent.pending_usage(),
        }
    }

    pub(crate) fn remember_foreground_output_failure(&self, address: &str) -> Error {
        let message = format!(
            "agent '{address}': tool output could not be durably captured; execution stopped before the next model request"
        );
        self.inner
            .foreground_output_failures
            .lock()
            .unwrap()
            .insert(address.into(), message.clone());
        Error::InvalidEventStream(message)
    }

    pub(crate) fn note_cleanup_failure(&self, address: &str, message: String) -> Error {
        let mut state = self.inner.state.lock().unwrap();
        self.commit(
            &mut state,
            Record::CleanupFailed {
                address: address.into(),
                message: message.clone(),
            },
        )
        .err()
        .unwrap_or(Error::InvalidEventStream(message))
    }

    #[cfg(test)]
    pub(crate) fn begin_test_turn(&self, address: &str) -> (u64, u64) {
        let mut state = self.inner.state.lock().unwrap();
        self.commit(
            &mut state,
            Record::AgentCreated {
                external_harness: false,
                task: None,
                title: None,
                command_id: format!("create-{address}"),
                fingerprint: String::new(),
                address: address.into(),
                config: crate::AgentConfig::default(),
            },
        )
        .unwrap();
        let execution = self
            .commit(
                &mut state,
                Record::ExecutionStarted {
                    external_harness: false,
                    address: address.into(),
                },
            )
            .unwrap();
        let agent = state.agent_mut(address).unwrap();
        agent.active_epoch = Some(execution);
        let turn = execution + 1;
        agent.snapshot.turn = Some(turn);
        (execution, turn)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::config::{
        ApiKey, Config, DiscoveryConfig, HandoffConfig, LogsConfig, ModelConfig, ModelRef,
        PluginConfig, ProviderConfig, ProviderFormat, ThinkLevel, UpdateConfig,
    };
    use crate::event::EventPayload;
    use crate::{
        AdapterFuture, AgentConfig, Error, ModelAdapter, ModelRequest, ModelStream, Session,
    };
    use tokio::sync::{Notify, watch};

    use super::super::{AgentStatus, Input, SessionOptions, Worker};
    use super::Record;

    #[derive(Debug)]
    struct GatedModel {
        started: Arc<Notify>,
        resume: Arc<Notify>,
    }

    impl ModelAdapter for GatedModel {
        fn stream(&self, _request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
            let started = self.started.clone();
            let resume = self.resume.clone();
            Box::pin(async move {
                started.notify_one();
                resume.notified().await;
                Err(Error::InvalidEventStream("fixture provider failure".into()))
            })
        }
    }

    fn model_config() -> Config {
        let default_model = ModelRef::new("openai", "runtime-test");
        let models = BTreeMap::from([(
            default_model.clone(),
            ModelConfig {
                request: None,
                think: ThinkLevel::Off,
                reasoning_effort: None,
                service_tier: None,
                context_window: Some(32_000),
                max_output_tokens: Some(128),
                purpose: String::new(),
                output: Default::default(),
            },
        )]);
        let providers = BTreeMap::from([(
            "openai".into(),
            ProviderConfig {
                format: ProviderFormat::OpenAiChat,
                base_url: "https://example.invalid/v1".into(),
                api_key: ApiKey::Plaintext("test".into()),
                options: Default::default(),
            },
        )]);
        Config {
            models,
            providers,
            default_model,
            discovery: DiscoveryConfig::default(),
            handoff: HandoffConfig::default(),
            logs: LogsConfig::default(),
            plugin: PluginConfig::default(),
            update: UpdateConfig::default(),
        }
    }

    async fn session_with_agent() -> (tempfile::TempDir, Session) {
        let directory = tempfile::tempdir().unwrap();
        let config = Config {
            models: BTreeMap::new(),
            providers: BTreeMap::new(),
            default_model: crate::config::ModelRef::default(),
            discovery: DiscoveryConfig::default(),
            handoff: HandoffConfig::default(),
            logs: LogsConfig::default(),
            plugin: PluginConfig::default(),
            update: UpdateConfig::default(),
        };
        let options = SessionOptions::new(directory.path(), directory.path().join("data"), config);
        let session = Session::open(options).await.unwrap();
        let mut state = session.inner.state.lock().unwrap();
        session
            .commit(
                &mut state,
                Record::AgentCreated {
                    external_harness: false,
                    task: None,
                    title: None,
                    command_id: "create-main".into(),
                    fingerprint: String::new(),
                    address: "main".into(),
                    config: AgentConfig::default(),
                },
            )
            .unwrap();
        drop(state);
        (directory, session)
    }

    async fn running_session() -> (tempfile::TempDir, Session, u64) {
        let (directory, session) = session_with_agent().await;
        let epoch = 17;
        let mut state = session.inner.state.lock().unwrap();
        session
            .commit(
                &mut state,
                Record::ExecutionStarted {
                    external_harness: false,
                    address: "main".into(),
                },
            )
            .unwrap();
        state.agent_mut("main").unwrap().active_epoch = Some(epoch);
        drop(state);
        (directory, session, epoch)
    }

    #[tokio::test]
    async fn wait_for_agent_returns_snapshot_when_agent_is_idle() {
        let (_directory, session) = session_with_agent().await;
        let snapshot = session.wait_for_agent("main").await.unwrap();
        assert_eq!(AgentStatus::Idle, snapshot.status);
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn wait_for_agent_reports_missing_or_empty_worker_completion() {
        let (_directory, session, _) = running_session().await;
        let missing = session.wait_for_agent("main").await.unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("running agent has no active worker")
        );
        session.close().await.unwrap();

        let (_directory, session, epoch) = running_session().await;
        let (cancel, _) = watch::channel(None);
        let (complete, done) = watch::channel(None);
        let join = tokio::spawn(async { Ok::<(), Error>(()) });
        drop(complete);
        session.inner.workers.lock().unwrap().insert(
            epoch,
            Worker {
                address: "main".into(),
                cancel,
                done,
                join,
            },
        );

        let empty = session.wait_for_agent("main").await.unwrap_err();
        assert!(
            empty
                .to_string()
                .contains("agent worker ended without publishing a completion result")
        );
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn wait_for_agent_returns_a_typed_timeout() {
        let (_directory, session, epoch) = running_session().await;
        let (cancel, _) = watch::channel(None);
        let (complete, done) = watch::channel(None);
        let join = tokio::spawn(async { Ok::<(), Error>(()) });
        session.inner.workers.lock().unwrap().insert(
            epoch,
            Worker {
                address: "main".into(),
                cancel,
                done,
                join,
            },
        );

        let error = session
            .wait_for_agent_with_timeout("main", Duration::from_millis(10))
            .await
            .unwrap_err();
        assert!(matches!(error, Error::AgentWaitTimeout));
        drop(complete);
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn wait_for_agent_surfaces_completed_error_after_terminal_state_and_worker_pruning() {
        let (_directory, session, epoch) = running_session().await;
        {
            let mut state = session.inner.state.lock().unwrap();
            session
                .commit(
                    &mut state,
                    Record::TurnSettled {
                        delegated_preview: None,
                        address: "main".into(),
                        status: AgentStatus::Interrupted,
                        output: None,
                        error: Some("worker cleanup failure".into()),
                        resume_blocked: false,
                        turn: None,
                        usage: Default::default(),
                    },
                )
                .unwrap();
            state.agent_mut("main").unwrap().active_epoch = None;
        }
        let (cancel, _) = watch::channel(None);
        let (complete, done) = watch::channel(Some(Err("worker cleanup failure".into())));
        drop(complete);
        let join = tokio::spawn(async {
            Err::<(), _>(Error::InvalidEventStream("worker cleanup failure".into()))
        });
        session.record_worker_outcome("main", epoch, Err("worker cleanup failure".into()));
        session.inner.workers.lock().unwrap().insert(
            epoch,
            Worker {
                address: "main".into(),
                cancel,
                done,
                join,
            },
        );

        assert_eq!(
            AgentStatus::Interrupted,
            session.agent("main").unwrap().status
        );
        let error = session.wait_for_agent("main").await.unwrap_err();
        assert!(error.to_string().contains("worker cleanup failure"));

        let worker = session
            .inner
            .workers
            .lock()
            .unwrap()
            .remove(&epoch)
            .unwrap();
        let _ = worker.join.await;
        let error = session.wait_for_agent("main").await.unwrap_err();
        assert!(error.to_string().contains("worker cleanup failure"));
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn wait_for_agent_uses_newer_success_instead_of_stale_worker_failure() {
        let (_directory, session, epoch) = running_session().await;
        {
            let mut state = session.inner.state.lock().unwrap();
            session
                .commit(
                    &mut state,
                    Record::TurnSettled {
                        delegated_preview: None,
                        address: "main".into(),
                        status: AgentStatus::Idle,
                        output: None,
                        error: None,
                        resume_blocked: false,
                        turn: None,
                        usage: Default::default(),
                    },
                )
                .unwrap();
            state.agent_mut("main").unwrap().active_epoch = None;
        }
        session.record_worker_outcome("main", epoch - 1, Err("stale worker failure".into()));
        let (cancel, _) = watch::channel(None);
        let (complete, done) = watch::channel(Some(Ok(())));
        drop(complete);
        let join = tokio::spawn(async { Ok::<(), Error>(()) });
        session.inner.workers.lock().unwrap().insert(
            epoch,
            Worker {
                address: "main".into(),
                cancel,
                done,
                join,
            },
        );

        let snapshot = session.wait_for_agent("main").await.unwrap();
        assert_eq!(AgentStatus::Idle, snapshot.status);

        session.record_worker_outcome("main", epoch, Ok(()));
        session.record_worker_outcome("main", epoch - 1, Err("late stale failure".into()));
        let worker = session
            .inner
            .workers
            .lock()
            .unwrap()
            .remove(&epoch)
            .unwrap();
        let _ = worker.join.await;

        let snapshot = session.wait_for_agent("main").await.unwrap();
        assert_eq!(AgentStatus::Idle, snapshot.status);
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn poisoned_writer_failure_reaches_waiter_through_production_worker() {
        let directory = tempfile::tempdir().unwrap();
        let started = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        let mut options = SessionOptions::new(
            directory.path(),
            directory.path().join("data"),
            model_config(),
        );
        options.model_adapter = Some(Arc::new(GatedModel {
            started: started.clone(),
            resume: resume.clone(),
        }));
        let session = Session::open(options).await.unwrap();
        session
            .create_agent(
                "create-main",
                "main",
                AgentConfig {
                    no_skills: true,
                    ..AgentConfig::default()
                },
            )
            .unwrap();
        session
            .send(Input::new("request", "main", "finish the task"))
            .unwrap();

        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .expect("production worker did not reach the model adapter");
        session
            .inner
            .writer
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .fail_next_write_for_test();
        resume.notify_one();

        let waiter = tokio::time::timeout(Duration::from_secs(2), session.wait_for_agent("main"))
            .await
            .expect("waiter did not return promptly");
        let error = waiter.unwrap_err();
        assert!(
            error
                .to_string()
                .contains("injected event journal write failure")
        );
        assert_eq!(AgentStatus::Running, session.agent("main").unwrap().status);

        let close_error = session.close().await.unwrap_err();
        assert!(
            close_error
                .to_string()
                .contains("injected event journal write failure")
        );
        assert_eq!(AgentStatus::Running, session.agent("main").unwrap().status);
        let events = session.events(0, 256).unwrap();
        assert!(!events.iter().any(|event| matches!(
            &event.payload,
            EventPayload::TurnCancelled { conversation, .. }
                | EventPayload::TurnInterrupted { conversation, .. }
                if conversation == "main"
        ) || matches!(
            &event.payload,
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.operation"
                    && value["record"]["operation"] == "turn_settled"
        )));
    }
}
