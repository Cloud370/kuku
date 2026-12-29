//! Policy lives here. The Session owns all mutations and the lifetime of a Turn.
use crate::event::history::event_turn;
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::{
    DelegationStatus, Error, InputSource, InputWithValues, OutputReference, Receipt, Result,
};

use super::Session;

/// Choose the next operation at a stable boundary of a Turn.
///
/// Methods run outside the Session lock. Use the supplied Turn as the source of
/// truth, including after a worker resumes. Decisions should be short and free
/// of side effects. Runtime checks ownership and authorizes actions separately.
pub trait Harness: std::fmt::Debug + Send + Sync {
    /// Choose what to do on admission, after a batch, or with a candidate answer.
    fn next(&self, turn: &Turn<'_>) -> Result<Action>;

    /// Inspect a complete model proposal before any call is prepared.
    fn review(&self, _turn: &Turn<'_>, _calls: &[ProposedCall<'_>]) -> Result<BatchDecision> {
        Ok(BatchDecision::Submit)
    }
}

/// One instruction to Runtime. A decision conveys no additional authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Prepare one model Step with all eligible steering and evidence.
    Model,
    /// Assign work to an existing Agent through the authorized delegate tool.
    Delegate {
        /// Recipient in this Session.
        to: String,
        /// The task the recipient should complete.
        task: String,
        /// Complete, accessible output references to share with the recipient.
        values: Vec<OutputReference>,
    },
    /// Wait for this outstanding delegation, or admit its already available reply.
    WaitFor(String),
    /// Offer the final answer. Runtime still checks required user decisions.
    Deliver(String),
}

/// One call in an immutable model proposal.
#[derive(Debug, Clone, Copy)]
pub struct ProposedCall<'a> {
    /// Stable provider call identity within the Turn.
    pub id: &'a str,
    /// Name selected by the model.
    pub name: &'a str,
    /// Arguments as proposed, before tool-specific preparation.
    pub arguments: &'a serde_json::Value,
    /// Whether the selected definition declares read-only access. Unknown tools return false.
    pub read_only: bool,
}

/// Decide once for the entire proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BatchDecision {
    /// Ask Runtime to prepare and authorize each proposed action.
    Submit,
    /// Record a non-execution result with this reason for every proposed call.
    Decline(String),
}

/// A dispatched task and the reply this Turn has admitted, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Delegation {
    /// The command ID identifies the request and the Agent is the recipient.
    pub request: Receipt,
    /// A delivered reply remains pending until admission.
    pub reply: Option<DelegationReply>,
}

/// Terminal evidence delivered by a delegated Agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegationReply {
    /// How the recipient's task ended.
    pub status: DelegationStatus,
    /// The bounded reply visible to the delegating Agent.
    pub text: String,
    /// Retained output attached to the reply, including longer answers.
    pub values: Vec<OutputReference>,
}

/// A borrowed, read-only view of one execution. It cannot be retained to write later.
#[derive(Debug)]
pub struct Turn<'a> {
    /// Agent whose Harness is deciding.
    pub agent: &'a str,
    /// Durable Turn identity, shared by resumed executions.
    pub id: u64,
    /// A completed model answer, when the Step proposed no tools.
    pub candidate: Option<&'a str>,
    session: &'a Session,
    execution: u64,
}

impl<'a> Turn<'a> {
    pub(crate) fn new(
        session: &'a Session,
        agent: &'a str,
        execution: u64,
        id: u64,
        candidate: Option<&'a str>,
    ) -> Self {
        Self {
            agent,
            id,
            candidate,
            session,
            execution,
        }
    }

    /// Inputs admitted to this Turn in admission order, including selected replies.
    pub fn inputs(&self) -> Result<Vec<InputWithValues>> {
        let state = self.session.inner.state.lock().unwrap();
        let agent = self
            .session
            .executing_turn(&state, self.agent, self.execution, self.id)?;
        Ok(agent
            .accepted
            .iter()
            .map(|entry| InputWithValues {
                input: entry.input.clone(),
                values: entry.values.clone(),
            })
            .collect())
    }

