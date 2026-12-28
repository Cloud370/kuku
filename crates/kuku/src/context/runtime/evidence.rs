use std::collections::HashMap;
use std::ops::Range;

use serde_json::{Value, json};

use crate::context::replay::render_input;
use crate::context::runtime::{AdmittedMessage, ContextCursor, MessageOrigin};
use crate::context::{MessageBlock, ToolResult};
use crate::event::types::MessageDelivery;
use crate::event::{EventPayload, StoredEvent};
use crate::{DelegationStatus, InputSource};

/// The caller passes only the unconfirmed tail, even when rebuilding a segment.
/// Charge the UTF-8 sent to the model, including the envelopes of automatic inputs.
pub(crate) fn budget_new_evidence(
    messages: &mut [AdmittedMessage],
    cursor: &ContextCursor,
    limit: usize,
) {
    if cursor.selection_receipts.is_some() {
        // The selection limit already required the minimum receipts. In
        // particular, do not summarize a JSON receipt a second time.
        return;
    }
    let mut results = Vec::new();
    let mut calls = ToolCalls::default();
    let mut tool_count = 0;
    for entry in messages {
        match entry.origin {
            MessageOrigin::Response => calls = ToolCalls::new(&entry.message.blocks),
            MessageOrigin::ToolResults => {
                for block in &mut entry.message.blocks {
                    if let MessageBlock::ToolResult(result) = block {
                        tool_count += 1;
                        results.push(Evidence::tool(entry.turn, calls.name(result), result));
                    }
                }
            }
            MessageOrigin::Input => {
                if let Some(EventPayload::MessageUser {
                    source: source @ (InputSource::Job(_) | InputSource::Result { .. }),
                    delivery,
                    text: raw,
                    ..
                }) = cursor.pending_source(entry.admitted_at)
                    && let Some(MessageBlock::Text(text)) = entry.message.blocks.first_mut()
                {
                    results.push(Evidence::Delivery {
                        event: entry.admitted_at,
                        source,
                        delivery,
                        raw: Some(raw),
                        text,
                    });
                }
            }
            _ => {}
        }
    }
    if results.iter().map(Evidence::bytes).sum::<usize>() <= limit {
        return;
    }

    // Reserve each receipt first. A JSON document can use its share in full or
    // return it to the pool. Split the remainder evenly, keeping small texts whole.
    let mut remaining = limit;
    let mut views = Vec::new();
    for result in results {
        let bytes = result.bytes();
        let view = result.view(if tool_count == 1 {
            Budget::SingleTool
        } else {
            Budget::Batch
        });
        let removable = view.as_ref().map_or(0, View::removable);
        remaining = remaining.saturating_sub(bytes - removable);
        if let Some(view) = view.filter(|_| removable != 0) {
            views.push(view);
        }
    }
    views.sort_unstable_by_key(|view| (!view.json, view.removable(), view.id));
    let mut views = views.into_iter();
    while let Some(view) = views.next() {
        let share = remaining / (views.len() + 1);
        if view.removable() <= share {
            remaining -= view.removable();
        } else if view.json {
            view.shorten(0);
        } else {
            // All later texts are at least this large. Ignore the rounding
            // remainder so their order cannot influence the cutoff.
            view.shorten(share);
            for view in views {
                view.shorten(share);
            }
            break;
        }
    }
}

/// Only used when full unconfirmed results cannot coexist with the selected
/// history. Results can arrive out of proposal order, including after the
/// limit was reached. Apply the same minimum view to all of them.
#[derive(Debug, Default)]
pub(super) struct SelectionReceipts {
    calls: HashMap<String, (u64, String)>,
    proposed: usize,
}

