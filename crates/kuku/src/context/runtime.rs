use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::context::{CanonicalMessage, MessageBlock, Role, ToolSchema};
use crate::conversation::address::ConversationAddress;
pub(crate) use crate::event::store::RouteSelectors;
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::prompt::PromptCatalog;
use crate::provider::types::ProviderCapabilities;
use crate::{Error, Result};

mod file_changes;
mod startup;
pub(crate) use file_changes::CheckpointFileChanges;
pub(crate) use startup::StartupCache;
#[cfg(test)]
use startup::read_agent_events;

const MAX_SELECTION_BYTES_FACTOR: usize = 4;
const MAX_CACHED_FILE_SNAPSHOTS: usize = 128;

#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct FrozenSegment {
    #[serde(skip)]
    pub(crate) id: u64,
    pub(crate) signature: String,
    pub(crate) configuration: u64,
    pub(crate) handoff: u64,
    pub(crate) system_prompt: String,
    pub(crate) prelude: Vec<CanonicalMessage>,
    pub(crate) tools: Vec<ToolSchema>,
    pub(crate) catalog: PromptCatalog,
    pub(crate) connection: String,
    pub(crate) protocol: String,
    pub(crate) model: String,
    pub(crate) endpoint: String,
    /// Exact URL from the latest confirmed request in this segment, when recorded.
    #[serde(skip)]
    pub(crate) last_request_url: Option<String>,
    pub(crate) capabilities: ProviderCapabilities,
    pub(crate) route_selectors: RouteSelectors,
    pub(crate) behavior: String,
    pub(crate) identity_slot: usize,
    pub(crate) handoff_prelude: Option<usize>,
    pub(crate) workspace: String,
    pub(crate) project_instruction_sources: Vec<crate::context::FileSource>,
    pub(crate) memory: Arc<Vec<crate::memory::MemoryDocument>>,
    pub(crate) memory_unavailable: Vec<crate::memory::MemoryScope>,
    pub(crate) checkpoint_files: CheckpointFileChanges,
    pub(crate) checkpoint_files_omitted: bool,
}

