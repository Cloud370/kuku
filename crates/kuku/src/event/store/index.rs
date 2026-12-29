use std::collections::{HashMap, VecDeque};
use std::ops::Range;

use rpds::HashTrieMapSync;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::message_index::MessageIndex;
use super::reader::EventRecord;
use super::{EventOffset, EventPayload, INDEX_STRIDE, StoredEvent};
use crate::event::history::{hidden_history, hidden_range};
use crate::{Error, Result};

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(crate) struct SegmentMark {
    pub(crate) id: u64,
    pub(crate) turn: Option<u64>,
    /// An edit landed after the request selected its input and before this segment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) memory_updates_after: Option<u64>,
    /// Segment that introduced the active memory prelude, across checkpoints.
    pub(crate) memory_origin: u64,
    confirmed: u64,
    checkpoint: bool,
}

#[derive(Default)]
pub(crate) struct ContextMarks {
    pub(crate) segment: Option<SegmentMark>,
    /// History cuts change the projected prefix, not the Agent's last confirmed route.
    pub(crate) latest_segment: Option<u64>,
    pub(crate) checkpoint: Option<u64>,
    pub(crate) configurations: HashMap<RouteSelectors, u64>,
    pub(crate) hidden: Vec<ContextCut>,
    pub(crate) hidden_corrections: Vec<u64>,
}