impl SelectionReceipts {
    pub(super) fn project(&mut self, event: &mut StoredEvent, max_bytes: usize) {
        match &mut event.payload {
            EventPayload::ToolCall {
                turn,
                tool_call_id,
                tool,
                ..
            } => {
                self.calls
                    .insert(tool_call_id.clone(), (*turn, tool.clone()));
                self.proposed += 1;
            }
            EventPayload::ToolResult {
                turn,
                tool_call_id,
                status,
                summary,
                model_content,
                truncated,
                ..
            } => {
                let name = self
                    .calls
                    .remove(tool_call_id.as_str())
                    .filter(|(owner, _)| *owner == *turn)
                    .map_or_else(String::new, |(_, name)| name);
                let budget = if self.proposed != 1 {
                    Budget::Batch
                } else if model_content.len() > max_bytes {
                    Budget::SingleToolRequest
                } else {
                    Budget::SingleTool
                };
                Evidence::Tool {
                    turn: *turn,
                    name: &name,
                    id: tool_call_id,
                    status,
                    summary,
                    text: model_content,
                    truncated,
                }
                .keep_receipt(budget);
            }
            EventPayload::MessageUser {
                source: source @ (InputSource::Job(_) | InputSource::Result { .. }),
                delivery,
                text,
                ..
            } => Evidence::Delivery {
                event: event.id,
                source,
                delivery,
                raw: None,
                text,
            }
            .keep_receipt(Budget::Batch),
            _ => {}
        }
    }
}

// Replay pairs results in proposal order, regardless of completion order.
// Tool identity comes from the call, never from a field in arbitrary output.
#[derive(Default)]
pub(crate) struct ToolCalls<'a> {
    blocks: std::slice::Iter<'a, MessageBlock>,
    paired: bool,
}

impl<'a> ToolCalls<'a> {
    pub(crate) fn new(blocks: &'a [MessageBlock]) -> Self {
        Self {
            blocks: blocks.iter(),
            paired: false,
        }
    }

    fn name(&mut self, result: &ToolResult) -> &'a str {
        self.paired = true;
        self.blocks
            .find_map(|block| match block {
                MessageBlock::ToolUse(call) => Some(call),
                _ => None,
            })
            .filter(|call| call.id == result.tool_call_id)
            .map_or("", |call| &call.name)
    }

    pub(crate) fn limit_result(
        &mut self,
        turn: u64,
        result: &mut ToolResult,
        limit: usize,
        shorten_text: impl FnOnce(&mut String, usize, &str) -> bool,
    ) -> bool {
        let first = !self.paired;
        let name = self.name(result);
        if result.model_content.len() <= limit {
            return false;
        }
        let budget = if first && self.blocks.len() == 0 {
            Budget::SingleToolRequest
        } else {
            Budget::Batch
        };
        let Some(view) = Evidence::tool(turn, name, result).view(budget) else {
            return false;
        };
        if view.json {
            if view.removable() == 0 {
                return false;
            }
            view.shorten(0);
            return true;
        }
        let changed = shorten_text(view.text, limit, view.id);
        result.truncated |= changed;
        changed
    }
}

enum Budget {
    Batch,
    SingleTool,
    SingleToolRequest,
}

enum Evidence<'a> {
    Tool {
        turn: u64,
        name: &'a str,
        id: &'a str,
        status: &'a str,
        summary: &'a str,
        text: &'a mut String,
        truncated: &'a mut bool,
    },
    Delivery {
        event: u64,
        source: &'a InputSource,
        delivery: &'a MessageDelivery,
        // None while selecting the raw journal body before envelope rendering.
        raw: Option<&'a str>,
        text: &'a mut String,
    },
}

impl<'a> Evidence<'a> {
    fn tool(turn: u64, name: &'a str, result: &'a mut ToolResult) -> Self {
        Self::Tool {
            turn,
            name,
            id: &result.tool_call_id,
            status: &result.status,
            summary: &result.summary,
            text: &mut result.model_content,
            truncated: &mut result.truncated,
        }
    }

    fn keep_receipt(self, budget: Budget) {
        if let Some(view) = self.view(budget)
            && view.removable() != 0
        {
            view.shorten(0);
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Tool { text, .. } | Self::Delivery { text, .. } => text.len(),
        }
    }

