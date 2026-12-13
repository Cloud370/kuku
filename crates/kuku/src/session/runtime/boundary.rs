use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

pub(super) use crate::context::replay::input_model_text;
use crate::event::types::MessageDelivery;
use crate::event::{EventPayload, EventStore};
use crate::skill::registry::SkillRegistry;
use crate::{Error, Result};

use super::record::{AgentState, QueuedDelivery, Record, State, timestamp};
use super::{
    AgentConfig, AgentStatus, Input, InputSource, InputStatus, InputTiming, Session, UsageTotals,
};

pub(super) struct TurnWork {
    pub(super) config: AgentConfig,
    pub(super) text: String,
    pub(super) images: Vec<crate::execution::InputImage>,
    pub(super) delivery: Option<MessageDelivery>,
    pub(super) skip_user_message: bool,
    pub(super) resume_turn: bool,
    pub(super) resume_input_turn: Option<u64>,
    pub(super) source: InputSource,
    pub(super) reply: Option<(String, bool)>,
    pub(super) execution: u64,
    pub(super) turn: u64,
    pub(super) skills: Vec<String>,
}

pub(crate) struct StepBoundary {
    pub(crate) source: Option<InputSource>,
    pub(crate) user_or_host_steered: bool,
    pub(crate) config: Option<AgentConfig>,
    pub(crate) skills: Vec<String>,
    pub(crate) context_limit: Option<u32>,
    pub(crate) route_config: Option<std::sync::Arc<crate::config::Config>>,
}

#[derive(Clone, Copy)]
pub(crate) enum StepWait<'a> {
    Boundary,
    Foreground,
    Job(&'a str),
}

impl AgentState {
    pub(super) fn admissible_step_input(
        &self,
        skill_names: &[String],
        wait: StepWait<'_>,
    ) -> Option<&Input> {
        self.inbox.iter().map(|entry| &entry.input).find(|input| {
            input.timing == InputTiming::NextStep
                && self.can_admit(input)
                && skill_is_eligible(input, skill_names)
                && match wait {
                    StepWait::Boundary => true,
                    // A choice is for the next model Step. It does not interrupt
                    // independent work or promote a command into a second delivery.
                    StepWait::Foreground => !input.source.is_question_resolution(),
                    StepWait::Job(except) => {
                        !matches!(&input.source, InputSource::Job(id) if id == except)
                    }
                }
        })
    }
}

fn skill_is_eligible(input: &Input, skill_names: &[String]) -> bool {
    input
        .bootstrap_skill
        .as_ref()
        .is_none_or(|name| skill_names.binary_search(name).is_ok())
}

impl Session {
    pub(super) fn validate_steering_skill(&self, agent: &AgentState, input: &Input) -> Result<()> {
        let Some(name) = input.bootstrap_skill.as_deref().filter(|_| {
            input.timing == InputTiming::NextStep
                && (agent.snapshot.status == AgentStatus::Running
                    || agent.snapshot.status == AgentStatus::Waiting)
        }) else {
            return Ok(());
        };
        let turn = agent.snapshot.turn.filter(|turn| {
            agent.continuing_turn()
                || agent
                    .snapshot
                    .execution_id
                    .is_some_and(|execution| *turn >= execution)
        });
        let Some(turn) = turn else {
            return Err(Error::InvalidArgument(
                "The current Turn has not prepared its Skill catalog; try again after it starts or send in a new Turn".into(),
            ));
        };
        let events = self.read_agent_events(&input.target)?;
        let snapshot = crate::skill::session::restore_turn_snapshot(
            &self.inner.options.data_dir,
            &events,
            &input.target,
            turn,
        )?;
        if skill_is_eligible(
            input,
            snapshot
                .as_ref()
                .map_or(&[], |snapshot| snapshot.registry.names()),
        ) {
            Ok(())
        } else {
            Err(Error::InvalidArgument(format!(
                "Skill '{name}' is not available in the current Turn; send it in a new Turn"
            )))
        }
    }