fn route_selectors_changed(segment: Option<&FrozenSegment>, config: &serde_json::Value) -> bool {
    segment
        .is_some_and(|segment| segment.route_selectors != RouteSelectors::from_agent_config(config))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageOrigin {
    Input,
    Response,
    ToolResults,
    Memory,
    Runtime,
    Checkpoint,
}

impl MessageOrigin {
    fn of(message: &CanonicalMessage) -> Self {
        if message.role == Role::Assistant {
            Self::Response
        } else if message
            .blocks
            .iter()
            .any(|block| matches!(block, MessageBlock::ToolResult(_)))
        {
            Self::ToolResults
        } else {
            Self::Input
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct AdmittedMessage {
    pub(crate) turn: u64,
    pub(crate) origin: MessageOrigin,
    pub(crate) message: CanonicalMessage,
    pub(crate) admitted_at: u64,
}

#[derive(Debug, Clone)]
struct PrefixEncoding {
    hasher: Sha256,
    bytes: usize,
}

impl Default for PrefixEncoding {
    fn default() -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"[");
        Self { hasher, bytes: 0 }
    }
}

impl PrefixEncoding {
    fn append(&mut self, message: &CanonicalMessage) -> Result<()> {
        let encoded = serde_json::to_vec(message)?;
        if self.bytes != 0 {
            self.hasher.update(b",");
        }
        self.hasher.update(&encoded);
        self.bytes = self.bytes.saturating_add(encoded.len());
        Ok(())
    }

    fn fingerprint(&self) -> String {
        let mut hasher = self.hasher.clone();
        hasher.update(b"]");
        format!("{:x}", hasher.finalize())
    }
}

#[derive(Debug, Default)]
pub(crate) struct ContextCursor {
    pub(crate) after: u64,
    pub(crate) segment: Option<Arc<FrozenSegment>>,
    pub(crate) admitted: Vec<AdmittedMessage>,
    pub(crate) configuration: u64,
    pub(crate) configured: u64,
    configurations: BTreeMap<u64, RouteSelectors>,
    pub(crate) handoff: Option<StoredEvent>,
    pub(crate) measured_input: Option<(usize, u32)>,
    pub(crate) events_read: u64,
    latest_turn: Option<u64>,
    tail: Vec<StoredEvent>,
    pending_admissions: Vec<StoredEvent>,
    pending_source_head: Option<u64>,
    admitted_encoding: PrefixEncoding,
    tail_bytes: usize,
    pending_bytes: usize,
    approved_segment: u64,
}

impl ContextCursor {
    fn observe_configuration(&mut self, event_id: u64, config: &serde_json::Value) {
        self.configuration = event_id;
        self.configurations
            .insert(event_id, RouteSelectors::from_agent_config(config));
    }

    pub(crate) fn select_configuration(&mut self, selectors: &RouteSelectors) {
        let matching = self
            .configurations
            .iter()
            .rev()
            .find(|(_, recorded)| *recorded == selectors)
            .map(|(event_id, _)| *event_id);
        if let Some(event_id) = matching {
            self.configuration = event_id;
            if self
                .segment
                .as_ref()
                .is_some_and(|segment| &segment.route_selectors != selectors)
            {
                self.configured = self.configured.max(event_id);
            }
        }
    }

    pub(crate) fn refresh(&mut self, path: &Path, agent: &str, max_bytes: usize) -> Result<()> {
        let mut hidden = Vec::new();
        let mut hidden_corrections = Vec::new();
        if self.after == 0 {
            let marks = EventStore::context_marks(path, agent)?;
            self.configuration = marks
                .configurations
                .last_key_value()
                .map_or(0, |(id, _)| *id);
            self.configurations = marks.configurations;
            hidden = marks.hidden;
            hidden_corrections = marks.hidden_corrections;
            if let Some(segment) = marks.segment {
                self.after = segment.id;
                self.approved_segment = segment.id;
                self.latest_turn = segment.turn;
                self.observe(read_indexed_event(path, segment.id)?, agent, max_bytes)?;
                self.events_read += 1;
                // Human edits may commit while a checkpoint request is in
                // flight. Its successor only admitted facts through source_head.
                if let Some(head) = segment.memory_updates_after {
                    EventStore::visit_committed(path, head, |event| {
                        let id = event.id;
                        if matches!(&event.payload, EventPayload::Unknown(value)
                            if value["kind"] == "runtime.operation"
                                && value["record"]["operation"] == "memory_updated")
                        {
                            self.observe(event, agent, max_bytes)?;
                        }
                        self.events_read += 1;
                        Ok(id < segment.id - 1)
                    })?;
                }
            }
        }
        let mut after = self.after;
        let mut seen = 0;
        let mut observe = |event| {
            seen += 1;
            self.observe(event, agent, max_bytes)
        };
        for range in hidden {
            if after >= range.end.saturating_sub(1) {
                continue;
            }
            if after < range.start.saturating_sub(1) {
                EventStore::visit_committed(path, after, |event| {
                    if event.id >= range.start {
                        return Ok(false);
                    }
                    observe(event).map(|()| true)
                })?;
            }
            after = range.end - 1;
        }
        self.after = EventStore::visit_after_path(path, after, observe)?;
        self.events_read += seen;
        if !hidden_corrections.is_empty() {
            let retained: BTreeSet<_> = self
                .admitted
                .iter()
                .filter(|entry| entry.origin == MessageOrigin::Memory)
                .map(|entry| entry.admitted_at)
                .collect();
            for id in hidden_corrections {
                if retained.contains(&id) {
                    continue;
                }
                // A hidden tool result no longer informs its own Agent, so
                // recover the committed change for that Agent as well.
                let event = read_indexed_event(path, id)?;
                self.tail_bytes += self.charge_event(&event, max_bytes)?;
                self.tail.push(event);
                self.events_read += 1;
            }
            self.tail.sort_unstable_by_key(|event| event.id);
        }
        Ok(())
    }

    pub(crate) fn observe(
        &mut self,
        event: StoredEvent,
        agent: &str,
        max_bytes: usize,
    ) -> Result<()> {
        if let EventPayload::Unknown(value) = &event.payload {
            let record = &value["record"];
            if value["kind"] == "runtime.operation"
                && record["operation"] == "message_rewind"
                && record["address"] == agent
            {
                let target_event_id = rewind_target(record)?;
                self.admitted.retain(|message| {
                    message.admitted_at < target_event_id || message.admitted_at >= event.id
                });
                self.pending_admissions
                    .retain(|admission| admission.id < target_event_id || admission.id >= event.id);
                self.tail
                    .retain(|source| source.id < target_event_id || source.id >= event.id);
                if self
                    .handoff
                    .as_ref()
                    .is_some_and(|handoff| handoff.id >= target_event_id)
                {
                    self.handoff = None;
                }
                if self
                    .segment
                    .as_ref()
                    .is_some_and(|segment| segment.id >= target_event_id)
                {
                    self.segment = None;
                }
                if self.pending_admissions.is_empty() {
                    self.pending_source_head = None;
                }
                self.measured_input = None;
                self.recount_after_rewind()?;
                return Ok(());
            }
        }
        if let EventPayload::TurnStarted {
            turn, conversation, ..
        } = &event.payload
        {
            if conversation == agent {
                self.latest_turn = Some(*turn);
            }
        }
        if let EventPayload::Unknown(value) = &event.payload {
            if value["kind"] == "runtime.operation" {
                let record = &value["record"];
                match record["operation"].as_str() {
                    Some("agent_created") if record["address"] == agent => {
                        self.observe_configuration(event.id, &record["config"]);
                    }
                    Some("agent_configured") if record["address"] == agent => {
                        self.observe_configuration(event.id, &record["config"]);
                        if route_selectors_changed(self.segment.as_deref(), &record["config"]) {
                            self.configured = event.id;
                        }
                    }
                    Some("input_delivered")
                        if record["input"]["target"] == agent && record["config"].is_object() =>
                    {
                        self.observe_configuration(event.id, &record["config"]);
                        if route_selectors_changed(self.segment.as_deref(), &record["config"]) {
                            self.configured = event.id;
                        }
                    }
                    _ => {}
                }
            }
            if value["agent"] == agent {
                match value["kind"].as_str() {
                    Some("runtime.context_segment") => {
                        if event.id != self.approved_segment {
                            return Ok(());
                        }
                        if self
                            .segment
                            .as_ref()
                            .is_none_or(|segment| segment.id != event.id)
                        {
                            let mut segment = FrozenSegment::deserialize(value)?;
                            segment.id = event.id;
                            self.segment = Some(Arc::new(segment));
                            self.admitted.clear();
                            self.measured_input = None;
                            self.tail.clear();
                            self.pending_admissions.clear();
                            self.pending_source_head = None;
                            self.admitted_encoding = PrefixEncoding::default();
                            self.tail_bytes = 0;
                            self.pending_bytes = 0;
                        }
                        return Ok(());
                    }
                    Some("runtime.context_admitted")
                        if self
                            .segment
                            .as_ref()
                            .is_some_and(|segment| value["segment"] == segment.id) =>
                    {
                        let ordinal = value["ordinal"].as_u64().ok_or_else(|| {
                            Error::InvalidEventStream("context admission has no ordinal".into())
                        })? as usize;
                        if ordinal < self.admitted.len() {
                            let message: CanonicalMessage =
                                serde_json::from_value(value["message"].clone())?;
                            if self.admitted[ordinal].message != message {
                                return Err(Error::InvalidEventStream(
                                    "committed context admission changed".into(),
                                ));
                            }
                            return Ok(());
                        }
                        let source_head = value["source_head"].as_u64().ok_or_else(|| {
                            Error::InvalidEventStream(
                                "context admission has no source boundary".into(),
                            )
                        })?;
                        if Some(source_head) != self.pending_source_head
                            || self.pending_admissions.first().is_some_and(|event| {
                                matches!(&event.payload, EventPayload::Unknown(value)
                                    if value["ordinal"].as_u64().is_some_and(|first| ordinal as u64 <= first))
                            })
                        {
                            self.pending_admissions.clear();
                            self.pending_bytes = 0;
                            self.pending_source_head = Some(source_head);
                        }
                        self.pending_bytes += self.charge_event(&event, max_bytes)?;
                        self.pending_admissions.push(event);
                        return Ok(());
                    }
                    _ if context_confirmation(value)
                        && value["segment"] == self.approved_segment =>
                    {
                        let source_head = value["source_head"].as_u64().ok_or_else(|| {
                            Error::InvalidEventStream(
                                "prepared context has no source boundary".into(),
                            )
                        })?;
                        self.confirm_admissions(value, source_head)?;
                        if let (Some(segment), Some(url)) =
                            (&mut self.segment, value["url"].as_str())
                            && segment.last_request_url.as_deref() != Some(url)
                        {
                            Arc::make_mut(segment).last_request_url = Some(url.to_owned());
                        }
                        self.drop_consumed_tail(source_head)?;
                        return Ok(());
                    }
                    Some(_) | None => {}
                }
            }
        }
        if matches!(&event.payload, EventPayload::Handoff { turn, .. } if Some(*turn) == self.latest_turn)
        {
            self.handoff = Some(event);
            return Ok(());
        }
        if let EventPayload::ModelResponse {
            conversation,
            input_tokens_total,
            ..
        } = &event.payload
        {
            if conversation == agent {
                self.measured_input = input_tokens_total
                    .map(|tokens| (self.admitted.len(), tokens.min(u64::from(u32::MAX)) as u32));
            }
        }
        if let Some(event) = project_source(event, agent, self.latest_turn) {
            self.tail_bytes += self.charge_event(&event, max_bytes)?;
            self.tail.push(event);
        }
        Ok(())
    }

    /// A confirmed Step consumes these records with the same source watermark
    /// as messages and tool results, including when replaying after reopen.
    pub(crate) fn memory_updates(&self) -> impl Iterator<Item = (u64, &serde_json::Value)> {
        self.tail.iter().flat_map(|event| {
            let updates = match &event.payload {
                EventPayload::Unknown(value) if value["kind"] == "runtime.operation" => {
                    value["record"]["updates"].as_array()
                }
                _ => None,
            };
            updates
                .into_iter()
                .flatten()
                .map(move |update| (event.id, update))
        })
    }

    pub(crate) fn history(&self, conversation: &ConversationAddress) -> Vec<AdmittedMessage> {
        let mut result = self.admitted.clone();
        let mut turns = BTreeMap::<u64, Vec<StoredEvent>>::new();
        for event in &self.tail {
            if let Some(turn) = source_turn(&event.payload) {
                turns.entry(turn).or_default().push(event.clone());
            }
        }
        for (turn, mut events) in turns {
            events.insert(
                0,
                StoredEvent {
                    id: 0,
                    payload: EventPayload::TurnStarted {
                        turn,
                        ts: String::new(),
                        conversation: conversation.as_str().into(),
                    },
                },
            );
            // This is a Session tail. The agent creation marker can be far
            // behind the frozen prefix and is deliberately absent here.
            let (_, messages) =
                super::replay::rebuild_history_with_provenance(&events, conversation, true);
            let stop = events.iter().find_map(|event| {
                matches!(
                    event.payload,
                    EventPayload::TurnCancelled { .. } | EventPayload::TurnInterrupted { .. }
                )
                .then_some(event.id)
            });
            result.extend(
                messages
                    .into_iter()
                    .map(|(message, admitted_at)| AdmittedMessage {
                        turn,
                        origin: if stop == Some(admitted_at) {
                            MessageOrigin::Runtime
                        } else {
                            MessageOrigin::of(&message)
                        },
                        message,
                        admitted_at,
                    }),
            );
        }
        result
    }

    fn confirm_admissions(&mut self, prepared: &serde_json::Value, source_head: u64) -> Result<()> {
        let head = prepared["context_head"].as_u64().ok_or_else(|| {
            Error::InvalidEventStream("prepared context has no admission boundary".into())
        })? as usize;
        if head < self.admitted.len() {
            return Err(Error::InvalidEventStream(
                "prepared context removed its committed admission prefix".into(),
            ));
        }
        let count = head - self.admitted.len();
        if count > 0 {
            if self.pending_source_head != Some(source_head) {
                return Err(Error::InvalidEventStream(
                    "prepared context does not reference its pending admission batch".into(),
                ));
            }
            if self.pending_admissions.len() != count {
                return Err(Error::InvalidEventStream(
                    "prepared context does not match its admission batch length".into(),
                ));
            }
        }
        self.pending_bytes = 0;
        for event in std::mem::take(&mut self.pending_admissions)
            .into_iter()
            .take(count)
        {
            let EventPayload::Unknown(value) = event.payload else {
                unreachable!("pending context admissions are runtime facts")
            };
            if value["ordinal"].as_u64() != Some(self.admitted.len() as u64) {
                return Err(Error::InvalidEventStream(
                    "context admissions are not contiguous".into(),
                ));
            }
            let message: CanonicalMessage = serde_json::from_value(value["message"].clone())?;
            let origin = serde_json::from_value(value["origin"].clone())?;
            let turn = value["turn"]
                .as_u64()
                .ok_or_else(|| Error::InvalidEventStream("context admission has no Turn".into()))?;
            let admitted_at = value["admitted_at"].as_u64().ok_or_else(|| {
                Error::InvalidEventStream("context admission has no provenance boundary".into())
            })?;
            self.admitted_encoding.append(&message)?;
            self.admitted.push(AdmittedMessage {
                turn,
                origin,
                message,
                admitted_at,
            });
        }
        self.pending_source_head = None;
        if self.admitted.len() != head {
            return Err(Error::InvalidEventStream(
                "prepared context admission batch is incomplete".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn commit(
        &mut self,
        segment: Arc<FrozenSegment>,
        admitted: Vec<AdmittedMessage>,
        source_head: u64,
    ) -> Result<()> {
        let reused = self
            .segment
            .as_ref()
            .is_some_and(|active| active.id == segment.id);
        let prefix_len = if reused { self.admitted.len() } else { 0 };
        let suffix = admitted.get(prefix_len..).ok_or_else(|| {
            Error::InvalidEventStream("new context is shorter than the committed prefix".into())
        })?;
        if !reused {
            self.measured_input = None;
            self.admitted_encoding = PrefixEncoding::default();
        }
        for message in suffix {
            self.admitted_encoding.append(&message.message)?;
        }
        self.approved_segment = segment.id;
        self.segment = Some(segment);
        self.admitted = admitted;
        self.pending_admissions.clear();
        self.pending_bytes = 0;
        self.pending_source_head = None;
        self.drop_consumed_tail(source_head)
    }

    pub(crate) fn history_prefix_hash(&self, head: usize) -> String {
        if head == 0 {
            return PrefixEncoding::default().fingerprint();
        }
        debug_assert_eq!(self.admitted.len(), head);
        self.admitted_encoding.fingerprint()
    }

    fn retained_bytes(&self) -> usize {
        self.admitted_encoding
            .bytes
            .saturating_add(self.tail_bytes)
            .saturating_add(self.pending_bytes)
    }

    fn charge_event(&self, event: &StoredEvent, max_bytes: usize) -> Result<usize> {
        let bytes = serde_json::to_vec(event)?.len();
        if self.retained_bytes().saturating_add(bytes)
            > max_bytes.saturating_mul(MAX_SELECTION_BYTES_FACTOR)
        {
            return Err(Error::InvalidArgument(
                "active context selection exceeds its request-byte budget".into(),
            ));
        }
        Ok(bytes)
    }

    fn drop_consumed_tail(&mut self, source_head: u64) -> Result<()> {
        self.tail.retain(|event| event.id > source_head);
        self.tail_bytes = encoded_events_size(&self.tail)?;
        Ok(())
    }

    fn recount_after_rewind(&mut self) -> Result<()> {
        self.admitted_encoding = PrefixEncoding::default();
        for admitted in &self.admitted {
            self.admitted_encoding.append(&admitted.message)?;
        }
        self.tail_bytes = encoded_events_size(&self.tail)?;
        self.pending_bytes = encoded_events_size(&self.pending_admissions)?;
        Ok(())
    }
}

fn encoded_events_size(events: &[StoredEvent]) -> Result<usize> {
    events.iter().try_fold(0usize, |bytes, event| {
        Ok(bytes.saturating_add(serde_json::to_vec(event)?.len()))
    })
}

pub(crate) fn latest_checkpoint_segment(path: &Path, agent: &str) -> Result<Option<u64>> {
    Ok(EventStore::context_marks(path, agent)?.checkpoint)
}

pub(crate) fn read_indexed_event(path: &Path, id: u64) -> Result<StoredEvent> {
    EventStore::read_page(path, id - 1, 1)?
        .pop()
        .filter(|event| event.id == id)
        .ok_or_else(|| Error::InvalidEventStream(format!("indexed context event {id} is missing")))
}

pub(crate) fn context_confirmation(value: &serde_json::Value) -> bool {
    value["kind"] == "runtime.step_prepared"
        || (value["kind"] == "runtime.compaction_finished" && value["status"] == "completed")
}

fn rewind_target(record: &serde_json::Value) -> Result<u64> {
    record["target_event_id"]
        .as_u64()
        .ok_or_else(|| Error::InvalidEventStream("message rewind has no target event".into()))
}

fn belongs(conversation: Option<&str>, turn: u64, agent: &str, latest_turn: Option<u64>) -> bool {
    conversation.map_or(Some(turn) == latest_turn, |conversation| {
        conversation == agent
    })
}

fn source_turn(payload: &EventPayload) -> Option<u64> {
    match payload {
        EventPayload::MessageUser { turn, .. }
        | EventPayload::MessageAssistant { turn, .. }
        | EventPayload::ModelResponse { turn, .. }
        | EventPayload::ToolCall { turn, .. }
        | EventPayload::TurnCancelled { turn, .. }
        | EventPayload::TurnInterrupted { turn, .. }
        | EventPayload::ToolResult { turn, .. } => Some(*turn),
        EventPayload::Unknown(value) if value["kind"] == "runtime.provider_replay" => {
            value["turn"].as_u64()
        }
        _ => None,
    }
}

fn project_source(
    mut event: StoredEvent,
    agent: &str,
    latest_turn: Option<u64>,
) -> Option<StoredEvent> {
    let selected = match &event.payload {
        EventPayload::MessageUser { conversation, .. }
        | EventPayload::MessageAssistant { conversation, .. }
        | EventPayload::TurnCancelled { conversation, .. }
        | EventPayload::TurnInterrupted { conversation, .. }
        | EventPayload::ModelResponse { conversation, .. } => conversation == agent,
        EventPayload::ToolCall {
            conversation, turn, ..
        }
        | EventPayload::ToolResult {
            conversation, turn, ..
        } => belongs(conversation.as_deref(), *turn, agent, latest_turn),
        EventPayload::Unknown(value) => {
            let record = &value["record"];
            (value["kind"] == "runtime.provider_replay" && value["agent"] == agent)
                || (value["kind"] == "runtime.operation"
                    && record["operation"] == "memory_updated"
                    // The originating Agent already receives its own tool result.
                    && (!record["command"].is_null() || record["address"] != agent))
        }
        _ => false,
    };
    if !selected {
        return None;
    }
    match &mut event.payload {
        EventPayload::TurnInterrupted {
            reason,
            partial_reply,
            ..
        } => {
            *reason = String::new();
            *partial_reply = None;
        }
        EventPayload::ToolCall { conversation, .. }
        | EventPayload::ToolResult { conversation, .. }
            if conversation.is_none() =>
        {
            *conversation = Some(agent.into())
        }
        _ => {}
    }
    if let EventPayload::ToolResult {
        structured,
        files_read,
        files_changed,
        commands_run,
        ..
    } = &mut event.payload
    {
        *structured = structured
            .as_ref()
            .and_then(crate::execution::ModelImage::from_tool_result)
            .map(|image| image.model_facts());
        files_read.clear();
        files_changed.clear();
        commands_run.clear();
    }
    Some(event)
}

pub(crate) fn read_frozen_catalog(path: &Path, agent: &str) -> Result<Option<PromptCatalog>> {
    let Some(segment) = EventStore::context_marks(path, agent)?.segment else {
        return Ok(None);
    };
    let EventPayload::Unknown(value) = read_indexed_event(path, segment.id)?.payload else {
        return Ok(None);
    };
    value
        .get("catalog")
        .filter(|catalog| !catalog.is_null())
        .map(|catalog| serde_json::from_value(catalog.clone()).map_err(Error::from))
        .transpose()
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
enum SnapshotKey {
    Read(String, u64),
    Write(u64, String),
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct SnapshotCache {
    #[serde(with = "crate::event::checkpoint_map")]
    entries: BTreeMap<SnapshotKey, FileSnapshot>,
    visible_writes: BTreeSet<u64>,
    segment: Option<u64>,
    pending: Option<WriteAdmissions>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FileSnapshot {
    accessed: u64,
    event: StoredEvent,
    event_bytes: usize,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct WriteAdmissions {
    segment: u64,
    source_head: u64,
    next_ordinal: u64,
    receipts: BTreeSet<u64>,
}

impl SnapshotCache {
    fn observe_context(&mut self, value: &serde_json::Value) {
        let (Some(segment), Some(source_head)) =
            (value["segment"].as_u64(), value["source_head"].as_u64())
        else {
            return;
        };
        match value["kind"].as_str() {
            Some("runtime.context_admitted") => self.admit(value, segment, source_head),
            Some("runtime.step_prepared") => {
                if self.segment != Some(segment) {
                    self.visible_writes.clear();
                    self.segment = Some(segment);
                }
                if let Some(batch) = self.pending.take().filter(|batch| {
                    batch.segment == segment
                        && batch.source_head == source_head
                        && Some(batch.next_ordinal) == value["context_head"].as_u64()
                }) {
                    self.visible_writes.extend(batch.receipts);
                }
                self.entries.retain(|key, snapshot| {
                    matches!(key, SnapshotKey::Read(..))
                        || snapshot.event.id > source_head
                        || self.visible_writes.contains(&snapshot.event.id)
                });
            }
            _ => {}
        }
    }

    fn admit(&mut self, value: &serde_json::Value, segment: u64, source_head: u64) {
        let (Some(ordinal), Some(turn), Some(blocks)) = (
            value["ordinal"].as_u64(),
            value["turn"].as_u64(),
            value["message"]["blocks"].as_array(),
        ) else {
            return;
        };
        if self.pending.as_ref().is_none_or(|batch| {
            batch.segment != segment
                || batch.source_head != source_head
                || batch.next_ordinal != ordinal
        }) {
            self.pending = Some(WriteAdmissions {
                segment,
                source_head,
                next_ordinal: ordinal,
                receipts: BTreeSet::new(),
            });
        }
        let batch = self.pending.as_mut().expect("matching admission batch");
        batch.next_ordinal = ordinal.saturating_add(1);
        for block in blocks {
            let result = &block["ToolResult"];
            let Some(call) = result["tool_call_id"]
                .as_str()
                .filter(|_| result["status"] == "ok")
            else {
                continue;
            };
            if let Some(snapshot) = self
                .entries
                .get(&SnapshotKey::Write(turn, call.into()))
                .filter(|snapshot| snapshot.event.id <= source_head)
            {
                batch.receipts.insert(snapshot.event.id);
            }
        }
    }

    fn observe_result(
        &mut self,
        event: &mut StoredEvent,
        agent: &str,
        latest_turn: Option<u64>,
    ) -> Result<bool> {
        let EventPayload::ToolResult {
            conversation,
            turn,
            tool_call_id,
            status,
            summary,
            model_content,
            structured: Some(value),
            ..
        } = &mut event.payload
        else {
            return Ok(false);
        };
        if status != "ok" || !belongs(conversation.as_deref(), *turn, agent, latest_turn) {
            return Ok(false);
        }
        let key = if value["kind"] == "file_content" {
            let Some(path) = value["canonical_path"].as_str() else {
                return Ok(false);
            };
            let key = SnapshotKey::Read(path.into(), value["start_line"].as_u64().unwrap_or(1));
            if value["cached"] == true {
                if let Some(snapshot) = self.entries.get_mut(&key) {
                    snapshot.accessed = event.id;
                }
                return Ok(true);
            }
            key
        } else if let Some((path, hash)) = super::replay::supplied_file_version(value) {
            *value = serde_json::json!({
                "kind": "file_write", "canonical_path": path, "content_hash_after": hash,
                "commit_state": "committed", (super::replay::SUPPLIED_FULL_WRITE): true,
            });
            summary.clear();
            model_content.clear();
            SnapshotKey::Write(*turn, tool_call_id.clone())
        } else {
            return Ok(false);
        };
        *conversation = Some(agent.into());
        self.entries.insert(
            key,
            FileSnapshot {
                accessed: event.id,
                event_bytes: serde_json::to_vec(event)?.len(),
                event: event.clone(),
            },
        );
        if self.entries.len() > MAX_CACHED_FILE_SNAPSHOTS {
            self.remove_oldest();
        }
        Ok(true)
    }

    fn remove_oldest(&mut self) -> bool {
        let Some(key) = self
            .entries
            .iter()
            .min_by_key(|(_, snapshot)| snapshot.accessed)
            .map(|(key, _)| key.clone())
        else {
            return false;
        };
        let snapshot = self.entries.remove(&key).expect("oldest snapshot exists");
        self.visible_writes.remove(&snapshot.event.id);
        if let Some(batch) = self.pending.as_mut() {
            batch.receipts.remove(&snapshot.event.id);
        }
        true
    }
}

#[cfg(test)]
mod tests;