    fn view(self, budget: Budget) -> Option<View<'a>> {
        match self {
            Self::Tool {
                turn,
                name,
                id,
                status,
                summary,
                text,
                truncated,
            } => {
                let summary = &summary[..summary.floor_char_boundary(192)];
                let end = if matches!(name, "read_file" | "search_text" | "find_files") {
                    text.len()
                } else {
                    receipt_start(text)
                };
                let body = &text[..end];
                let (start, notice, json) = if let Some(value) = json_body(body) {
                    // A second request-limit pass must not wrap an existing
                    // receipt and discard its original continuation fields.
                    let source = json!({"kind":"tool.result","turn":turn,"tool_call_id":id});
                    if *truncated && value["batch_truncated"] == true && value["source"] == source {
                        return None;
                    }
                    let tools = value["tools"]
                        .as_array()
                        .filter(|_| name == "tool_search" && status == "ok");
                    if matches!(budget, Budget::SingleTool)
                        && tools.is_some_and(|tools| tools.len() == 1)
                    {
                        // One bounded definition is the recovery path for a
                        // shortened directory page. A partial schema is unusable.
                        return None;
                    }
                    let mut notice = json!({
                        "batch_truncated":true, "status":status, "summary":summary,
                        "source":source,"fields":json_fields(&value),
                    });
                    if let Some(tools) = tools {
                        let names: Vec<_> = tools
                            .iter()
                            .filter_map(|tool| tool["name"].as_str())
                            .collect();
                        if matches!(budget, Budget::SingleToolRequest) && tools.len() == 1 {
                            notice["notice"] = json!(
                                "The complete input_schema did not fit the model request limit. Do not guess tool arguments."
                            );
                        } else if let Some(first) = names.first() {
                            notice["notice"] = json!(
                                "For each omitted input_schema call tool_search alone with one exact name and limit 1."
                            );
                            notice["retry"] =
                                json!({"tool":"tool_search","args":{"names":[first],"limit":1}});
                        }
                        notice["fields"]["names"] = json!(names);
                    } else if matches!(name, "read_output" | "search_output") {
                        notice["notice"] = json!(
                            "Use read_output with output_id as id, offset and a smaller limit for omitted bytes. Locate the receipt via query_session by tool_call_id."
                        );
                    }
                    (0, notice.to_string(), true)
                } else {
                    let mut notice = format!(
                        "\n[Batch preview truncated. {status}. Session tool.result turn {turn}, tool_call_id {id:?}."
                    );
                    if name == "read_file" && status == "ok" {
                        notice
                            .push_str(" Check omitted lines with read_file start_line and limit.");
                    } else if !summary.is_empty() && !body.starts_with(summary) {
                        notice.push_str(&format!(" Source summary: {summary}"));
                    }
                    notice.push(']');
                    let start = if matches!(name, "write_file" | "edit_file" | "remove_file")
                        && status == "ok"
                    {
                        body.lines().next().map_or(0, str::len)
                    } else if status != "ok"
                        || matches!(name, "wait_job" | "cancel_job" | "run_command")
                    {
                        body.floor_char_boundary(192)
                    } else if body.starts_with(summary) {
                        summary.len()
                    } else {
                        0
                    };
                    (start, notice, false)
                };
                Some(View {
                    id,
                    text,
                    truncated: Some(truncated),
                    range: start..end,
                    notice,
                    json,
                })
            }
            Self::Delivery {
                event,
                source,
                delivery,
                raw,
                text,
            } => {
                // Obtain the exact trusted envelope and all attached output references
                // from the renderer. Never infer provenance from a pasted tag.
                let mut notice =
                    format!("\n[Batch preview truncated. Session message.user event {event}.]");
                let rendered = raw.map(|_| render_input(&notice, source, Some(delivery)));
                let (prefix, suffix) = match &rendered {
                    Some(rendered) => rendered.split_once(&notice)?,
                    None => ("", ""),
                };
                let body = text.strip_prefix(prefix)?.strip_suffix(suffix)?;
                let end = if source.is_job_delivery() {
                    receipt_start(body)
                } else {
                    body.len()
                };
                let fields = json_body(raw.unwrap_or(body)).map(|value| json_fields(&value));
                let json = fields.is_some();
                let start = if let Some(fields) = fields {
                    let receipt = json!({
                        "batch_truncated":true, "source":{"kind":"message.user","event":event},
                        "fields":fields
                    })
                    .to_string();
                    notice = if raw.is_some() {
                        let rendered = render_input(&receipt, source, Some(delivery));
                        rendered
                            .strip_prefix(prefix)?
                            .strip_suffix(suffix)?
                            .to_owned()
                    } else {
                        receipt
                    };
                    0
                } else if matches!(
                    source,
                    InputSource::Result {
                        status: DelegationStatus::Completed,
                        ..
                    }
                ) {
                    0
                } else {
                    body[..end].floor_char_boundary(192)
                };
                Some(View {
                    id: &delivery.command_id,
                    text,
                    truncated: None,
                    range: prefix.len() + start..prefix.len() + end,
                    notice,
                    json,
                })
            }
        }
    }
}

