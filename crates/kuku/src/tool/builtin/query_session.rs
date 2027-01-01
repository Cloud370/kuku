use std::path::Path;

use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::WorkspaceIoLimits;
use crate::context::revert::{RewindVisibility, event_owner_with};
use crate::conversation::address::ConversationAddress;
use crate::event::store::SKILL_CATALOG_CHUNK;
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::tool::ToolResultEnvelope;

use super::common::{
    FileCancellation, ScanDeadline, charge_entry, ensure_active, file_read_error, is_io_limit,
    optional_positive_usize,
};

mod page;
mod preview;
mod receipts;

const MAX_RESULT_BYTES: usize = 8_000;
const MAX_EVENT_BYTES: usize = 600;
const DEFAULT_LIMIT: usize = 20;
const MAX_TERMS: usize = 8;
const MAX_TERM_BYTES: usize = 160;

pub(crate) fn query_session_definition() -> crate::tool::ToolDefinition {
    crate::tool::ToolDefinition {
        name: "query_session".to_string(),
        description: "Look up missing evidence in this Session, including compacted history. Search for distinctive phrases or omit search to browse recent messages. For a final decision, check later user messages without the old keywords if needed. Page with next_before or apply each resume entry separately. An incomplete scan can miss evidence.".to_string(),
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "search": { "type": ["string","array"], "items":{"type":"string"}, "minItems":1,"maxItems":MAX_TERMS, "description": "One case-insensitive phrase or up to 8 alternatives (160 encoded bytes each). Group independent lookups in one array." },
                "view":{"type":"string","enum":["dialogue","user","assistant","agent","tools"],"description":"Default dialogue searches human and assistant text. Use user for human input, agent for incoming Agent messages, tools for calls and receipts."},
                "event_id": { "type": "integer", "minimum": 1, "description": "Read the original by returned event_id. Omit search." },
                "offset": { "type": "integer", "minimum": 0, "description": "With event_id, use the excerpt's offset, next_offset to continue, or 0 for the beginning (UTF-8 bytes)." },
                "kind": { "type": "string", "description": "Diagnostics only. Exact event type such as tool.result or model.response, instead of view." },
                "conversation": { "type": "string", "description": "Agent address owning the history. Defaults to the current Agent." },
                "before": { "type": "integer", "minimum": 0, "description": "Older than this event ID. Use next_before to page back." },
                "after": { "type": "integer", "minimum": 0, "description": "Newer than this event ID." },
                "limit": { "type": "integer", "minimum": 1, "description": "Maximum items across phrases (default 20)." },
                "skip_rolled_back": { "type": "boolean", "default": true }
            }
        }),
        read_only: true,
        risk: "read".to_string(),
    }
}

pub(crate) fn query_session(
    args: &Value,
    events_path: &Path,
    agent: &str,
    history_before: Option<u64>,
    current_input: Option<u64>,
    limits: WorkspaceIoLimits,
    cancelled: &FileCancellation<'_>,
) -> ToolResultEnvelope {
    let filters = match QueryFilters::new(args, agent, history_before) {
        Ok(filters) => filters,
        Err(error) => return error,
    };
    match run_query(&filters, current_input, events_path, limits, cancelled) {
        Ok(matches) => matches.render(&filters),
        Err(crate::Error::Io(error)) => file_read_error(Path::new("Session journal"), error),
        Err(e) => ToolResultEnvelope::error("query_session failed", e.to_string()),
    }
}

fn run_query(
    filters: &QueryFilters<'_>,
    current_input: Option<u64>,
    events_path: &Path,
    limits: WorkspaceIoLimits,
    cancelled: &FileCancellation<'_>,
) -> Result<page::Matches, crate::error::Error> {
    ensure_active(cancelled)?;
    let mut result = page::Matches::new(filters);
    if filters
        .before
        .is_some_and(|id| id <= filters.after.saturating_add(1))
    {
        return Ok(result);
    }
    let deadline = ScanDeadline::new(limits.scan_timeout_ms);
    let mut entries_left = limits.scan_entries;
    let history = EventStore::query_history_marks(events_path, filters.kind.is_some())?;
    let visibility = RewindVisibility::new(&history.controls);
    let mut receipts = receipts::Receipts::default();
    let mut last_scanned = None;
    EventStore::visit_committed_before(events_path, filters.before, |event| {
        // Only resolve the names of pending receipts beyond the requested lower bound.
        if event.id <= filters.after && receipts.is_empty() {
            return Ok(false);
        }
        if let Err(error) = deadline
            .check()
            .and_then(|()| charge_entry(&mut entries_left, cancelled))
        {
            if !is_io_limit(&error) {
                return Err(error.into());
            }
            result.interrupt(error.to_string(), last_scanned);
            return Ok(false);
        }
        let owner = event_owner_with(&event, |turn| {
            history.turn_owners.get(&turn).map(String::as_str)
        });
        if filters.in_conversation(&event.payload, owner)
            && (!filters.skip_rolled_back || visibility.includes(&event, owner))
            && event.payload.kind_name() != SKILL_CATALOG_CHUNK
        {
            // A keyword in the caller's current question must not crowd out its answer.
            if Some(event.id) == current_input
                && filters.kind.is_none()
                && !filters.terms.is_empty()
                && filters.accepts(View::User)
                && let EventPayload::MessageUser { text, .. } = &event.payload
            {
                result.note_current_input(event.id, text, filters);
            } else {
                receipts.observe(&event, filters, &mut result);
            }
        }
        if receipts.is_empty() {
            last_scanned = Some(event.id);
        }
        Ok(!result.full())
    })?;
    receipts.finish(&mut result);
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum View {
    Dialogue,
    User,
    Assistant,
    Agent,
    Tools,
}

struct Term<'a> {
    literal: &'a str,
    pattern: Regex,
}

