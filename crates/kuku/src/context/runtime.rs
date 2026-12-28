use std::collections::{BTreeMap, BTreeSet, HashMap};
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

mod evidence;
mod file_changes;
mod startup;
pub(crate) use evidence::{ToolCalls, budget_new_evidence};
pub(crate) use file_changes::CheckpointFileChanges;
pub(crate) use startup::StartupCache;
#[cfg(test)]
use startup::read_agent_events;

const MAX_SELECTION_BYTES_FACTOR: usize = 4;
const MAX_CACHED_FILE_SNAPSHOTS: usize = 128;
// One frozen segment already fits in one journal record. Allow at most one
// more MiB of admitted messages and metadata to stay warm between Turns.
const MAX_RECENT_HISTORY_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, serde::Deserialize)]
pub(crate) struct FrozenSegment {
    #[serde(skip)]
    pub(crate) id: u64,
    pub(crate) signature: String,
    pub(crate) configuration: u64,
    pub(crate) system_prompt: String,
    pub(crate) prelude: Vec<CanonicalMessage>,
    pub(crate) tools: Vec<ToolSchema>,
    pub(crate) catalog: PromptCatalog,
    pub(crate) connection: String,
    pub(crate) protocol: String,
    pub(crate) model: String,
    pub(crate) endpoint: String,
    /// SHA-256 of the resolved request URL. The display endpoint is not a route identity.
    pub(crate) endpoint_hash: String,
    pub(crate) capabilities: ProviderCapabilities,
    pub(crate) route_selectors: RouteSelectors,
    pub(crate) behavior: String,
    pub(crate) identity_slot: usize,
    pub(crate) workspace: String,
    pub(crate) project_instruction_sources: Vec<crate::context::FileSource>,
    pub(crate) memory: Arc<Vec<crate::memory::MemoryDocument>>,
    pub(crate) memory_unavailable: Vec<crate::memory::MemoryScope>,
    pub(crate) checkpoint_files: CheckpointFileChanges,
    pub(crate) checkpoint_files_omitted: bool,
}

