use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::Result;
use crate::context::runtime::StartupCache;
use crate::event::store::{JournalSummary, Replay};
use crate::event::tool::{ToolFact, ToolPhase};
use crate::event::{EventPayload, EventStore};
use crate::tool::ToolResultEnvelope;

use super::jobs::JobReplay;
use super::record::{AgentState, Record, State, fingerprint};
use super::turns::TurnProgress;
use super::{InputStatus, Session, reduce_event, retention};

// Packed projections are rebuilt from the journal when their derived fields change.
const PROJECTION_VERSION: u8 = 3;

#[derive(Serialize, Deserialize)]
pub(super) struct Projection {
    version: u8,
    id: String,
    pub(super) state: State,
    pub(super) startup: StartupCache,
    pub(super) jobs: JobReplay,
}

impl Projection {
    fn new(output_dir: &Path, id: &str, max_bytes: usize) -> Result<Self> {
        Ok(Self {
            version: PROJECTION_VERSION,
            id: id.into(),
            state: State {
                outputs: retention::OutputStore::recover(output_dir)?,
                ..State::default()
            },
            startup: StartupCache::new(max_bytes),
            jobs: JobReplay::default(),
        })
    }

    fn observe(
        &mut self,
        replay: Replay<'_>,
        required_startup_limit: Option<usize>,
        pending: Option<&mut super::boundary::PendingAdmissions>,
    ) -> Result<bool> {
        match replay {
            Replay::Checkpoint(bytes) => {
                let Ok(mut projected) = serde_json::from_str::<Self>(bytes.get()) else {
                    return Ok(false);
                };
                if projected.version != PROJECTION_VERSION
                    || projected.id != self.id
                    || required_startup_limit
                        .is_some_and(|limit| !projected.startup.accepts_limit(limit))
                {
                    return Ok(false);
                }
                let mut outputs = std::mem::take(&mut self.state.outputs);
                outputs.restore_ownership(std::mem::take(&mut projected.state.outputs));
                projected.state.outputs = outputs;
                *self = projected;
            }
            Replay::Event(event) => {
                self.startup.observe(&event);
                reduce_event(&mut self.state, &mut self.jobs, &event)?;
                if let Some(pending) = pending {
                    pending.observe(&self.state, &event)?;
                }
            }
        }
        Ok(true)
    }
}

pub(super) fn open(
    events: &Path,
    output_dir: &Path,
    id: &str,
    max_bytes: usize,
) -> Result<(EventStore, Projection, super::boundary::PendingAdmissions)> {
    // Output recovery removes abandoned drafts. Only the writer can tell that
    // an existing draft is abandoned, including when the journal is empty.
    let recover = || Projection::new(output_dir, id, max_bytes);
    let mut projection = None;
    let mut pending = super::boundary::PendingAdmissions::default();
    let writer = EventStore::open_replaying(events, |replay| {
        let checkpoint = match &mut projection {
            Some(checkpoint) => checkpoint,
            slot => slot.insert(recover()?),
        };
        checkpoint.observe(replay, None, Some(&mut pending))
    })?;
    let mut checkpoint = projection.map_or_else(recover, Ok)?;
    checkpoint.state.restore_memory_views(events)?;
    checkpoint.startup = checkpoint.startup.at_limit(max_bytes);
    Ok((writer, checkpoint, pending))
}

pub(super) fn pack(writer: EventStore, events: &Path, id: &str, max_bytes: usize) -> Result<()> {
    let output_dir = retention::output_dir(events)?;
    let mut checkpoint = Projection::new(&output_dir, id, max_bytes)?;
    let head = writer.visit_recovery(|replay| checkpoint.observe(replay, Some(max_bytes), None))?;
    checkpoint.state.restore_memory_views(events)?;
    writer.pack_closed(head, &checkpoint)?;
    Ok(())
}

pub(super) fn report_pack_failure(data_dir: &Path, id: &str, error: impl std::fmt::Display) {
    use crate::log::{BufferedLogWriter, LogLevel, LogRecord, LogScope, runtime_log_path};

    let now = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default();
    if let Some(day) = now.get(..10) {
        if let Ok(path) = runtime_log_path(data_dir, day) {
            let mut record = LogRecord::new(now, LogLevel::Warn, LogScope::Runtime);
            record.kind = "runtime.journal_pack_failed".into();
            record.message = error.to_string();
            record.session_id = Some(id.into());
            let _ = BufferedLogWriter::new(path).push(record);
        }
    }
}

