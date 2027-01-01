use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::context::{CanonicalMessage, MessageBlock, ToolSchema};
use crate::conversation::address::ConversationAddress;
pub(crate) use crate::event::store::RouteSelectors;
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::prompt::PromptCatalog;
use crate::provider::types::ProviderCapabilities;
use crate::{Error, Result};

mod evidence;
mod file_changes;
mod instructions;
mod startup;
pub(crate) use evidence::{ToolCalls, budget_new_evidence};
pub(crate) use file_changes::CheckpointFileChanges;
use instructions::TailSource;
pub(crate) use instructions::{RECENT_SCOPES, RecentDirectory};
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
    pub(crate) policy_date: Option<String>,
    pub(crate) workspace: String,
    pub(crate) memory: Arc<Vec<crate::memory::MemoryDocument>>,
    pub(crate) memory_unavailable: Vec<crate::memory::MemoryScope>,
    pub(crate) checkpoint_files: CheckpointFileChanges,
    pub(crate) checkpoint_files_omitted: bool,
}

impl FrozenSegment {
    pub(crate) fn matches_native_route(
        &self,
        connection: &str,
        protocol: &str,
        model: &str,
        endpoint_hash: &str,
    ) -> bool {
        self.connection == connection
            && self.protocol == protocol
            && self.model == model
            && self.endpoint_hash == endpoint_hash
    }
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
    /// A user message or a user's reply to a question.
    Input,
    Delivery,
    InputChannel,
    RuntimeSettings,
    AgentBehavior,
    Response,
    ToolResults,
    Memory,
    ProjectInstructions,
    Runtime,
    ToolDirectory,
    /// Origin of a permission notice already admitted to a frozen journal prefix.
    PermissionMode,
    Checkpoint,
}