    /// The earliest outstanding assignment, without copying any reply bodies.
    pub fn first_pending_delegation(&self) -> Result<Option<Receipt>> {
        let state = self.session.inner.state.lock().unwrap();
        let agent = self
            .session
            .executing_turn(&state, self.agent, self.execution, self.id)?;
        let mut first: Option<&Receipt> = None;
        for id in agent.snapshot.pending_delegations.keys() {
            let receipt = state.delegation_receipt(id)?;
            if first.is_none_or(|prior| receipt.event_id < prior.event_id) {
                first = Some(receipt);
            }
        }
        Ok(first.cloned())
    }

    /// Outstanding requests and admitted replies in original dispatch order.
    /// Repeating a recipient does not merge assignments.
    pub fn delegations(&self) -> Result<Vec<Delegation>> {
        let state = self.session.inner.state.lock().unwrap();
        let agent = self
            .session
            .executing_turn(&state, self.agent, self.execution, self.id)?;
        let mut tasks = Vec::with_capacity(agent.snapshot.pending_delegations.len());
        for id in agent.snapshot.pending_delegations.keys() {
            tasks.push(Delegation {
                request: state.delegation_receipt(id)?.clone(),
                reply: None,
            });
        }
        for entry in &agent.accepted {
            if let InputSource::Result {
                request: id,
                status,
                ..
            } = &entry.input.source
            {
                tasks.push(Delegation {
                    request: state.delegation_receipt(id)?.clone(),
                    reply: Some(DelegationReply {
                        status: *status,
                        text: entry.input.text.clone(),
                        values: entry.values.clone(),
                    }),
                });
            }
        }
        drop(state);
        tasks.sort_unstable_by_key(|task| task.request.event_id);
        Ok(tasks)
    }

    /// Read this Agent's committed Turn events in journal order, including full tool results.
    /// This explicit read fails if the journal span since admission exceeds 16 MiB,
    /// including interleaved work. It never returns a partial batch on overflow.
    pub fn events(&self) -> Result<Vec<StoredEvent>> {
        self.read_events(16 * 1024 * 1024)
    }

    fn read_events(&self, limit: usize) -> Result<Vec<StoredEvent>> {
        self.session
            .require_turn(self.agent, self.execution, self.id)?;
        // The startup projection strips response text and tool evidence. Read a
        // committed snapshot only on demand, stopping at the admission record.
        let mut events = Vec::new();
        let mut remaining = limit;
        EventStore::visit_committed_before_with_size(
            self.session.events_path(),
            None,
            |event, bytes| {
                if event.id <= self.id {
                    return Ok(false);
                }
                remaining = remaining.checked_sub(bytes).ok_or_else(|| {
                    Error::InvalidArgument(format!(
                        "Turn {} event scan exceeds {limit} bytes",
                        self.id
                    ))
                })?;
                // Permission events carry only the Session-unique Turn ID.
                let payload = &event.payload;
                let belongs = event_turn(payload) == Some(self.id)
                    && payload
                        .agent_address()
                        .is_none_or(|owner| owner == self.agent);
                let runtime = matches!(payload, EventPayload::Unknown(value)
                if value["agent"] == self.agent && value["turn"] == self.id);
                if belongs || runtime {
                    events.push(event);
                }
                Ok(true)
            },
        )?;
        events.reverse();
        Ok(events)
    }
}

/// A paired tool call from this Turn. The result body stays in the journal until requested.
#[derive(Debug)]
pub struct CompletedCall<'a> {
    /// Stable call identity within the Turn.
    pub id: String,
    /// Name from the proposal.
    pub name: String,
    /// Recorded result status, including blocked and failed calls.
    pub status: String,
    turn: &'a Turn<'a>,
    result_id: u64,
}