#[derive(Deserialize)]
struct StateCheckpoint {
    version: u8,
    state: State,
    jobs: JobReplay,
}

pub(super) fn read_state(events: &Path, state: State) -> Result<(State, u64, JobReplay)> {
    recover_state(events, state, false).map(|(state, cursor, jobs, _)| (state, cursor, jobs))
}

pub(super) fn read_listing(events: &Path) -> Result<(State, JournalSummary)> {
    if let Some(listing) = EventStore::read_sealed_summary(events, decode_listing)? {
        return Ok(listing);
    }
    recover_state(events, State::default(), true).map(|(state, _, _, summary)| (state, summary))
}

fn decode_listing(summary: JournalSummary, runtime: &RawValue) -> Option<(State, JournalSummary)> {
    #[derive(Deserialize)]
    struct ListingCheckpoint {
        state: ListingState,
    }

    #[derive(Deserialize)]
    struct ListingState {
        agents: BTreeMap<String, AgentState>,
        deliveries: HashMap<String, InputStatus>,
    }

    let saved = serde_json::from_str::<ListingCheckpoint>(runtime.get()).ok()?;
    let mut state = State {
        agents: saved.state.agents,
        deliveries: saved.state.deliveries,
        ..State::default()
    };
    state.mark_interrupted();
    Some((state, summary))
}

fn recover_state(
    events: &Path,
    mut state: State,
    with_summary: bool,
) -> Result<(State, u64, JobReplay, JournalSummary)> {
    let mut job_replay = JobReplay::default();
    let visit = |item: Replay<'_>| {
        match item {
            Replay::Checkpoint(raw) => {
                let Ok(mut saved) = serde_json::from_str::<StateCheckpoint>(raw.get()) else {
                    return Ok(false);
                };
                if saved.version != PROJECTION_VERSION {
                    return Ok(false);
                }
                let mut outputs = std::mem::take(&mut state.outputs);
                outputs.restore_ownership(std::mem::take(&mut saved.state.outputs));
                saved.state.outputs = outputs;
                state = saved.state;
                job_replay = saved.jobs;
            }
            Replay::Event(event) => reduce_event(&mut state, &mut job_replay, &event)?,
        }
        Ok(true)
    };
    let (cursor, summary) = if with_summary {
        EventStore::visit_summary_path(events, visit)?
    } else {
        (
            EventStore::visit_recovery_path(events, visit)?,
            JournalSummary::default(),
        )
    };
    state.restore_memory_views(events)?;
    state.mark_interrupted();
    Ok((state, cursor, job_replay, summary))
}

// Retain proposal order only until the Harness submits or declines it.
#[derive(Debug, Serialize, Deserialize)]
pub(super) enum Batch {
    Proposed {
        request: String,
        calls: Vec<(String, String)>,
    },
    Submitted(u64),
}

// Keep the dispatch proof for each call, including siblings with the same tool
// name. After dispatch only inline receipts need this entry. Turn IDs are
// Session-wide, including on permission events without an Agent address.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PendingCall {
    agent: String,
    tool: String,
    state: CallState,
}

#[derive(Debug, Serialize, Deserialize)]
enum CallState {
    Proposed,
    Prepared {
        // Bind the published request without retaining a second argument body.
        action: String,
        review: Option<String>,
        allowed: bool,
    },
    Denied(String),
    Dispatched(Option<u64>),
}

impl CallState {
    fn awaiting_dispatch(&self) -> bool {
        matches!(self, Self::Proposed | Self::Prepared { .. })
    }
}

impl AgentState {
    fn consume_permission(&mut self, turn: u64, id: &str) {
        if self
            .snapshot
            .permission
            .as_ref()
            .is_some_and(|p| p.turn == turn && p.tool_call_id == id)
        {
            self.snapshot.permission = None;
            self.permission_reply = None;
        }
    }
}

impl State {
    pub(super) fn has_undispatched_calls(&self, turn: u64) -> bool {
        self.pending_calls
            .range((turn, String::new())..)
            .take_while(|((owner, _), _)| *owner == turn)
            .any(|(_, call)| call.state.awaiting_dispatch())
    }