    pub(crate) fn prepare_step_boundary(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        first_step: bool,
        catalog: Option<&SkillRegistry>,
    ) -> Result<StepBoundary> {
        let mut state = self.inner.state.lock().unwrap();
        let context_limit = state.context_limit_for(address);
        let route_config = self
            .inner
            .options
            .model_config_updates
            .as_ref()
            .map(|updates| updates.load_full());
        let agent = self.executing_agent(&state, address, execution)?;
        if agent.snapshot.turn != Some(turn) {
            return Err(Error::ExecutionNotActive(execution));
        }
        // Give the Turn's first image delivery its own request before admitting steering.
        if first_step
            && agent
                .accepted
                .iter()
                .any(|entry| !entry.input.images.is_empty())
        {
            return Ok(StepBoundary {
                source: None,
                user_or_host_steered: false,
                config: None,
                skills: Vec::new(),
                context_limit,
                route_config,
            });
        }
        let skill_names = catalog.map(SkillRegistry::names).unwrap_or_default();
        let inputs = self.select_inputs(agent, Some(InputTiming::NextStep), |input| {
            skill_is_eligible(input, skill_names)
        });
        let config = update_model_selection(&agent.snapshot);
        if inputs.iter().any(|entry| !entry.input.images.is_empty()) {
            self.validate_image_route(config.as_ref().unwrap_or(&agent.snapshot.config))?;
        }
        let config = config
            .map(|config| -> Result<_> {
                self.resolve_model(&config)?;
                self.commit(
                    &mut state,
                    Record::StepConfigured {
                        address: address.into(),
                        config: config.clone(),
                    },
                )?;
                Ok(config)
            })
            .transpose()?;
        let source = self.accept_steering(&mut state, address, turn, &inputs)?;
        Ok(StepBoundary {
            source,
            user_or_host_steered: inputs.iter().any(|entry| {
                matches!(entry.input.source, InputSource::User | InputSource::Host(_))
            }),
            config,
            skills: input_skills(&inputs),
            context_limit,
            route_config,
        })
    }

    fn accept_steering(
        &self,
        state: &mut State,
        address: &str,
        turn: u64,
        inputs: &[QueuedDelivery],
    ) -> Result<Option<InputSource>> {
        let Some(last) = inputs.last() else {
            return Ok(None);
        };
        // The last admission is the current input for this model step.
        let source = last.input.source.clone();
        // Interrupted work can replay the assignment and its steering through
        // separate boundaries. Reuse every message already admitted to history.
        let persisted = persisted_user_messages(self.events_path(), address, inputs)?;
        let fresh = inputs.iter().filter(|entry| !persisted.contains(entry));
        let message_input_ids = fresh
            .clone()
            .map(|entry| entry.input.command_id.clone())
            .collect::<Vec<_>>();
        self.accept(state, address, inputs, Some(turn), &message_input_ids)?;
        if !message_input_ids.is_empty() {
            self.append_admitted_messages(address, turn, fresh, true)?;
        }
        Ok(Some(source))
    }

