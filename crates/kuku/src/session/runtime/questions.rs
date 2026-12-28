//! Question resolution and queued results that can activate an Agent.
//! The host owns timers. Resolution, extension and cancellation share the Session writer.

use super::record::{AgentState, InputWait, Record, State};
use super::{
    Activation, AgentStatus, IfUnanswered, Input, InputSource, JobStatus, QuestionRequest, Receipt,
    RuntimeLimits, Session, SessionOptions, ensure_open,
};
use crate::tool::ToolResultEnvelope;
use crate::{Error, Result};

const WINDOW_MS: u64 = 30_000;
pub(super) const DEFAULT_PREFIX: &str = "question-default:";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AskUser {
    question: String,
    options: Vec<String>,
    pub(crate) if_unanswered: IfUnanswered,
}

pub(crate) enum TextBoundary {
    Finish,
    Wait(Option<super::Admission>),
}

impl AgentState {
    fn question(&self, id: &str) -> Option<&QuestionRequest> {
        self.snapshot
            .questions
            .iter()
            .find(|question| question.id == id)
    }

    // A retry can admit the same work into a new Turn. The question keeps
    // its original identity both when pausing and when presenting the wait.
    pub(super) fn required_question(&self) -> Option<&QuestionRequest> {
        self.snapshot
            .questions
            .iter()
            .find(|question| question.if_unanswered != IfUnanswered::Skip)
    }

    // The delivery that requests activation must itself satisfy the current wait.
    // An offline view has no bindings for Agents that require an external Harness.
    pub(super) fn pending_wake(
        &self,
        state: &State,
        options: Option<&SessionOptions>,
        event: Option<u64>,
    ) -> Option<&Receipt> {
        let snapshot = &self.snapshot;
        let wait = match snapshot.status {
            AgentStatus::Idle => None,
            AgentStatus::Waiting => Some(self.waiting_for.as_ref()?),
            AgentStatus::Running | AgentStatus::Stopped | AgentStatus::Interrupted => return None,
        };
        if self.active_epoch.is_some()
            || snapshot.permission.is_some()
            || snapshot.resume_blocked
            || snapshot.job_needing_review().is_some()
            || self.external_harness
                && options.is_none_or(|options| !options.harnesses.contains_key(&snapshot.address))
        {
            return None;
        }
        self.inbox.iter().find_map(|entry| {
            let input = &entry.input;
            if event.is_some_and(|id| entry.receipt.event_id != id)
                || entry.accepted_turn.is_some()
                || input.activation != Activation::Wake
                || wait.is_some_and(|wait| !wait.accepts(input))
            {
                return None;
            }
            let ready = match &input.source {
                InputSource::Agent(_) => true,
                InputSource::Result { agent, request, .. } => {
                    // Question waits allow independent work. The reply must
                    // still belong to an outstanding request of this Turn.
                    wait.is_some() && snapshot.pending_delegations.get(request) == Some(agent)
                }
                InputSource::Job(id) => state.jobs.get(&snapshot.address, id).is_ok_and(|job| {
                    job.finished_at == Some(entry.receipt.event_id)
                        && job.status != JobStatus::Interrupted
                }),
                source => source.is_question_resolution(),
            };
            ready.then_some(&entry.receipt)
        })
    }
}

impl State {
    pub(super) fn pending_wakes(&self, options: Option<&SessionOptions>) -> Vec<Receipt> {
        if self.closing || self.closed {
            return Vec::new();
        }
        self.agents
            .values()
            .filter_map(|agent| {
                let receipt = agent.pending_wake(self, options, None)?;
                // A smaller limit can block an earlier eligible delivery. Do not
                // make the host reserve capacity or retry this Agent on every tick.
                let blocked = match options {
                    Some(options) => agent.blocked_input(self, &options.limits),
                    None => agent.blocked_input(self, &RuntimeLimits::default()),
                };
                blocked.is_none().then_some(receipt)
            })
            .cloned()
            .collect()
    }
}

impl QuestionRequest {
    pub(super) fn tool_result(&self, guidance: &str) -> Result<ToolResultEnvelope> {
        let receipt = serde_json::json!({
            "id": self.id, "status": "pending", "if_unanswered": self.if_unanswered,
            "deadline_ms": self.deadline_ms, "guidance": guidance,
        });
        let mut structured = serde_json::to_value(self)?;
        structured["status"] = "pending".into();
        Ok(ToolResultEnvelope::ok(
            "question submitted",
            serde_json::to_string(&receipt)?,
            structured,
        ))
    }
}

