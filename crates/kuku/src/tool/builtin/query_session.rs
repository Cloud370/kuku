use std::collections::{HashMap, VecDeque};
use std::path::Path;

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

const MAX_RESULT_BYTES: usize = 8_000;
const MAX_EVENT_BYTES: usize = 600;
const RESULT_METADATA_BYTES: usize = 512;
const DEFAULT_LIMIT: usize = 20;

pub(crate) fn query_session_definition() -> crate::tool::ToolDefinition {
    crate::tool::ToolDefinition {
        name: "query_session".to_string(),
        description: "Find recent Session events in chronological order. When has_more, pass next_before as before for older events. Check scan_complete for scan limits.".to_string(),
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "search": { "type": "string", "description": "Text to search for in event content" },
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
            && filters.matches(&event.payload)
            && (result.entries.len() == filters.limit || !result.push(&event))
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
    search: Option<String>,
    skip_rolled_back: bool,
    before: Option<u64>,
    after: u64,
    from_turn: u64,
    to_turn: Option<u64>,
    limit: usize,
}

impl<'a> QueryFilters<'a> {
    fn new(args: &'a Value) -> Result<Self, ToolResultEnvelope> {
        for field in ["before", "after", "from_turn", "to_turn"] {
            if args.get(field).is_some_and(|value| !value.is_u64()) {
                return Err(ToolResultEnvelope::error(
                    "invalid session query bound",
                    format!("{field} must be a non-negative integer"),
                ));
            }
        }
        Ok(Self {
            kind: args["kind"].as_str(),
            conversation: args["conversation"].as_str(),
            search: args["search"].as_str().map(str::to_lowercase),
            skip_rolled_back: args["skip_rolled_back"].as_bool().unwrap_or(true),
            before: args["before"].as_u64(),
            after: args["after"].as_u64().unwrap_or_default(),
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

    fn matches(&self, payload: &EventPayload) -> bool {
        let kind = payload.kind_name();
        if kind == SKILL_CATALOG_CHUNK {
            return false;
        }
        self.kind.map_or(
            !matches!(payload, EventPayload::ContextSkills { .. }),
            |filter| kind == filter,
        ) && self.search.as_ref().is_none_or(|query| {
            let mut encoded = serde_json::to_string(payload).unwrap_or_default();
            if encoded.is_ascii() {
                encoded.make_ascii_lowercase();
                encoded.contains(query)
            } else {
                encoded.to_lowercase().contains(query)
            }
        })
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
    fn push(&mut self, event: &StoredEvent) -> bool {
        let (event, bytes) = format_event(event);
        if self.size + bytes + 1 > MAX_RESULT_BYTES - RESULT_METADATA_BYTES {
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

fn format_event(event: &StoredEvent) -> (Value, usize) {
    let kind = event.payload.kind_name();
    let mut body = match serde_json::to_value(&event.payload) {
        Ok(Value::Object(fields)) => Value::Object(fields),
        _ => json!({}),
    };
    body["id"] = json!(event.id);
    body["kind"] = json!(kind);
    let bytes = body.to_string().len();
    if bytes <= MAX_EVENT_BYTES {
        return (body, bytes);
    }

    let kind = if serde_json::to_string(kind).expect("kind is a string").len() <= 256 {
        kind
    } else {
        &kind[..kind.floor_char_boundary(80)]
    };
    let mut preview = json!({"id": event.id, "kind": kind, "abbreviated": true});
    if let Some((address, turn)) = event.payload.completed_turn()
        && address.len() <= 256
    {
        let record = &body["record"];
        let mut settlement = preview.clone();
        settlement["record"] = json!({
            "operation": record["operation"], "address": address, "turn": turn,
            "status": record["status"]
        });
        let bytes = settlement.to_string().len();
        if bytes <= MAX_EVENT_BYTES {
            return (settlement, bytes);
        }
    }
    for field in ["turn", "tool_call_id"] {
        if let Some(value) = body
            .get(field)
            .or_else(|| body["record"].get(field))
            .filter(|value| value.is_u64() || value.as_str().is_some_and(|text| text.len() <= 256))
        {
            preview[field] = value.clone();
            if preview.to_string().len() > MAX_EVENT_BYTES {
                preview
                    .as_object_mut()
                    .expect("event preview is an object")
                    .remove(field);
            }
        }
    }
    if matches!(event.payload, EventPayload::MessageUser { .. }) {
        // Never show an abbreviated input body without its author and recipient.
        let mut message = preview.clone();
        message["conversation"] = body["conversation"].take();
        message["source"] = body["source"].take();
        let bytes = message.to_string().len();
        if bytes > MAX_EVENT_BYTES {
            let bytes = preview.to_string().len();
            return (preview, bytes);
        }
        preview = message;
    }
    if let Some((field, content)) = ["text", "model_content", "summary", "content"]
        .into_iter()
        .find_map(|field| body[field].as_str().map(|text| (field, text)))
    {
        let mut end = content.floor_char_boundary(400);
        loop {
            preview[field] = json!(&content[..end]);
            let bytes = preview.to_string().len();
            if bytes <= MAX_EVENT_BYTES {
                return (preview, bytes);
            }
            if end == 0 {
                preview
                    .as_object_mut()
                    .expect("event preview is an object")
                    .remove(field);
                break;
            }
            end = content.floor_char_boundary(end.saturating_sub(bytes - MAX_EVENT_BYTES));
        }
    }
    let bytes = preview.to_string().len();
    (preview, bytes)
}

#[cfg(test)]
#[path = "query_session/tests.rs"]
mod tests;
