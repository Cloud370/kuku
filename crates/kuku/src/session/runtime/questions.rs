//! Only a text boundary with an unresolved required choice can pause a Turn.
//! The host owns timers. Resolution, extension and cancellation share the Session writer.

use super::record::{AgentState, Record, State};
use super::{
    AgentStatus, IfUnanswered, Input, InputSource, QuestionRequest, Receipt, Session, ensure_open,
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
    Continue,
    WaitForDelegation,
    Paused,
}

impl AgentState {
    fn question(&self, id: &str) -> Option<&QuestionRequest> {
        self.snapshot
            .questions
            .iter()
            .find(|question| question.id == id)
    }

    // Resolution and its wake intent are one durable delivery. Nothing here
    // authorizes resuming a stopped or interrupted execution, or bypassing a
    // permission request. A worker accepts all eligible replies at its boundary.
    fn pending_question_wake(&self) -> Option<&Receipt> {
        if !matches!(
            self.snapshot.status,
            AgentStatus::Idle | AgentStatus::Waiting
        ) || self.active_epoch.is_some()
            || self.snapshot.permission.is_some()
            || self.snapshot.job_needing_review().is_some()
        {
            return None;
        }
        self.inbox.iter().find_map(|entry| {
            (entry.accepted_turn.is_none()
                && entry.input.activation == super::Activation::Wake
                && entry.input.source.is_question_resolution())
            .then_some(&entry.receipt)
        })
    }
}

impl State {
    pub(super) fn pending_question_wakes(&self) -> Vec<Receipt> {
        self.agents
            .values()
            .filter_map(AgentState::pending_question_wake)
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
        let agent = self.executing_agent(&state, address, execution)?;
        if agent.snapshot.turn != Some(turn) {
            return Err(Error::ExecutionNotActive(execution));
        }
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
        let agent = self.executing_agent(&state, address, execution)?;
        if agent.snapshot.turn != Some(turn) {
            return Err(Error::ExecutionNotActive(execution));
        }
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
        }) || agent
            .snapshot
            .questions
            .iter()
            .any(|q| q.if_unanswered != IfUnanswered::Skip)
        {
            if agent
                .admissible_step_input(skills, super::StepWait::Boundary)
                .is_some()
            {
                return Ok(TextBoundary::Continue);
            }
            self.commit(
                &mut state,
                Record::QuestionWaiting {
                    address: address.into(),
                    turn,
                },
            )?;
            state.agent_mut(address)?.active_epoch = None;
            return Ok(TextBoundary::Paused);
        }
        if !agent.snapshot.pending_delegations.is_empty() {
            return Ok(TextBoundary::WaitForDelegation);
        }
        Ok(TextBoundary::Finish)
    }

    /// After reopening, find replies or deadline assumptions delivered just
    /// before a crash but still awaiting activation. At most one per Agent.
    pub fn pending_question_wakes(&self) -> Vec<Receipt> {
        self.inner.state.lock().unwrap().pending_question_wakes()
    }

    /// Activate one queued resolution after the host obtains execution capacity.
    /// A stale receipt cannot activate a different delivery or override a stop.
    pub fn wake_question_reply(&self, receipt: &Receipt) -> Result<bool> {
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if state.agent(&receipt.agent)?.pending_question_wake() != Some(receipt) {
            return Ok(false);
        }
        self.schedule_locked(&mut state, &receipt.agent)?;
        Ok(true)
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
        self.commit(
            &mut state,
            Record::QuestionDefaulted {
                request_id: request_id.into(),
                turn,
                input,
            },
        )?;
        self.schedule_locked(&mut state, address)?;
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
        let text = text.into();
        if text.trim().is_empty() || text.len() > self.inner.options.limits.max_input_bytes {
            return Err(Error::InvalidArgument(
                "question reply must be nonempty and within the input byte limit".into(),
            ));
        }
        let digest = super::receipts::question_fingerprint(command_id, address, request_id, &text)?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &digest)? {
            self.activate_delivery(&mut state, address, &receipt, false)?;
            return Ok(receipt);
        }
        let question = state
            .agent(address)?
            .question(request_id)
            .ok_or_else(|| Error::QuestionRequestNotPending(request_id.into()))?;
        let turn = question.turn;
        let mut input = Input::new(command_id, address, text);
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
        self.schedule_locked(&mut state, address)?;
        Ok(state.commands[command_id].1.clone())
    }
}