    pub(super) fn validate_permission(
        &self,
        agent: &str,
        request: &crate::query::PermissionRequest,
    ) -> Result<()> {
        let invalid = || {
            crate::Error::InvalidEventStream(format!(
                "approval does not match the prepared tool call: {}",
                request.id
            ))
        };
        let call = self
            .pending_calls
            .get(&(request.turn, request.tool_call_id.clone()))
            .filter(|call| call.agent == agent && call.tool == request.tool)
            .ok_or_else(invalid)?;
        let CallState::Prepared {
            action,
            review: Some(review),
            allowed: false,
        } = &call.state
        else {
            return Err(invalid());
        };
        if !request.matches_tool_request(agent)
            || !matches!(self.agent(agent)?.batch, Some(Batch::Submitted(turn)) if turn == request.turn)
            || *action
                != fingerprint(&(
                    &request.arguments,
                    &request.workspace,
                    serde_json::to_value(&request.binding)?,
                ))?
            || *review
                != fingerprint(&(
                    &request.risk,
                    &request.summary,
                    &request.candidate,
                    &request.source,
                    &request.workspace,
                ))?
        {
            return Err(invalid());
        }
        Ok(())
    }

    fn observe_dispatch(&mut self, agent: &str, turn: u64, id: &str, tool: &str) -> Result<()> {
        // A stray marker must not leave the original call available for redispatch.
        let key = (turn, id.to_owned());
        let call = self
            .pending_calls
            .get_mut(&key)
            .filter(|call| {
                call.agent == agent
                    && call.tool == tool
                    && matches!(call.state, CallState::Prepared { allowed: true, .. })
            })
            .ok_or_else(|| {
                crate::Error::InvalidEventStream(format!(
                    "dispatch has no matching prepared and allowed tool call in turn {turn}: {id}"
                ))
            })?;
        if let Some(owner) = self.agents.get_mut(agent) {
            owner.consume_permission(turn, id);
        }
        if matches!(tool, "ask_user" | "update_memory") {
            call.state = CallState::Dispatched(None);
        } else {
            self.pending_calls.remove(&key);
            if tool == "run_js" {
                self.recoverable_scripts.insert((turn, agent.into(), key.1));
            }
        }
        Ok(())
    }

