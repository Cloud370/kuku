use std::collections::BTreeMap;
use std::path::Path;

use crate::event::history::event_turn;
use crate::event::tool;
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::{Error, Result};

use super::{ContextCursor, MAX_SELECTION_BYTES_FACTOR, SnapshotCache, read_indexed_event};

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct StartupCache {
    after: u64,
    budget: usize,
    agents: BTreeMap<String, AgentStartup>,
}

impl StartupCache {
    pub(crate) fn new(max_bytes: usize) -> Self {
        Self {
            after: 0,
            budget: max_bytes.saturating_mul(MAX_SELECTION_BYTES_FACTOR),
            agents: BTreeMap::new(),
        }
    }

    pub(crate) fn at_limit(self, max_bytes: usize) -> Self {
        if self.accepts_limit(max_bytes) {
            self
        } else {
            Self::new(max_bytes)
        }
    }

    pub(crate) fn accepts_limit(&self, max_bytes: usize) -> bool {
        self.budget == max_bytes.saturating_mul(MAX_SELECTION_BYTES_FACTOR)
    }

    pub(crate) fn clear(&mut self) {
        self.agents.clear();
    }

    pub(crate) fn observe(&mut self, event: &StoredEvent) {
        self.after = event.id;
        // Only permission records identify the Agent by its Session-unique Turn.
        let address = match &event.payload {
            EventPayload::PermissionRequested { turn, .. }
            | EventPayload::PermissionAllow { turn, .. }
            | EventPayload::PermissionDeny { turn, .. } => {
                if let Some((agent, startup)) = self
                    .agents
                    .iter_mut()
                    .find(|(_, startup)| startup.latest_turn == Some(*turn))
                {
                    startup.observe(event, agent);
                }
                return;
            }
            EventPayload::TurnStarted { conversation, .. }
            | EventPayload::ContextSkills { conversation, .. }
            | EventPayload::ModelResponse { conversation, .. }
            | EventPayload::ModelError { conversation, .. }
            | EventPayload::ToolCall { conversation, .. }
            | EventPayload::ToolResult { conversation, .. } => conversation.as_str(),
            EventPayload::Unknown(value) => {
                let Some(agent) = value["agent"].as_str() else {
                    return;
                };
                match value["kind"].as_str() {
                    Some(
                        tool::SUBMITTED
                        | tool::PREPARED
                        | tool::DISPATCHED
                        | "runtime.model_rejected"
                        | "runtime.compaction_started",
                    ) => agent,
                    Some("runtime.model_retry")
                        if value["recovery"] == "regenerate_tool_arguments" =>
                    {
                        agent
                    }
                    _ => return,
                }
            }
            _ => return,
        };
        self.agent(address).observe(event, address);
    }

    fn agent(&mut self, address: &str) -> &mut AgentStartup {
        self.agents
            .entry(address.into())
            .or_insert_with(|| AgentStartup::new(self.budget))
    }

    fn refresh(&mut self, path: &Path, agent: &str) -> Result<Option<&mut AgentStartup>> {
        EventStore::visit_after_path(path, self.after, |event| {
            self.observe(&event);
            Ok(())
        })?;
        let startup = self.agents.get_mut(agent);
        if let Some(failure) = startup
            .as_ref()
            .and_then(|startup| startup.failure.as_ref())
        {
            return Err(Error::InvalidArgument(failure.clone()));
        }
        Ok(startup)
    }

    // Borrow call identities and result cursors without restoring pending actions
    // or materializing snapshots from other Turns.
    pub(crate) fn current(&mut self, path: &Path, agent: &str) -> Result<&[StoredEvent]> {
        Ok(self
            .refresh(path, agent)?
            .map_or(&[], |startup| startup.current.as_slice()))
    }

    pub(crate) fn read(&mut self, path: &Path, agent: &str) -> Result<Vec<StoredEvent>> {
        match self.refresh(path, agent)? {
            Some(startup) => startup.events(path),
            None => Ok(Vec::new()),
        }
    }