impl Session {
    pub(crate) fn request_question(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        tool_call_id: &str,
        args: AskUser,
        guidance: &str,
    ) -> Result<ToolResultEnvelope> {
        let AskUser {
            question,
            options,
            if_unanswered,
        } = args;
        let limits = &self.inner.options.limits;
        if question.trim().is_empty()
            || !(1..=4).contains(&options.len())
            || options.iter().any(|option| option.trim().is_empty())
            || question.len() + options.iter().map(String::len).sum::<usize>()
                > limits.max_input_bytes
        {
            return Err(Error::InvalidArgument(
                "ask_user requires a question and 1–4 nonempty options within the input byte limit"
                    .into(),
            ));
        }
        let mut state = self.inner.state.lock().unwrap();
        let agent = self.executing_turn(&state, address, execution, turn)?;
        // Optional questions from previous assignments must never exhaust the
        // slots for choices that block the current task.
        let optional = if_unanswered == IfUnanswered::Skip;
        if agent
            .snapshot
            .questions
            .iter()
            .filter(|q| (q.if_unanswered == IfUnanswered::Skip) == optional)
            .count()
            >= limits.max_pending_inputs
        {
            return Err(Error::InvalidArgument(
                "too many outstanding questions".into(),
            ));
        }
        let deadline_ms = (if_unanswered == IfUnanswered::UseFirst)
            .then(|| {
                let now = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
                u64::try_from(now)
                    .ok()
                    .and_then(|ms| ms.checked_add(WINDOW_MS))
                    .ok_or_else(|| {
                        Error::InvalidArgument("invalid system time for ask_user".into())
                    })
            })
            .transpose()?;
        let request = QuestionRequest {
            id: format!("question:{address}:{turn}:{tool_call_id}"),
            agent: address.into(),
            turn,
            tool_call_id: tool_call_id.into(),
            text: question,
            options,
            if_unanswered,
            deadline_ms,
            extended: false,
        };
        let result = request.tool_result(guidance)?;
        self.commit(
            &mut state,
            Record::QuestionRequested {
                address: address.into(),
                request,
                guidance: guidance.into(),
            },
        )?;
        Ok(result)
    }

    pub(crate) fn text_boundary(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        skills: &[String],
    ) -> Result<TextBoundary> {
        let mut state = self.inner.state.lock().unwrap();
        let agent = self.executing_turn(&state, address, execution, turn)?;
        // Only a required decision can make this text provisional. An optional
        // reply that arrived in flight wakes its own Turn after delivery, so
        // its acknowledgement cannot replace the result owed to a delegator.
        if agent.inbox.iter().any(|entry| {
            matches!(
                entry.input.source,
                InputSource::QuestionDefault { .. }
                    | InputSource::QuestionReply {
                        if_unanswered: IfUnanswered::Wait | IfUnanswered::UseFirst,
                        ..
                    }
            )
        }) || agent.required_question().is_some()
        {
            let input =
                self.admit_or_pause(&mut state, address, turn, Some(skills), InputWait::Question)?;
            return Ok(TextBoundary::Wait(input));
        }
        Ok(TextBoundary::Finish)
    }

    /// Find queued Agent messages, question resolutions, matching delegation results
    /// and Job completions ready for activation, including after reopen.
    /// Returns at most one per Agent.
    pub fn pending_wakes(&self) -> Vec<Receipt> {
        self.inner
            .state
            .lock()
            .unwrap()
            .pending_wakes(Some(&self.inner.options))
    }

    /// Recheck a queued reply after the host obtains execution capacity.
    /// Returns false if the receipt is stale or the Agent cannot run.
    pub fn wake_input(&self, receipt: &Receipt) -> Result<bool> {
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        let pending = state
            .agents
            .get(&receipt.agent)
            .and_then(|agent| agent.pending_wake(&state, Some(&self.inner.options), None));
        if pending != Some(receipt) {
            return Ok(false);
        }
        self.activate_delivery(&mut state, receipt, false)?;
        Ok(state.agent(&receipt.agent)?.active_epoch.is_some())
    }

    /// Return (agent, request ID, Unix deadline in milliseconds) for host timers.
    /// Reading deadlines never advances execution.
    pub fn question_deadlines(&self) -> Vec<(String, String, u64)> {
        self.inner
            .state
            .lock()
            .unwrap()
            .agents
            .values()
            .filter(|agent| {
                !matches!(
                    agent.snapshot.status,
                    AgentStatus::Stopped | AgentStatus::Interrupted
                )
            })
            .flat_map(|agent| agent.snapshot.questions.iter())
            .filter_map(|q| Some((q.agent.clone(), q.id.clone(), q.deadline_ms?)))
            .collect()
    }

