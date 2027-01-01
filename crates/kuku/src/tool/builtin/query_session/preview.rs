use std::borrow::Cow;
use std::ops::Range;

use serde_json::{Value, json};

use super::{EventPayload, MAX_EVENT_BYTES, MAX_RESULT_BYTES, QueryFilters, StoredEvent, View};
use crate::InputSource;
use crate::context::replay::delivered_answer;
use crate::event::ModelStopReason;

pub(super) struct Hit {
    pub term: usize,
    pub item: Value,
}

pub(super) fn project(event: &StoredEvent, f: &QueryFilters<'_>) -> Vec<Hit> {
    let id = event.id;
    let payload = &event.payload;
    if let Some(kind) = f.kind {
        if kind != payload.kind_name() {
            return Vec::new();
        }
        return diagnostic(event, kind, f);
    }
    match payload {
        EventPayload::MessageUser { text, source, .. } => {
            let mut item = match source {
                InputSource::User | InputSource::QuestionReply { .. } if f.accepts(View::User) => {
                    json!({"event_id":id,"role":"user"})
                }
                InputSource::Agent(_)
                | InputSource::Result { .. }
                | InputSource::Delegation { .. }
                    if f.accepts(View::Agent) =>
                {
                    json!({"event_id":id,"role":"agent","source":source})
                }
                _ => return Vec::new(),
            };
            if let InputSource::QuestionReply { question, .. } = source {
                // A question provides context for a short reply, never a user-authored match.
                let end = take_bytes(question.chars(), 150);
                if end < question.len() {
                    item["question_excerpt"] = json!(&question[..end]);
                } else {
                    item["question"] = json!(question);
                }
            }
            fragments(item, text, None, f)
        }
        _ if f.accepts(View::Assistant) => {
            // Tool steps carry their own commentary. A final model response is
            // only a candidate: the Harness can replace it or deliver directly.
            let text = match payload {
                EventPayload::ModelResponse {
                    text,
                    stop_reason: ModelStopReason::ToolUse,
                    ..
                } => Some(text.as_str()),
                _ => delivered_answer(payload, f.conversation).map(|(_, text)| text),
            };
            let Some(text) = text.filter(|s| !s.trim().is_empty()) else {
                return Vec::new();
            };
            fragments(json!({"event_id":id,"role":"assistant"}), text, None, f)
        }
        _ => Vec::new(),
    }
}

pub(super) fn fragments(
    mut base: Value,
    text: &str,
    also: Option<&str>,
    f: &QueryFilters<'_>,
) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut last: Option<(Range<usize>, Value)> = None;
    let mut ranges = Vec::new();
    if f.terms.is_empty() {
        ranges.push((0, 0..0));
    }
    for (term, query) in f.terms.iter().enumerate() {
        if let Some(m) = query.pattern.find(text) {
            ranges.push((term, m.range()));
        } else if also.is_some_and(|v| query.pattern.is_match(v)) {
            ranges.push((term, 0..0));
        }
    }
    if ranges.is_empty() {
        return hits;
    }
    ranges.sort_by_key(|(_, r)| r.start);
    // Receipts acquire the tool name later in the reverse scan. Allow for
    // the longest public MCP name, including its server and separators.
    let limit = if base["role"] == "tool_result" {
        item_limit(f) - (199 + r#","tool":"""#.len())
    } else {
        item_limit(f)
    };
    let cursors = format!(
        r#","excerpt":"","offset":{0},"next_offset":{0}"#,
        text.len()
    )
    .len();
    let hit_bytes = ranges
        .iter()
        .map(|(_, span)| text[span.clone()].chars().map(encoded_len).sum::<usize>())
        .max()
        .unwrap_or_default();
    // Reserve at least one JSON-escaped character even on offset reads.
    // Search still sees the original provider ID. A partial ID is unusable.
    let budget = limit.saturating_sub(cursors + hit_bytes.max(6));
    let mut meta = base.to_string().len();
    if meta > budget {
        base["metadata_truncated"] = true.into();
        let fields = base.as_object_mut().expect("history metadata object");
        fields.remove("tool_call_id");
        fields.remove("source");
        meta = base.to_string().len();
        if meta > budget {
            base.as_object_mut().unwrap().retain(|key, _| {
                matches!(
                    key.as_str(),
                    "event_id"
                        | "role"
                        | "result_event_id"
                        | "source_truncated"
                        | "metadata_truncated"
                )
            });
            meta = base.to_string().len();
        }
    }
    for (term, range) in ranges {
        if let Some((span, item)) = &last
            && span.start <= range.start
            && range.end <= span.end
        {
            hits.push(Hit {
                term,
                item: item.clone(),
            });
            continue;
        }
        let (span, item) = excerpt(base.clone(), limit - meta, cursors, text, range, f);
        hits.push(Hit {
            term,
            item: item.clone(),
        });
        last = Some((span, item));
    }
    hits
}