    pub(super) fn observe_tool(&mut self, payload: &EventPayload) -> Result<()> {
        match payload {
            EventPayload::ToolCall {
                turn,
                conversation: agent,
                tool_call_id,
                tool,
                args,
                request_id,
                ..
            } => {
                let tool = crate::tool::registry::action(tool, args).0;
                if let Some(owner) = self.agents.get_mut(agent)
                    && owner.snapshot.turn == Some(*turn)
                {
                    // Calls precede the response and direct Harness actions have
                    // no response. The first call retires the preceding receipt.
                    let member = (tool_call_id.clone(), tool.to_owned());
                    match &mut owner.batch {
                        Some(Batch::Proposed { request, calls }) if request == request_id => {
                            calls.push(member);
                        }
                        _ => {
                            owner.batch = Some(Batch::Proposed {
                                request: request_id.clone(),
                                calls: vec![member],
                            })
                        }
                    }
                }
                self.pending_calls
                    .entry((*turn, tool_call_id.clone()))
                    .or_insert_with(|| PendingCall {
                        agent: agent.clone(),
                        tool: tool.to_owned(),
                        state: CallState::Proposed,
                    });
            }
            EventPayload::Unknown(data) if let Some(fact) = ToolFact::read(data) => {
                let ToolFact { agent, turn, phase } = fact;
                match phase {
                    ToolPhase::Submitted => {
                        let owner = self
                            .agents
                            .get_mut(agent)
                            .filter(|owner| {
                                owner.snapshot.turn == Some(turn) && owner.stopped_at.is_none()
                            })
                            .ok_or_else(|| {
                                crate::Error::InvalidEventStream(
                                    "submission outside the active turn".into(),
                                )
                            })?;
                        let Some(Batch::Proposed { request, calls }) = &owner.batch else {
                            return Err(crate::Error::InvalidEventStream(
                                "submission without a proposal".into(),
                            ));
                        };
                        crate::query::validate_submission(
                            data,
                            request,
                            calls.iter().map(|(id, tool)| (id.as_str(), tool.as_str())),
                        )?;
                        owner.batch = Some(Batch::Submitted(turn));
                    }
                    ToolPhase::Prepared { id } => {
                        if let Some(call) = self.pending_calls.get_mut(&(turn, id.to_owned()))
                            && call.agent == agent
                            && matches!(call.state, CallState::Proposed)
                        {
                            call.state = CallState::Prepared {
                                action: fingerprint(&(
                                    &data["args"],
                                    &data["workspace"],
                                    &data["binding"],
                                ))?,
                                review: None,
                                allowed: false,
                            };
                        }
                    }
                    ToolPhase::Dispatched { id, tool } => {
                        self.observe_dispatch(agent, turn, id, tool)?;
                    }
                }
            }
            EventPayload::PermissionRequested {
                turn,
                tool_call_id,
                tool,
                risk,
                summary,
                candidate,
                source,
                workspace,
                ..
            } => {
                if let Some(call) = self.pending_calls.get_mut(&(*turn, tool_call_id.clone()))
                    && call.tool == *tool
                    && let CallState::Prepared {
                        review, allowed, ..
                    } = &mut call.state
                {
                    *review = Some(fingerprint(&(risk, summary, candidate, source, workspace))?);
                    *allowed = false;
                }
            }
            EventPayload::PermissionAllow {
                turn,
                tool_call_id,
                tool,
                ..
            } => {
                if let Some(call) = self.pending_calls.get_mut(&(*turn, tool_call_id.clone()))
                    && call.tool == *tool
                    && let CallState::Prepared { allowed, .. } = &mut call.state
                {
                    *allowed = true;
                }
            }
            EventPayload::PermissionDeny {
                turn,
                tool_call_id,
                tool,
                reason,
                ..
            } => {
                if let Some(call) = self.pending_calls.get_mut(&(*turn, tool_call_id.clone()))
                    && call.tool == *tool
                    && call.state.awaiting_dispatch()
                {
                    call.state = CallState::Denied(reason.clone());
                    if let Some(agent) = self.agents.get_mut(&call.agent) {
                        agent.consume_permission(*turn, tool_call_id);
                    }
                }
            }
            EventPayload::ToolResult {
                turn,
                conversation: address,
                tool_call_id,
                ..
            } => {
                if let Some(agent) = self.agents.get_mut(address) {
                    agent.consume_permission(*turn, tool_call_id);
                    if agent.snapshot.turn == Some(*turn)
                        && matches!(agent.batch, Some(Batch::Proposed { .. }))
                    {
                        agent.batch = None;
                    }
                }
                if !self.recoverable_scripts.is_empty() {
                    self.recoverable_scripts.remove(&(
                        *turn,
                        address.clone(),
                        tool_call_id.clone(),
                    ));
                }
                let key = (*turn, tool_call_id.clone());
                if self
                    .pending_calls
                    .get(&key)
                    .is_some_and(|call| call.agent == *address)
                {
                    self.pending_calls.remove(&key);
                }
            }
            EventPayload::ModelResponse {
                conversation, turn, ..
            } => {
                if let Some(agent) = self.agents.get_mut(conversation)
                    && matches!(agent.batch, Some(Batch::Submitted(id)) if id == *turn)
                {
                    agent.batch = None;
                }
            }
            _ => {
                if let Some((agent, turn)) = payload.terminal_turn() {
                    self.finish_tool_calls(agent, turn);
                }
            }
        }
        Ok(())
    }

    pub(super) fn finish_tool_calls(&mut self, address: &str, turn: u64) {
        if let Some(agent) = self.agents.get_mut(address)
            && agent.snapshot.turn == Some(turn)
        {
            agent.batch = None;
        }
        self.pending_calls
            .retain(|(owner, _), call| *owner != turn || !call.state.awaiting_dispatch());
    }

    pub(super) fn inline_receipt(
        &mut self,
        event: u64,
        tool: &str,
        agent: &str,
        turn: u64,
        id: &str,
    ) {
        if let Some(call) = self.pending_calls.get_mut(&(turn, id.to_owned()))
            && call.agent == agent
            && call.tool == tool
            && let CallState::Dispatched(receipt) = &mut call.state
        {
            *receipt = Some(event);
        }
    }
}

