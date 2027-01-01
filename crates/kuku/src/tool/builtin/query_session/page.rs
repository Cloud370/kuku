//! Keep the newest prefix per phrase, then share one output budget fairly.

use std::collections::VecDeque;

use serde_json::{Value, json};

use super::preview::Hit;
use super::{MAX_RESULT_BYTES, QueryFilters, ToolResultEnvelope, invalid};

#[derive(Default)]
struct Lane {
    items: VecDeque<Value>,
    bytes: usize,
    before: Option<u64>,
}

pub(super) struct Matches {
    lanes: Vec<Lane>,
    limit: usize,
    gap: Option<String>,
    current_input: Option<u64>,
}

impl Matches {
    pub(super) fn new(f: &QueryFilters<'_>) -> Self {
        Self {
            lanes: (0..f.terms.len().max(1)).map(|_| Lane::default()).collect(),
            limit: f.limit,
            gap: None,
            current_input: None,
        }
    }

    pub(super) fn note_current_input(&mut self, id: u64, text: &str, f: &QueryFilters<'_>) {
        if f.terms.iter().any(|q| q.pattern.is_match(text)) {
            self.current_input = Some(id);
        }
    }

    pub(super) fn full(&self) -> bool {
        self.gap.is_some() || self.lanes.iter().all(|l| l.before.is_some())
    }

    pub(super) fn interrupt(&mut self, reason: String, before: Option<u64>) {
        self.gap = Some(reason);
        for lane in &mut self.lanes {
            if lane.before.is_none() {
                lane.before = before;
            }
        }
    }

    pub(super) fn push(&mut self, hits: Vec<Hit>) {
        for Hit { term, item } in hits {
            let lane = &mut self.lanes[term];
            if lane.before.is_some() {
                continue;
            }
            let bytes = item.to_string().len() + 1;
            if lane.items.len() >= self.limit
                || (!lane.items.is_empty() && lane.bytes + bytes > MAX_RESULT_BYTES)
            {
                lane.before = Some(id(&item).saturating_add(1));
            } else {
                lane.bytes += bytes;
                lane.items.push_back(item);
            }
        }
    }

    pub(super) fn render(mut self, f: &QueryFilters<'_>) -> ToolResultEnvelope {
        let multi = self.lanes.len() > 1;
        let mut output = json!({"conversation":f.conversation});
        if let Some(id) = self.current_input {
            output["current_input_match"] = json!(id);
        }
        if let Some(kind) = f.kind {
            output["kind"] = json!(kind);
        } else if f.event_id.is_none() {
            output["view"] = json!(f.view.unwrap_or(super::View::Dialogue));
        }
        if let Some(reason) = &self.gap {
            output["scan_limit"] = json!(reason);
        }
        let mut budget = MAX_RESULT_BYTES.saturating_sub(output.to_string().len() + 192);
        if multi {
            // A separate retry for every term must fit even when their cursors diverge.
            for term in &f.terms {
                budget = budget.saturating_sub(json!(term.literal).to_string().len() + 52);
            }
        }
        let mut missing = Vec::new();
        let mut items: Vec<Value> = Vec::new();
        for (i, lane) in self.lanes.iter().enumerate() {
            if lane.items.is_empty()
                && lane.before.is_none()
                && self.gap.is_none()
                && let Some(t) = f.terms.get(i)
            {
                missing.push(t.literal);
            }
        }
        loop {
            let mut progress = false;
            for (i, lane) in self.lanes.iter_mut().enumerate() {
                let Some(item) = lane.items.front() else {
                    continue;
                };
                let phrase = multi.then(|| json!(f.terms[i].literal));
                let existing = items.iter().position(|row| {
                    id(row) == id(item)
                        && row["offset"] == item["offset"]
                        && row["excerpt"] == item["excerpt"]
                });
                let added = phrase.as_ref().map_or(0, |s| s.to_string().len() + 14);
                if let Some(idx) = existing {
                    if added > budget {
                        continue;
                    }
                    items[idx]["matched"]
                        .as_array_mut()
                        .expect("multi-term result")
                        .push(phrase.unwrap());
                    budget -= added;
                    lane.items.pop_front();
                } else {
                    let bytes = item.to_string().len() + 1 + added;
                    if bytes > budget || items.len() >= self.limit {
                        continue;
                    }
                    let mut row = lane.items.pop_front().unwrap();
                    if let Some(phrase) = phrase {
                        row["matched"] = json!([phrase]);
                    }
                    items.push(row);
                    budget -= bytes;
                }
                progress = true;
            }
            if !progress {
                break;
            }
        }
        let mut resume = Vec::new();
        for (index, lane) in self.lanes.into_iter().enumerate() {
            let next = lane
                .items
                .front()
                .map(|v| id(v).saturating_add(1))
                .or(lane.before);
            if let Some(before) = next {
                if multi {
                    resume.push(json!({"search":f.terms[index].literal,"before":before}));
                } else {
                    output["next_before"] = json!(before);
                }
            }
        }
        if !resume.is_empty() {
            output["resume"] = json!(resume);
        }
        if !missing.is_empty() {
            output["not_found"] = json!(missing);
        }
        let more = output.get("next_before").is_some() || output.get("resume").is_some();
        if items.is_empty() && more && self.gap.is_none() {
            return invalid(
                "a result exceeds the preview budget. Narrow the query or request one phrase.",
            );
        }
        output["page"] = json!(if self.gap.is_some() {
            "incomplete"
        } else if more {
            "more"
        } else {
            "end"
        });
        items.sort_by_key(|item| (id(item), item["offset"].as_u64()));
        let truncated =
            more || self.gap.is_some() || items.iter().any(|v| v.get("excerpt").is_some());
        let summary = format!("{} events returned", items.len());
        output["items"] = Value::Array(items);
        let text = output.to_string();
        if text.len() > MAX_RESULT_BYTES {
            return invalid("result too large. Try a shorter query.");
        }
        if truncated {
            ToolResultEnvelope::ok_truncated(summary, text, output)
        } else {
            ToolResultEnvelope::ok(summary, text, output)
        }
    }
}

fn id(item: &Value) -> u64 {
    item["event_id"].as_u64().expect("history event ID")
}