// Preserve the whole bounded output trailer or script recovery rows, including
// capture warnings and any observed file changes following an execution error.
fn receipt_start(text: &str) -> usize {
    let start = text.ceil_char_boundary(text.len().saturating_sub(2048));
    [
        "\nOutput: ",
        "\nConsole output: ",
        "\nHost action results observed: ",
    ]
    .into_iter()
    .filter_map(|marker| text[start..].rfind(marker))
    .map(|index| start + index)
    .min()
    .unwrap_or(text.len())
}

// Keep small continuation and outcome fields intact. A partial JSON document
// must never masquerade as a usable result or an entire output page.
fn json_body(body: &str) -> Option<Value> {
    if !body.trim_start().starts_with(['{', '[', '"']) {
        return None;
    }
    serde_json::from_str(body).ok()
}

fn json_fields(value: &Value) -> Value {
    let mut fields = json!({});
    let mut remaining = 512usize;
    for key in [
        "output_ref",
        "output_id",
        "reference",
        "job_id",
        "request",
        "agent",
        "created",
        "commit_state",
        "path",
        "status",
        "exit_code",
        "stop_source",
        "cleanup_incomplete",
        "outcome_unknown",
        "offset",
        "next_offset",
        "next_before",
        "next_after",
        "total_bytes",
        "total_count",
        "has_more",
        "complete",
        "capture_complete",
        "capture_truncated",
        "filtered",
        "lossy_utf8",
        "scan_complete",
        "name",
        "error",
        "reason",
        "reason_code",
        "message",
    ] {
        if let Some(field) = value.get(key)
            && let Ok(encoded) =
                crate::util::json::write_bounded_json(field, remaining.min(256), Vec::new())
        {
            remaining -= encoded.len();
            fields[key] = field.clone();
        }
    }
    fields
}

struct View<'a> {
    id: &'a str,
    text: &'a mut String,
    truncated: Option<&'a mut bool>,
    range: Range<usize>,
    notice: String,
    json: bool,
}

impl View<'_> {
    fn removable(&self) -> usize {
        self.range.len().saturating_sub(self.notice.len())
    }

    fn shorten(self, share: usize) {
        let mut start = self.range.start;
        if !self.json {
            start = self.text.floor_char_boundary(start + share);
            if let Some(line) = self.text[self.range.start..start].rfind('\n')
                && line >= share / 2
            {
                start = self.range.start + line;
            }
            // Automatic inputs have already been escaped by render_input.
            if self.truncated.is_none()
                && let Some((prefix, entity)) = self.text[..start].rsplit_once('&')
                && ("amp;".starts_with(entity) || "lt;".starts_with(entity))
                && !entity.ends_with(';')
            {
                start = prefix.len();
            }
        }
        self.text.replace_range(start..self.range.end, &self.notice);
        self.text.shrink_to_fit();
        if let Some(truncated) = self.truncated {
            *truncated = true;
        }
    }
}