    fn append_admitted_messages<'a>(
        &self,
        address: &str,
        turn: u64,
        inputs: impl Iterator<Item = &'a QueuedDelivery>,
        steering: bool,
    ) -> Result<()> {
        let ts = timestamp()?;
        EventStore::open(self.events_path())?.append_batch(|_| {
            Ok(inputs
                .map(|entry| EventPayload::MessageUser {
                    turn,
                    ts: ts.clone(),
                    conversation: address.into(),
                    text: input_text(std::slice::from_ref(entry)),
                    source: entry.input.source.clone(),
                    delivery: Some(MessageDelivery {
                        command_id: entry.input.command_id.clone(),
                        steering,
                        values: entry.values.clone(),
                    }),
                    images: entry.input.images.clone(),
                })
                .collect())
        })?;
        Ok(())
    }

    pub(crate) fn require_execution(&self, address: &str, execution: u64) -> Result<()> {
        let state = self.inner.state.lock().unwrap();
        self.executing_agent(&state, address, execution).map(|_| ())
    }

    pub(crate) fn mark_tool_dispatch(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        tool_call_id: &str,
        tool: &str,
        can_run_during_review: bool,
    ) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        if self
            .executing_agent(&state, address, execution)?
            .snapshot
            .turn
            != Some(turn)
        {
            return Err(Error::ExecutionNotActive(execution));
        }
        if !can_run_during_review
            && let Some(job_id) = state.agent(address)?.snapshot.job_needing_review()
        {
            return Err(Error::JobCleanupReviewRequired(job_id.to_owned()));
        }
        let event = EventStore::open(self.events_path())?.append(EventPayload::Unknown(
            serde_json::json!({
                "kind": "runtime.tool_dispatched", "ts": timestamp()?, "agent": address,
                "turn": turn, "tool_call_id": tool_call_id, "tool": tool,
            }),
        ))?;
        state.observe_script_dispatch(&event.payload);
        Ok(())
    }

    pub(super) fn accept_turn(&self, address: &str, epoch: u64) -> Result<Option<TurnWork>> {
        let mut state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        if agent.active_epoch != Some(epoch)
            || agent.snapshot.status != AgentStatus::Running
            || state.closing
        {
            return Ok(None);
        }
        if agent.snapshot.job_needing_review().is_some() {
            self.commit(
                &mut state,
                Record::ExecutionDeferred {
                    address: address.into(),
                },
            )?;
            state.agent_mut(address)?.active_epoch = None;
            return Ok(None);
        }
        let execution = agent
            .snapshot
            .execution_id
            .expect("running agent has a durable execution ID");
        let config = agent
            .snapshot
            .active_config
            .as_ref()
            .unwrap_or(&agent.snapshot.config)
            .clone();
        // Both approval and question pauses retain the admitted Turn. Its
        // messages are already durable. Only the next Step may admit new input.
        if let Some(latest) = agent.accepted.last() {
            let turn = agent.snapshot.turn.ok_or_else(|| {
                Error::InvalidEventStream(format!("agent '{address}' continuation has no turn"))
            })?;
            return Ok(Some(TurnWork {
                config,
                text: latest.input.text.clone(),
                images: Vec::new(),
                delivery: None,
                skip_user_message: true,
                resume_turn: true,
                resume_input_turn: latest.accepted_turn.or(Some(turn)),
                source: latest.input.source.clone(),
                skills: input_skills(&agent.accepted),
                reply: agent.permission_reply.clone(),
                execution,
                turn,
            }));
        }
        let inputs = self.select_inputs(agent, None, |_| true);
        let Some(latest) = inputs.last() else {
            self.commit(
                &mut state,
                Record::TurnSettled {
                    delegated_preview: None,
                    address: address.into(),
                    status: AgentStatus::Idle,
                    output: None,
                    error: None,
                    resume_blocked: false,
                    turn: None,
                    usage: UsageTotals::default(),
                },
            )?;
            state.agent_mut(address)?.active_epoch = None;
            return Ok(None);
        };
        let source = latest.input.source.clone();
        let persisted_messages = persisted_user_messages(self.events_path(), address, &inputs)?;
        let (text, skip_user_message, resume_input_turn, message_input_ids) = {
            let mut prompt_inputs = Vec::new();
            let mut message_input_ids = Vec::new();
            for entry in &inputs {
                match state.input_status(address, &entry.input.command_id)? {
                    InputStatus::Queued => {
                        prompt_inputs.push(entry.clone());
                        message_input_ids.push(entry.input.command_id.clone());
                    }
                    InputStatus::Accepted => {
                        if !persisted_messages.contains(entry) {
                            prompt_inputs.push(entry.clone());
                            message_input_ids.push(entry.input.command_id.clone());
                        }
                    }
                    InputStatus::Withdrawn => {
                        return Err(Error::InvalidEventStream(format!(
                            "agent '{address}': withdrawn input '{}' remains in its inbox",
                            entry.input.command_id
                        )));
                    }
                }
            }
            if prompt_inputs.is_empty() {
                let resume_input_turn = inputs.last().and_then(|entry| entry.accepted_turn);
                if let Some(source_turn) = resume_input_turn {
                    if let Some(text) = persisted_messages.texts.get(&source_turn) {
                        (text.clone(), true, Some(source_turn), Vec::new())
                    } else {
                        let message_input_ids = inputs
                            .iter()
                            .map(|entry| entry.input.command_id.clone())
                            .collect();
                        (input_text(&inputs), false, None, message_input_ids)
                    }
                } else {
                    let message_input_ids = inputs
                        .iter()
                        .map(|entry| entry.input.command_id.clone())
                        .collect();
                    (input_text(&inputs), false, None, message_input_ids)
                }
            } else {
                (input_text(&prompt_inputs), false, None, message_input_ids)
            }
        };
        let images = if skip_user_message {
            Vec::new()
        } else {
            let selected: Vec<_> = inputs
                .iter()
                .filter(|entry| message_input_ids.contains(&entry.input.command_id))
                .collect();
            if selected.iter().any(|entry| !entry.input.images.is_empty()) {
                self.validate_image_route(&config)?;
            }
            images_for_inputs(selected)
        };
        let turn = self.accept(&mut state, address, &inputs, None, &message_input_ids)?;
        let saved_batch = !skip_user_message && message_input_ids.len() > 1;
        if saved_batch {
            let inputs = inputs
                .iter()
                .filter(|entry| message_input_ids.contains(&entry.input.command_id));
            self.append_admitted_messages(address, turn, inputs, false)?;
        }
        let delivery = if skip_user_message || saved_batch {
            None
        } else {
            inputs
                .iter()
                .find(|entry| message_input_ids.contains(&entry.input.command_id))
                .map(|entry| MessageDelivery {
                    command_id: entry.input.command_id.clone(),
                    steering: false,
                    values: entry.values.clone(),
                })
        };
        Ok(Some(TurnWork {
            config,
            text,
            images,
            delivery,
            skip_user_message: skip_user_message || saved_batch,
            resume_turn: false,
            resume_input_turn: if saved_batch {
                Some(turn)
            } else {
                resume_input_turn
            },
            source,
            skills: input_skills(&inputs),
            reply: None,
            execution,
            turn,
        }))
    }

    /// Observe eligible input without consuming it. Admission remains at the model boundary.
    pub(crate) async fn wait_for_step_input(
        &self,
        address: &str,
        skill_names: &[String],
        wait: StepWait<'_>,
    ) -> Result<(InputSource, Option<String>)> {
        let changed = self
            .inner
            .writer
            .lock()
            .unwrap()
            .as_ref()
            .ok_or_else(|| Error::InvalidArgument("Session is closed".into()))?
            .changed();
        loop {
            let notified = changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let state = self.inner.state.lock().unwrap();
                super::ensure_open(&state)?;
                self.ensure_journal_healthy()?;
                let agent = state.agent(address)?;
                if let Some(input) = agent.admissible_step_input(skill_names, wait) {
                    let job = match &input.source {
                        InputSource::Job(id) => Some(id.clone()),
                        _ => None,
                    };
                    return Ok((input.source.clone(), job));
                }
            }
            notified.await;
        }
    }

    pub(crate) fn has_admissible_step_input(
        &self,
        address: &str,
        skill_names: &[String],
    ) -> Result<bool> {
        let state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        Ok(agent
            .admissible_step_input(skill_names, StepWait::Boundary)
            .is_some())
    }

    pub(crate) fn accepted_input_turns(
        &self,
        address: &str,
        execution: u64,
    ) -> Result<HashSet<u64>> {
        let state = self.inner.state.lock().unwrap();
        let agent = self.executing_agent(&state, address, execution)?;
        Ok(agent
            .accepted
            .iter()
            .filter_map(|entry| entry.accepted_turn)
            .collect())
    }

    fn select_inputs(
        &self,
        agent: &AgentState,
        timing: Option<InputTiming>,
        eligible_input: impl Fn(&Input) -> bool,
    ) -> Vec<QueuedDelivery> {
        let mut eligible = agent
            .inbox
            .iter()
            .filter(|entry| timing.is_none_or(|timing| entry.input.timing == timing))
            .filter(|entry| agent.can_admit(&entry.input) && eligible_input(&entry.input))
            .peekable();
        let first = eligible.peek().copied();
        let mut bytes = 0;
        eligible
            .enumerate()
            .take_while(|(index, entry)| {
                bytes += input_model_text(&entry.input.text, &entry.values).len() + 2;
                (*index == 0
                    || first.is_some_and(|first| {
                        first.input.images.is_empty()
                            && entry.input.images.is_empty()
                            && !matches!(first.input.source, InputSource::Delegation { .. })
                            && (entry.input.source == first.input.source
                                || timing.is_some() && matches!((&first.input.source, &entry.input.source),
                                    (InputSource::Result { .. }, InputSource::Result { .. })
                                    | (InputSource::QuestionReply { .. }, InputSource::QuestionReply { .. })
                                    | (InputSource::QuestionDefault { .. }, InputSource::QuestionDefault { .. })))
                    }))
                    // Runtime outcomes are bounded when produced. A single status or
                    // output reference must be admissible even under a tiny input limit.
                    && (bytes <= self.inner.options.limits.max_input_bytes + 2
                        || *index == 0 && entry.input.source.is_outcome())
            })
            .map(|(_, entry)| entry.clone())
            .collect()
    }

    fn accept(
        &self,
        state: &mut State,
        address: &str,
        entries: &[QueuedDelivery],
        turn: Option<u64>,
        message_input_ids: &[String],
    ) -> Result<u64> {
        self.commit(
            state,
            Record::InputsAccepted {
                address: address.into(),
                input_ids: entries
                    .iter()
                    .map(|entry| entry.input.command_id.clone())
                    .collect(),
                message_input_ids: message_input_ids.to_vec(),
                turn,
            },
        )
    }

    pub(super) fn executing_agent<'a>(
        &self,
        state: &'a State,
        address: &str,
        execution: u64,
    ) -> Result<&'a AgentState> {
        self.ensure_journal_healthy()?;
        let agent = state.agent(address)?;
        if state.closing
            || agent.snapshot.status != AgentStatus::Running
            || agent.snapshot.execution_id != Some(execution)
        {
            return Err(Error::ExecutionNotActive(execution));
        }
        Ok(agent)
    }
}

