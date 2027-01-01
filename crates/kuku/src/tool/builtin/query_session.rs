use std::collections::{HashMap, VecDeque};
use std::path::Path;

use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use crate::WorkspaceIoLimits;
use crate::context::revert::{RewindVisibility, event_owner_with};
use crate::conversation::address::ConversationAddress;
use crate::event::history::event_turn;
use crate::event::store::{HistoryMarks, SKILL_CATALOG_CHUNK};
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::tool::ToolResultEnvelope;

use super::common::{
    FileCancellation, ScanDeadline, charge_entry, ensure_active, file_read_error, is_io_limit,
    optional_positive_usize,
};

mod preview;

const MAX_RESULT_BYTES: usize = 8_000;
const MAX_EVENT_BYTES: usize = 600;
const RESULT_METADATA_BYTES: usize = 512;
const DEFAULT_LIMIT: usize = 20;

pub(crate) fn query_session_definition() -> crate::tool::ToolDefinition {
    crate::tool::ToolDefinition {
        name: "query_session".to_string(),
        description: "Search Session history, including compacted turns. Expand an excerpt with event_id and the same search. Use next_offset as offset for more text, next_before as before for older events. Check scan_complete for gaps.".to_string(),
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "search": { "type": "string", "description": "Case-insensitive literal. Excerpts show the first text match." },
                "event_id": { "type": "integer", "minimum": 1, "description": "Read one visible event by id." },
                "offset": { "type": "integer", "minimum": 0, "description": "UTF-8 byte offset within that event's text. Use 0 for the beginning." },
                "kind": { "type": "string", "description": "Filter by event kind" },
                "conversation": { "type": "string", "description": "Filter by Agent address" },
                "before": { "type": "integer", "minimum": 0, "description": "Only events with ID below this value (exclusive)" },
                "after": { "type": "integer", "minimum": 0, "description": "Only events with ID above this value (exclusive)" },
                "from_turn": { "type": "integer", "minimum": 0, "description": "Start from N turns ago (0 = most recent)" },
                "to_turn": { "type": "integer", "minimum": 0, "description": "Up to N turns ago (inclusive)" },
                "limit": { "type": "integer", "minimum": 1, "description": "Max events to return (default 20)" },
                "skip_rolled_back": { "type": "boolean", "description": "Skip events in rolled-back turns (default: true)", "default": true }
            }
        }),
        read_only: true,
        risk: "read".to_string(),
    }
}

pub(crate) fn query_session(
    args: &Value,
    events_path: &Path,
    limits: WorkspaceIoLimits,
    cancelled: &FileCancellation<'_>,
) -> ToolResultEnvelope {
    let filters = match QueryFilters::new(args) {
        Ok(filters) => filters,
        Err(error) => return error,
    };
    match run_query(filters, events_path, limits, cancelled) {
        Ok(matches) => matches.render(),
        Err(crate::Error::Io(error)) => file_read_error(Path::new("Session journal"), error),
        Err(e) => ToolResultEnvelope::error(
            format!("query_session failed: {e}"),
            format!("error querying session: {e}"),
        ),
    }
}

