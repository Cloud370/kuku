use std::sync::Arc;

use tokio::sync::watch;

use crate::event::{EventPayload, EventStore};
use crate::query::{PermissionChoice, UiEvent};
use crate::{Error, Result};

use super::boundary::TurnWork;
use super::record::{Record, State, timestamp};
use super::usage::UnfinishedSummary;
use super::{Activation, AgentStatus, InputSource, Session, Worker, ensure_open};

enum DriveFailure {
    Execution(Error),
    Cleanup(Error),
}

pub(super) enum Work {
    Turn,
    Compaction(Box<crate::Query>, AgentStatus),
}

impl From<Error> for DriveFailure {
    fn from(error: Error) -> Self {
        Self::Execution(error)
    }
}

impl Session {
    pub(super) fn schedule_locked(&self, state: &mut State, address: &str) -> Result<()> {
        ensure_open(state)?;
        self.ensure_journal_healthy()?;
        let agent = state.agent(address)?;
        if matches!(
            agent.snapshot.status,
            AgentStatus::Stopped | AgentStatus::Interrupted | AgentStatus::Waiting
        ) {
            return Ok(());
        }
        if agent.active_epoch.is_some() {
            return Ok(());
        }
        if agent.snapshot.job_needing_review().is_some()
            || agent.inbox.is_empty() && agent.permission_reply.is_none()
        {
            return Ok(());
        }
        let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
            Error::InvalidArgument("activating a session requires a Tokio runtime".into())
        })?;
        let epoch = self.commit(
            state,
            Record::ExecutionStarted {
                address: address.into(),
            },
        )?;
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
        let (cancel, receive_cancel) = watch::channel(false);
        let (complete, done) = watch::channel(None);
        let session = self.clone();
        let target = address.to_string();
        let join = runtime.spawn(async move {
            let result = match work {
                Work::Turn => match session.drive_agent(&target, epoch, receive_cancel).await {
                    Ok(()) => Ok(()),
                    Err(failure) => session.settle_worker_failure(&target, epoch, failure),
                },
                Work::Compaction(query, status) => {
                    session
                        .drive_compaction(&target, epoch, *query, status, receive_cancel)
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
        mut cancel: watch::Receiver<bool>,
    ) -> std::result::Result<(), DriveFailure> {
        let settle_cancelled = || {
            self.settle_cancelled(address, epoch)
                .map_err(DriveFailure::Cleanup)
        };
        loop {
            if *cancel.borrow() || self.inner.state.lock().unwrap().closing {
                return settle_cancelled();
            }
            let Some(mut work) = self.accept_turn(address, epoch)? else {
                return settle_cancelled();
            };
            let execution = work.execution;
            let turn = work.turn;
            let reply = work.reply.take();
            let query = self.build_query(address, work)?;
            let mut run = match query.start_nested(&cancel).await {
                Err(Error::Io(error))
                    if error.kind() == std::io::ErrorKind::Interrupted && *cancel.borrow() =>
                {
                    return settle_cancelled();
                }
                result => result?,
            };
            if *cancel.borrow() || self.inner.state.lock().unwrap().closing {
                self.cleanup_failed_run(address, execution, turn, &mut run)
                    .await
                    .map_err(DriveFailure::Cleanup)?;
                return settle_cancelled();
            }
            if let Some((request_id, allow)) = reply {
                let original_id = self
                    .agent(address)?
                    .permission
                    .map(|request| request.tool_call_id)
                    .ok_or(Error::PermissionRequestNotPending(request_id))?;
                run.decide(
                    &original_id,
                    if allow {
                        PermissionChoice::Once
                    } else {
                        PermissionChoice::Deny
                    },
                )
                .await?;
            }
            let mut cancelling = false;
            let mut cleanup_failure = None;
            loop {
                let event = if cancelling {
                    run.next_with_tool_faults().await
                } else {
                    tokio::select! {
                        biased;
                        _ = cancel.changed() => { cancelling = true; run.cancel(); continue }
                        result = run.next_with_tool_faults() => result,
                    }
                };
                let event = match event {
                    Ok(event) => event,
                    Err(error) => {
                        self.cleanup_failed_run(address, execution, turn, &mut run)
                            .await
                            .map_err(DriveFailure::Cleanup)?;
                        if matches!(error, Error::ExecutionNotActive(id) if id == execution) {
                            return settle_cancelled();
                        }
                        return Err(error.into());
                    }
                };
                let Some((event, faults)) = event else {
                    if cancelling {
                        settle_cancelled()?;
                        return cleanup_failure
                            .map_or(Ok(()), |error| Err(DriveFailure::Cleanup(error)));
                    }
                    return Err(Error::InvalidEventStream(format!(
                        "agent '{address}' execution ended without a durable completion"
                    ))
                    .into());
                };
                if !matches!(
                    event,
                    UiEvent::Done { .. } | UiEvent::PermissionRequested { .. }
                ) {
                    self.publish(address, execution, turn, event.clone());
                }
                let output_failure = faults
                    .output_persistence_failed
                    .then(|| self.remember_foreground_output_failure(address));
                if faults.cleanup_incomplete {
                    let message = format!(
                        "agent '{address}' tool cleanup did not finish; owned resources may remain"
                    );
                    let mut state = self.inner.state.lock().unwrap();
                    let result = self.commit(
                        &mut state,
                        Record::CleanupFailed {
                            address: address.into(),
                            message: message.clone(),
                        },
                    );
                    cleanup_failure.get_or_insert_with(|| {
                        result.err().unwrap_or(Error::InvalidEventStream(message))
                    });
                    cancelling = true;
                    continue;
                }
                if let Some(error) = output_failure {
                    self.cleanup_failed_run(address, execution, turn, &mut run)
                        .await
                        .map_err(DriveFailure::Cleanup)?;
                    return Err(DriveFailure::Cleanup(error));
                }
                match event {
                    UiEvent::Done { output, .. } => {
                        let mut state = self.inner.state.lock().unwrap();
                        if state.agent_mut(address)?.active_epoch != Some(epoch) {
                            return Ok(());
                        }
                        cancelling |= state.agents[address].snapshot.status == AgentStatus::Stopped;
                        if cancelling || state.closing {
                            drop(state);
                            return settle_cancelled();
                        }
                        let waiting = state.agents[address].snapshot.question.is_some();
                        let usage = state.agents[address]
                            .model_usage
                            .turn_totals(Some(output.turn));
                        self.commit(
                            &mut state,
                            Record::TurnSettled {
                                address: address.into(),
                                status: if waiting {
                                    AgentStatus::Waiting
                                } else {
                                    AgentStatus::Idle
                                },
                                output: Some(output.text.clone()),
                                error: None,
                                resume_blocked: false,
                                turn: Some(output.turn),
                                usage,
                            },
                        )?;
                        self.publish_locked(
                            &mut state,
                            address,
                            execution,
                            turn,
                            UiEvent::Done {
                                output,
                                usage: None,
                                turn,
                            },
                        );
                        let pending = &state.agents[address].inbox;
                        if waiting
                            || state.agents[address]
                                .snapshot
                                .job_needing_review()
                                .is_some()
                            || !pending
                                .iter()
                                .any(|entry| entry.input.activation == Activation::Wake)
                        {
                            state.agent_mut(address)?.active_epoch = None;
                            return Ok(());
                        }
                        self.commit(
                            &mut state,
                            Record::ExecutionStarted {
                                address: address.into(),
                            },
                        )?;
                        break;
                    }
                    UiEvent::Cancelled { .. } => {
                        settle_cancelled()?;
                        return cleanup_failure
                            .map_or(Ok(()), |error| Err(DriveFailure::Cleanup(error)));
                    }
                    UiEvent::PermissionRequested { mut request } => {
                        request.id = format!(
                            "permission:{address}:{}:{}",
                            request.turn, request.tool_call_id
                        );
                        if self.wait_for_permission(address, epoch, request)? {
                            return Ok(());
                        }
                        self.cleanup_failed_run(address, execution, turn, &mut run)
                            .await
                            .map_err(DriveFailure::Cleanup)?;
                        return settle_cancelled();
                    }
                    UiEvent::TextDelta { .. }
                    | UiEvent::ThinkingDelta { .. }
                    | UiEvent::ModelProgress { .. }
                    | UiEvent::ModelOutputUsage { .. }
                    | UiEvent::ToolStart { .. }
                    | UiEvent::ToolOutput { .. }
                    | UiEvent::ToolIo { .. }
                    | UiEvent::ToolEnd { .. }
                    | UiEvent::Error { .. }
                    | UiEvent::ModelRequest { .. }
                    | UiEvent::ModelRecovery { .. }
                    | UiEvent::Log { .. }
                    | UiEvent::TurnStart { .. } => {}
                }
            }
        }
    }

    fn settle_worker_failure(
        &self,
        address: &str,
        epoch: u64,
        failure: DriveFailure,
    ) -> Result<()> {
        self.settle_failure(address, epoch, &failure)?;
        match failure {
            DriveFailure::Execution(_) => Ok(()),
            DriveFailure::Cleanup(error) => Err(error),
        }
    }

    fn wait_for_permission(
        &self,
        address: &str,
        epoch: u64,
        request: crate::query::PermissionRequest,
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
        state.agent_mut(address)?.active_epoch = None;
        Ok(true)
    }

    fn build_query(&self, address: &str, work: TurnWork) -> Result<crate::Query> {
        let bootstrap = work
            .config
            .bootstrap_skill
            .clone()
            .filter(|_| !work.config.no_skills);
        let mut query = self.query_for_config(address, work.config, work.text)?;
        query.input_source = work.source;
        query.input_skills = work.skills;
        query.input_skills.extend(bootstrap);
        query.runtime_execution = Some(work.execution);
        query.turn_override = Some(work.turn);
        query.skip_user_message = work.skip_user_message;
        query.input_delivery = work.delivery;
        query.input_images = work.images;
        query.resume_input_turn = work.resume_input_turn;
        Ok(query)
    }

    pub(super) fn query_for_config(
        &self,
        address: &str,
        config: super::AgentConfig,
        text: String,
    ) -> Result<crate::Query> {
        let config = self.resolve_defaults(address, config)?;
        let mut query = crate::query(text)
            .session(&self.inner.id)
            .conversation(address)
            .workspace(self.workspace_for(&config))
            .kuku_home(&self.inner.options.data_dir)
            .config(self.inner.options.model_config().into_owned());
        query.connection = config.connection.clone();
        query.reasoning_effort = config.reasoning_effort.clone();
        query.output = config.output;
        query.service_tier = config.service_tier.clone();
        query.authorizer = Some(self.inner.options.authorizer.clone());
        query.model_adapter = self.inner.options.model_adapter.clone();
        query.provider_trace = self.inner.options.provider_trace;
        query.tool_adapters = self.inner.tool_adapters.clone();
        query.runtime_limits = self.inner.options.limits.clone();
        query.model_capacity = Some(self.inner.model_capacity.clone());
        query.model_request_budget = self.inner.model_request_budget.clone();
        query.runtime = Some(Arc::downgrade(&self.inner));
        query.events_path_override = Some(self.inner.events_path.clone());
        if let Some(model) = &config.model {
            query = query.model(model);
        }
        if let Some(max_output_tokens) = config.max_output_tokens {
            query = query.max_output_tokens(max_output_tokens);
        }
        if let Some(prompts_dir) = &self.inner.options.prompts_dir {
            query = query.prompts_dir(prompts_dir);
        }
        if config.no_skills {
            query = query.no_skills();
        }
        if config.no_agents {
            query = query.no_agents();
        }
        query.agent_instructions = config.instructions.clone();
        query.tool_registry_override =
            Some(self.selected_tools(&config, &self.resolve_model(&config)?)?);
        Ok(query)
    }

    fn settle_cancelled(&self, address: &str, epoch: u64) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        if state.agent_mut(address)?.active_epoch != Some(epoch) {
            return Ok(());
        }
        self.settle_open_summary(&mut state, address, UnfinishedSummary::Cancelled)?;
        let agent = state.agent(address)?;
        let cancellation_error = if agent.accepted.is_empty() {
            None
        } else {
            agent
                .snapshot
                .turn
                .and_then(|turn| self.settle_cancelled_turn(address, turn).err())
        };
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
        let usage = agent.pending_usage();
        let turn = agent.snapshot.turn.filter(|_| !agent.accepted.is_empty());
        self.commit(
            &mut state,
            Record::TurnSettled {
                address: address.into(),
                status: if cleanup.is_some() {
                    AgentStatus::Interrupted
                } else {
                    AgentStatus::Stopped
                },
                output: None,
                error: cleanup,
                resume_blocked,
                turn,
                usage,
            },
        )?;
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
                    && matches!(entry.input.source, InputSource::Host(_))
                    && (agent.continue_queued
                        || agent
                            .stopped_at
                            .is_some_and(|stopped| entry.queued_at > stopped))
            })
        {
            self.resume(state, address, None)?;
            self.schedule_locked(state, address)?;
        }
        Ok(())
    }

    fn settle_failure(&self, address: &str, epoch: u64, failure: &DriveFailure) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        if agent.active_epoch != Some(epoch) {
            return Ok(());
        }
        if agent.snapshot.status == AgentStatus::Stopped
            && matches!(failure, DriveFailure::Execution(_))
        {
            drop(state);
            return self.settle_cancelled(address, epoch);
        }
        let (DriveFailure::Execution(error) | DriveFailure::Cleanup(error)) = failure;
        let usage = agent.pending_usage();
        let turn = agent.snapshot.turn.filter(|_| !agent.accepted.is_empty());
        if let Some(turn) = turn {
            self.interrupt_open_turn(address, turn, error.code())?;
        }
        self.settle_open_summary(
            &mut state,
            address,
            UnfinishedSummary::Interrupted("Execution ended before compaction settled"),
        )?;
        self.commit(
            &mut state,
            Record::TurnSettled {
                address: address.into(),
                status: AgentStatus::Interrupted,
                output: None,
                error: Some(error.to_string()),
                resume_blocked: matches!(error, Error::InterruptedOpenTool(_)),
                turn,
                usage,
            },
        )?;
        state.agent_mut(address)?.active_epoch = None;
        Ok(())
    }

    fn interrupt_open_turn(&self, address: &str, turn: u64, reason: &str) -> Result<()> {
        let mut cursor = turn;
        let mut started = false;
        loop {
            let events = self.events(cursor, 128)?;
            if events.is_empty() {
                break;
            }
            for event in events {
                cursor = event.id;
                match event.payload {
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
                    } if conversation == address && target == turn => return Ok(()),
                    _ => {}
                }
            }
        }
        if started {
            EventStore::open(self.events_path())?.append(EventPayload::TurnInterrupted {
                ts: timestamp()?,
                conversation: address.into(),
                turn,
                partial_reply: None,
                reason: reason.into(),
            })?;
        }
        Ok(())
    }

    fn remember_foreground_output_failure(&self, address: &str) -> Error {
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

    async fn cleanup_failed_run(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        run: &mut crate::Run,
    ) -> Result<()> {
        run.cancel();
        let mut failure = None;
        while !run.slots.is_empty() {
            match run.next_with_tool_faults().await {
                Ok(Some((event, faults))) => {
                    if faults.output_persistence_failed {
                        let error = self.remember_foreground_output_failure(address);
                        failure.get_or_insert(error);
                    }
                    if faults.cleanup_incomplete {
                        let message = format!(
                            "agent '{address}' cleanup after an execution error was incomplete"
                        );
                        let mut state = self.inner.state.lock().unwrap();
                        let result = self.commit(
                            &mut state,
                            Record::CleanupFailed {
                                address: address.into(),
                                message: message.clone(),
                            },
                        );
                        failure.get_or_insert_with(|| {
                            result.err().unwrap_or(Error::InvalidEventStream(message))
                        });
                    }
                    self.publish(address, execution, turn, event);
                }
                Ok(None) => break,
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        failure.map_or(Ok(()), Err)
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
                    address: "main".into(),
                },
            )
            .unwrap();
        state.agent_mut("main").unwrap().active_epoch = Some(epoch);
        drop(state);
        (directory, session, epoch)
    }

    #[tokio::test]
    async fn delivery_wait_resolves_the_matching_turn_after_newer_work_and_reopen() {
        let (directory, session) = session_with_agent().await;
        let make_input = |id| {
            let mut input = Input::new(id, "main", "delegated work");
            input.source = crate::InputSource::Agent("reviewer".into());
            input.activation = crate::Activation::Enqueue;
            input
        };
        let first = session.send(make_input("first-delivery")).unwrap();
        let companion = session.send(make_input("companion-delivery")).unwrap();
        let second = session.send(make_input("second-delivery")).unwrap();
        let instant = Duration::ZERO;
        let pending = session
            .wait_for_delivery("reviewer", "main", first.event_id, instant)
            .await
            .unwrap();
        assert_eq!(pending["status"], "pending");
        assert!(
            session
                .wait_for_delivery("unknown", "main", first.event_id, instant)
                .await
                .is_err()
        );
        assert!(
            session
                .wait_for_delivery("reviewer", "wrong-recipient", first.event_id, instant)
                .await
                .is_err()
        );
        let admit = |ids: &[&str]| {
            let ids = ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
            session
                .commit(
                    &mut session.inner.state.lock().unwrap(),
                    Record::InputsAccepted {
                        address: "main".into(),
                        message_input_ids: ids.clone(),
                        input_ids: ids,
                        turn: None,
                    },
                )
                .unwrap()
        };
        let settle = |turn, output: &str| {
            session
                .commit(
                    &mut session.inner.state.lock().unwrap(),
                    Record::TurnSettled {
                        address: "main".into(),
                        status: AgentStatus::Idle,
                        output: Some(output.into()),
                        error: None,
                        resume_blocked: false,
                        turn: Some(turn),
                        usage: Default::default(),
                    },
                )
                .unwrap()
        };
        let first_turn = admit(&["first-delivery", "companion-delivery"]);
        let short_wait = session
            .wait_for_delivery("reviewer", "main", first.event_id, instant)
            .await
            .unwrap();
        assert_eq!(short_wait["status"], "timed_out");
        assert_eq!(short_wait["turn"], first_turn);
        let expected = {
            let waiting = session.wait_for_delivery(
                "reviewer",
                "main",
                first.event_id,
                Duration::from_secs(2),
            );
            tokio::pin!(waiting);
            tokio::select! {
                biased;
                result = &mut waiting => panic!("wait returned before settlement: {result:?}"),
                _ = tokio::task::yield_now() => {}
            }
            settle(first_turn, "first result");
            waiting.await.unwrap()
        };
        assert_eq!(expected["status"], "completed");
        assert_eq!(expected["output"], "first result");
        assert_eq!(expected["summary"]["tool_calls"], 0);
        assert_eq!(
            session
                .wait_for_delivery("reviewer", "main", companion.event_id, instant)
                .await
                .unwrap()["turn"],
            first_turn
        );
        let second_turn = admit(&["second-delivery"]);
        settle(second_turn, "second result");
        assert_eq!(
            session
                .wait_for_delivery("reviewer", "main", second.event_id, instant)
                .await
                .unwrap()["output"],
            "second result"
        );
        assert_eq!(
            session
                .wait_for_delivery("reviewer", "main", first.event_id, instant)
                .await
                .unwrap(),
            expected
        );

        let mut options = SessionOptions::new(
            directory.path(),
            directory.path().join("data"),
            model_config(),
        );
        options.session_id = Some(session.id().into());
        session.close().await.unwrap();
        let reopened = Session::open(options).await.unwrap();
        assert_eq!(
            reopened
                .wait_for_delivery("reviewer", "main", first.event_id, instant)
                .await
                .unwrap(),
            expected
        );
        reopened.close().await.unwrap();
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
        let (cancel, _) = watch::channel(false);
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
        let (cancel, _) = watch::channel(false);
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
        let (cancel, _) = watch::channel(false);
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
        let (cancel, _) = watch::channel(false);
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
            EventPayload::TurnCompleted { conversation, .. }
                | EventPayload::TurnCancelled { conversation, .. }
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