impl MessageOrigin {
    pub(crate) fn is_input(self) -> bool {
        matches!(self, Self::Input | Self::Delivery)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct InstructionNotice {
    pub(crate) scope: String,
    pub(crate) sources: Vec<crate::context::FileSource>,
    pub(crate) state: InstructionState,
}

impl InstructionNotice {
    /// An omission or read failure may affect just one of several files.
    pub(crate) fn has_rules(&self) -> bool {
        !self.sources.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum InstructionState {
    Active,
    Removed,
    Unavailable,
    Omitted,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AdmittedMessage {
    pub(crate) turn: u64,
    pub(crate) origin: MessageOrigin,
    pub(crate) instructions: Option<Arc<InstructionNotice>>,
    pub(crate) message: CanonicalMessage,
    pub(crate) admitted_at: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct PrefixEncoding {
    // Index the trusted fact as the prefix is encoded, including on reopen
    // and rewind. Neither the Session tail nor input text identifies it.
    channel_notice: Option<usize>,
    tool_directory: Option<(usize, Arc<str>)>,
    instruction_indices: Arc<Vec<usize>>,
    hasher: Sha256,
    bytes: usize,
}

impl Default for PrefixEncoding {
    fn default() -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"[");
        Self {
            channel_notice: None,
            tool_directory: None,
            instruction_indices: Arc::default(),
            hasher,
            bytes: 0,
        }
    }
}

impl PrefixEncoding {
    pub(crate) fn append(&mut self, index: usize, entry: &AdmittedMessage) -> Result<usize> {
        if (entry.origin == MessageOrigin::ProjectInstructions) != entry.instructions.is_some() {
            return Err(Error::InvalidEventStream(
                "project instruction provenance does not match the admission origin".into(),
            ));
        }
        let encoded = serde_json::to_vec(&entry.message)?;
        // Charge provenance to the cursor and journal, but hash only model-visible bytes.
        let bytes = match &entry.instructions {
            Some(notice) => {
                let bytes = encoded.len() + serde_json::to_vec(notice)?.len();
                Arc::make_mut(&mut self.instruction_indices).push(index);
                bytes
            }
            None => encoded.len(),
        };
        match entry.origin {
            MessageOrigin::InputChannel => self.channel_notice = Some(index),
            MessageOrigin::ToolDirectory => {
                // Reuse the encoded bytes once. Unchanged Steps need only
                // compare the admitted message and its cached digest.
                let id = format!("{:x}", Sha256::digest(&encoded));
                self.tool_directory = Some((index, id.into()));
            }
            _ => {}
        }
        if self.bytes != 0 {
            self.hasher.update(b",");
        }
        self.hasher.update(&encoded);
        self.bytes = self.bytes.saturating_add(bytes);
        Ok(bytes)
    }

    fn fingerprint(&self) -> String {
        let mut hasher = self.hasher.clone();
        hasher.update(b"]");
        format!("{:x}", hasher.finalize())
    }
}

// A restored segment can be followed by raw responses from several discarded
// successors. Only a request prepared on the selected prefix can measure it.
#[derive(Debug)]
struct PreparedStep {
    turn: u64,
    request_id: String,
    source: StepSource,
}

#[derive(Debug)]
enum StepSource {
    Prefix { head: usize, tool_images: u32 },
    Successor(Arc<ReplayRoute>),
}

#[derive(Debug, Deserialize)]
struct ReplayRoute {
    connection: String,
    protocol: String,
    model: String,
    endpoint_hash: String,
}

/// The selected prefix may predate a confirmed change after undoing a
/// checkpoint. Retain only its catalog digest and message rewind boundary.
#[derive(Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
pub(crate) struct ConfirmedCatalog {
    pub(crate) id: String,
    pub(crate) admitted_at: u64,
}

impl PreparedStep {
    fn matches(&self, turn: u64, request_id: &str) -> bool {
        self.turn == turn && self.request_id == request_id
    }

    fn from_receipt(value: &serde_json::Value, selected: bool) -> Option<Self> {
        Some(Self {
            turn: value["turn"].as_u64()?,
            request_id: value["request_id"].as_str()?.into(),
            source: if selected {
                StepSource::Prefix {
                    head: usize::try_from(value["context_head"].as_u64()?).ok()?,
                    tool_images: u32::try_from(value["tool_image_count"].as_u64().unwrap_or(0))
                        .ok()?,
                }
            } else {
                StepSource::Successor(Arc::new(ReplayRoute::deserialize(value).ok()?))
            },
        })
    }
}

#[derive(Debug, Default)]
pub(crate) struct ContextCursor {
    pub(crate) after: u64,
    pub(crate) segment: Option<Arc<FrozenSegment>>,
    pub(crate) admitted: Arc<Vec<AdmittedMessage>>,
    pub(crate) confirmed_skills: Option<Arc<ConfirmedCatalog>>,
    pub(crate) confirmed_tools: Option<Arc<ConfirmedCatalog>>,
    // The selected prefix can confirm an unchanged directory without a new
    // directory message. TurnStarted alone does not confirm that prefix.
    pub(crate) confirmed_turn: Option<u64>,
    // Recent *accesses* include directories which had no rules when visited.
    // They carry no model text and change only on confirmed requests.
    pub(crate) recent_dirs: Arc<Vec<RecentDirectory>>,
    agent: String,
    prepared_head: usize,
    // Ordinals of result batches in the current Step prefix, ordered by the
    // last result event of each batch. No duplicate bodies or call IDs.
    prepared_results: Vec<usize>,
    configurations: HashMap<RouteSelectors, u64>,
    pub(crate) measured_input: Option<(usize, u32, u32)>,
    prepared_step: Option<PreparedStep>,
    // Only unadmitted responses from other segments need a route of their own.
    successor_routes: BTreeMap<u64, Arc<ReplayRoute>>,
    pub(crate) events_read: u64,
    latest_turn: Option<u64>,
    tail: Vec<TailSource>,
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
            .saturating_add(
                self.admitted_encoding.instruction_indices.capacity() * size_of::<usize>(),
            )
            .saturating_add(self.prepared_results.capacity() * size_of::<usize>())
            .saturating_add(segment.endpoint_hash.len());
        if self.latest_turn != Some(turn)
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
                self.prepared_step = None;
                self.confirmed_turn = None;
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
                self.push_source(TailSource::new(read_indexed_event(path, id)?), max_bytes)?;
                self.events_read += 1;
            }
            self.tail.sort_unstable_by_key(|source| source.event.id);
        }
        Ok(())
    }

    pub(crate) fn observe(
        &mut self,
        mut event: StoredEvent,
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
                self.tail.retain(|source| {
                    source.event.id < target_event_id || source.event.id >= event.id
                });
                if self
                    .recent_dirs
                    .iter()
                    .any(|dir| (target_event_id..event.id).contains(&dir.event))
                {
                    Arc::make_mut(&mut self.recent_dirs)
                        .retain(|dir| !(target_event_id..event.id).contains(&dir.event));
                }
                self.successor_routes
                    .retain(|id, _| *id < target_event_id || *id >= event.id);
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
                self.prepared_step = None;
                self.confirmed_turn = None;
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
            if value["agent"] == agent {
                let selected = self
                    .segment
                    .as_ref()
                    .is_some_and(|segment| value["segment"] == segment.id);
                if value["kind"] == "runtime.step_prepared" {
                    self.prepared_step = PreparedStep::from_receipt(value, selected);
                }
                if selected
                    && (value["kind"] == "runtime.context_admitted" || context_confirmation(value))
                {
                    return self.observe_batch(event, max_bytes, None);
                }
                // Undoing compaction restores a different prefix but keeps
                // subsequent Turns and their confirmed catalog changes.
                if context_confirmation(value) {
                    self.observe_catalogs(value, None)?;
                }
                if value["kind"] == "runtime.provider_replay" {
                    let Some(step) = self.prepared_step.as_ref().filter(|step| {
                        value["turn"] == step.turn && value["request_id"] == step.request_id
                    }) else {
                        return Ok(());
                    };
                    // A torn append can end on a native item before its
                    // response. That item is then the assistant's source ID.
                    if let StepSource::Successor(route) = &step.source {
                        self.successor_routes.insert(event.id, Arc::clone(route));
                    }
                }
            }
        }
        if let EventPayload::ModelResponse {
            conversation,
            turn,
            request_id,
            thinking,
            input_tokens_total,
            ..
        } = &mut event.payload
            && conversation == agent
        {
            let step = self
                .prepared_step
                .take()
                .filter(|step| step.matches(*turn, request_id));
            match step.map(|step| step.source) {
                Some(StepSource::Prefix { head, tool_images }) => {
                    self.measured_input = input_tokens_total
                        .map(|tokens| (head, tokens.min(u64::from(u32::MAX)) as u32, tool_images));
                }
                Some(StepSource::Successor(route)) => {
                    // A complete assistant message uses the response event ID.
                    self.successor_routes.insert(event.id, route);
                }
                None => *thinking = None,
            }
        }
        let source =
            if let Some((turn, output)) = super::replay::delivered_answer(&event.payload, agent) {
                // The usual delivery already has its complete response in the
                // unadmitted tail. Avoid retaining and charging its text twice.
                if matches!(self.tail.last().map(|source| &source.event.payload),
                Some(EventPayload::ModelResponse {
                    turn: previous, text, stop_reason: crate::event::ModelStopReason::EndTurn, ..
                }) if *previous == turn && text == output)
                {
                    return Ok(());
                }
                Some(TailSource::new(event))
            } else {
                project_source(event, agent)
            };
        if let Some(source) = source {
            self.push_source(source, max_bytes)?;
        }
        Ok(())
    }