impl<'a> CompletedCall<'a> {
    pub(crate) fn new(
        turn: &'a Turn<'a>,
        id: &str,
        name: &str,
        status: &str,
        result_id: u64,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            status: status.into(),
            turn,
            result_id,
        }
    }

    /// Read this call's committed result. An expired execution or a missing or
    /// mismatched journal record returns an error.
    pub fn result(&self) -> Result<crate::ToolResult> {
        let view = self.turn;
        view.session
            .require_turn(view.agent, view.execution, view.id)?;
        let event = crate::context::runtime::read_indexed_event(
            view.session.events_path(),
            self.result_id,
        )?;
        match event.payload {
            EventPayload::ToolResult {
                conversation,
                turn,
                tool_call_id,
                status,
                summary,
                model_content,
                structured,
                truncated,
                ..
            } if conversation == view.agent
                && turn == view.id
                && tool_call_id == self.id
                && status == self.status =>
            {
                Ok(crate::ToolResult {
                    tool_call_id,
                    status,
                    summary,
                    model_content,
                    structured,
                    truncated,
                })
            }
            _ => Err(Error::InvalidEventStream(format!(
                "result event {} does not match tool call {} in Turn {}",
                self.result_id, self.id, view.id
            ))),
        }
    }
}

impl Turn<'_> {
    /// The most recent fully paired batch in proposal order, or an empty list
    /// before the first batch completes. A proposal under review is excluded.
    pub fn last_batch(&self) -> Result<Vec<CompletedCall<'_>>> {
        self.session
            .require_turn(self.agent, self.execution, self.id)?;
        let path = self.session.events_path();
        let mut startup = self.session.inner.startup.lock().unwrap();
        crate::query::last_completed_batch(startup.current(path, self.agent)?, path, self)
    }
}

impl super::record::State {
    pub(super) fn delegation_receipt(&self, id: &str) -> Result<&Receipt> {
        self.commands
            .get(id)
            .map(|(_, receipt)| receipt)
            .ok_or_else(|| {
                Error::InvalidEventStream(format!("missing delegation receipt for '{id}'"))
            })
    }
}

/// The built-in model and tool loop, available to other Harnesses as a default.
#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultHarness;

impl Harness for DefaultHarness {
    fn next(&self, turn: &Turn<'_>) -> Result<Action> {
        let Some(answer) = turn.candidate else {
            return Ok(Action::Model);
        };
        if let Some(request) = turn.first_pending_delegation()? {
            return Ok(Action::WaitFor(request.command_id));
        }
        Ok(Action::Deliver(answer.to_owned()))
    }
}

impl Session {
    /// Whether this Agent requires an external Harness missing from this open Session.
    pub fn needs_harness(&self, address: &str) -> Result<bool> {
        let state = self.inner.state.lock().unwrap();
        Ok(state.agent(address)?.external_harness
            && !self.inner.options.harnesses.contains_key(address))
    }

