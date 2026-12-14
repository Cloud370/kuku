use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use crate::Result;
use crate::context::runtime::StartupCache;
use crate::event::store::{JournalSummary, Replay};
use crate::event::{EventPayload, EventStore};
use crate::tool::ToolResultEnvelope;

use super::jobs::JobReplay;
use super::record::{AgentState, Record, State};
use super::{InputStatus, Session, reduce_event, retention};

// Packed projections are rebuilt from the journal when their derived fields change.
const PROJECTION_VERSION: u8 = 1;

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
                reduce_event(&mut self.state, &mut self.jobs, event)?;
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
) -> Result<(EventStore, Projection)> {
    let mut checkpoint = Projection::new(output_dir, id, max_bytes)?;
    let writer = EventStore::open_replaying(events, |replay| checkpoint.observe(replay, None))?;
    checkpoint.state.restore_memory_views(events)?;
    checkpoint.startup = checkpoint.startup.at_limit(max_bytes);
    Ok((writer, checkpoint))
}

pub(super) fn pack(writer: EventStore, events: &Path, id: &str, max_bytes: usize) -> Result<()> {
    let output_dir = retention::output_dir(events)?;
    let mut checkpoint = Projection::new(&output_dir, id, max_bytes)?;
    let head = writer.visit_recovery(|replay| checkpoint.observe(replay, Some(max_bytes)))?;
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

pub(super) fn read_state(events: &Path, state: State) -> Result<(State, u64)> {
    recover_state(events, state, false).map(|(state, cursor, _)| (state, cursor))
}

pub(super) fn read_listing(events: &Path) -> Result<(State, JournalSummary)> {
    if let Some(listing) = EventStore::read_sealed_summary(events, decode_listing)? {
        return Ok(listing);
    }
    recover_state(events, State::default(), true).map(|(state, _, summary)| (state, summary))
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
) -> Result<(State, u64, JournalSummary)> {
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
            Replay::Event(event) => reduce_event(&mut state, &mut job_replay, event)?,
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
    Ok((state, cursor, summary))
}

// Replay retains only open calls and event IDs. A confirmed effect can outlive
// the worker that normally appends its ToolResult, including across a checkpoint.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct InlineCall {
    agent: String,
    turn: u64,
    id: String,
    tool: String,
    dispatched: bool,
    receipt: Option<u64>,
}

impl State {
    pub(super) fn observe_inline(&mut self, payload: &EventPayload) {
        match payload {
            EventPayload::ToolCall {
                turn,
                conversation: Some(agent),
                tool_call_id,
                tool,
                ..
            } if matches!(tool.as_str(), "ask_user" | "update_memory") => {
                self.inline_calls.push(InlineCall {
                    agent: agent.clone(),
                    turn: *turn,
                    id: tool_call_id.clone(),
                    tool: tool.clone(),
                    dispatched: false,
                    receipt: None,
                });
            }
            EventPayload::Unknown(data) if data["kind"] == "runtime.tool_dispatched" => {
                let Some(call) = self.inline_calls.iter_mut().find(|c| {
                    data["agent"] == c.agent
                        && data["turn"] == c.turn
                        && data["tool_call_id"] == c.id
                        && data["tool"] == c.tool
                }) else {
                    return;
                };
                call.dispatched = true;
                // The dispatch consumed this approval. Don't replay run.decide.
                if let Some(agent) = self.agents.get_mut(&call.agent)
                    && agent
                        .snapshot
                        .permission
                        .as_ref()
                        .is_some_and(|p| p.turn == call.turn && p.tool_call_id == call.id)
                {
                    agent.snapshot.permission = None;
                    agent.permission_reply = None;
                }
            }
            EventPayload::ToolResult {
                turn,
                conversation: Some(agent),
                tool_call_id,
                ..
            } => self
                .inline_calls
                .retain(|c| c.agent != *agent || c.turn != *turn || c.id != *tool_call_id),
            EventPayload::TurnCompleted {
                conversation, turn, ..
            }
            | EventPayload::TurnCancelled {
                conversation, turn, ..
            }
            | EventPayload::TurnInterrupted {
                conversation, turn, ..
            } => {
                self.inline_calls
                    .retain(|c| c.dispatched || c.turn != *turn || c.agent != *conversation);
            }
            _ => {}
        }
    }

    pub(super) fn inline_receipt(
        &mut self,
        event: u64,
        tool: &str,
        agent: &str,
        turn: u64,
        id: &str,
    ) {
        if let Some(call) = self.inline_calls.iter_mut().find(|call| {
            call.dispatched
                && call.agent == agent
                && call.turn == turn
                && call.id == id
                && call.tool == tool
        }) {
            call.receipt = Some(event);
        }
    }
}

impl Session {
    pub(super) fn recover_inline_results(&self) -> Result<()> {
        let calls = std::mem::take(&mut self.inner.state.lock().unwrap().inline_calls);
        for call in calls.into_iter().filter(|call| call.dispatched) {
            let result = if let Some(id) = call.receipt {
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
            } else {
                // No question or publication intent was journaled before the
                // crash. Neither tool can have taken effect without that record.
                let reason = format!("{} interrupted before taking effect", call.tool);
                let mut result = ToolResultEnvelope::cancelled(&reason);
                result.model_content = reason;
                result
            };
            EventStore::open(self.events_path())?.append(
                super::controls::cancelled_tool_result(
                    &call.agent,
                    call.turn,
                    &call.id,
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
                            task: None,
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
            saved.observe(Replay::Event(event.clone()), None).unwrap();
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
                .observe(Replay::Checkpoint(&checkpoint), None)
                .unwrap()
        );
        assert!(super::decode_listing(Default::default(), &checkpoint).is_none());
        for event in created {
            recovered.observe(Replay::Event(event), None).unwrap();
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
                    task: None,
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
        let prompt = writer
            .append(EventPayload::MessageUser {
                ts: String::new(),
                conversation: "main".into(),
                turn: 1,
                text: "a".repeat(20_000),
                source: crate::InputSource::User,
                delivery: None,
                images: Vec::new(),
            })
            .unwrap();
        let mut saved = Projection::new(&outputs, "session", original_limit).unwrap();
        for event in [created, started, prompt.clone()] {
            saved.observe(Replay::Event(event), None).unwrap();
        }
        assert!(saved.startup.read(&events, "main").is_err());
        let checkpoint = serde_json::value::to_raw_value(&saved).unwrap();
        let mut live = Projection::new(&outputs, "session", new_limit).unwrap();
        assert!(live.observe(Replay::Checkpoint(&checkpoint), None).unwrap());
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
        assert!(actual.contains(&prompt));
        assert_eq!(actual, expected);

        let mut packing = Projection::new(&outputs, "session", new_limit).unwrap();
        assert!(
            !packing
                .observe(Replay::Checkpoint(&checkpoint), Some(new_limit))
                .unwrap()
        );
    }
}