    fn push_source(&mut self, mut source: TailSource, max_bytes: usize) -> Result<()> {
        let extra = source.access_bytes();
        let bytes = self.charge_event(&mut source.event, max_bytes, extra)?;
        self.tail_bytes += bytes;
        self.tail.push(source);
        Ok(())
    }

    fn observe_catalogs(&mut self, value: &serde_json::Value, cut: Option<u64>) -> Result<()> {
        for (field, confirmed) in [
            ("confirmed_skills", &mut self.confirmed_skills),
            ("confirmed_tools", &mut self.confirmed_tools),
        ] {
            let Some(reference) = value.get(field) else {
                continue;
            };
            let catalog = ConfirmedCatalog::deserialize(reference)?;
            if catalog.id.len() != 64
                || !catalog.id.bytes().all(|byte| byte.is_ascii_hexdigit())
                || catalog.admitted_at == 0
                || value["source_head"]
                    .as_u64()
                    .is_none_or(|head| catalog.admitted_at > head)
            {
                return Err(Error::InvalidEventStream(format!(
                    "invalid {field} reference"
                )));
            }
            if cut.is_none_or(|target| catalog.admitted_at < target) {
                *confirmed = Some(Arc::new(catalog));
            }
        }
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
            self.confirm_admissions(
                value,
                source_head,
                rewind.as_ref().map(|(_, skipped)| &**skipped),
            )?;
            self.observe_catalogs(value, rewind.as_ref().map(|(target, _)| *target))?;
            self.confirmed_turn = value["turn"].as_u64();
            if let Some(dirs) = value.get("recent_dirs") {
                let mut recent = Vec::<RecentDirectory>::deserialize(dirs)?;
                if recent.len() > RECENT_SCOPES
                    || recent
                        .iter()
                        .any(|dir| dir.event == 0 || dir.event > source_head)
                {
                    return Err(Error::InvalidEventStream(
                        "invalid recent directory evidence".into(),
                    ));
                }
                if let Some((cut, _)) = rewind {
                    recent.retain(|dir| dir.event < cut);
                    RecentDirectory::fill(&mut recent, &self.recent_dirs);
                }
                self.recent_dirs = Arc::new(recent);
            }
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
            let entry = &self.admitted[ordinal];
            let frozen = &entry.message;
            let total = value["block_count"]
                .as_u64()
                .unwrap_or(message.blocks.len() as u64);
            if value["turn"] != entry.turn
                || value["admitted_at"] != entry.admitted_at
                || entry.origin != MessageOrigin::deserialize(&value["origin"])?
                || entry.instructions != admission_instructions(value)?
                || frozen.role != message.role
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
        let bytes = self.charge_event(&mut event, max_bytes, 0)?;
        self.pending_bytes += bytes;
        self.pending_admissions.push(event);
        Ok(())
    }

