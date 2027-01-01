//! Receipts follow their proposals in the journal. Resolve names during the
//! same reverse scan, before emitting the batch in descending event order.

use std::collections::HashMap;

use serde_json::json;

use super::{
    EventPayload, QueryFilters, StoredEvent, View,
    page::Matches,
    preview::{self, Hit},
};

struct Pending {
    index: usize,
    event_id: u64,
    status: String,
}

#[derive(Default)]
pub(super) struct Receipts {
    pending: HashMap<(u64, String), Pending>,
    rows: Vec<Vec<Hit>>,
}

impl Receipts {
    pub(super) fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub(super) fn observe(&mut self, event: &StoredEvent, f: &QueryFilters<'_>, out: &mut Matches) {
        if f.kind.is_some() || !f.accepts(View::Tools) {
            out.push(preview::project(event, f));
            return;
        }
        let id = event.id;
        match &event.payload {
            EventPayload::ToolResult {
                turn,
                tool_call_id,
                status,
                summary,
                model_content,
                truncated,
                structured,
                ..
            } if id > f.after => {
                let mut meta = json!({"event_id":id,"role":"tool_result","tool_call_id":tool_call_id,"status":status});
                if *truncated {
                    meta["source_truncated"] = json!(true);
                }
                if let Some(output) = structured
                    .as_ref()
                    .and_then(|v| v["output_id"].as_str())
                    .filter(|s| s.len() <= 128)
                {
                    meta["output_id"] = json!(output);
                }
                let body;
                let text = if model_content.starts_with(summary) {
                    model_content
                } else if model_content.is_empty() {
                    summary
                } else {
                    body = format!("{summary}\n{model_content}");
                    &body
                };
                let hits = preview::fragments(meta, text, Some(tool_call_id), f);
                self.pending.insert(
                    (*turn, tool_call_id.clone()),
                    Pending {
                        index: self.rows.len(),
                        event_id: id,
                        status: status.clone(),
                    },
                );
                self.rows.push(hits);
            }
            EventPayload::ToolCall {
                turn,
                tool_call_id,
                tool,
                args,
                ..
            } => {
                let (tool, args) = crate::tool::registry::action(tool, args);
                let mut meta = json!({"event_id":id,"role":"tool_call","tool_call_id":tool_call_id,"tool":tool});
                if let Some(pending) = self.pending.remove(&(*turn, tool_call_id.clone())) {
                    let rows = &mut self.rows[pending.index];
                    if tool == "query_session" {
                        rows.clear();
                    } else {
                        meta["result_event_id"] = json!(pending.event_id);
                        meta["status"] = json!(pending.status);
                        for row in rows {
                            row.item["tool"] = json!(tool);
                        }
                    }
                }
                if tool != "query_session" && id > f.after {
                    let text = args.to_string();
                    let hits =
                        preview::fragments(meta, &text, Some(&format!("{tool} {tool_call_id}")), f);
                    if !hits.is_empty() {
                        self.rows.push(hits);
                    }
                }
            }
            _ if id > f.after => {
                let hits = preview::project(event, f);
                if !hits.is_empty() {
                    self.rows.push(hits);
                }
            }
            _ => {}
        }
        if self.pending.is_empty() {
            self.finish(out);
        } else if self.rows.len() > 128 {
            out.interrupt(
                "too many unresolved tool receipts, narrow the search".into(),
                None,
            );
        }
    }

    pub(super) fn finish(&mut self, out: &mut Matches) {
        // Do not expose unresolved receipts: they may be old history queries.
        if !self.pending.is_empty() {
            if !out.full() {
                out.interrupt("a receipt has no visible tool call".into(), None);
            }
            return;
        }
        for rows in self.rows.drain(..) {
            out.push(rows);
        }
    }
}
