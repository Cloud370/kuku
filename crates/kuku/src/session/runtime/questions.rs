//! User questions, replies and queued results that can activate an Agent.

use super::record::{AgentState, InputWait, Record, State};
use super::{
    Activation, AgentStatus, Input, InputSource, JobStatus, QuestionRequest, Receipt,
    RuntimeLimits, Session, SessionOptions, ensure_open,
};
use crate::tool::ToolResultEnvelope;
use crate::{Error, Result};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AskUser {
    question: String,
    options: Vec<String>,
    pub(crate) required: bool,
}

pub(crate) enum TextBoundary {
    Finish,
    Wait(Option<super::Admission>),
}

impl AgentState {
    // A retry can admit the same work into a new Turn. The question keeps
    // its original identity both when pausing and when presenting the wait.
    pub(super) fn required_question(&self) -> Option<&QuestionRequest> {
        self.snapshot
            .questions
            .iter()
            .find(|question| question.required)
    }

    // A reply removes the question immediately, but it still has to reach
    // the waiting Turn before the Harness can deliver an answer.
    pub(super) fn has_required_question_or_reply(&self) -> bool {
        self.required_question().is_some()
            || self.inbox.iter().any(|entry| {
                matches!(
                    entry.input.source,
                    InputSource::QuestionReply { required: true, .. }
                )
            })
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
        let wait = wait.map(|wait| match options {
            Some(options) => wait.admission(self, &options.limits),
            None => wait.admission(self, &RuntimeLimits::default()),
        });
        self.inbox.iter().find_map(|entry| {
            let input = &entry.input;
            if event.is_some_and(|id| entry.receipt.event_id != id)
                || entry.accepted_turn.is_some()
                || input.activation != Activation::Wake
                || wait.as_ref().is_some_and(|wait| !wait.accepts(entry))
            {
                return None;
            }
            let ready = match &input.source {
                // A host may have queued a delivery without reserving a worker.
                // Any current wait has already checked this exact input above.
                InputSource::Agent(_)
                | InputSource::QuestionReply { .. }
                | InputSource::User
                | InputSource::Host(_)
                | InputSource::External(_)
                | InputSource::Delegation { .. } => true,
                InputSource::Result { agent, request, .. } => {
                    // Question waits allow independent work. The reply must
                    // still belong to an outstanding request of this Turn.
                    wait.is_some() && snapshot.pending_delegations.get(request) == Some(agent)
                }
                InputSource::Job(id) => state.jobs.get(&snapshot.address, id).is_ok_and(|job| {
                    job.finished_at == Some(entry.receipt.event_id)
                        && job.status != JobStatus::Interrupted
                }),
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
            "id": self.id, "status": "pending", "required": self.required, "guidance": guidance,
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
            required,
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
        if agent
            .snapshot
            .questions
            .iter()
            .filter(|q| q.required == required)
            .count()
            >= limits.max_pending_inputs
        {
            return Err(Error::InvalidArgument(
                "too many outstanding questions".into(),
            ));
        }
        let request = QuestionRequest {
            id: format!("question:{address}:{turn}:{tool_call_id}"),
            agent: address.into(),
            turn,
            tool_call_id: tool_call_id.into(),
            text: question,
            options,
            required,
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
        if agent.has_required_question_or_reply() {
            let input =
                self.admit_or_pause(&mut state, address, turn, Some(skills), InputWait::Question)?;
            return Ok(TextBoundary::Wait(input));
        }
        Ok(TextBoundary::Finish)
    }

    /// Find queued inputs ready for activation, including independent work after
    /// a delegation, question replies, matching results and Job completions.
    /// Returns at most one per Agent.
    pub fn pending_wakes(&self) -> Vec<Receipt> {
        self.inner
            .state
            .lock()
            .unwrap()
            .pending_wakes(Some(&self.inner.options))
    }

    /// Recheck a queued input after the host obtains execution capacity.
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
        self.start_ready(
            &mut state,
            &receipt.agent,
            super::driver::Trigger::Delivery(receipt),
        )?;
        Ok(state.agent(&receipt.agent)?.active_epoch.is_some())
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
            .snapshot
            .questions
            .iter()
            .find(|question| question.id == request_id)
            .ok_or_else(|| Error::QuestionRequestNotPending(request_id.into()))?;
        let turn = question.turn;
        let mut input = Input::new(command_id, address, text);
        input.channel = channel.map(str::to_owned);
        input.correlation = Some(request_id.into());
        input.source = InputSource::QuestionReply {
            required: question.required,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pending_limits_isolate_submissions_and_each_question_kind() {
        let root = tempfile::tempdir().unwrap();
        let mut options =
            SessionOptions::new(root.path(), root.path(), crate::config::test_config());
        options.limits.max_pending_inputs = 1;
        let session = Session::open(options).await.unwrap();
        let (execution, turn) = session.begin_test_turn("main");
        let ask = |id: &str, required| {
            let args = AskUser {
                question: "Which option?".into(),
                options: vec!["First".into()],
                required,
            };
            session.request_question("main", execution, turn, id, args, "")
        };

        ask("optional", false).unwrap();
        assert!(matches!(
            ask("extra", false),
            Err(Error::InvalidArgument(_))
        ));
        ask("required", true).unwrap();
        let questions = session.agent("main").unwrap().questions;
        session
            .reply_question("reply", "main", &questions[0].id, "Other")
            .unwrap();
        session
            .send(Input {
                activation: Activation::Enqueue,
                ..Input::new("submission", "main", "More context")
            })
            .unwrap();
        ask("next", false).unwrap();
        assert!(matches!(
            ask("another", true),
            Err(Error::InvalidArgument(_))
        ));
        assert_eq!(session.agent("main").unwrap().questions[0], questions[1]);
        assert_eq!(session.pending_inputs("main").unwrap().len(), 2);
        session.close().await.unwrap();
    }
}