struct QueryFilters<'a> {
    kind: Option<&'a str>,
    conversation: &'a str,
    view: Option<View>,
    terms: Vec<Term<'a>>,
    event_id: Option<u64>,
    offset: Option<usize>,
    skip_rolled_back: bool,
    before: Option<u64>,
    after: u64,
    limit: usize,
}

fn invalid(reason: impl Into<String>) -> ToolResultEnvelope {
    ToolResultEnvelope::error("invalid session query", reason)
}

impl<'a> QueryFilters<'a> {
    fn new(
        args: &'a Value,
        agent: &'a str,
        history_before: Option<u64>,
    ) -> Result<Self, ToolResultEnvelope> {
        for field in ["before", "after", "event_id", "offset"] {
            if args.get(field).is_some_and(|value| !value.is_u64()) {
                return Err(invalid(format!("{field} must be a non-negative integer")));
            }
        }
        let event_id = args["event_id"].as_u64();
        if event_id == Some(0) || (args.get("offset").is_some() && event_id.is_none()) {
            return Err(invalid(
                "pass a positive event_id to read a single message at an offset",
            ));
        }
        if event_id.is_some() && args.get("search").is_some() {
            return Err(invalid(
                "omit search with event_id. Use the excerpt's offset to start there.",
            ));
        }
        let mut before = args["before"]
            .as_u64()
            .into_iter()
            .chain(history_before)
            .min();
        let mut after = args["after"].as_u64().unwrap_or_default();
        if let Some(id) = event_id {
            after = after.max(id - 1);
            if let Some(end) = id.checked_add(1) {
                before = Some(before.map_or(end, |b| b.min(end)));
            }
        }
        let kind = args["kind"].as_str();
        let view = args
            .get("view")
            .map(|value| {
                View::deserialize(value)
                    .map_err(|_| invalid("choose view: dialogue, user, assistant, agent or tools"))
            })
            .transpose()?;
        if kind.is_some() && view.is_some() {
            return Err(invalid("use view or an exact kind, not both"));
        }
        match kind {
            Some("user" | "MessageUser") => {
                return Err(invalid("use view=\"user\" for human messages"));
            }
            Some("assistant" | "message.assistant") => {
                return Err(invalid("use view=\"assistant\" for assistant text"));
            }
            Some("agent" | "dialogue" | "tools") => {
                return Err(invalid("use view for dialogue, agent or tools"));
            }
            Some("") => return Err(invalid("omit kind or use an exact event type")),
            _ => {}
        }
        let values = match args.get("search") {
            None => &[][..],
            Some(Value::Array(list)) if (1..=MAX_TERMS).contains(&list.len()) => list.as_slice(),
            Some(v @ Value::String(_)) => std::slice::from_ref(v),
            _ => {
                return Err(invalid(
                    "search takes a phrase or an array of 1 to 8 phrases",
                ));
            }
        };
        let mut terms: Vec<Term<'_>> = Vec::new();
        for value in values {
            let literal = value
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| invalid("use non-empty phrases or omit search to browse"))?;
            if literal.len() > MAX_TERM_BYTES || value.to_string().len() > MAX_TERM_BYTES + 2 {
                return Err(invalid(
                    "use a shorter distinctive phrase (up to 160 encoded bytes)",
                ));
            }
            if terms.iter().any(|t| t.literal == literal) {
                continue;
            }
            let pattern = RegexBuilder::new(&regex::escape(literal))
                .case_insensitive(true)
                .build()
                .map_err(|_| invalid("use a shorter literal search"))?;
            terms.push(Term { literal, pattern });
        }
        Ok(Self {
            kind,
            view,
            terms,
            event_id,
            before,
            after,
            conversation: args["conversation"].as_str().unwrap_or(agent),
            offset: args["offset"]
                .as_u64()
                .map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
            skip_rolled_back: args["skip_rolled_back"].as_bool().unwrap_or(true),
            limit: optional_positive_usize(args, "limit")?.unwrap_or(DEFAULT_LIMIT),
        })
    }

    fn accepts(&self, view: View) -> bool {
        self.view == Some(view)
            || (self.view.is_none() && self.event_id.is_some())
            || (matches!(self.view, None | Some(View::Dialogue))
                && matches!(view, View::User | View::Assistant))
    }

    fn in_conversation(&self, payload: &EventPayload, owner: Option<&str>) -> bool {
        match payload {
            EventPayload::SessionCreated { .. } => {
                self.conversation == ConversationAddress::MAIN.as_str()
            }
            EventPayload::Unknown(_) => self.kind.is_some() && owner == Some(self.conversation),
            _ => owner == Some(self.conversation),
        }
    }
}

#[cfg(test)]
#[path = "query_session/tests.rs"]
mod tests;
