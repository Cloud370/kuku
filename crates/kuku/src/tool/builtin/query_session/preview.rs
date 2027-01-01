use std::borrow::Cow;

use serde_json::{Value, json};

use super::{
    EventPayload, MAX_EVENT_BYTES, MAX_RESULT_BYTES, QueryFilters, RESULT_METADATA_BYTES,
    StoredEvent,
};

const EXCERPT_BYTES: usize = 400;
const TEXT_FIELDS: [&str; 4] = ["text", "model_content", "summary", "content"];

pub(super) fn format_event(
    event: &StoredEvent,
    filters: &QueryFilters<'_>,
) -> Option<(Value, usize)> {
    let kind = event.payload.kind_name();
    // Runtime records may contain a large nested replay. Borrow it until it matches.
    let body = match &event.payload {
        EventPayload::Unknown(value @ Value::Object(_)) => Cow::Borrowed(value),
        EventPayload::Unknown(_) => return None,
        payload => Cow::Owned(serde_json::to_value(payload).ok()?),
    };
    let mut field = TEXT_FIELDS.into_iter().find(|key| body[*key].is_string());
    let mut hit = 0..0;
    if let Some(search) = &filters.search {
        // Search decoded text first so quotes, backslashes and line breaks are literal.
        if let Some((key, found)) = TEXT_FIELDS
            .into_iter()
            .find_map(|key| search.find(body[key].as_str()?).map(|m| (key, m.range())))
        {
            field = Some(key);
            hit = found;
        } else if !search.is_match(&body.to_string()) {
            return None;
        }
    }
    let limit = if filters.event_id.is_some() {
        MAX_RESULT_BYTES - RESULT_METADATA_BYTES - 1
    } else {
        MAX_EVENT_BYTES
    };
    let mut body = body.into_owned();
    body["id"] = json!(event.id);
    body["kind"] = json!(kind);
    if filters.offset.unwrap_or_default() == 0
        && field
            .and_then(|key| body[key].as_str())
            .is_none_or(|s| s.len() <= limit)
    {
        let bytes = body.to_string().len();
        if bytes <= limit {
            return Some((body, bytes));
        }
    }

    let mut preview = metadata(event, &mut body);
    if let Some(key) = field
        && let Some(content) = body[key].as_str()
        && (!matches!(event.payload, EventPayload::MessageUser { .. })
            || preview.get("source").is_some())
    {
        add_excerpt(&mut preview, key, content, hit, filters.offset, limit);
    }
    let bytes = preview.to_string().len();
    Some((preview, bytes))
}

fn metadata(event: &StoredEvent, body: &mut Value) -> Value {
    let kind = event.payload.kind_name();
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
            return settlement;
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
            return preview;
        }
        preview = message;
    }
    preview
}

// Count bytes as serialized by serde_json, including escapes but excluding quotes.
fn encoded_len(c: char) -> usize {
    match c {
        '"' | '\\' | '\n' | '\r' | '\t' | '\x08' | '\x0c' => 2,
        '\x00'..='\x1f' => 6,
        _ => c.len_utf8(),
    }
}

fn take_bytes(chars: impl Iterator<Item = char>, mut budget: usize) -> usize {
    chars
        .map_while(|c| {
            budget = budget.checked_sub(encoded_len(c))?;
            Some(c.len_utf8())
        })
        .sum()
}

fn add_excerpt(
    preview: &mut Value,
    field: &str,
    text: &str,
    hit: std::ops::Range<usize>,
    offset: Option<usize>,
    limit: usize,
) {
    // Reserve the widest possible cursors before allocating space to the text itself.
    let mut result = preview.clone();
    result[field] = json!("");
    result["total_bytes"] = json!(text.len());
    result["offset"] = json!(text.len());
    result["next_offset"] = json!(text.len());
    let mut room = limit.saturating_sub(result.to_string().len());
    if limit == MAX_EVENT_BYTES {
        room = room.min(EXCERPT_BYTES);
    }
    let mut start = offset.map_or_else(
        || {
            // Preserve the match before spending up to a quarter of the preview on its left context.
            let cost = text[hit.clone()].chars().take(room).map(encoded_len).sum();
            let left = take_bytes(
                text[..hit.start].chars().rev(),
                (room / 4).min(room.saturating_sub(cost)),
            );
            hit.start - left
        },
        |n| text.floor_char_boundary(n),
    );
    let end = start + take_bytes(text[start..].chars(), room);
    // Near the end, use any spare space for context before the hit. Explicit
    // cursors must stay fixed so successive reads never overlap.
    if offset.is_none() && start > 0 && end == text.len() {
        start = end - take_bytes(text.chars().rev(), room);
    }
    if room == 0 || (start == end && start < text.len()) {
        return;
    }
    result[field] = json!(&text[start..end]);
    result["offset"] = json!(start);
    if end < text.len() {
        result["next_offset"] = json!(end);
    } else {
        result
            .as_object_mut()
            .expect("preview is an object")
            .remove("next_offset");
    }
    *preview = result;
}