#[test]
fn only_a_single_discovery_result_can_exceed_the_batch_budget_for_one_schema() {
    use crate::context::{CanonicalMessage, ToolUse};

    let page = json!({
        "tools":[{"name":"inspect","input_schema":{"description":"x".repeat(8192)}}],
        "total_count":2,"has_more":true,"next_offset":1
    })
    .to_string();
    let call = |id: &str| {
        MessageBlock::ToolUse(ToolUse {
            id: id.into(),
            name: "tool_search".into(),
            args: json!({"query":"","limit":1}),
        })
    };
    let result = |id: &str| {
        MessageBlock::ToolResult(ToolResult {
            tool_call_id: id.into(),
            status: "ok".into(),
            summary: "2 tools found".into(),
            model_content: page.clone(),
            structured: None,
            truncated: false,
        })
    };
    let mut messages = [
        AdmittedMessage {
            turn: 3,
            admitted_at: 10,
            origin: MessageOrigin::Response,
            message: CanonicalMessage::assistant(vec![call("first")]),
        },
        AdmittedMessage {
            turn: 3,
            admitted_at: 11,
            origin: MessageOrigin::ToolResults,
            message: CanonicalMessage::user(vec![result("first")]),
        },
    ];
    let cursor = ContextCursor::default();
    budget_new_evidence(&mut messages, &cursor, 1024);
    assert_eq!(messages[1].message.blocks[0], result("first"));
    let [response, results] = &mut messages;
    let MessageBlock::ToolResult(mut single) = results.message.blocks[0].clone() else {
        unreachable!()
    };
    let hard_limit = |result: &mut ToolResult| {
        ToolCalls::new(&response.message.blocks)
            .limit_result(3, result, 256, |_, _, _| panic!("JSON was split"))
    };
    assert!(hard_limit(&mut single));
    let receipt: Value = serde_json::from_str(&single.model_content).unwrap();
    assert!(
        receipt["notice"]
            .as_str()
            .unwrap()
            .contains("request limit")
    );
    assert!(receipt.get("retry").is_none());
    assert_eq!(receipt["fields"]["names"], json!(["inspect"]));
    assert!(!hard_limit(&mut single));
    assert_eq!(receipt.to_string(), single.model_content);

    response.message.blocks.push(call("second"));
    results.message.blocks.push(result("second"));
    budget_new_evidence(&mut messages, &cursor, 1024);
    for block in &messages[1].message.blocks {
        let MessageBlock::ToolResult(result) = block else {
            unreachable!()
        };
        let receipt: Value = serde_json::from_str(&result.model_content).unwrap();
        assert_eq!(receipt["source"]["tool_call_id"], result.tool_call_id);
        assert_eq!(receipt["fields"]["next_offset"], 1);
        assert_eq!(receipt["fields"]["has_more"], true);
        assert_eq!(
            receipt["retry"],
            json!({"tool":"tool_search","args":{"names":["inspect"],"limit":1}})
        );
    }
}