pub(crate) struct ContextCut {
    pub(crate) range: Range<u64>,
    /// An admission after a message can still describe an earlier source.
    pub(crate) message_rewind: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(crate) struct RouteSelectors {
    pub(crate) connection: Option<String>,
    pub(crate) model: Option<String>,
}

impl RouteSelectors {
    pub(crate) fn from_agent_config(config: &serde_json::Value) -> Self {
        Self {
            connection: config["connection"].as_str().map(str::to_owned),
            model: config["model"].as_str().map(str::to_owned),
        }
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) struct FileFact {
    pub(super) location: EventOffset,
    pub(super) bytes: usize,
}

#[derive(Default)]
pub(crate) struct HistoryMarks {
    pub(crate) cursor: u64,
    pub(crate) controls: Vec<StoredEvent>,
    pub(crate) turn_owners: TurnOwnerIndex,
    pub(crate) message_rewinds: Vec<MessageRewind>,
    pub(crate) editable: HashMap<String, super::MessagePreviews>,
}

#[derive(Clone, Debug)]
pub struct MessageRewind {
    pub event_id: u64,
    pub target_event_id: u64,
    pub agent: String,
}

pub(crate) type TurnOwnerIndex = HashTrieMapSync<u64, String>;

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct JournalSummary {
    pub(crate) title: Option<String>,
    pub(crate) created_at: String,
    pub(crate) turns: u64,
    pub(crate) main_completed: bool,
}

impl JournalSummary {
    pub(super) fn observe(&mut self, event: &StoredEvent) {
        match &event.payload {
            EventPayload::TurnStarted { conversation, .. } => {
                self.turns += 1;
                if conversation == "main" {
                    self.main_completed = false;
                }
            }
            EventPayload::TurnCancelled { conversation, .. }
            | EventPayload::TurnInterrupted { conversation, .. }
                if conversation == "main" =>
            {
                self.main_completed = false;
            }
            payload if matches!(payload.completed_turn(), Some(("main", _))) => {
                self.main_completed = true;
            }
            EventPayload::MessageUser {
                text,
                source: crate::InputSource::User,
                ..
            } if self.title.is_none() => {
                self.title = Some(text.clone());
            }
            EventPayload::SessionCreated { created_at, .. } => {
                self.created_at.clone_from(created_at)
            }
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.operation"
                    && value["record"]["operation"] == "session_claimed"
                    && self.created_at.is_empty() =>
            {
                if let Some(created_at) = value["record"]["claim"]["created_at"].as_str() {
                    self.created_at = created_at.into();
                }
            }
            _ => {}
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct JournalIndex {
    pub(super) summary: JournalSummary,
    // Only committed replacements, removals and undo can supersede frozen notes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    memory_corrections: Vec<u64>,
    agents: HashMap<String, AgentFacts>,
    rewinds: Vec<StoredEvent>,
    turn_owners: TurnOwnerIndex,
    pub(super) files: Vec<FileFact>,
    pub(super) skill_catalogs: HashMap<String, Range<u64>>,
    #[serde(skip)]
    pending_catalog: Option<(EventOffset, Sha256)>,
    #[serde(skip)]
    pub(super) recent_ends: VecDeque<EventOffset>,
}

#[derive(Default, Serialize, Deserialize)]
struct AgentFacts {
    turns: HashMap<u64, (bool, Option<u64>)>,
    messages: MessageIndex,
    input_batch: u64,
    turn: Option<u64>,
    #[serde(with = "crate::event::checkpoint_map")]
    configurations: HashMap<RouteSelectors, u64>,
    candidate: Option<SegmentMark>,
    confirmed_segments: Vec<SegmentMark>,
    compaction_reverts: Vec<(u64, u64)>,
    invalid_rewind: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pending_memory_rewind: bool,
}

impl JournalIndex {
    pub(super) fn observe_location(&mut self, record: &EventRecord) {
        let event = &record.event;
        let offset = record.offset;
        // Context and observer cursors usually point into the newest stride.
        // Keep the end of each record so a refresh skips the entire last batch.
        if self.recent_ends.len() == INDEX_STRIDE {
            self.recent_ends.pop_front();
        }
        self.recent_ends.push_back(EventOffset {
            id: event.id,
            offset: offset + record.bytes as u64,
        });
        if let Some(chunk) = &record.skill_chunk
            && let EventPayload::Unknown(value) = &event.payload
        {
            let part = value["part"].as_u64();
            if part == Some(0) {
                self.pending_catalog = Some((
                    EventOffset {
                        id: event.id,
                        offset,
                    },
                    Sha256::new(),
                ));
            }
            if let Some((first, digest)) = &mut self.pending_catalog
                && part == event.id.checked_sub(first.id)
            {
                digest.update(chunk);
            } else {
                self.pending_catalog = None;
            }
            return;
        }
        // Only the immediately following reference can commit a contiguous
        // sequence. A partial batch is harmless, including across a reopen.
        if let Some((first, digest)) = self.pending_catalog.take()
            && let EventPayload::ContextSkills { catalog_id, .. } = &event.payload
            && format!("{:x}", digest.finalize()) == *catalog_id
        {
            self.skill_catalogs
                .insert(catalog_id.clone(), first.offset..offset);
        }
        self.observe(event);
        if let EventPayload::ToolResult {
            structured: Some(value),
            ..
        } = &event.payload
        {
            if matches!(
                value["kind"].as_str(),
                Some("file_content" | "file_edit" | "file_write")
            ) {
                self.files.push(FileFact {
                    location: EventOffset {
                        id: event.id,
                        offset,
                    },
                    bytes: record.bytes,
                });
            }
        }
    }

    pub(super) fn observe(&mut self, event: &StoredEvent) {
        self.summary.observe(event);
        if let Some((agent, turn)) = event.payload.terminal_turn() {
            self.agent(agent).turns.entry(turn).or_default().0 = true;
        }
        match &event.payload {
            EventPayload::TurnStarted {
                conversation, turn, ..
            } => {
                self.agent(conversation).turn = Some(*turn);
            }
            EventPayload::MessageUser {
                conversation,
                turn,
                text,
                source,
                ..
            } => {
                let preview = source.is_user().then(|| text.chars().take(160).collect());
                let agent = self.agent(conversation);
                agent
                    .messages
                    .push(event.id, *turn, agent.input_batch, preview);
            }
            EventPayload::Unknown(value) => self.observe_runtime(event.id, value),
            _ => {}
        }
    }

    pub(super) fn history_marks(
        &self,
        include_owners: bool,
        include_previews: bool,
        cursor: u64,
    ) -> HistoryMarks {
        HistoryMarks {
            cursor,
            controls: self.rewind_controls(),
            turn_owners: if include_owners || !self.rewinds.is_empty() {
                self.turn_owners.clone()
            } else {
                TurnOwnerIndex::default()
            },
            message_rewinds: self
                .rewinds
                .iter()
                .filter_map(|event| {
                    let EventPayload::Unknown(value) = &event.payload else {
                        return None;
                    };
                    let record = &value["record"];
                    if record["operation"] != "message_rewind" {
                        return None;
                    }
                    let agent = record["address"].as_str()?;
                    let target_event_id = record["target_event_id"].as_u64()?;
                    (target_event_id < event.id
                        && self.agents.get(agent)?.messages.contains(target_event_id))
                    .then(|| MessageRewind {
                        event_id: event.id,
                        target_event_id,
                        agent: agent.into(),
                    })
                })
                .collect(),
            editable: if include_previews {
                self.agents
                    .iter()
                    .map(|(address, facts)| (address.clone(), facts.messages.previews.clone()))
                    .collect()
            } else {
                HashMap::new()
            },
        }
    }

    pub(super) fn rewind_controls(&self) -> Vec<StoredEvent> {
        self.rewinds.clone()
    }

    pub(super) fn agent_rewind_ranges(&self, address: &str, through: u64) -> Vec<Range<u64>> {
        let end = self.rewinds.partition_point(|event| event.id <= through);
        hidden_history(self.rewinds[..end].iter(), address)
    }

    pub(super) fn latest_agent_turn(&self, address: &str) -> Option<u64> {
        self.agents.get(address)?.turn
    }

    pub(super) fn latest_visible_batch(&self, address: &str) -> Option<Vec<u64>> {
        let messages = &self.agents.get(address)?.messages;
        messages.latest_visible_batch(&hidden_history(self.rewinds.iter(), address))
    }

    pub(super) fn turn_terminal(&self, address: &str, turn: u64) -> (bool, Option<u64>) {
        self.agents
            .get(address)
            .and_then(|agent| agent.turns.get(&turn))
            .copied()
            .unwrap_or_default()
    }

    pub(super) fn context_marks(&self, address: &str) -> Result<ContextMarks> {
        let Some(agent) = self.agents.get(address) else {
            return Ok(ContextMarks::default());
        };
        if let Some(error) = &agent.invalid_rewind {
            return Err(Error::InvalidEventStream(error.clone()));
        }
        let hidden = hidden_history(self.rewinds.iter(), address);
        let mut segments = agent.confirmed_segments.iter().rev().filter(|segment| {
            hidden_range(&hidden, segment.id).is_none()
                && hidden_range(&hidden, segment.confirmed).is_none()
                && !agent.compaction_reverts.iter().any(|&(at, first)| {
                    first <= segment.id
                        && segment.confirmed < at
                        && hidden_range(&hidden, at).is_none()
                })
        });
        let segment = segments.next().copied();
        // The first request after a history cut must recover durable changes
        // even when the message or tool result that carried them disappeared.
        let mut hidden_corrections = Vec::new();
        if agent.pending_memory_rewind
            && let Some(segment) = segment
        {
            for range in &hidden {
                if range.end <= segment.id {
                    continue;
                }
                let first = self
                    .memory_corrections
                    .partition_point(|id| *id < range.start);
                let end = self
                    .memory_corrections
                    .partition_point(|id| *id < range.end);
                hidden_corrections.extend_from_slice(&self.memory_corrections[first..end]);
            }
        }
        let checkpoint = segment
            .filter(|mark| mark.checkpoint)
            .or_else(|| segments.find(|mark| mark.checkpoint).copied())
            .map(|mark| mark.id);
        let hidden = hidden.into_iter().map(|range| {
            let index = self.rewinds.partition_point(|event| event.id < range.end);
            let message_rewind = matches!(&self.rewinds[index].payload, EventPayload::Unknown(value)
                if value["record"]["operation"] == "message_rewind");
            ContextCut { range, message_rewind }
        }).collect();
        Ok(ContextMarks {
            segment,
            latest_segment: agent.confirmed_segments.last().map(|mark| mark.id),
            checkpoint,
            hidden,
            hidden_corrections,
            configurations: agent.configurations.clone(),
        })
    }

    fn agent(&mut self, address: &str) -> &mut AgentFacts {
        if !self.agents.contains_key(address) {
            self.agents.insert(address.into(), AgentFacts::default());
        }
        self.agents.get_mut(address).unwrap()
    }

    fn observe_runtime(&mut self, id: u64, value: &serde_json::Value) {
        match value["kind"].as_str() {
            Some("runtime.model_dispatched") => {
                if let Some(address) = value["agent"].as_str() {
                    self.agent(address).input_batch = id;
                }
            }
            Some("runtime.operation") => self.observe_operation(id, &value["record"]),
            Some("runtime.context_segment") => {
                if let Some(address) = value["agent"].as_str() {
                    let agent = self.agent(address);
                    let memory_origin = if value["memory_reused"] == true
                        && let Some(previous) = value["predecessor"].as_u64()
                        && let Ok(index) = agent
                            .confirmed_segments
                            .binary_search_by_key(&previous, |mark| mark.id)
                    {
                        agent.confirmed_segments[index].memory_origin
                    } else {
                        id
                    };
                    agent.candidate = Some(SegmentMark {
                        id,
                        memory_origin,
                        turn: agent.turn,
                        memory_updates_after: None,
                        confirmed: 0,
                        checkpoint: false,
                    });
                }
            }
            Some("runtime.step_prepared" | "runtime.compaction_finished") => {
                let checkpoint = value["kind"] == "runtime.compaction_finished";
                if checkpoint && value["status"] != "completed" {
                    return;
                }
                if let Some(agent) = value["agent"]
                    .as_str()
                    .and_then(|address| self.agents.get_mut(address))
                {
                    agent.pending_memory_rewind = false;
                    if let Some(mut candidate) = agent
                        .candidate
                        .filter(|segment| value["segment"] == segment.id)
                    {
                        // A checkpoint normally has usage events between its input and
                        // the successor. Seek back only if that gap can contain an edit.
                        candidate.memory_updates_after =
                            value["source_head"].as_u64().filter(|head| {
                                *head < candidate.id - 1
                                    && self.memory_corrections.last().is_some_and(|id| id > head)
                            });
                        candidate.checkpoint = checkpoint;
                        candidate.confirmed = id;
                        agent.confirmed_segments.push(candidate);
                        agent.candidate = None;
                    }
                }
            }
            _ => {}
        }
    }

    fn observe_operation(&mut self, id: u64, record: &serde_json::Value) {
        let Some(operation) = record["operation"].as_str() else {
            return;
        };
        if operation == "input_delivered" && record["config"].is_object() {
            if let Some(address) = record["input"]["target"].as_str() {
                self.agent(address)
                    .remember_configuration(id, &record["config"]);
            }
            return;
        }
        let Some(address) = record["address"].as_str() else {
            return;
        };
        match operation {
            "memory_updated" => {
                if record["updates"].as_array().is_some_and(|updates| {
                    updates.iter().any(|update| {
                        update["status"] == "undone"
                            || (update["status"] == "saved"
                                && update["change"]["edit"]["before"].is_string())
                    })
                }) {
                    self.memory_corrections.push(id);
                }
            }
            "agent_created" | "agent_configured" => {
                self.agent(address)
                    .remember_configuration(id, &record["config"]);
            }
            "agent_stopped" => {
                if let Some(turn) = record["interruption"]["turn"].as_u64() {
                    let facts = self.agent(address).turns.entry(turn).or_default();
                    if !facts.0 {
                        facts.1 = Some(id);
                    }
                }
            }
            // A new Turn takes the admission event ID. Steering reuses that Turn.
            "inputs_accepted" if record["turn"].is_null() => {
                self.turn_owners.insert_mut(id, address.into());
                // A retry inherits messages written by the previous Turn. Keep
                // their batch open until dispatch. A wholly fresh Turn starts
                // a new batch even when a Harness never contacted a model.
                if let Some(ids) = record["receipt_ids"].as_array()
                    && record["message_indices"]
                        .as_array()
                        .is_some_and(|indices| indices.len() == ids.len())
                {
                    self.agent(address).input_batch = id;
                }
            }
            "message_rewind" | "history_jump" => {
                let target = record["target_event_id"].as_u64();
                let has_corrections = !self.memory_corrections.is_empty();
                let agent = self.agent(address);
                agent.pending_memory_rewind = has_corrections;
                agent.discard_candidate(target, "history change has no target event");
                if let Some(target_event_id) = target {
                    self.rewinds.push(StoredEvent {
                        id,
                        payload: EventPayload::Unknown(serde_json::json!({
                            "id":id,"kind":"runtime.operation","record":{
                                "operation":operation,"address":address,"target_event_id":target_event_id
                            }
                        })),
                    });
                }
            }
            "compaction_reverted" => {
                // The checkpoint may have been the first admission of an
                // earlier history cut's corrections.
                let has_corrections = !self.memory_corrections.is_empty();
                let agent = self.agent(address);
                agent.pending_memory_rewind = has_corrections;
                let target = record["segment"].as_u64();
                agent.discard_candidate(target, "compaction rewind has no segment");
                if let Some(target) = target {
                    agent.compaction_reverts.push((id, target));
                }
            }
            _ => {}
        }
    }
}

impl AgentFacts {
    fn remember_configuration(&mut self, id: u64, config: &serde_json::Value) {
        self.configurations
            .insert(RouteSelectors::from_agent_config(config), id);
    }

    fn discard_candidate(&mut self, target: Option<u64>, error: &'static str) {
        let Some(target) = target else {
            self.invalid_rewind.get_or_insert_with(|| error.into());
            return;
        };
        if self.candidate.is_some_and(|segment| segment.id >= target) {
            self.candidate = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{JournalIndex, StoredEvent};

    fn admit_message(
        index: &mut JournalIndex,
        id: u64,
        turn: Option<u64>,
        text: &str,
        source: crate::InputSource,
    ) {
        let command_id = format!("input-{id}");
        index.observe_operation(
            id,
            &json!({
                "operation":"inputs_accepted", "address":"main", "turn":turn,
                "receipt_ids":[id], "message_indices":[0]
            }),
        );
        let message_id = if turn.is_some() { id + 1 } else { id + 2 };
        let event: StoredEvent = serde_json::from_value(json!({
            "id":message_id, "kind":"message.user", "ts":"", "conversation":"main",
            "turn":turn.unwrap_or(id), "text":text, "source":source,
            "delivery":{"command_id":command_id, "steering":turn.is_some()}
        }))
        .unwrap();
        index.observe(&event);
    }

    #[test]
    fn only_corrections_and_undo_grow_the_rewind_index() {
        let mut index = JournalIndex::default();
        let initial = serde_json::to_vec(&index).unwrap().len();
        let observe = |index: &mut JournalIndex, id: u64, status: &str, before: Option<&str>| {
            index.observe_operation(
                id,
                &json!({
                    "operation":"memory_updated","address":"main","updates":[{
                        "status":status, "change":{"edit":{"before":before, "after":"entry"}}
                    }]
                }),
            );
        };
        for id in 1..=512 {
            observe(&mut index, id, "saved", None);
        }
        observe(&mut index, 513, "suggested", Some("old"));
        observe(&mut index, 514, "rejected", Some("old"));
        assert_eq!(initial, serde_json::to_vec(&index).unwrap().len());
        observe(&mut index, 515, "saved", Some("old"));
        observe(&mut index, 516, "undone", None);
        let encoded = serde_json::to_vec(&index).unwrap();
        assert_eq!(
            encoded.len() - initial,
            br#","memory_corrections":[515,516]"#.len()
        );
        let recovered: JournalIndex = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(recovered.memory_corrections, [515, 516]);
    }

    #[test]
    fn history_views_share_index_entries_across_reads_and_committed_updates() {
        let mut index = JournalIndex::default();
        admit_message(
            &mut index,
            1,
            None,
            "First message",
            crate::InputSource::User,
        );
        admit_message(
            &mut index,
            4,
            None,
            "Second message",
            crate::InputSource::User,
        );
        admit_message(
            &mut index,
            7,
            Some(4),
            "Job output",
            crate::InputSource::Job("job-1".into()),
        );
        let old = index.history_marks(true, true, 8);
        let same = index.history_marks(true, true, 8);
        assert!(old.turn_owners.ptr_eq(&same.turn_owners));
        assert!(old.editable["main"].ptr_eq(&same.editable["main"]));

        admit_message(
            &mut index,
            9,
            Some(4),
            "Follow-up",
            crate::InputSource::User,
        );
        // A crash can leave only the first event of the peer's admission batch.
        index.observe_operation(
            11,
            &json!({
                "operation":"inputs_accepted", "address":"peer",
                "receipt_ids":[10], "message_indices":[0]
            }),
        );
        let current = index.history_marks(true, true, 11);
        assert!(old.turn_owners.get(&11).is_none());
        assert!(current.turn_owners.get(&7).is_none());
        assert!(current.turn_owners.get(&9).is_none());
        assert_eq!("main", current.turn_owners[&4]);
        assert_eq!("peer", current.turn_owners[&11]);
        assert_eq!(1, old.editable["main"][&4].len());
        assert_eq!(2, current.editable["main"][&4].len());
        assert!(std::ptr::eq(
            &old.editable["main"][&1][0],
            &current.editable["main"][&1][0]
        ));

        let saved = serde_json::to_value(&index).unwrap();
        assert_eq!(
            json!([
                {"id":3,"turn":1,"batch":1,"preview":"First message"},
                {"id":6,"turn":4,"batch":4,"preview":"Second message"},
                {"id":8,"turn":4,"batch":4,"preview":null},
                {"id":10,"turn":4,"batch":4,"preview":"Follow-up"}
            ]),
            saved["agents"]["main"]["messages"]
        );
        let restored: JournalIndex = serde_json::from_value(saved).unwrap();
        let history = restored.history_marks(true, true, 11);
        assert_eq!("peer", history.turn_owners[&11]);
        assert_eq!("Follow-up", history.editable["main"][&4][1].text);
        assert!(restored.agents["main"].messages.contains(8));
        assert_eq!(Some(vec![6, 8, 10]), restored.latest_visible_batch("main"));
        index.observe_runtime(
            12,
            &json!({"kind":"runtime.model_dispatched", "agent":"main", "turn":4}),
        );
        admit_message(
            &mut index,
            13,
            Some(4),
            "Next step",
            crate::InputSource::User,
        );
        let saved = serde_json::to_value(&index).unwrap();
        let restored: JournalIndex = serde_json::from_value(saved).unwrap();
        assert_eq!(Some(vec![14]), restored.latest_visible_batch("main"));
    }
}