impl Session {
    /// Finish a torn transcript/settlement pair after tool and Job recovery.
    /// Replay queues delegation results but never grants a wake on reopen.
    pub(super) fn recover_terminal_turns(&self) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        let pending = state
            .agents
            .values()
            .filter_map(|agent| self.terminal_settlement(&state, agent))
            .collect::<Vec<_>>();
        for record in pending {
            self.append_record(&mut state, record)?;
        }
        Ok(())
    }

    pub(super) fn terminal_settlement(&self, state: &State, agent: &AgentState) -> Option<Record> {
        let address = &agent.snapshot.address;
        let turn = agent.snapshot.turn.filter(|_| agent.continuing_turn())?;
        let failure = match state.turns.progress(address, turn)? {
            TurnProgress::Started { .. } => return None,
            TurnProgress::Cancelled => state.cleanup_failures.get(address).cloned(),
            TurnProgress::Interrupted(reason) => Some(reason.clone()),
        };
        let blocked = agent.snapshot.resume_blocked;
        let error = if blocked {
            agent.snapshot.last_error.clone()
        } else {
            failure
        };
        Some(self.unfinished_settlement(agent, error, blocked))
    }

    pub(super) fn recover_inline_results(&self) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        let calls = std::mem::take(&mut state.pending_calls);
        for ((turn, tool_call_id), call) in calls {
            let result = match call.state {
                CallState::Proposed | CallState::Prepared { .. } => {
                    // Replay already retired terminal proposals. Keep the current
                    // batch so a denial after reopening consumes its exact request.
                    if state
                        .agents
                        .get(&call.agent)
                        .is_some_and(|agent| agent.snapshot.turn == Some(turn))
                    {
                        state.pending_calls.insert((turn, tool_call_id), call);
                    }
                    continue;
                }
                CallState::Denied(reason) => ToolResultEnvelope::blocked(
                    &reason,
                    format!("The action was not dispatched. {reason}."),
                ),
                CallState::Dispatched(Some(id)) => {
                    let page = EventStore::read_page(self.events_path(), id - 1, 1)?;
                    let receipt = page
                        .first()
                        .filter(|e| e.id == id)
                        .map(Record::from_event)
                        .transpose()?
                        .flatten();
                    match receipt {
                        Some(Record::QuestionRequested {
                            request, guidance, ..
                        }) => request.tool_result(&guidance)?,
                        Some(Record::MemoryUpdated { updates, .. }) => match updates.as_slice() {
                            [update] => crate::memory::MemoryUpdate::tool_result(Some(update))?,
                            _ => ToolResultEnvelope::error(
                                "memory update unconfirmed",
                                "The write could not be confirmed. Inspect memory before retrying.",
                            ),
                        },
                        _ => {
                            return Err(crate::Error::InvalidEventStream(format!(
                                "missing inline tool receipt at event {id}"
                            )));
                        }
                    }
                }
                CallState::Dispatched(None) => {
                    // No question or publication intent was journaled before the
                    // crash. Neither tool can have taken effect without that record.
                    let reason = format!("{} interrupted before taking effect", call.tool);
                    let mut result = ToolResultEnvelope::cancelled(&reason);
                    result.model_content = reason;
                    result
                }
            };
            self.append_execution_fact(
                &mut state,
                super::controls::cancelled_tool_result(
                    &call.agent,
                    turn,
                    &tool_call_id,
                    result,
                    None,
                )?,
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{EventStore, Projection, Replay, StartupCache};
    use crate::AgentConfig;
    use crate::event::EventPayload;
    use crate::session::runtime::record::Record;

    #[test]
    fn sealed_listing_reads_only_the_state_it_projects() {
        let runtime = serde_json::value::to_raw_value(&serde_json::json!({
            "state": {"agents": {}, "deliveries": {}, "turns": "unreadable"},
            "jobs": "unreadable",
        }))
        .unwrap();
        let summary = super::JournalSummary {
            title: Some("Saved title".into()),
            ..Default::default()
        };
        let (state, summary) = super::decode_listing(summary, &runtime).unwrap();
        assert!(state.snapshots().is_empty());
        assert_eq!(Some("Saved title"), summary.title.as_deref());
    }

    #[test]
    fn checkpoint_without_agent_creation_identity_is_rejected_for_journal_replay() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let outputs = dir.path().join("outputs");
        let mut writer = EventStore::open(&events).unwrap();
        let mut saved = Projection::new(&outputs, "session", 4096).unwrap();
        let created = ["main", "z-review", "a-tests"]
            .into_iter()
            .map(|address| {
                writer
                    .append(
                        Record::AgentCreated {
                            external_harness: false,
                            task: None,
                            title: None,
                            command_id: format!("create-{address}"),
                            fingerprint: "fingerprint".into(),
                            address: address.into(),
                            config: AgentConfig::default(),
                        }
                        .payload()
                        .unwrap(),
                    )
                    .unwrap()
            })
            .collect::<Vec<_>>();
        for event in &created {
            saved
                .observe(Replay::Event(event.clone()), None, None)
                .unwrap();
        }
        let mut old = serde_json::to_value(&saved).unwrap();
        for agent in old["state"]["agents"].as_object_mut().unwrap().values_mut() {
            agent["snapshot"]
                .as_object_mut()
                .unwrap()
                .remove("creation_event_id");
        }
        let checkpoint = serde_json::value::to_raw_value(&old).unwrap();
        let mut recovered = Projection::new(&outputs, "session", 4096).unwrap();
        assert!(
            !recovered
                .observe(Replay::Checkpoint(&checkpoint), None, None)
                .unwrap()
        );
        assert!(super::decode_listing(Default::default(), &checkpoint).is_none());
        for event in created {
            recovered.observe(Replay::Event(event), None, None).unwrap();
        }
        let mut agents = recovered.state.snapshots();
        agents.sort_by_key(|agent| agent.creation_event_id);
        assert_eq!(
            [("main", 1), ("z-review", 2), ("a-tests", 3)],
            agents
                .iter()
                .map(|agent| (agent.address.as_str(), agent.creation_event_id))
                .collect::<Vec<_>>()
                .as_slice()
        );
    }

    #[test]
    fn changing_request_limit_keeps_committed_state_and_rebuilds_startup_facts() {
        let dir = tempfile::tempdir().unwrap();
        let events = dir.path().join("events.jsonl");
        let outputs = dir.path().join("outputs");
        let mut writer = EventStore::open(&events).unwrap();
        let original_limit = 4096;
        let new_limit = 8192;
        let created = writer
            .append(
                Record::AgentCreated {
                    external_harness: false,
                    task: None,
                    title: None,
                    command_id: "create".into(),
                    fingerprint: "fingerprint".into(),
                    address: "main".into(),
                    config: AgentConfig::default(),
                }
                .payload()
                .unwrap(),
            )
            .unwrap();
        let started = writer
            .append(EventPayload::TurnStarted {
                ts: String::new(),
                conversation: "main".into(),
                turn: 1,
            })
            .unwrap();
        let pending = writer
            .append(EventPayload::ToolCall {
                ts: String::new(),
                conversation: "main".into(),
                turn: 1,
                request_id: "req_1".into(),
                tool_call_id: "write".into(),
                index: 0,
                tool: "write_file".into(),
                args: serde_json::json!({"path":"file", "content":"a".repeat(20_000)}),
            })
            .unwrap();
        let mut saved = Projection::new(&outputs, "session", original_limit).unwrap();
        for event in [created, started, pending.clone()] {
            saved.observe(Replay::Event(event), None, None).unwrap();
        }
        assert!(saved.startup.read(&events, "main").is_err());
        let checkpoint = serde_json::value::to_raw_value(&saved).unwrap();
        let mut live = Projection::new(&outputs, "session", new_limit).unwrap();
        assert!(
            live.observe(Replay::Checkpoint(&checkpoint), None, None)
                .unwrap()
        );
        assert_eq!(
            live.state
                .retry("create", "fingerprint")
                .unwrap()
                .unwrap()
                .event_id,
            1
        );
        let actual = live
            .startup
            .at_limit(new_limit)
            .read(&events, "main")
            .unwrap();
        let expected = StartupCache::new(new_limit).read(&events, "main").unwrap();
        assert!(actual.contains(&pending));
        assert_eq!(actual, expected);

        let mut packing = Projection::new(&outputs, "session", new_limit).unwrap();
        assert!(
            !packing
                .observe(Replay::Checkpoint(&checkpoint), Some(new_limit), None)
                .unwrap()
        );
    }
}