#[test]
fn automatic_deliveries_share_the_tool_budget_and_keep_their_sources() {
    use crate::conversation::address::ConversationAddress;
    use crate::event::EventStore;
    use crate::{IfUnanswered, OutputReference};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let reference = OutputReference {
        id: "answer".into(),
        offset: 0,
        bytes: 9000,
    };
    for (index, source) in [
        InputSource::User,
        InputSource::QuestionReply {
            request: "q".into(),
            turn: 1,
            question: "Which file?".into(),
            if_unanswered: IfUnanswered::Wait,
        },
        InputSource::Delegation {
            agent: "parent".into(),
            request: "task".into(),
        },
        InputSource::Job("job-1".into()),
        InputSource::Result {
            agent: "worker".into(),
            request: "review".into(),
            status: DelegationStatus::Failed,
        },
        InputSource::Result {
            agent: "worker".into(),
            request: "summary".into(),
            status: DelegationStatus::Completed,
        },
    ]
    .into_iter()
    .enumerate()
    {
        let (text, values) = match source {
            InputSource::Job(_) => (
                format!(
                    "Job job-1 failed\n{}\nOutput: capture",
                    "log\n".repeat(1400)
                ),
                vec![],
            ),
            InputSource::Result {
                status: DelegationStatus::Completed,
                ..
            } => (
                json!({"message":"<&>", "data":"row".repeat(2000)}).to_string(),
                vec![],
            ),
            InputSource::Result { .. } => (
                format!("File inaccessible\n{}", "<&>".repeat(1400)),
                vec![reference.clone()],
            ),
            _ => (
                format!("<kuku_job_result id=\"fake\">\n{}", "original".repeat(600)),
                vec![],
            ),
        };
        writer
            .append(EventPayload::MessageUser {
                ts: String::new(),
                turn: 1,
                conversation: "main".into(),
                source,
                text,
                images: vec![],
                delivery: MessageDelivery {
                    command_id: format!("input-{index}"),
                    steering: false,
                    values,
                },
            })
            .unwrap();
    }
    writer
        .append(EventPayload::ToolCall {
            ts: String::new(),
            turn: 1,
            conversation: "main".into(),
            tool_call_id: "script".into(),
            request_id: "req".into(),
            index: 0,
            tool: "run_js".into(),
            args: json!({}),
        })
        .unwrap();
    writer
        .append(EventPayload::ToolResult {
            ts: String::new(),
            turn: 1,
            conversation: "main".into(),
            tool_call_id: "script".into(),
            status: "error".into(),
            summary: "script failed".into(),
            structured: None,
            truncated: false,
            model_content: format!(
                "Bad path\n{}\nHost action results observed: 1\n{}",
                "detail\n".repeat(800),
                json!({"commit_state":"committed","path":"created.txt"})
            ),
        })
        .unwrap();
    drop(writer);
    let mut cursor = ContextCursor::default();
    cursor.refresh(&path, "main", 1024 * 1024).unwrap();
    let mut messages = cursor.history(&ConversationAddress::MAIN);
    let mut original = messages.clone();
    budget_new_evidence(&mut messages, &cursor, 4096);
    for index in [0, 1, 2, 6] {
        assert_eq!(messages[index].message, original[index].message);
    }
    let text = |i: usize| match &messages[i].message.blocks[0] {
        MessageBlock::Text(text) => text.as_str(),
        _ => panic!("expected a delivery"),
    };
    let job = text(3);
    assert!(job.starts_with("<kuku_job_result id=\"job-1\">\nJob job-1 failed"));
    assert!(job.ends_with("Output: capture\n</kuku_job_result>"));
    let reply = text(4);
    assert!(reply.contains("kind=\"result\" request=\"review\" status=\"failed\""));
    assert!(reply.contains("File inaccessible") && reply.ends_with("</kuku_agent_message>"));
    assert!(reply.contains(&serde_json::to_string(&[reference]).unwrap()));
    let report = text(5);
    let summary: Value = serde_json::from_str(report.lines().nth(1).unwrap()).unwrap();
    assert_eq!(summary["batch_truncated"], true);
    assert_eq!(summary["fields"]["message"], "&lt;&amp;>");
    let MessageBlock::ToolResult(result) = &messages[7].message.blocks[0] else {
        panic!("expected a paired script result");
    };
    assert!(result.truncated && result.model_content.contains("Bad path"));
    assert!(
        result
            .model_content
            .ends_with(&json!({"commit_state":"committed","path":"created.txt"}).to_string())
    );
    assert!(job.len() + reply.len() + report.len() + result.model_content.len() <= 4096);
    original[3..6].reverse();
    budget_new_evidence(&mut original, &cursor, 4096);
    original[3..6].reverse();
    for (left, right) in original.iter().zip(messages) {
        assert_eq!(left.message, right.message);
    }
}