fn diagnostic(event: &StoredEvent, kind: &str, f: &QueryFilters<'_>) -> Vec<Hit> {
    let body = match &event.payload {
        EventPayload::Unknown(value @ Value::Object(_)) => Cow::Borrowed(value),
        EventPayload::Unknown(_) => return Vec::new(),
        payload => Cow::Owned(serde_json::to_value(payload).expect("serializable event")),
    };
    let mut meta = json!({"event_id":event.id,"kind":kind});
    for field in ["turn", "tool_call_id"] {
        if let Some(value) = body.get(field).or_else(|| body["record"].get(field))
            && (value.is_u64() || value.as_str().is_some_and(|s| s.len() <= 128))
        {
            meta[field] = value.clone();
        }
    }
    if let Some((address, turn)) = event.payload.completed_turn() {
        let record = &body["record"];
        meta["record"] = json!({"operation":record["operation"],"address":address,"turn":turn,"status":record["status"]});
    }
    // An explicit diagnostic kind opts into searching its serialized fields.
    let raw = body.to_string();
    if f.offset.is_none() && raw.len() + 48 <= item_limit(f) {
        let mut item = body.into_owned();
        item["event_id"] = json!(event.id);
        item["kind"] = json!(kind);
        if f.terms.is_empty() {
            return vec![Hit { term: 0, item }];
        }
        return f
            .terms
            .iter()
            .enumerate()
            .filter(|(_, t)| t.pattern.is_match(&raw))
            .map(|(term, _)| Hit {
                term,
                item: item.clone(),
            })
            .collect();
    }
    meta["abbreviated"] = json!(true);
    fragments(meta, &raw, None, f)
}

fn item_limit(f: &QueryFilters<'_>) -> usize {
    if f.event_id.is_some() {
        MAX_RESULT_BYTES - 512
    } else {
        MAX_EVENT_BYTES
    }
}

// JSON-encoded bytes, excluding the surrounding quotes.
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

fn excerpt(
    mut item: Value,
    available: usize,
    cursors: usize,
    text: &str,
    hit: Range<usize>,
    f: &QueryFilters<'_>,
) -> (Range<usize>, Value) {
    let room = available.saturating_sub(10);
    if f.offset.unwrap_or(0) == 0
        && text.len() <= room
        && take_bytes(text.chars(), room) == text.len()
    {
        item["text"] = json!(text);
        return (0..text.len(), item);
    }
    let room = available - cursors;
    let mut start = f.offset.map_or_else(
        || {
            let cost = text[hit.clone()].chars().map(encoded_len).sum::<usize>();
            let left = take_bytes(
                text[..hit.start].chars().rev(),
                (room / 3).min(room.saturating_sub(cost)),
            );
            hit.start - left
        },
        |offset| text.floor_char_boundary(offset),
    );
    let mut end = start + take_bytes(text[start..].chars(), room);
    if f.offset.is_none() && f.event_id.is_none() {
        // Trim only partial boundary lines. Nearby corrections belong with
        // the hit, even when the match itself occupies a line of its own.
        if start > 0
            && !text[..start].ends_with('\n')
            && let Some(n) = text[start..hit.start].find('\n')
        {
            start += n + 1;
            end = start + take_bytes(text[start..].chars(), room);
        }
        if end < text.len()
            && end >= hit.end
            && let Some(n) = text[hit.end..end].rfind('\n')
        {
            end = hit.end + n + 1;
        }
    }
    item["excerpt"] = json!(&text[start..end]);
    item["offset"] = json!(start);
    if end < text.len() {
        item["next_offset"] = json!(end);
    }
    (start..end, item)
}