    /// Extend an open first-option window once by 30 seconds. The host supplies
    /// Unix milliseconds. Retrying the same command returns the original receipt.
    pub fn extend_question(
        &self,
        command_id: &str,
        address: &str,
        request_id: &str,
        now_ms: u64,
    ) -> Result<Receipt> {
        let command = super::controls::command(
            command_id,
            address,
            &("extend_question", address, request_id),
        )?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &command.fingerprint)? {
            return Ok(receipt);
        }
        let agent = state.agent(address)?;
        let deadline_ms = agent
            .question(request_id)
            .filter(|q| !q.extended)
            .and_then(|q| q.deadline_ms)
            .filter(|deadline| now_ms < *deadline)
            .and_then(|deadline| deadline.checked_add(WINDOW_MS))
            .ok_or_else(|| Error::QuestionRequestNotPending(request_id.into()))?;
        self.commit(
            &mut state,
            Record::QuestionExtended {
                command,
                address: address.into(),
                request_id: request_id.into(),
                deadline_ms,
            },
        )?;
        Ok(state.commands[command_id].1.clone())
    }

    /// Commit the first option as a runtime assumption if its deadline has
    /// passed. Returns false for an early, stale, or inapplicable timer.
    /// The first committed resolution wins against a simultaneous reply.
    pub fn expire_question(&self, address: &str, request_id: &str, now_ms: u64) -> Result<bool> {
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        let agent = state.agent(address)?;
        let Some(question) = agent.question(request_id).filter(|q| {
            !matches!(
                agent.snapshot.status,
                AgentStatus::Stopped | AgentStatus::Interrupted
            ) && q.deadline_ms.is_some_and(|deadline| now_ms >= deadline)
        }) else {
            return Ok(false);
        };
        let turn = question.turn;
        let mut input = Input::new(
            format!("{DEFAULT_PREFIX}{request_id}"),
            address,
            &question.options[0],
        );
        input.correlation = Some(request_id.into());
        input.source = InputSource::QuestionDefault {
            request: request_id.into(),
            turn,
            question: question.text.clone(),
        };
        let command_id = input.command_id.clone();
        self.commit(
            &mut state,
            Record::QuestionDefaulted {
                request_id: request_id.into(),
                turn,
                input,
            },
        )?;
        let receipt = state.commands[&command_id].1.clone();
        self.activate_delivery(&mut state, &receipt, true)?;
        Ok(true)
    }

    /// Deliver a user reply once to its original agent, including an optional
    /// question left open after delivery. An outstanding approval still blocks execution.
    pub fn reply_question(
        &self,
        command_id: &str,
        address: &str,
        request_id: &str,
        text: impl Into<String>,
    ) -> Result<Receipt> {
        self.reply_question_with_channel(command_id, address, request_id, text, None)
    }

    /// Deliver the user's answer with the name of the client that submitted this reply.
    pub fn reply_question_with_channel(
        &self,
        command_id: &str,
        address: &str,
        request_id: &str,
        text: impl Into<String>,
        channel: Option<&str>,
    ) -> Result<Receipt> {
        let text = text.into();
        let digest =
            super::receipts::question_fingerprint(command_id, address, request_id, &text, channel)?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            self.activate_delivery(&mut state, &receipt, false)?;
            return Ok(receipt);
        }
        if text.trim().is_empty() || text.len() > self.inner.options.limits.max_input_bytes {
            return Err(Error::InvalidArgument(
                "question reply must be nonempty and within the input byte limit".into(),
            ));
        }
        let question = state
            .agent(address)?
            .question(request_id)
            .ok_or_else(|| Error::QuestionRequestNotPending(request_id.into()))?;
        let turn = question.turn;
        let mut input = Input::new(command_id, address, text);
        input.channel = channel.map(str::to_owned);
        input.correlation = Some(request_id.into());
        input.source = InputSource::QuestionReply {
            if_unanswered: question.if_unanswered,
            request: request_id.into(),
            turn,
            question: question.text.clone(),
        };
        self.commit(
            &mut state,
            Record::QuestionReplied {
                fingerprint: digest,
                request_id: request_id.into(),
                turn,
                input,
            },
        )?;
        let receipt = state.commands[command_id].1.clone();
        self.activate_delivery(&mut state, &receipt, true)?;
        Ok(receipt)
    }
}