fn run_query(
    filters: QueryFilters<'_>,
    events_path: &Path,
    limits: WorkspaceIoLimits,
    cancelled: &FileCancellation<'_>,
) -> Result<Matches, crate::error::Error> {
    ensure_active(cancelled)?;
    if filters
        .before
        .is_some_and(|id| id <= filters.after.saturating_add(1))
    {
        return Ok(Matches::default());
    }
    let deadline = ScanDeadline::new(limits.scan_timeout_ms);
    let mut entries_left = limits.scan_entries;
    let history = if filters.skip_rolled_back || filters.conversation.is_some() {
        EventStore::query_history_marks(events_path, filters.conversation.is_some())?
    } else {
        HistoryMarks::default()
    };
    let visibility = RewindVisibility::new(&history.controls);
    let check_visibility = filters.skip_rolled_back && !history.controls.is_empty();
    let mut result = Matches::default();
    // Relative Turn numbers count from the visible head, even on later pages.
    let relative_turns = filters.from_turn != 0 || filters.to_turn.is_some();
    let start = if relative_turns { None } else { filters.before };
    let mut last_scanned = None;
    let mut turns = RelativeTurns::default();

    EventStore::visit_committed_before(events_path, start, |event| {
        if event.id <= filters.after {
            return Ok(false);
        }
        if let Err(error) = deadline
            .check()
            .and_then(|()| charge_entry(&mut entries_left, cancelled))
        {
            if !is_io_limit(&error) {
                return Err(error.into());
            }
            result.scan_limit = Some(error.to_string());
            result.next_before = last_scanned;
            return Ok(false);
        }
        let in_range = filters.before.is_none_or(|id| event.id < id);
        let previous = last_scanned;
        if in_range {
            last_scanned = Some(event.id);
        }
        let owner = if check_visibility || filters.conversation.is_some() {
            event_owner_with(&event, |turn| {
                history.turn_owners.get(&turn).map(String::as_str)
            })
        } else {
            None
        };
        if check_visibility && !visibility.includes(&event, owner) {
            return Ok(true);
        }
        if !filters.in_conversation(&event.payload, owner) {
            return Ok(true);
        }
        if relative_turns {
            // Rewinding the first admitted message leaves its preceding start
            // visible. That marker alone must not displace the last visible Turn.
            if check_visibility
                && let EventPayload::TurnStarted {
                    conversation, turn, ..
                } = &event.payload
                && !turns.open.contains_key(turn)
                && visibility
                    .hidden_start(conversation, event.id.saturating_add(1))
                    .is_some()
            {
                return Ok(true);
            }
            turns.observe(&event.payload, filters.to_turn);
        }
        if in_range
            && turns.current >= filters.from_turn
            && filters
                .to_turn
                .is_none_or(|maximum| turns.current <= maximum)
            && filters.includes_kind(event.payload.kind_name())
            && !result.push(&event, &filters)
        {
            // This match belongs to the next page. Skip only events already consumed.
            result.next_before = previous;
            return Ok(false);
        }
        Ok(!turns.finished(filters.to_turn))
    })?;
    Ok(result)
}

#[derive(Default)]
struct RelativeTurns {
    open: HashMap<u64, u64>,
    next: u64,
    current: u64,
}

impl RelativeTurns {
    fn observe(&mut self, payload: &EventPayload, maximum: Option<u64>) {
        // Only conversation events establish a Turn. Internal records can carry
        // unrelated Turn IDs (for example, a Job's originating Turn).
        let Some(id) = event_turn(payload) else {
            return;
        };
        // Scanning backwards, the latest visible event ranks a Turn even if it
        // hasn't settled. Other Agents' events can interleave before its start.
        if let Some(&rank) = self.open.get(&id) {
            self.current = rank;
        } else {
            self.current = self.next;
            if maximum.is_some_and(|last| self.next > last) {
                return;
            }
            self.open.insert(id, self.next);
            self.next += 1;
        }
        if matches!(payload, EventPayload::TurnStarted { .. }) {
            self.open.remove(&id);
        }
    }

    fn finished(&self, maximum: Option<u64>) -> bool {
        maximum.is_some_and(|last| self.next > last) && self.open.is_empty()
    }
}

struct QueryFilters<'a> {
    kind: Option<&'a str>,
    conversation: Option<&'a str>,
    search: Option<Regex>,
    event_id: Option<u64>,
    offset: Option<usize>,
    skip_rolled_back: bool,
    before: Option<u64>,
    after: u64,
    from_turn: u64,
    to_turn: Option<u64>,
    limit: usize,
}