fn read_segment(path: &Path, id: u64) -> Result<FrozenSegment> {
    let EventPayload::Unknown(value) = read_indexed_event(path, id)?.payload else {
        return Err(Error::InvalidEventStream(format!(
            "missing context segment {id}"
        )));
    };
    let mut segment = FrozenSegment::deserialize(value)?;
    segment.id = id;
    Ok(segment)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageOrigin {
    Input,
    Response,
    ToolResults,
    Memory,
    Runtime,
    ToolDirectory,
    PermissionMode,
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
pub(crate) struct PrefixEncoding {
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
    pub(crate) fn append(&mut self, message: &CanonicalMessage) -> Result<usize> {
        let encoded = serde_json::to_vec(message)?;
        if self.bytes != 0 {
            self.hasher.update(b",");
        }
        self.hasher.update(&encoded);
        self.bytes = self.bytes.saturating_add(encoded.len());
        Ok(encoded.len())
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
    pub(crate) admitted: Arc<Vec<AdmittedMessage>>,
    agent: String,
    prepared_head: usize,
    // Ordinals of result batches in the current Step prefix, ordered by the
    // last result event of each batch. No duplicate bodies or call IDs.
    prepared_results: Vec<usize>,
    configurations: HashMap<RouteSelectors, u64>,
    pub(crate) measured_input: Option<(usize, u32)>,
    pub(crate) events_read: u64,
    latest_turn: Option<u64>,
    tail: Vec<StoredEvent>,
    selection_receipts: Option<Box<evidence::SelectionReceipts>>,
    pending_admissions: Vec<StoredEvent>,
    pending_source_head: Option<u64>,
    admitted_encoding: PrefixEncoding,
    tail_bytes: usize,
    pending_bytes: usize,
    latest_segment: Option<u64>,
}

impl ContextCursor {
    pub(crate) fn into_recent(mut self: Box<Self>, turn: u64) -> Option<Box<Self>> {
        let segment = self.segment.as_ref()?;
        let bytes = self
            .retained_bytes()
            .saturating_add(self.admitted.capacity() * size_of::<AdmittedMessage>())
            .saturating_add(self.prepared_results.capacity() * size_of::<usize>())
            .saturating_add(segment.endpoint_hash.len());
        if self.latest_turn != Some(turn)
            || self.latest_segment != Some(segment.id)
            || !self.tail.is_empty()
            || !self.pending_admissions.is_empty()
            || bytes > MAX_RECENT_HISTORY_BYTES
        {
            return None;
        }
        // Release scratch capacity and recover route selectors from the index.
        self.tail = Vec::new();
        self.pending_admissions = Vec::new();
        self.configurations.clear();
        Some(self)
    }

    /// A new Turn can reuse the previous prefix only if the index still
    /// selects it and no intervening cut or configuration requires replay.
    pub(crate) fn revalidate(
        mut self: Box<Self>,
        path: &Path,
        agent: &str,
    ) -> Result<Option<Box<Self>>> {
        let marks = EventStore::context_marks(path, agent)?;
        if let Some(segment) = self.segment.as_ref()
            && marks.segment.is_some_and(|active| active.id == segment.id)
            && marks.latest_segment == self.latest_segment
            && marks
                .hidden
                .last()
                .is_none_or(|cut| cut.range.end <= self.after)
            && marks.hidden_corrections.is_empty()
            && marks.configurations.values().all(|id| *id <= self.after)
        {
            self.configurations = marks.configurations;
            return Ok(Some(self));
        }
        Ok(None)
    }

    pub(crate) fn configuration_for(&self, selectors: &RouteSelectors) -> u64 {
        self.configurations
            .get(selectors)
            .copied()
            .unwrap_or_default()
    }

    /// A restored prefix can predate the route already used with this configuration.
    pub(crate) fn route_after_cut(&mut self, path: &Path) -> Result<Option<FrozenSegment>> {
        if let Some(id) = self.latest_segment
            && self.segment.as_ref().is_none_or(|segment| segment.id != id)
        {
            self.events_read += 1;
            return read_segment(path, id).map(Some);
        }
        Ok(None)
    }

    pub(crate) fn refresh(&mut self, path: &Path, agent: &str, max_bytes: usize) -> Result<()> {
        let mut hidden = Vec::new();
        let mut hidden_corrections = Vec::new();
        if self.after == 0 {
            agent.clone_into(&mut self.agent);
            let marks = EventStore::context_marks(path, agent)?;
            self.latest_segment = marks.latest_segment;
            self.configurations = marks.configurations;
            hidden = marks.hidden;
            hidden_corrections = marks.hidden_corrections;
            if let Some(segment) = marks.segment {
                self.after = segment.id;
                self.latest_turn = segment.turn;
                self.segment = Some(Arc::new(read_segment(path, segment.id)?));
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
        for cut in hidden {
            let range = cut.range;
            if after >= range.end.saturating_sub(1) {
                continue;
            }
            let mut skipped = BTreeSet::new();
            EventStore::visit_committed(path, after, |event| {
                self.events_read += 1;
                if event.id < range.start {
                    self.observe(event, agent, max_bytes)?;
                    return Ok(true);
                }
                // The first confirmed request across a message cut consumes
                // the preceding tail. Recover only its pre-cut admissions,
                // then seek over the rest of the hidden branch.
                if !cut.message_rewind || self.segment.is_none() || event.id >= range.end {
                    return Ok(false);
                }
                let EventPayload::Unknown(value) = &event.payload else {
                    return Ok(true);
                };
                if value["agent"] != agent {
                    return Ok(true);
                }
                let covers_cut = context_confirmation(value)
                    && value["source_head"]
                        .as_u64()
                        .is_some_and(|head| head >= range.start);
                if self
                    .segment
                    .as_ref()
                    .is_some_and(|segment| value["segment"] == segment.id)
                {
                    self.observe_batch(event, max_bytes, Some((range.start, &mut skipped)))?;
                }
                Ok(!covers_cut)
            })?;
            if cut.message_rewind {
                self.measured_input = None;
                self.pending_admissions.clear();
                self.pending_source_head = None;
                self.pending_bytes = 0;
            }
            after = range.end;
        }
        self.after = EventStore::visit_after_path(path, after, |event| {
            self.events_read += 1;
            self.observe(event, agent, max_bytes)
        })?;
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
                self.push_source(read_indexed_event(path, id)?, max_bytes)?;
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
                Arc::make_mut(&mut self.admitted).retain(|message| {
                    message.admitted_at < target_event_id || message.admitted_at >= event.id
                });
                self.pending_admissions
                    .retain(|admission| admission.id < target_event_id || admission.id >= event.id);
                self.tail
                    .retain(|source| source.id < target_event_id || source.id >= event.id);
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
                let configured = match record["operation"].as_str() {
                    Some("agent_created" | "agent_configured") => record["address"] == agent,
                    Some("input_delivered") => {
                        record["input"]["target"] == agent && record["config"].is_object()
                    }
                    _ => false,
                };
                if configured {
                    let selectors = RouteSelectors::from_agent_config(&record["config"]);
                    let latest = self.configurations.entry(selectors).or_default();
                    *latest = (*latest).max(event.id);
                }
            }
            if value["agent"] == agent
                && self
                    .segment
                    .as_ref()
                    .is_some_and(|segment| value["segment"] == segment.id)
                && (value["kind"] == "runtime.context_admitted" || context_confirmation(value))
            {
                return self.observe_batch(event, max_bytes, None);
            }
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
        let source =
            if let Some((turn, output)) = super::replay::delivered_answer(&event.payload, agent) {
                // The usual delivery already has its complete response in the
                // unadmitted tail. Avoid retaining and charging its text twice.
                if matches!(self.tail.last().map(|event| &event.payload),
                Some(EventPayload::ModelResponse {
                    turn: previous, text, stop_reason: crate::event::ModelStopReason::EndTurn, ..
                }) if *previous == turn && text == output)
                {
                    return Ok(());
                }
                Some(event)
            } else {
                project_source(event, agent)
            };
        if let Some(event) = source {
            self.push_source(event, max_bytes)?;
        }
        Ok(())
    }

    fn push_source(&mut self, mut event: StoredEvent, max_bytes: usize) -> Result<()> {
        let bytes = self.charge_event(&mut event, max_bytes)?;
        self.tail_bytes += bytes;
        self.tail.push(event);
        Ok(())
    }

    fn observe_batch(
        &mut self,
        mut event: StoredEvent,
        max_bytes: usize,
        mut rewind: Option<(u64, &mut BTreeSet<usize>)>,
    ) -> Result<()> {
        let EventPayload::Unknown(value) = &event.payload else {
            unreachable!("context batch records are runtime events")
        };
        if context_confirmation(value) {
            let source_head = value["source_head"].as_u64().ok_or_else(|| {
                Error::InvalidEventStream("prepared context has no source boundary".into())
            })?;
            self.confirm_admissions(value, source_head, rewind.map(|(_, skipped)| &*skipped))?;
            self.index_prepared_results(value["kind"] == "runtime.step_prepared");
            return self.drop_consumed_tail(source_head);
        }
        if value["kind"] != "runtime.context_admitted" {
            return Ok(());
        }
        let ordinal = value["ordinal"]
            .as_u64()
            .ok_or_else(|| Error::InvalidEventStream("context admission has no ordinal".into()))?
            as usize;
        let offset = value["block_offset"].as_u64().unwrap_or(0) as usize;
        if ordinal < self.admitted.len() {
            let message = CanonicalMessage::deserialize(&value["message"])?;
            let frozen = &self.admitted[ordinal].message;
            let total = value["block_count"]
                .as_u64()
                .unwrap_or(message.blocks.len() as u64);
            if frozen.role != message.role
                || frozen.blocks.len() as u64 != total
                || frozen
                    .blocks
                    .get(offset..offset.saturating_add(message.blocks.len()))
                    != Some(message.blocks.as_slice())
            {
                return Err(Error::InvalidEventStream(
                    "committed context admission changed".into(),
                ));
            }
            return Ok(());
        }
        let source_head = value["source_head"].as_u64().ok_or_else(|| {
            Error::InvalidEventStream("context admission has no source boundary".into())
        })?;
        // A retry may reuse both the logical ordinal and the source head
        // of a batch cut short before confirmation.
        if Some(source_head) != self.pending_source_head
            || (ordinal == self.admitted.len() && offset == 0)
        {
            self.pending_admissions.clear();
            self.pending_bytes = 0;
            self.pending_source_head = Some(source_head);
            if let Some((_, skipped)) = &mut rewind {
                skipped.clear();
            }
        }
        if let Some((target, skipped)) = rewind
            && value["admitted_at"].as_u64().is_some_and(|id| id >= target)
        {
            skipped.insert(ordinal);
            return Ok(());
        }
        let bytes = self.charge_event(&mut event, max_bytes)?;
        self.pending_bytes += bytes;
        self.pending_admissions.push(event);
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

    pub(crate) fn pending_source(&self, id: u64) -> Option<&EventPayload> {
        self.tail
            .binary_search_by_key(&id, |event| event.id)
            .ok()
            .map(|i| &self.tail[i].payload)
    }

    pub(crate) fn history(&self, conversation: &ConversationAddress) -> Vec<AdmittedMessage> {
        let mut result = self.admitted.as_ref().clone();
        let mut turns = BTreeMap::<u64, Vec<&StoredEvent>>::new();
        for event in &self.tail {
            if let Some(turn) = source_turn(&event.payload) {
                turns.entry(turn).or_default().push(event);
            }
        }
        for (turn, events) in turns {
            let stop = events.iter().find_map(|event| {
                matches!(
                    event.payload,
                    EventPayload::TurnCancelled { .. } | EventPayload::TurnInterrupted { .. }
                )
                .then_some(event.id)
            });
            result.extend(
                super::replay::rebuild_history_with_provenance(events, conversation)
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

    fn confirm_admissions(
        &mut self,
        prepared: &serde_json::Value,
        source_head: u64,
        skipped: Option<&BTreeSet<usize>>,
    ) -> Result<()> {
        let head = prepared["context_head"].as_u64().ok_or_else(|| {
            Error::InvalidEventStream("prepared context has no admission boundary".into())
        })? as usize;
        if head < self.admitted.len() {
            return Err(Error::InvalidEventStream(
                "prepared context removed its committed admission prefix".into(),
            ));
        }
        let count = head - self.admitted.len();
        if count > 0 && self.pending_source_head != Some(source_head) {
            return Err(Error::InvalidEventStream(
                "prepared context does not reference its pending admission batch".into(),
            ));
        }
        self.pending_bytes = 0;
        let mut pending = std::mem::take(&mut self.pending_admissions).into_iter();
        for ordinal in self.admitted.len()..head {
            if skipped.is_some_and(|skipped| skipped.contains(&ordinal)) {
                continue;
            }
            let Some(StoredEvent {
                payload: EventPayload::Unknown(mut value),
                ..
            }) = pending.next()
            else {
                return Err(Error::InvalidEventStream(
                    "missing context admission".into(),
                ));
            };
            if value["ordinal"].as_u64() != Some(ordinal as u64) {
                return Err(Error::InvalidEventStream(
                    "context admissions are not contiguous".into(),
                ));
            }
            let message = admission_message(&mut value, &mut pending)?;
            let origin = serde_json::from_value(value["origin"].take())?;
            let turn = value["turn"]
                .as_u64()
                .ok_or_else(|| Error::InvalidEventStream("context admission has no Turn".into()))?;
            let admitted_at = value["admitted_at"].as_u64().ok_or_else(|| {
                Error::InvalidEventStream("context admission has no provenance boundary".into())
            })?;
            self.admitted_encoding.append(&message)?;
            Arc::make_mut(&mut self.admitted).push(AdmittedMessage {
                turn,
                origin,
                message,
                admitted_at,
            });
        }
        self.pending_source_head = None;
        if count > 0 && pending.next().is_some() {
            return Err(Error::InvalidEventStream(
                "prepared context has extra admission records".into(),
            ));
        }
        Ok(())
    }

    pub(crate) fn staged_encoding(&self, new_segment: bool) -> PrefixEncoding {
        if new_segment {
            PrefixEncoding::default()
        } else {
            self.admitted_encoding.clone()
        }
    }

    pub(crate) fn commit(
        &mut self,
        segment: Arc<FrozenSegment>,
        admitted: Arc<Vec<AdmittedMessage>>,
        source_head: u64,
        encoding: PrefixEncoding,
        step: bool,
    ) -> Result<()> {
        if self
            .segment
            .as_ref()
            .is_none_or(|active| active.id != segment.id)
        {
            self.measured_input = None;
            self.prepared_head = 0;
        }
        self.admitted_encoding = encoding;
        self.latest_segment = Some(segment.id);
        self.segment = Some(segment);
        self.admitted = admitted;
        self.index_prepared_results(step);
        self.pending_admissions.clear();
        self.pending_bytes = 0;
        self.pending_source_head = None;
        self.drop_consumed_tail(source_head)
    }

    // A checkpoint commits the successor's history, but no task Step has
    // consumed it yet. Its first Step may have no new admissions at all.
    fn index_prepared_results(&mut self, step: bool) {
        if !step || self.prepared_head == 0 {
            self.prepared_results.clear();
        }
        if !step {
            self.prepared_head = 0;
            return;
        }
        self.prepared_results.extend(
            (self.prepared_head..self.admitted.len())
                .filter(|&index| self.admitted[index].origin == MessageOrigin::ToolResults),
        );
        self.prepared_head = self.admitted.len();
    }

    fn prepared_result(
        &self,
        event_id: u64,
        turn: u64,
        call: &str,
    ) -> Option<&crate::context::ToolResult> {
        let batch = self
            .prepared_results
            .partition_point(|&index| self.admitted[index].admitted_at < event_id);
        let entry = &self.admitted[*self.prepared_results.get(batch)?];
        if entry.turn != turn {
            return None;
        }
        entry.message.blocks.iter().find_map(|block| match block {
            MessageBlock::ToolResult(result)
                if result.tool_call_id == call && result.status == "ok" =>
            {
                Some(result)
            }
            _ => None,
        })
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

    fn charge_event(&mut self, event: &mut StoredEvent, max_bytes: usize) -> Result<usize> {
        let limit = max_bytes.saturating_mul(MAX_SELECTION_BYTES_FACTOR);
        if let Some(receipts) = &mut self.selection_receipts {
            receipts.project(event, max_bytes);
        }
        let mut bytes = serde_json::to_vec(event)?.len();
        if self.retained_bytes().saturating_add(bytes) > limit && self.selection_receipts.is_none()
        {
            // A first batch can exceed selection before admission. During
            // replay the same sources also coexist with unconfirmed records.
            // Reduce only the bounded raw tail, once per source boundary.
            // Confirmation always installs the exact journaled views.
            let mut receipts = Box::<evidence::SelectionReceipts>::default();
            for source in &mut self.tail {
                receipts.project(source, max_bytes);
            }
            self.tail_bytes = encoded_events_size(&self.tail)?;
            receipts.project(event, max_bytes);
            bytes = serde_json::to_vec(event)?.len();
            self.selection_receipts = Some(receipts);
        }
        if self.retained_bytes().saturating_add(bytes) > limit {
            return Err(Error::InvalidArgument(
                "active context selection exceeds its request-byte budget".into(),
            ));
        }
        Ok(bytes)
    }

    fn drop_consumed_tail(&mut self, source_head: u64) -> Result<()> {
        self.tail.retain(|event| event.id > source_head);
        self.tail_bytes = encoded_events_size(&self.tail)?;
        self.selection_receipts = None;
        Ok(())
    }

    fn recount_after_rewind(&mut self) -> Result<()> {
        self.selection_receipts = None;
        let step = self.segment.is_some() && self.prepared_head != 0;
        self.prepared_head = 0;
        self.index_prepared_results(step);
        self.admitted_encoding = PrefixEncoding::default();
        for admitted in self.admitted.iter() {
            self.admitted_encoding.append(&admitted.message)?;
        }
        self.tail_bytes = encoded_events_size(&self.tail)?;
        self.pending_bytes = encoded_events_size(&self.pending_admissions)?;
        Ok(())
    }
}

// A single logical ordinal can span multiple journal records. Consume only
// the blocks already charged to this Agent, segment and source boundary.
fn admission_message(
    value: &mut serde_json::Value,
    pending: &mut impl Iterator<Item = StoredEvent>,
) -> Result<CanonicalMessage> {
    let mut message: CanonicalMessage = serde_json::from_value(value["message"].take())?;
    let Some(total) = value["block_count"].as_u64() else {
        return Ok(message);
    };
    let invalid = || Error::InvalidEventStream("invalid context admission fragments".into());
    if value["block_offset"] != 0 || message.blocks.is_empty() {
        return Err(invalid());
    }
    while (message.blocks.len() as u64) < total {
        let Some(StoredEvent {
            payload: EventPayload::Unknown(mut part),
            ..
        }) = pending.next()
        else {
            return Err(invalid());
        };
        if part["block_offset"] != message.blocks.len() as u64
            || part["block_count"] != total
            || part["ordinal"] != value["ordinal"]
            || part["turn"] != value["turn"]
            || part["origin"] != value["origin"]
            || part["admitted_at"] != value["admitted_at"]
        {
            return Err(invalid());
        }
        let next: CanonicalMessage = serde_json::from_value(part["message"].take())?;
        if next.role != message.role || next.blocks.is_empty() {
            return Err(invalid());
        }
        message.blocks.extend(next.blocks);
    }
    if message.blocks.len() as u64 != total {
        return Err(invalid());
    }
    Ok(message)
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

fn source_turn(payload: &EventPayload) -> Option<u64> {
    match payload {
        EventPayload::MessageUser { turn, .. }
        | EventPayload::ModelResponse { turn, .. }
        | EventPayload::ToolCall { turn, .. }
        | EventPayload::TurnCancelled { turn, .. }
        | EventPayload::TurnInterrupted { turn, .. }
        | EventPayload::ToolResult { turn, .. } => Some(*turn),
        EventPayload::Unknown(value) if value["kind"] == "runtime.provider_replay" => {
            value["turn"].as_u64()
        }
        _ => payload.completed_turn().map(|(_, turn)| turn),
    }
}

fn project_source(mut event: StoredEvent, agent: &str) -> Option<StoredEvent> {
    let selected = match &event.payload {
        EventPayload::MessageUser { conversation, .. }
        | EventPayload::TurnCancelled { conversation, .. }
        | EventPayload::TurnInterrupted { conversation, .. }
        | EventPayload::ModelResponse { conversation, .. }
        | EventPayload::ToolCall { conversation, .. }
        | EventPayload::ToolResult { conversation, .. } => conversation == agent,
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
    if let EventPayload::TurnInterrupted {
        reason,
        partial_reply,
        ..
    } = &mut event.payload
    {
        *reason = String::new();
        *partial_reply = None;
    }
    if let EventPayload::ToolResult { structured, .. } = &mut event.payload {
        *structured = structured
            .as_ref()
            .and_then(crate::execution::ModelImage::from_tool_result)
            .map(|image| image.model_facts());
    }
    Some(event)
}

pub(crate) fn read_frozen_catalog(path: &Path, agent: &str) -> Result<Option<PromptCatalog>> {
    let Some(segment) = EventStore::context_marks(path, agent)?.segment else {
        return Ok(None);
    };
    let EventPayload::Unknown(mut value) = read_indexed_event(path, segment.id)?.payload else {
        return Ok(None);
    };
    value
        .get_mut("catalog")
        .filter(|catalog| !catalog.is_null())
        .map(|catalog| serde_json::from_value(catalog.take()).map_err(Error::from))
        .transpose()
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct SnapshotCache {
    // Separate observations may start at the same line but cover different
    // ranges or belong to different branches. The journal ID identifies both.
    entries: BTreeMap<u64, FileSnapshot>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FileSnapshot {
    accessed: u64,
    event: StoredEvent,
    event_bytes: usize,
}

impl FileSnapshot {
    fn for_workspace(
        &self,
        cursor: &ContextCursor,
        batch_start: Option<u64>,
    ) -> Option<StoredEvent> {
        let EventPayload::ToolResult {
            turn,
            tool_call_id,
            model_content,
            truncated,
            structured: Some(facts),
            ..
        } = &self.event.payload
        else {
            return None;
        };
        let result = cursor.prepared_result(self.event.id, *turn, tool_call_id);
        // An acknowledged full write supplied its contents in the call.
        // A read needs its exact result, except for an ordered edit in the
        // same native batch, which must not suppress a fresh model read.
        let write = facts["kind"] == "file_write";
        let visible = result.is_some_and(|result| {
            write || (result.model_content == *model_content && result.truncated == *truncated)
        });
        if !visible && (write || batch_start.is_none_or(|start| self.event.id <= start)) {
            return None;
        }
        let mut event = self.event.clone();
        if visible
            && let EventPayload::ToolResult {
                structured: Some(facts),
                ..
            } = &mut event.payload
        {
            facts["context_visible"] = true.into();
        }
        Some(event)
    }
}

impl SnapshotCache {
    fn observe_result(&mut self, event: &mut StoredEvent, native_read: bool) -> Result<bool> {
        let EventPayload::ToolResult {
            status,
            summary,
            model_content,
            structured: Some(value),
            ..
        } = &mut event.payload
        else {
            return Ok(false);
        };
        if status != "ok" {
            return Ok(false);
        }
        if native_read && value["kind"] == "file_content" && value["read_by"] == "model" {
            if value["cached"] == true {
                if let Some(snapshot) = value["prior_read_event_id"]
                    .as_u64()
                    .and_then(|id| self.entries.get_mut(&id))
                {
                    snapshot.accessed = event.id;
                }
                return Ok(true);
            }
            if !value["canonical_path"].is_string() || !value["raw_text"].is_string() {
                return Ok(false);
            }
            // Only the private copy handed to a workspace tool may attest
            // visibility. Never trust this field on an incoming result.
            value.as_object_mut().unwrap().remove("context_visible");
        } else if let Some((path, hash)) = super::replay::supplied_file_version(value) {
            *value = serde_json::json!({
                "kind": "file_write", "canonical_path": path, "content_hash_after": hash,
                "commit_state": "committed", (super::replay::SUPPLIED_FULL_WRITE): true,
            });
            summary.clear();
            model_content.clear();
        } else {
            return Ok(false);
        }
        let marker_bytes = r#","context_visible":true"#.len();
        self.entries.insert(
            event.id,
            FileSnapshot {
                accessed: event.id,
                event_bytes: serde_json::to_vec(event)?.len() + marker_bytes,
                event: event.clone(),
            },
        );
        if self.entries.len() > MAX_CACHED_FILE_SNAPSHOTS {
            self.remove_oldest();
        }
        Ok(true)
    }

    fn remove_oldest(&mut self) -> bool {
        let Some((&key, _)) = self
            .entries
            .iter()
            .min_by_key(|(_, snapshot)| snapshot.accessed)
        else {
            return false;
        };
        self.entries.remove(&key);
        true
    }
}

#[cfg(test)]
mod tests;