    pub(crate) fn read_for_workspace(
        &mut self,
        path: &Path,
        agent: &str,
        cursor: &ContextCursor,
        call_id: &str,
    ) -> Result<Vec<StoredEvent>> {
        if cursor.agent != agent {
            return Err(Error::InvalidEventStream(
                "file evidence belongs to another Agent".into(),
            ));
        }
        match self.refresh(path, agent)? {
            Some(startup) => startup.workspace_events(path, cursor, call_id),
            None => Ok(Vec::new()),
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct AgentStartup {
    failure: Option<String>,
    latest_turn: Option<u64>,
    current: Vec<StoredEvent>,
    pending: BTreeMap<String, PendingTool>,
    pending_bytes: usize,
    skills: Vec<StoredEvent>,
    snapshots: SnapshotCache,
    current_bytes: usize,
    skills_bytes: usize,
    budget: usize,
}

// The current Turn keeps proposal identities in model order for accounting
// and batch validation. Only unpaired calls need the action and its authority.
#[derive(Default, serde::Serialize, serde::Deserialize)]
struct PendingTool {
    wrapped: bool,
    native_read: bool,
    arguments: Vec<(u64, serde_json::Value)>,
    actions: Vec<StoredEvent>,
    deferred: Vec<u64>,
    bytes: usize,
}

impl AgentStartup {
    fn new(budget: usize) -> Self {
        Self {
            failure: None,
            latest_turn: None,
            current: Vec::new(),
            pending: BTreeMap::new(),
            pending_bytes: 0,
            skills: Vec::new(),
            snapshots: SnapshotCache::default(),
            current_bytes: 2,
            skills_bytes: 2,
            budget,
        }
    }

    fn reset_turn(&mut self, turn: Option<u64>) {
        self.latest_turn = turn;
        self.current = Vec::new();
        self.current_bytes = 2;
        self.pending.clear();
        self.pending_bytes = 0;
    }

    fn observe(&mut self, event: &StoredEvent, agent: &str) {
        if let Err(error) = self.reduce(event, agent) {
            self.failure = Some(match error {
                Error::InvalidArgument(message) => message,
                error => error.to_string(),
            });
            // Keep observing cross-Turn evidence and the next Turn's boundary.
            self.reset_turn(None);
        }
    }

    fn reduce(&mut self, event: &StoredEvent, agent: &str) -> Result<()> {
        let turn = match &event.payload {
            EventPayload::ContextSkills { .. } => {
                if self.skills.len() == 2 {
                    self.skills.remove(0);
                }
                self.skills.push(event.clone());
                self.skills_bytes = serde_json::to_vec(&self.skills)?.len();
                return Ok(());
            }
            EventPayload::TurnStarted { turn, .. } => {
                self.failure = None;
                self.reset_turn(Some(*turn));
                self.current_bytes = json_array_bytes(1, serde_json::to_vec(event)?.len());
                self.current.push(event.clone());
                return Ok(());
            }
            EventPayload::Unknown(value) => value["turn"].as_u64(),
            payload => event_turn(payload),
        };
        let current = turn.is_some() && turn == self.latest_turn;
        if !current && !matches!(event.payload, EventPayload::ToolResult { .. }) {
            return Ok(());
        }
        let mut event = event.clone();
        let native_read = current
            && matches!(
                &event.payload,
                EventPayload::ToolResult { tool_call_id, conversation, .. }
                    if conversation == agent && self.pending.get(tool_call_id).is_some_and(|call| call.native_read)
            );
        let changed = self.snapshots.observe_result(&mut event, native_read)?;
        if current {
            self.record_current(event)?;
        } else if !changed {
            return Ok(());
        }
        // Evict the same snapshots during replay and live observation, regardless
        // of whether a reader visited this intermediate state of the batch.
        let base = self.current_bytes + self.skills_bytes;
        let active = base + self.pending_bytes;
        let bytes = if fits_without_snapshots(active, self.budget) {
            active
        } else {
            base
        };
        trim_snapshot_cache(bytes, &mut self.snapshots, self.budget)
    }

    fn record_current(&mut self, mut event: StoredEvent) -> Result<()> {
        let action = match &event.payload {
            EventPayload::PermissionRequested { tool_call_id, .. }
            | EventPayload::PermissionAllow { tool_call_id, .. } => Some(tool_call_id.as_str()),
            EventPayload::Unknown(value) => {
                tool::ToolFact::read(value).and_then(|fact| fact.call_id())
            }
            _ => None,
        };
        if let Some(pending) = action.and_then(|id| self.pending.get_mut(id)) {
            // Record the actual dispatch before a large action is deferred.
            if let EventPayload::Unknown(value) = &event.payload
                && value["kind"] == tool::DISPATCHED
            {
                pending.native_read = value["tool"] == "read_file";
            }
            if pending.reserve(
                event.id,
                serde_json::to_vec(&event)?.len() + 1,
                &mut self.pending_bytes,
                self.budget,
            ) {
                pending.actions.push(event);
            }
            return Ok(());
        }
        match &mut event.payload {
            EventPayload::ModelResponse { text, thinking, .. } => {
                *text = String::new();
                *thinking = None;
            }
            EventPayload::ModelError { message, .. } => {
                *message = String::new();
            }
            EventPayload::ToolCall {
                tool_call_id,
                tool,
                args,
                ..
            } => {
                let pending = self.pending.entry(tool_call_id.clone()).or_default();
                let body = args.take();
                // A completed deferred call still needs its exact dispatch
                // identity. Only an open call can recover the original body.
                let (target, _) = crate::tool::registry::action(tool, &body);
                if target != tool {
                    pending.wrapped = true;
                    *tool = target.to_owned();
                }
                let bytes = serde_json::to_vec(&body)?
                    .len()
                    .saturating_sub(b"null".len());
                if pending.reserve(event.id, bytes, &mut self.pending_bytes, self.budget) {
                    pending.arguments.push((event.id, body));
                }
            }
            EventPayload::ToolResult {
                tool_call_id,
                model_content,
                summary,
                structured,
                ..
            } => {
                if let Some(pending) = self.pending.remove(tool_call_id) {
                    self.pending_bytes -= pending.bytes;
                }
                *model_content = String::new();
                *summary = String::new();
                *structured = None;
            }
            EventPayload::PermissionDeny { reason, source, .. } => {
                *reason = String::new();
                *source = String::new();
            }
            _ => {}
        }
        self.current_bytes +=
            serde_json::to_vec(&event)?.len() + usize::from(!self.current.is_empty());
        self.current.push(event);
        Ok(())
    }

    fn fit_snapshots(&mut self) -> Result<()> {
        trim_snapshot_cache(
            self.current_bytes + self.skills_bytes + self.pending_bytes,
            &mut self.snapshots,
            self.budget,
        )
    }

    fn workspace_events(
        &mut self,
        path: &Path,
        cursor: &ContextCursor,
        call_id: &str,
    ) -> Result<Vec<StoredEvent>> {
        // A file operation needs visible snapshots, its own denial and the
        // original supplied write. Never materialize peers or their approvals.
        self.fit_snapshots()?;
        let pending = self.pending.get_mut(call_id);
        let batch_start = pending.as_ref().and_then(|_| {
            self.current.iter().rev().find_map(|event| {
                matches!(&event.payload, EventPayload::Unknown(value) if value["kind"] == tool::SUBMITTED)
                    .then_some(event.id)
            })
        });
        let mut events = self
            .snapshots
            .entries
            .values()
            .filter_map(|snapshot| snapshot.for_workspace(cursor, batch_start, &self.snapshots))
            .collect::<Vec<_>>();
        if let Some(denied) = self.current.iter().rev().find(|event| {
            matches!(&event.payload, EventPayload::PermissionDeny { tool_call_id, .. } if tool_call_id == call_id)
        }) {
            events.push(denied.clone());
        } else if let Some(pending) = pending.filter(|call| !call.wrapped)
            && let Some(write) = self.current.iter().rev().find(|event| {
                matches!(&event.payload, EventPayload::ToolCall { tool, tool_call_id, .. }
                    if tool == "write_file" && tool_call_id == call_id)
            })
        {
            pending.restore(path)?;
            if let Some((_, body)) = pending.arguments.iter().find(|(id, _)| *id == write.id) {
                let mut proposal = write.clone();
                if let EventPayload::ToolCall { args, .. } = &mut proposal.payload {
                    *args = body.clone();
                }
                events.push(proposal);
            }
        }
        Ok(events)
    }

    fn events(&mut self, path: &Path) -> Result<Vec<StoredEvent>> {
        self.fit_snapshots()?;
        for pending in self.pending.values_mut() {
            pending.restore(path)?;
        }
        let mut selected = self
            .current
            .iter()
            .chain(self.pending.values().flat_map(|pending| &pending.actions))
            .chain(&self.skills)
            .map(|event| (event.id, event.clone()))
            .collect::<BTreeMap<_, _>>();
        for pending in self.pending.values() {
            for (id, body) in &pending.arguments {
                if let Some(StoredEvent {
                    payload: EventPayload::ToolCall { tool, args, .. },
                    ..
                }) = selected.get_mut(id)
                {
                    if pending.wrapped {
                        *tool = "call_tool".into();
                    }
                    *args = body.clone();
                }
            }
        }
        let result = selected.into_values().collect::<Vec<_>>();
        if serde_json::to_vec(&result)?.len() > self.budget {
            return Err(Error::InvalidArgument(
                "agent startup facts exceed the context selection byte limit".into(),
            ));
        }
        Ok(result)
    }
}

impl PendingTool {
    fn restore(&mut self, path: &Path) -> Result<()> {
        while let Some(&id) = self.deferred.last() {
            let event = read_indexed_event(path, id)?;
            if let EventPayload::ToolCall { args, .. } = event.payload {
                self.arguments.push((id, args));
            } else {
                self.actions.push(event);
            }
            self.deferred.pop();
        }
        Ok(())
    }

    fn reserve(&mut self, id: u64, bytes: usize, total: &mut usize, budget: usize) -> bool {
        self.bytes += bytes;
        *total += bytes;
        // A large batch can briefly exceed the budget while replay passes its
        // proposals. Only look up overflow records if they still need recovery.
        if *total > budget {
            self.deferred.push(id);
            return false;
        }
        true
    }
}

#[cfg(test)]
pub(super) fn read_agent_events(
    path: &Path,
    agent: &str,
    max_bytes: usize,
) -> Result<Vec<StoredEvent>> {
    StartupCache::new(max_bytes).read(path, agent)
}

fn trim_snapshot_cache(
    other_bytes: usize,
    snapshots: &mut SnapshotCache,
    budget: usize,
) -> Result<()> {
    loop {
        let entry_bytes = snapshots
            .entries
            .values()
            .map(|snapshot| {
                let access_bytes = snapshot.accessed.checked_ilog10().unwrap_or(0) as usize + 1;
                json_array_bytes(2, snapshot.event_bytes + access_bytes)
            })
            .sum();
        let snapshot_bytes = json_array_bytes(snapshots.entries.len(), entry_bytes);
        let selected = json_array_bytes(3, other_bytes + snapshot_bytes);
        if selected <= budget {
            // Version key, Turn and two byte positions with JSON delimiters.
            snapshots.bound_evictions((budget - selected) / 112);
            return Ok(());
        }
        if !fits_without_snapshots(other_bytes, budget) || !snapshots.remove_oldest() {
            return Err(Error::InvalidArgument(
                "agent startup facts exceed the context selection byte limit".into(),
            ));
        }
    }
}

fn fits_without_snapshots(other_bytes: usize, budget: usize) -> bool {
    json_array_bytes(3, other_bytes + json_array_bytes(0, 0)) <= budget
}

fn json_array_bytes(entries: usize, content_bytes: usize) -> usize {
    content_bytes + entries.saturating_sub(1) + 2
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        EventPayload, EventStore, SnapshotCache, StartupCache, StoredEvent, trim_snapshot_cache,
    };
    use crate::context::runtime::FileSnapshot;

    fn start(turn: u64) -> EventPayload {
        EventPayload::TurnStarted {
            ts: String::new(),
            conversation: "main".into(),
            turn,
        }
    }

    #[test]
    fn deferred_call_retains_its_target_but_only_open_calls_restore_arguments() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let mut writer = EventStore::open(&path).unwrap();
        writer.append(start(1)).unwrap();
        let original = json!({"name":"remote_lookup","arguments":{"query":"private".repeat(128)}});
        let proposal = writer
            .append(EventPayload::ToolCall {
                ts: String::new(),
                conversation: "main".into(),
                turn: 1,
                index: 0,
                request_id: "req_1".into(),
                tool_call_id: "remote".into(),
                tool: "call_tool".into(),
                args: original,
            })
            .unwrap();
        let mut cache = StartupCache::new(4096);
        assert_eq!(proposal, cache.read(&path, "main").unwrap()[1]);
        let mut restored: StartupCache =
            serde_json::from_slice(&serde_json::to_vec(&cache).unwrap()).unwrap();
        assert_eq!(proposal, restored.read(&path, "main").unwrap()[1]);
        writer
            .append(EventPayload::ToolResult {
                ts: String::new(),
                conversation: "main".into(),
                turn: 1,
                tool_call_id: "remote".into(),
                status: "ok".into(),
                summary: String::new(),
                model_content: "done".into(),
                truncated: false,
                structured: None,
            })
            .unwrap();
        let events = restored.read(&path, "main").unwrap();
        assert!(
            matches!(&events[1].payload, EventPayload::ToolCall { tool,args, .. }
            if tool == "remote_lookup" && args.is_null())
        );
        assert!(
            !serde_json::to_string(&restored)
                .unwrap()
                .contains("private")
        );
        assert_eq!(events, StartupCache::new(4096).read(&path, "main").unwrap());
    }

    #[test]
    fn transient_overflow_releases_only_paired_actions_across_checkpoint_replay() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let mut writer = EventStore::open(&path).unwrap();
        let mut cache = StartupCache::new(4096);
        writer.append(start(1)).unwrap();
        for (index, id, size) in [(0, "large", 12_000), (1, "pending", 6_000)] {
            writer
                .append(EventPayload::ToolCall {
                    ts: String::new(),
                    conversation: "main".into(),
                    turn: 1,
                    index,
                    tool_call_id: id.into(),
                    request_id: "req_1".into(),
                    tool: "write_file".into(),
                    args: json!({"path": id, "content": "x".repeat(size)}),
                })
                .unwrap();
        }
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.tool_batch_submitted", "agent":"main", "turn":1,
                "request_id":"req_1", "origin":"model", "definitions":{"write_file":"reviewed"},
                "tool_call_ids":["large","pending"]
            })))
            .unwrap();
        for id in ["large", "pending"] {
            writer
                .append(EventPayload::Unknown(json!({
                    "kind":"runtime.tool_prepared", "agent":"main", "turn":1, "tool_call_id":id,
                    "args":{"path":id,"content":"y".repeat(6_000)},
                    "workspace":"project", "source_fingerprint":crate::util::fingerprint(&[crate::InputSource::User]).unwrap()
                })))
                .unwrap();
        }
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.tool_dispatched", "agent":"main", "turn":1, "tool_call_id":"large",
                "tool":"write_file"
            })))
            .unwrap();
        assert!(cache.read(&path, "main").is_err());
        let checkpoint = serde_json::to_vec(&cache).unwrap();
        let mut restored: StartupCache = serde_json::from_slice(&checkpoint).unwrap();
        let result = |id: &str| EventPayload::ToolResult {
            ts: String::new(),
            conversation: "main".into(),
            turn: 1,
            tool_call_id: id.into(),
            status: "error".into(),
            summary: String::new(),
            model_content: "z".repeat(32_000),
            truncated: false,
            structured: None,
        };
        writer.append(result("large")).unwrap();
        let cursor = super::ContextCursor {
            agent: "main".into(),
            ..Default::default()
        };
        // The other proposal and the prepared body are not file evidence.
        let workspace = restored
            .read_for_workspace(&path, "main", &cursor, "pending")
            .unwrap();
        assert!(matches!(workspace.as_slice(), [StoredEvent {
            payload: EventPayload::ToolCall { tool_call_id, args, .. }, ..
        }] if tool_call_id == "pending" && args["content"] == "x".repeat(6_000)));
        assert!(
            restored
                .read_for_workspace(&path, "main", &cursor, "large")
                .unwrap()
                .is_empty()
        );
        let selected = cache.read(&path, "main").unwrap();
        assert_eq!(selected, restored.read(&path, "main").unwrap());
        assert_eq!(
            selected,
            StartupCache::new(4096).read(&path, "main").unwrap()
        );
        assert!(
            matches!(&selected[1].payload, EventPayload::ToolCall { args, .. } if args.is_null())
        );
        assert!(
            matches!(&selected[2].payload, EventPayload::ToolCall { args, conversation, .. }
            if args["content"] == "x".repeat(6_000) && conversation == "main")
        );
        assert!(matches!(&selected[3].payload, EventPayload::Unknown(value)
            if value["tool_call_ids"] == json!(["large","pending"])
                && value["definitions"]["write_file"] == "reviewed"));
        assert!(matches!(&selected[4].payload, EventPayload::Unknown(value)
            if value["tool_call_id"] == "pending" && value["args"]["content"] == "y".repeat(6_000)));
        assert!(
            matches!(&selected[5].payload, EventPayload::ToolResult { status, .. } if status == "error")
        );
        assert_eq!(selected.len(), 6);
        writer.append(result("pending")).unwrap();
        cache.read(&path, "main").unwrap();
        assert!(serde_json::to_vec(&cache).unwrap().len() < 4096);
    }

    #[test]
    fn oversized_pending_arguments_are_released_at_the_next_turn() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("events.jsonl");
        let mut writer = EventStore::open(&path).unwrap();
        let mut cache = StartupCache::new(4096);
        writer.append(start(1)).unwrap();
        writer
            .append(EventPayload::ToolCall {
                ts: String::new(),
                conversation: "main".into(),
                turn: 1,
                tool_call_id: "write".into(),
                request_id: "req_1".into(),
                index: 0,
                tool: "write_file".into(),
                args: json!({"path":"file", "content":"x".repeat(20_000)}),
            })
            .unwrap();
        assert!(matches!(
            cache.read(&path, "main"),
            Err(crate::Error::InvalidArgument(_))
        ));
        let next = writer.append(start(2)).unwrap();
        let selected = cache.read(&path, "main").unwrap();
        assert_eq!(selected, [next]);
        assert_eq!(
            selected,
            StartupCache::new(4096).read(&path, "main").unwrap()
        );
    }

    #[test]
    fn evicted_pages_cannot_make_a_duplicate_edit_unique() {
        use crate::context::runtime::{
            AdmittedMessage, ContextCursor, MAX_CACHED_FILE_SNAPSHOTS, MessageOrigin,
        };
        use crate::context::{CanonicalMessage, MessageBlock, ToolResult};
        use crate::conversation::address::ConversationAddress;
        use crate::tool::builtin::common::FileScope;
        use crate::tool::builtin::test_helpers::stored_read_event;
        use crate::tool::builtin::{edit_file, read_file};

        for (count, first_line) in [
            (3, Some(1)),
            (3, Some(2)),
            (3, None),
            (MAX_CACHED_FILE_SNAPSHOTS + 1, Some(1)),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let scope = FileScope::Unprepared(dir.path());
            let owner = &ConversationAddress::MAIN;
            // With a default preview the second match is visible only in the end sample.
            let preview = format!("first\nsame\n{}same\n", "other\n".repeat(98));
            let original = if first_line.is_none() {
                preview.as_str()
            } else {
                "same\nsame\n"
            };
            std::fs::write(dir.path().join("a.txt"), original).unwrap();
            std::fs::write(dir.path().join("b.txt"), "same\nsame\n").unwrap();
            let mut startup = super::AgentStartup::new(1024 * 1024);
            let mut admitted = Vec::new();
            for index in 0..count {
                let id = index as u64 + 1;
                let file = if index + 1 == count { "b.txt" } else { "a.txt" };
                let line = if index == 0 { first_line } else { Some(2) };
                let args = match line {
                    Some(line) => json!({"path":file,"start_line":line,"limit":1,"reread":true}),
                    None => json!({"path":file}),
                };
                let read = read_file(
                    &args,
                    scope,
                    owner,
                    &[],
                    id,
                    &crate::RuntimeLimits::default(),
                    &|| false,
                );
                assert_eq!("ok", read.status);
                let mut event =
                    stored_read_event(id, &read.model_content, read.structured.unwrap());
                if let EventPayload::ToolResult { truncated, .. } = &mut event.payload {
                    *truncated = read.truncated;
                }
                startup.snapshots.observe_result(&mut event, true).unwrap();
                admitted.push(AdmittedMessage {
                    turn: 1,
                    origin: MessageOrigin::ToolResults,
                    instructions: None,
                    admitted_at: id,
                    message: CanonicalMessage::user(vec![MessageBlock::ToolResult(ToolResult {
                        tool_call_id: format!("tool_{id}"),
                        status: read.status,
                        summary: read.summary,
                        // A shortened preview keeps its original byte bounds only.
                        model_content: if line.is_none() {
                            "[shortened]".into()
                        } else {
                            read.model_content
                        },
                        structured: None,
                        truncated: read.truncated,
                    })]),
                });
            }
            let mut cursor = ContextCursor {
                admitted: admitted.into(),
                ..ContextCursor::default()
            };
            cursor.index_prepared_results(true);
            let edit = |path, events: &[StoredEvent]| {
                edit_file(
                    &json!({"path":path,"old_text":"same","new_text":"changed"}),
                    scope,
                    owner,
                    events,
                    crate::WorkspaceIoLimits::default().text_bytes,
                    &|| false,
                )
            };
            if first_line.is_none() {
                let events = startup.workspace_events(dir.path(), &cursor, "").unwrap();
                assert_eq!("error", edit("a.txt", &events).status);
            }
            if count == 3 {
                // Fit two pages and their selection metadata, but not a third.
                startup.budget = startup.snapshots.entries[&3].event_bytes * 2 + 256;
            }
            let events = startup.workspace_events(dir.path(), &cursor, "").unwrap();
            assert_eq!(count - 1, events.len());
            assert_eq!(2, events[0].id);
            let mut restored: super::AgentStartup =
                serde_json::from_slice(&serde_json::to_vec(&startup).unwrap()).unwrap();
            assert_eq!(
                events,
                restored.workspace_events(dir.path(), &cursor, "").unwrap()
            );
            if first_line != Some(2) {
                assert_eq!("error", edit("a.txt", &events).status);
                assert_eq!(
                    original,
                    std::fs::read_to_string(dir.path().join("a.txt")).unwrap()
                );
            } else {
                // Rereading the same page still locates just the second occurrence.
                assert_eq!("ok", edit("a.txt", &events).status);
                assert_eq!(
                    "same\nchanged\n",
                    std::fs::read_to_string(dir.path().join("a.txt")).unwrap()
                );
            }
            assert_eq!("ok", edit("b.txt", &events).status);
            assert_eq!(
                "same\nchanged\n",
                std::fs::read_to_string(dir.path().join("b.txt")).unwrap()
            );
        }
    }

    #[test]
    fn snapshot_budget_matches_the_encoded_selection_at_the_eviction_boundary() {
        let event = StoredEvent {
            id: 99,
            payload: EventPayload::Unknown(json!({"text":"a\\b\n文"})),
        };
        let accessed = 1000;
        let current = [&event];
        let skills = [&event];
        let exact_size = serde_json::to_vec(&(current, skills, [(accessed, &event)]))
            .unwrap()
            .len();
        let other_bytes = serde_json::to_vec(&current).unwrap().len()
            + serde_json::to_vec(&skills).unwrap().len();
        let mut snapshots = SnapshotCache::default();
        snapshots.entries.insert(
            event.id,
            FileSnapshot {
                accessed,
                version: None,
                event_bytes: serde_json::to_vec(&event).unwrap().len(),
                event,
            },
        );
        trim_snapshot_cache(other_bytes, &mut snapshots, exact_size).unwrap();
        assert_eq!(1, snapshots.entries.len());
        trim_snapshot_cache(other_bytes, &mut snapshots, exact_size - 1).unwrap();
        assert!(snapshots.entries.is_empty());
    }
}