    /// A confirmed Step consumes these records with the same source watermark
    /// as messages and tool results, including when replaying after reopen.
    pub(crate) fn memory_updates(&self) -> impl Iterator<Item = (u64, &serde_json::Value)> {
        self.tail.iter().flat_map(|source| {
            let event = &source.event;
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
            .binary_search_by_key(&id, |source| source.event.id)
            .ok()
            .map(|i| &self.tail[i].event.payload)
    }

    pub(crate) fn tool_directory(&self) -> Option<(&CanonicalMessage, &str)> {
        self.admitted_encoding
            .tool_directory
            .as_ref()
            .map(|(i, id)| (&self.admitted[*i].message, id.as_ref()))
    }

    pub(crate) fn instruction_history(&self) -> impl Iterator<Item = &Arc<InstructionNotice>> {
        self.admitted_encoding
            .instruction_indices
            .iter()
            .rev()
            .filter_map(|&index| self.admitted[index].instructions.as_ref())
    }

    pub(crate) fn history(&self, conversation: &ConversationAddress) -> Vec<AdmittedMessage> {
        let mut result = self.admitted.as_ref().clone();
        let mut turns = BTreeMap::<u64, Vec<&StoredEvent>>::new();
        for source in &self.tail {
            let event = &source.event;
            if let Some(turn) = source_turn(&event.payload) {
                turns.entry(turn).or_default().push(event);
            }
        }
        let mut channel = self
            .admitted_encoding
            .channel_notice
            .and_then(|index| self.admitted[index].input_channel());
        for (turn, events) in turns {
            result.extend(
                super::replay::rebuild_history_with_provenance(events, conversation, &mut channel)
                    .into_iter()
                    .map(|(message, admitted_at, origin)| AdmittedMessage {
                        turn,
                        origin,
                        instructions: None,
                        message,
                        admitted_at,
                    }),
            );
        }
        result
    }

    pub(crate) fn retain_native_replay(
        &self,
        messages: &mut Vec<AdmittedMessage>,
        target: &FrozenSegment,
    ) {
        let same_prefix_route = self.segment.as_ref().is_some_and(|segment| {
            target.matches_native_route(
                &segment.connection,
                &segment.protocol,
                &segment.model,
                &segment.endpoint_hash,
            )
        });
        if same_prefix_route && self.successor_routes.is_empty() {
            return;
        }
        messages.retain_mut(|entry| {
            if entry.origin != MessageOrigin::Response {
                return true;
            }
            let matches =
                self.successor_routes
                    .get(&entry.admitted_at)
                    .map_or(same_prefix_route, |route| {
                        target.matches_native_route(
                            &route.connection,
                            &route.protocol,
                            &route.model,
                            &route.endpoint_hash,
                        )
                    });
            if !matches {
                entry.message.blocks.retain(|block| {
                    !matches!(
                        block,
                        MessageBlock::ProviderReplay { .. } | MessageBlock::Thinking(_)
                    )
                });
            }
            !entry.message.blocks.is_empty()
        });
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
            let entry = AdmittedMessage {
                turn,
                origin,
                instructions: admission_instructions(&value)?,
                message,
                admitted_at,
            };
            self.admitted_encoding.append(self.admitted.len(), &entry)?;
            Arc::make_mut(&mut self.admitted).push(entry);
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
        request: Option<(u64, &str, u32)>,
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
        // Undo can append to an older segment. The index still authorizes
        // against the most recently created and confirmed segment.
        self.latest_segment = self.latest_segment.max(Some(segment.id));
        self.segment = Some(segment);
        self.admitted = admitted;
        self.confirmed_turn = request.map(|(turn, ..)| turn).or(self.latest_turn);
        self.prepared_step = request.map(|(turn, request_id, tool_images)| PreparedStep {
            turn,
            request_id: request_id.into(),
            source: StepSource::Prefix {
                head: self.admitted.len(),
                tool_images,
            },
        });
        self.index_prepared_results(request.is_some());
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
            .saturating_add(
                self.recent_dirs
                    .iter()
                    .map(|dir| size_of::<RecentDirectory>() + dir.path.len())
                    .sum::<usize>(),
            )
            .saturating_add(self.tail_bytes)
            .saturating_add(self.pending_bytes)
    }

    fn charge_event(
        &mut self,
        event: &mut StoredEvent,
        max_bytes: usize,
        extra: usize,
    ) -> Result<usize> {
        let limit = max_bytes.saturating_mul(MAX_SELECTION_BYTES_FACTOR);
        if let Some(receipts) = &mut self.selection_receipts {
            receipts.project(event, max_bytes);
        }
        let mut bytes = serde_json::to_vec(event)?.len() + extra;
        if self.retained_bytes().saturating_add(bytes) > limit && self.selection_receipts.is_none()
        {
            // A first batch can exceed selection before admission. During
            // replay the same sources also coexist with unconfirmed records.
            // Reduce only the bounded raw tail, once per source boundary.
            // Confirmation always installs the exact journaled views.
            let mut receipts = Box::<evidence::SelectionReceipts>::default();
            for source in &mut self.tail {
                receipts.project(&mut source.event, max_bytes);
            }
            self.recount_tail()?;
            receipts.project(event, max_bytes);
            bytes = serde_json::to_vec(event)?.len() + extra;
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
        self.tail.retain(|source| source.event.id > source_head);
        self.successor_routes.retain(|id, _| *id > source_head);
        self.selection_receipts = None;
        self.recount_tail()
    }

    fn recount_tail(&mut self) -> Result<()> {
        self.tail_bytes = 0;
        for source in &self.tail {
            self.tail_bytes += serde_json::to_vec(&source.event)?.len() + source.access_bytes();
        }
        Ok(())
    }

    fn recount_after_rewind(&mut self) -> Result<()> {
        self.selection_receipts = None;
        let step = self.segment.is_some() && self.prepared_head != 0;
        self.prepared_head = 0;
        self.index_prepared_results(step);
        self.admitted_encoding = PrefixEncoding::default();
        for (index, admitted) in self.admitted.iter().enumerate() {
            self.admitted_encoding.append(index, admitted)?;
        }
        self.recount_tail()?;
        self.pending_bytes = encoded_events_size(&self.pending_admissions)?;
        Ok(())
    }
}

fn admission_instructions(value: &serde_json::Value) -> Result<Option<Arc<InstructionNotice>>> {
    Ok(value
        .get("instructions")
        .map(Arc::deserialize)
        .transpose()?)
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
            || part.get("instructions") != value.get("instructions")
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

fn project_source(mut event: StoredEvent, agent: &str) -> Option<TailSource> {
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
                    // Even the writer needs the committed change if its
                    // result is shortened before the next admission.
                    && record["updates"].as_array().is_some_and(|updates| {
                        updates.iter().any(|update| {
                            update["status"] == "undone"
                                || (update["status"] == "saved"
                                    && update["change"]["edit"]["before"].is_string())
                        })
                    }))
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
    Some(TailSource::new(event))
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
    // Losing a page must never make a repeated edit unique. Keep one
    // conservative byte interval per version, never another copy of text.
    evicted: BTreeMap<u64, EvictedPages>,
    untracked_through: Option<u64>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct EvictedPages {
    turn: u64,
    start: u64,
    end: u64,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FileSnapshot {
    accessed: u64,
    version: Option<u64>,
    event: StoredEvent,
    event_bytes: usize,
}

impl FileSnapshot {
    fn version_key(facts: &serde_json::Value) -> Option<u64> {
        // An empty page or a request beyond EOF showed no possible match.
        if facts["kind"] == "file_content"
            && facts["raw_text"] == ""
            && facts["prefix_end_byte"].is_null()
        {
            return None;
        }
        let path = facts["canonical_path"].as_str()?;
        let hash = facts["content_hash"]
            .as_str()
            .or_else(|| facts["content_hash_after"].as_str())?;
        // A collision can only veto an edit, never authorize one.
        let digest = Sha256::new()
            .chain_update(path)
            .chain_update(hash)
            .finalize();
        Some(u64::from_le_bytes(digest[..8].try_into().unwrap()))
    }

    fn for_workspace(
        &self,
        cursor: &ContextCursor,
        batch_start: Option<u64>,
        cache: &SnapshotCache,
    ) -> Option<StoredEvent> {
        let EventPayload::ToolResult {
            turn,
            tool_call_id,
            ts,
            conversation,
            status,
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
        if !visible && result.is_some() {
            // A shortened page can still show a second occurrence. Its byte
            // bounds can veto an ambiguous edit but cannot authorize one.
            // Avoid cloning the omitted text into each workspace operation.
            return Some(StoredEvent {
                id: self.event.id,
                payload: EventPayload::ToolResult {
                    turn: *turn,
                    ts: ts.clone(),
                    conversation: conversation.clone(),
                    tool_call_id: tool_call_id.clone(),
                    status: status.clone(),
                    summary: String::new(),
                    model_content: String::new(),
                    truncated: true,
                    structured: Some(serde_json::json!({
                        "kind":"file_content", "read_by":"model", "context_visible":false,
                        "canonical_path":facts["canonical_path"], "content_hash":facts["content_hash"],
                        "start_byte":facts["start_byte"],
                        "end_byte":facts.get("prefix_end_byte").unwrap_or(&facts["end_byte"]),
                        "end_sample_bytes":facts["end_sample_bytes"],
                        "context_evicted":cache.evicted_range(self, cursor),
                    })),
                },
            });
        }
        if !visible && (write || batch_start.is_none_or(|start| self.event.id <= start)) {
            return None;
        }
        let mut event = self.event.clone();
        if let EventPayload::ToolResult {
            structured: Some(facts),
            ..
        } = &mut event.payload
        {
            if visible {
                facts["context_visible"] = true.into();
            }
            if !write && let Some(range) = cache.evicted_range(self, cursor) {
                facts["context_evicted"] = serde_json::json!(range);
            }
        }
        Some(event)
    }
}

impl SnapshotCache {
    fn evicted_range(&self, snapshot: &FileSnapshot, cursor: &ContextCursor) -> Option<[u64; 2]> {
        let key = snapshot.version?;
        // A successor can retain results from before its segment ID. Use
        // the oldest prepared result Turn, or just the current native batch.
        let first = cursor
            .prepared_results
            .first()
            .map(|&index| cursor.admitted[index].turn)
            .or(cursor.latest_turn)
            .unwrap_or_default();
        if self.untracked_through.is_some_and(|turn| turn >= first) {
            return Some([0, u64::MAX]);
        }
        let pages = self.evicted.get(&key)?;
        (pages.turn >= first).then_some([pages.start, pages.end])
    }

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
            let object = value.as_object_mut().unwrap();
            object.remove("context_visible");
            object.remove("context_evicted");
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
        let version = FileSnapshot::version_key(value);
        let marker_bytes = r#","context_visible":true,"context_evicted":[,]"#.len() + 40;
        self.entries.insert(
            event.id,
            FileSnapshot {
                accessed: event.id,
                version,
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
        let snapshot = self.entries.remove(&key).unwrap();
        if let Some(version) = snapshot.version
            && let EventPayload::ToolResult {
                turn,
                structured: Some(facts),
                ..
            } = snapshot.event.payload
        {
            // A supplied full write has no page bounds and covers the file.
            let start = facts["start_byte"].as_u64().unwrap_or(0);
            // The bounded eviction marker spans every displayed range, including
            // a separate end sample that could contain another occurrence.
            let end = facts["end_sample_bytes"][1]
                .as_u64()
                .or_else(|| facts["prefix_end_byte"].as_u64())
                .or_else(|| facts["end_byte"].as_u64())
                .unwrap_or(u64::MAX);
            let pages = self
                .evicted
                .entry(version)
                .or_insert(EvictedPages { turn, start, end });
            pages.turn = pages.turn.max(turn);
            pages.start = pages.start.min(start);
            pages.end = pages.end.max(end);
            self.bound_evictions(MAX_CACHED_FILE_SNAPSHOTS);
        }
        true
    }

    fn bound_evictions(&mut self, limit: usize) {
        // When even the keys do not fit, keep one conservative Turn boundary.
        while self.evicted.len() > limit {
            let (&version, pages) = self
                .evicted
                .iter()
                .min_by_key(|(_, pages)| pages.turn)
                .unwrap();
            self.untracked_through = self.untracked_through.max(Some(pages.turn));
            self.evicted.remove(&version);
        }
    }
}

#[cfg(test)]
mod tests;