fn update_model_selection(snapshot: &super::AgentSnapshot) -> Option<AgentConfig> {
    let requested = &snapshot.config;
    let active = snapshot.active_config.as_ref()?;
    let config = AgentConfig {
        connection: requested.connection.clone(),
        model: requested.model.clone(),
        reasoning_effort: requested.reasoning_effort.clone(),
        output: requested.output,
        service_tier: requested.service_tier.clone(),
        max_output_tokens: requested.max_output_tokens,
        ..active.clone()
    };
    (config != *active).then_some(config)
}

fn images_for_inputs<'a>(
    entries: impl IntoIterator<Item = &'a QueuedDelivery>,
) -> Vec<crate::execution::InputImage> {
    let mut images: Vec<_> = entries
        .into_iter()
        .flat_map(|entry| entry.input.images.iter().cloned())
        .collect();
    images.sort_by_key(|image| image.marker().map_or(usize::MAX, |marker| marker.offset));
    images
}

fn input_text(entries: &[QueuedDelivery]) -> String {
    entries
        .iter()
        .map(|entry| {
            if entry.input.text.trim().is_empty() && !entry.input.images.is_empty() {
                let markers = (1..=entry.input.images.len())
                    .map(|index| format!("[Image #{index}]"))
                    .collect::<Vec<_>>()
                    .join(" ");
                Cow::Owned(markers)
            } else {
                Cow::Borrowed(entry.input.text.as_str())
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[derive(Default)]
struct PersistedUserMessages {
    texts: HashMap<u64, String>,
    unwritten: HashMap<u64, HashSet<String>>,
}

impl PersistedUserMessages {
    fn contains(&self, entry: &QueuedDelivery) -> bool {
        entry.accepted_turn.is_some_and(|turn| {
            self.texts.contains_key(&turn)
                && !self
                    .unwritten
                    .get(&turn)
                    .is_some_and(|commands| commands.contains(&entry.input.command_id))
        })
    }
}

fn persisted_user_messages(
    events_path: &std::path::Path,
    address: &str,
    inputs: &[QueuedDelivery],
) -> Result<PersistedUserMessages> {
    let turns = inputs
        .iter()
        .filter_map(|entry| entry.accepted_turn)
        .collect::<HashSet<_>>();
    let mut messages = PersistedUserMessages::default();
    if turns.is_empty() {
        return Ok(messages);
    }
    EventStore::visit_after_path(events_path, 0, |event| {
        match event.payload {
            EventPayload::Unknown(ref value)
                if value["record"]["operation"] == "inputs_accepted"
                    && value["record"]["address"] == address =>
            {
                if let Some(Record::InputsAccepted {
                    turn,
                    message_input_ids,
                    ..
                }) = Record::from_event(&event)?
                {
                    let turn = turn.unwrap_or(event.id);
                    if turns.contains(&turn) {
                        messages
                            .unwritten
                            .entry(turn)
                            .or_default()
                            .extend(message_input_ids);
                    }
                }
            }
            EventPayload::MessageUser {
                conversation,
                turn,
                text,
                delivery,
                ..
            } if conversation == address && turns.contains(&turn) => {
                messages.texts.insert(turn, text);
                if let Some(delivery) = delivery
                    && let Some(commands) = messages.unwritten.get_mut(&turn)
                {
                    commands.remove(&delivery.command_id);
                }
            }
            _ => {}
        }
        Ok(())
    })?;
    Ok(messages)
}

fn input_skills(entries: &[QueuedDelivery]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|entry| entry.input.bootstrap_skill.clone())
        .collect()
}