    pub(crate) fn decide_with<T>(
        &self,
        address: &str,
        decide: impl FnOnce(&dyn Harness) -> Result<T>,
    ) -> Result<T> {
        if let Some(harness) = self.inner.options.harnesses.get(address) {
            // This callback has no mutable runtime access and runs outside the
            // writer lock. A faulty policy must still return the Turn for cleanup.
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                decide(harness.as_ref())
            }))
            .map_err(|_| {
                Error::InvalidArgument(format!("external Harness for '{address}' panicked"))
            })?;
        }
        if self.needs_harness(address)? {
            return Err(Error::InvalidArgument(format!(
                "agent '{address}' requires its external Harness"
            )));
        }
        decide(&DefaultHarness)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::event::ModelStopReason;
    use crate::session::runtime::record::Record;
    use crate::{Activation, AgentConfig, Input, SessionOptions};

    async fn setup(root: &std::path::Path) -> (Session, SessionOptions) {
        let mut options =
            SessionOptions::new(root, root.join("data"), crate::config::test_config());
        let session = Session::open(options.clone()).await.unwrap();
        options.session_id = Some(session.id().into());
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        session
            .send(Input {
                activation: Activation::Enqueue,
                ..Input::new("delivery", "main", "inspect")
            })
            .unwrap();
        (session, options)
    }

    // Admit or resume the Turn without scheduling a provider.
    fn begin(session: &Session) -> Turn<'_> {
        let epoch = {
            let mut state = session.inner.state.lock().unwrap();
            let epoch = session
                .commit(
                    &mut state,
                    Record::ExecutionStarted {
                        address: "main".into(),
                        external_harness: false,
                    },
                )
                .unwrap();
            state.agent_mut("main").unwrap().active_epoch = Some(epoch);
            epoch
        };
        let work = session.accept_turn("main", epoch).unwrap().unwrap();
        Turn::new(session, "main", work.execution, work.turn, None)
    }

    #[tokio::test]
    async fn turn_events_preserve_committed_evidence_across_reopen() {
        let root = tempfile::tempdir().unwrap();
        let (session, options) = setup(root.path()).await;
        let view = begin(&session);
        let turn = view.id;
        let facts = [
            EventPayload::ModelResponse {
                conversation: "main".into(),
                turn,
                ts: "t".into(),
                request_id: "req_1".into(),
                text: "checking".into(),
                thinking: Some("inspect the file".into()),
                stop_reason: ModelStopReason::ToolUse,
                input_tokens_total: None,
                output_tokens_total: None,
            },
            EventPayload::ToolCall {
                conversation: "main".into(),
                turn,
                ts: "t".into(),
                request_id: "req_1".into(),
                tool_call_id: "read".into(),
                index: 0,
                tool: "read_file".into(),
                args: json!({"path": "notes"}),
            },
            EventPayload::Unknown(json!({
                "kind": "runtime.tool_batch_submitted", "ts": "t", "agent": "main",
                "turn": turn, "request_id": "req_1", "origin":"model", "definitions":{"read_file":"reviewed"}, "tool_call_ids": ["read"]
            })),
            EventPayload::PermissionAllow {
                turn,
                ts: "t".into(),
                tool_call_id: "read".into(),
                tool: "read_file".into(),
                source: "host".into(),
            },
            EventPayload::ToolResult {
                conversation: "main".into(),
                turn,
                ts: "t".into(),
                tool_call_id: "read".into(),
                status: "ok".into(),
                summary: "read notes".into(),
                model_content: "file text".into(),
                truncated: false,
                structured: Some(json!({"kind": "read_file", "lines": 3})),
            },
        ];
        session
            .commit_model_facts("main", view.execution, facts)
            .unwrap();
        let expected = session.events(turn, 64).unwrap();
        assert_eq!(view.events().unwrap(), expected);
        {
            let mut state = session.inner.state.lock().unwrap();
            session
                .commit(
                    &mut state,
                    Record::QuestionWaiting {
                        address: "main".into(),
                        turn,
                        deferred: Default::default(),
                    },
                )
                .unwrap();
            state.agent_mut("main").unwrap().active_epoch = None;
        }
        assert!(matches!(view.events(), Err(Error::ExecutionNotActive(_))));
        session.close().await.unwrap();
        let reopened = Session::open(options).await.unwrap();
        reopened
            .send(Input {
                activation: Activation::Enqueue,
                ..Input::new("steer", "main", "continue the inspection")
            })
            .unwrap();
        let resumed = begin(&reopened);
        assert_eq!(resumed.id, turn);
        assert_ne!(resumed.execution, view.execution);
        let mut events = resumed.events().unwrap();
        assert!(matches!(
            events.pop().map(|event| event.payload),
            Some(EventPayload::MessageUser { delivery, .. })
                if delivery.steering && delivery.command_id == "steer"
        ));
        assert_eq!(events, expected);
        reopened.close().await.unwrap();
    }

    #[tokio::test]
    async fn turn_events_filter_by_owner_and_turn_and_bound_the_entire_span() {
        let root = tempfile::tempdir().unwrap();
        let (session, _) = setup(root.path()).await;
        let view = begin(&session);
        let expected = session.events(view.id, 64).unwrap();
        let error = |owner: &str, turn| EventPayload::ModelError {
            conversation: owner.into(),
            turn,
            ts: "t".into(),
            request_id: "req_2".into(),
            kind: "fixture".into(),
            message: "unrelated failure".into(),
        };
        session
            .commit_model_facts(
                "main",
                view.execution,
                [error("peer", view.id), error("main", view.id - 1)],
            )
            .unwrap();
        let bytes = session
            .events(view.id, 64)
            .unwrap()
            .iter()
            .map(|event| serde_json::to_vec(event).unwrap().len() + 1)
            .sum::<usize>();
        assert_eq!(view.read_events(bytes).unwrap(), expected);
        assert!(matches!(
            view.read_events(bytes - 1),
            Err(Error::InvalidArgument(_))
        ));
        session.close().await.unwrap();
    }
}