impl<'a> QueryFilters<'a> {
    fn new(args: &'a Value) -> Result<Self, ToolResultEnvelope> {
        for field in [
            "before",
            "after",
            "from_turn",
            "to_turn",
            "event_id",
            "offset",
        ] {
            if args.get(field).is_some_and(|value| !value.is_u64()) {
                return Err(ToolResultEnvelope::error(
                    "invalid session query bound",
                    format!("{field} must be a non-negative integer"),
                ));
            }
        }
        let event_id = args["event_id"].as_u64();
        if event_id == Some(0) || (args.get("offset").is_some() && event_id.is_none()) {
            return Err(ToolResultEnvelope::error(
                "invalid session event selection",
                "pass a positive event_id to read a single event at an offset",
            ));
        }
        // Intersect with existing bounds so exact reads use the same visibility and scan rules.
        let mut before = args["before"].as_u64();
        let mut after = args["after"].as_u64().unwrap_or_default();
        if let Some(id) = event_id {
            after = after.max(id - 1);
            if let Some(end) = id.checked_add(1) {
                before = Some(before.map_or(end, |b| b.min(end)));
            }
        }
        let search = args["search"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|s| {
                RegexBuilder::new(&regex::escape(s))
                    .case_insensitive(true)
                    .build()
            })
            .transpose()
            .map_err(|_| {
                ToolResultEnvelope::error("invalid search", "use a shorter literal search")
            })?;
        Ok(Self {
            kind: args["kind"].as_str(),
            conversation: args["conversation"].as_str(),
            search,
            event_id,
            offset: args["offset"]
                .as_u64()
                .map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
            skip_rolled_back: args["skip_rolled_back"].as_bool().unwrap_or(true),
            before,
            after,
            from_turn: args["from_turn"].as_u64().unwrap_or_default(),
            to_turn: args["to_turn"].as_u64(),
            limit: optional_positive_usize(args, "limit")?.unwrap_or(DEFAULT_LIMIT),
        })
    }

    fn in_conversation(&self, payload: &EventPayload, owner: Option<&str>) -> bool {
        self.conversation.is_none_or(|conversation| match payload {
            EventPayload::SessionCreated { .. } => {
                conversation == ConversationAddress::MAIN.as_str()
            }
            // Internal runtime operations affect visibility, but only settlements
            // belong to the conversation returned by a scoped query.
            EventPayload::Unknown(_) => payload
                .completed_turn()
                .is_some_and(|(agent, _)| agent == conversation),
            _ => owner == Some(conversation),
        })
    }

    fn includes_kind(&self, kind: &str) -> bool {
        if kind == SKILL_CATALOG_CHUNK {
            return false;
        }
        self.kind
            .map_or(kind != "context.skills", |filter| kind == filter)
    }
}

#[derive(Default)]
struct Matches {
    entries: VecDeque<Value>,
    size: usize,
    next_before: Option<u64>,
    abbreviated: bool,
    scan_limit: Option<String>,
}

impl Matches {
    fn push(&mut self, event: &StoredEvent, filters: &QueryFilters<'_>) -> bool {
        let Some((event, bytes)) = preview::format_event(event, filters) else {
            return true;
        };
        if self.entries.len() == filters.limit
            || self.size + bytes + 1 > MAX_RESULT_BYTES - RESULT_METADATA_BYTES
        {
            return false;
        }
        self.abbreviated |= event["abbreviated"] == true;
        self.entries.push_front(event);
        self.size += bytes + 1;
        true
    }

    fn render(self) -> ToolResultEnvelope {
        let returned = self.entries.len();
        let truncated = self.next_before.is_some() || self.abbreviated || self.scan_limit.is_some();
        let output = json!({
            "events": self.entries,
            "has_more": self.next_before.is_some(),
            "next_before": self.next_before,
            "scan_complete": self.scan_limit.is_none(),
            "scan_limit": self.scan_limit,
        });
        let summary = format!("{returned} events returned");
        let text = output.to_string();
        if truncated {
            ToolResultEnvelope::ok_truncated(summary, text, output)
        } else {
            ToolResultEnvelope::ok(summary, text, output)
        }
    }
}

#[cfg(test)]
#[path = "query_session/tests.rs"]
mod tests;
