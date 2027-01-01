use std::collections::HashMap;
use std::ops::Range;

use serde::Deserialize;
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
            MessageOrigin::Delivery => {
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

    // Reserve each receipt first. An atomic result can use its share in full or
    // return it to the pool. Split the remainder evenly, keeping small texts whole.
    let mut remaining = limit;
    let per_result = limit / results.len();
    let mut views = Vec::new();
    for result in results {
        let bytes = result.bytes();
        let budget = if tool_count == 1 {
            Budget::SingleTool
        } else {
            Budget::Batch
        };
        let view = result.view(budget, per_result);
        let removable = view.as_ref().map_or(0, View::removable);
        remaining = remaining.saturating_sub(bytes - removable);
        if let Some(view) = view.filter(|_| removable != 0) {
            views.push(view);
        }
    }
    views.sort_unstable_by_key(|view| (!view.atomic, view.removable(), view.id));
    let mut views = views.into_iter();
    while let Some(view) = views.next() {
        let share = remaining / (views.len() + 1);
        if view.removable() <= share {
            remaining -= view.removable();
        } else if view.atomic {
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
                structured,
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
                    fields: structured.as_ref(),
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

    pub(crate) fn name(&mut self, result: &ToolResult) -> &'a str {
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
    ) -> bool {
        let first = !self.paired;
        let name = self.name(result);
        // A full correction can be the sole notice superseding a frozen
        // instruction. Initial batch selection has the committed change for
        // a separate notice, but a later checkpoint reduction does not.
        if result.model_content.len() <= limit
            || (name == "update_memory"
                && result
                    .structured
                    .as_ref()
                    .is_some_and(|facts| facts["correction"] == true))
        {
            return false;
        }
        let budget = if first && self.blocks.len() == 0 {
            Budget::SingleToolRequest
        } else {
            Budget::Batch
        };
        let Some(view) = Evidence::tool(turn, name, result).view(budget, limit) else {
            return false;
        };
        // Rebuild the same minimum from projected facts. An existing receipt
        // has nothing left to remove, even below the smallest request limit.
        let removable = view.removable();
        if removable == 0 {
            return false;
        }
        let share = limit.saturating_sub(view.text.len() - removable);
        view.shorten(share);
        true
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
        status: &'a mut String,
        summary: &'a str,
        fields: Option<&'a Value>,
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
            status: &mut result.status,
            summary: &result.summary,
            fields: result.structured.as_ref(),
            text: &mut result.model_content,
            truncated: &mut result.truncated,
        }
    }

    fn keep_receipt(self, budget: Budget) {
        if let Some(view) = self.view(budget, 0)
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

    fn view(self, budget: Budget, share: usize) -> Option<View<'a>> {
        match self {
            Self::Tool {
                turn,
                name,
                id,
                status,
                summary,
                fields,
                text,
                truncated,
            } => {
                if name == "use_skill"
                    && let Some(skill) = fields.filter(|fields| fields["reused"] == false)
                {
                    // A single bounded Skill is the recovery path for a
                    // crowded batch. Never interpret a partial revision.
                    if *truncated || matches!(budget, Budget::SingleTool) {
                        return None;
                    }
                    let notice = match budget {
                        Budget::Batch => {
                            "Skill not loaded. Call use_skill alone with the same skill_name this Turn to load the full revision."
                        }
                        _ => {
                            "Skill not loaded. The full revision did not fit the model request limit."
                        }
                    };
                    return Some(View {
                        id,
                        range: 0..text.len(),
                        text,
                        truncated: Some(truncated),
                        notice: json!({
                            "status":"error", "notice":notice, "skill_name":skill["name"],
                            "revision":skill["revision"], "turn":turn, "tool_call_id":id
                        })
                        .to_string(),
                        atomic: true,
                        fail_on_omission: Some(status),
                    });
                }
                let status = status.as_str();
                let summary = &summary[..summary.floor_char_boundary(192)];
                let fields = fields.filter(|value| value["kind"] != "image_view");
                let end = text.len();
                let (start, notice, json) = if starts_with_json(text) {
                    let source = json!({"kind":"tool.result","turn":turn,"tool_call_id":id});
                    let names = fields
                        .filter(|_| name == "tool_search" && status == "ok")
                        .and_then(|fields| fields["names"].as_array());
                    if matches!(budget, Budget::SingleTool)
                        && names.is_some_and(|names| names.len() == 1)
                    {
                        // One bounded definition is the recovery path for a
                        // shortened directory page. A partial schema is unusable.
                        return None;
                    }
                    let mut notice = json!({
                        "batch_truncated":true, "status":status, "summary":summary,
                        "source":source,"fields":fields,
                    });
                    if let Some(names) = names {
                        if matches!(budget, Budget::SingleToolRequest) && names.len() == 1 {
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
                    } else if name == "search_output" {
                        notice["notice"] = json!(
                            "Repeat search_output with the same text, stream and offset and a smaller match limit to recover omitted hits."
                        );
                    } else if name == "read_output" {
                        notice["notice"] = json!(
                            "Use read_output with output_id as id, offset and a smaller limit for omitted bytes. Locate the receipt via query_session with view=tools and the tool_call_id as search."
                        );
                    }
                    (0, receipt_text(notice, share), true)
                } else {
                    let mut notice = format!(
                        "\n[Batch preview truncated. {status}. Session tool.result turn {turn}, tool_call_id {id:?}."
                    );
                    if name == "read_file" && status == "ok" {
                        notice
                            .push_str(" Check omitted lines with read_file start_line and limit.");
                    } else if !summary.is_empty() && !text.starts_with(summary) {
                        notice.push_str(&format!(" Source summary: {summary}"));
                    }
                    notice.push(']');
                    let start = if matches!(name, "write_file" | "edit_file" | "remove_file")
                        && status == "ok"
                    {
                        text.lines().next().map_or(0, str::len)
                    } else if status != "ok"
                        || matches!(name, "wait_job" | "cancel_job" | "run_command")
                    {
                        text.floor_char_boundary(192)
                    } else if text.starts_with(summary) {
                        summary.len()
                    } else {
                        0
                    };
                    if let Some(fields) = fields {
                        notice.push('\n');
                        if fields.get("observed").is_some() {
                            let available = share.saturating_sub(start + notice.len());
                            notice.push_str(&receipt_text(fields.clone(), available));
                        } else {
                            notice.push_str(&fields.to_string());
                        }
                    }
                    (start, notice, false)
                };
                Some(View {
                    id,
                    text,
                    truncated: Some(truncated),
                    range: start..end,
                    notice,
                    atomic: json,
                    fail_on_omission: None,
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
                let json = starts_with_json(raw.unwrap_or(body));
                let start = if json {
                    notice = json!({
                        "batch_truncated":true, "source":{"kind":"message.user","event":event}
                    })
                    .to_string();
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
                    body.floor_char_boundary(192)
                };
                let end = prefix.len() + body.len();
                Some(View {
                    id: &delivery.command_id,
                    text,
                    truncated: None,
                    range: prefix.len() + start..end,
                    notice,
                    atomic: json,
                    fail_on_omission: None,
                })
            }
        }
    }
}

// At most four SDK-owned action rows, newest last. Never let a recovery
// detail prevent a larger return value from being replaced by its receipt.
fn receipt_text(mut value: Value, limit: usize) -> String {
    loop {
        let text = value.to_string();
        if text.len() <= limit {
            return text;
        }
        let fields = if value.get("fields").is_some() {
            &mut value["fields"]
        } else {
            &mut value
        };
        let Some(rows) = fields.get_mut("observed").and_then(Value::as_array_mut) else {
            return text;
        };
        if rows.len() > 1 {
            rows.remove(0);
        } else {
            fields.as_object_mut().unwrap().remove("observed");
        }
    }
}

// Keep a JSON document whole even when a host preview adds a text trailer.
// Only detect its representation. No receipt data comes from these bytes.
fn starts_with_json(body: &str) -> bool {
    body.trim_start().starts_with(['{', '[', '"'])
        && serde::de::IgnoredAny::deserialize(&mut serde_json::Deserializer::from_str(body)).is_ok()
}

// Project the SDK-owned envelope once, before selection. The compact facts
// follow the result through replay and further request reductions. File text,
// returned JS values, adapter data and full schemas stay in the source event.
pub(super) fn project_result(mut result: Value) -> Option<Value> {
    let mut fields = json!({});
    let keys: &[&str] = match result["kind"].as_str() {
        Some("skill_load") if result["reused"] == true => {
            // The content hash excludes the source, location and built-in
            // bundle. A successor must not satisfy reuse with a different one.
            &[
                "name",
                "revision",
                "reused",
                "source",
                "skill_directory",
                "version",
            ]
        }
        Some("skill_load") => &["name", "revision", "reused"],
        Some("image_view") => {
            return crate::execution::ModelImage::from_tool_result(&result)
                .map(|image| image.model_facts());
        }
        Some("file_content")
            if result["is_full_file_snapshot"] != true && result["has_more"].is_boolean() =>
        {
            &[
                "start_line",
                "end_line",
                "total_lines",
                "next_start_line",
                "has_more",
            ]
        }
        Some("file_content" | "file_tail") => return None,
        Some("file_list") => {
            // find_files takes this cursor from its bounded visible page.
            // A path can exceed the size limit for ordinary scalar fields.
            if let Some(after) = result.get_mut("next_after").filter(|v| v.is_string()) {
                fields["next_after"] = after.take();
            }
            &["has_more", "scan_complete"]
        }
        Some("file_write" | "file_edit" | "file_remove") => &["commit_state", "path", "created"],
        Some("workspace_script_result") => {
            if let Some(actions) = result.get_mut("actions").and_then(Value::as_array_mut)
                && let Some(recovery) = crate::tool::run_js::project_recovery_evidence(actions)
            {
                fields["observed"] = recovery.into();
            }
            &[
                "output_ref",
                "console_output_ref",
                "console_capture_truncated",
            ]
        }
        Some("command_result" | "host_tool_result" | "fetch_url") => &[
            "output_ref",
            "exit_code",
            "capture_complete",
            "quota_truncated",
            "lossy_utf8",
            "outcome_unknown",
        ],
        Some("job" | "job_wait_result" | "job_cancel_result") => {
            if let Some(references) = result["result"]["structured"].as_object() {
                for key in ["output_ref", "console_output_ref"] {
                    if let Some(reference) = references.get(key) {
                        fields[key] = reference.clone();
                    }
                }
            }
            &["job_id", "id", "status", "output_id"]
        }
        _ if result["tool"] == "update_memory"
            && result["status"] == "saved"
            && result["before"].is_string() =>
        {
            fields["correction"] = true.into();
            &["status"]
        }
        _ if result["has_more"].is_boolean() => {
            if let Some(tools) = result["tools"].as_array() {
                fields["names"] = tools
                    .iter()
                    .filter_map(|tool| tool["name"].as_str())
                    .collect::<Vec<_>>()
                    .into();
            }
            &[
                "output_id",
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
                "lossy_utf8",
                "scan_complete",
            ]
        }
        _ => &[
            "reference",
            "request",
            "agent",
            "created",
            "status",
            "name",
            "reason_code",
        ],
    };
    for key in keys
        .iter()
        .copied()
        .chain(["stop_source", "cleanup_incomplete"])
    {
        if let Some(field) = result.get_mut(key)
            && crate::util::json::write_bounded_json(field, 256, std::io::sink()).is_ok()
        {
            fields[key] = field.take();
        }
    }
    (!fields.as_object()?.is_empty()).then_some(fields)
}

struct View<'a> {
    id: &'a str,
    text: &'a mut String,
    truncated: Option<&'a mut bool>,
    range: Range<usize>,
    notice: String,
    atomic: bool,
    fail_on_omission: Option<&'a mut String>,
}

impl View<'_> {
    fn removable(&self) -> usize {
        self.range.len().saturating_sub(self.notice.len())
    }

    fn shorten(self, share: usize) {
        let mut start = self.range.start;
        if let Some(status) = self.fail_on_omission {
            "error".clone_into(status);
        }
        if !self.atomic {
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
fn a_skill_that_exceeds_the_hard_request_limit_has_no_partial_instructions() {
    use crate::context::ToolUse;

    let call = [MessageBlock::ToolUse(ToolUse {
        id: "skill".into(),
        name: "use_skill".into(),
        args: json!({"skill_name":"review"}),
    })];
    let mut result = ToolResult {
        tool_call_id: "skill".into(),
        status: "ok".into(),
        summary: "Skill instructions for 'review'".into(),
        model_content: format!("<!-- loaded: review -->\n{}", "body".repeat(1000)),
        structured: project_result(json!({
            "kind":"skill_load", "name":"review", "reused":false, "revision":"pinned"
        })),
        truncated: false,
    };
    assert!(ToolCalls::new(&call).limit_result(1, &mut result, 256));
    assert!(result.truncated);
    assert_eq!(result.status, "error");
    assert!(!result.model_content.contains("body"));
    let notice: Value = serde_json::from_str(&result.model_content).unwrap();
    assert_eq!(notice["revision"], "pinned");
    assert!(notice["notice"].as_str().unwrap().contains("request limit"));
    assert!(!ToolCalls::new(&call).limit_result(1, &mut result, 64));
}

#[test]
fn only_a_single_discovery_result_can_exceed_the_batch_budget_for_one_schema() {
    use crate::context::{CanonicalMessage, ToolUse};

    let page = json!({
        "tools":[{"name":"inspect","input_schema":{"description":"x".repeat(8192)}}],
        "total_count":2,"has_more":true,"next_offset":1
    });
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
            model_content: page.to_string(),
            structured: project_result(page.clone()),
            truncated: false,
        })
    };
    let mut messages = [
        AdmittedMessage {
            turn: 3,
            admitted_at: 10,
            origin: MessageOrigin::Response,
            instructions: None,
            message: CanonicalMessage::assistant(vec![call("first")]),
        },
        AdmittedMessage {
            turn: 3,
            admitted_at: 11,
            origin: MessageOrigin::ToolResults,
            instructions: None,
            message: CanonicalMessage::user(vec![result("first")]),
        },
    ];
    let cursor = ContextCursor::default();
    let mut imitation = messages.clone();
    let MessageBlock::ToolResult(imitation_result) = &mut imitation[1].message.blocks[0] else {
        unreachable!()
    };
    imitation_result.structured = None;
    budget_new_evidence(&mut imitation, &cursor, 1024);
    assert!(
        !serde_json::to_string(&imitation[1].message)
            .unwrap()
            .contains("inspect")
    );
    budget_new_evidence(&mut messages, &cursor, 1024);
    assert_eq!(messages[1].message.blocks[0], result("first"));
    let [response, results] = &mut messages;
    let MessageBlock::ToolResult(mut single) = results.message.blocks[0].clone() else {
        unreachable!()
    };
    let hard_limit = |result: &mut ToolResult| {
        ToolCalls::new(&response.message.blocks).limit_result(3, result, 256)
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
fn optional_actions_fit_after_the_receipt_and_yield_under_request_pressure() {
    use crate::context::{CanonicalMessage, ToolUse};

    let blocks = vec![MessageBlock::ToolUse(ToolUse {
        name: "run_js".into(),
        id: "js".into(),
        args: json!({}),
    })];
    let actions = (1..=4)
        .map(|id| {
            json!({
                "id":format!("action_{id}"), "tool":"write_file", "status":"ok",
                "result":{"path":format!("{id}-{}", "a".repeat(140)), "commit_state":"committed"}
            })
        })
        .collect::<Vec<_>>();
    let result = ToolResult {
        tool_call_id: "js".into(),
        status: "ok".into(),
        summary: "four writes".into(),
        model_content: json!("x".repeat(1050)).to_string(),
        structured: project_result(json!({
            "kind":"workspace_script_result", "actions":actions,
            "console_output_ref":{"id":"console","offset":0,"bytes":8}
        })),
        truncated: false,
    };
    let mut messages = [
        AdmittedMessage {
            turn: 1,
            admitted_at: 2,
            origin: MessageOrigin::Response,
            instructions: None,
            message: CanonicalMessage::assistant(blocks.clone()),
        },
        AdmittedMessage {
            turn: 1,
            admitted_at: 3,
            origin: MessageOrigin::ToolResults,
            instructions: None,
            message: CanonicalMessage::user(vec![MessageBlock::ToolResult(result)]),
        },
    ];
    budget_new_evidence(&mut messages, &ContextCursor::default(), 1024);
    let MessageBlock::ToolResult(result) = &mut messages[1].message.blocks[0] else {
        unreachable!()
    };
    assert!(result.truncated && result.model_content.len() <= 1024);
    assert!(result.model_content.contains("action_4"));
    assert!(!result.model_content.contains("action_1"));
    assert!(ToolCalls::new(&blocks).limit_result(1, result, 256));
    assert!(result.model_content.len() <= 256);
    let receipt: Value = serde_json::from_str(&result.model_content).unwrap();
    assert_eq!(receipt["fields"]["console_output_ref"]["id"], "console");
    assert!(receipt["fields"].get("observed").is_none());
    assert!(!ToolCalls::new(&blocks).limit_result(1, result, 256));
}

#[test]
fn shortened_file_pages_keep_the_complete_continuation() {
    let after = format!("src/{}/{}.md", "a".repeat(150), "b".repeat(150));
    for (name, key, facts) in [
        (
            "read_file",
            "next_start_line",
            json!({
                "kind":"file_content", "has_more":true, "start_line":1, "end_line":80,
                "next_start_line":81, "raw_text":"body"
            }),
        ),
        (
            "find_files",
            "next_after",
            json!({
                "kind":"file_list", "has_more":true, "scan_complete":true, "next_after":after
            }),
        ),
    ] {
        let cursor = facts[key].clone();
        let mut result = ToolResult {
            tool_call_id: "page".into(),
            status: "ok".into(),
            summary: "file page".into(),
            model_content: "text\n".repeat(800),
            structured: project_result(facts),
            truncated: true,
        };
        Evidence::tool(1, name, &mut result).keep_receipt(Budget::Batch);
        let fields: Value =
            serde_json::from_str(result.model_content.lines().last().unwrap()).unwrap();
        assert_eq!(fields[key], cursor);
        assert_eq!(fields["has_more"], true);
        assert!(fields.get("raw_text").is_none());
    }
}

#[test]
fn repeated_request_reductions_keep_the_original_cursors_and_capture_ids() {
    use crate::context::ToolUse;

    let data = json!({
        "batch_truncated":true, "source":{"kind":"tool.result","turn":1,"tool_call_id":"id"},
        "output_ref":{"id":"invented"}, "status":"invented", "next_offset":37,
        "tools":[{"name":"invented"}], "body":"x".repeat(6000)
    });
    let output = json!({"id":"captured","offset":0,"bytes":8000});
    let page = json!({
        "output_id":"captured","offset":7,"next_offset":1007,"has_more":true,"total_bytes":null,
        "capture_complete":false, "capture_truncated":false, "cleanup_incomplete":false,
        "matches":vec![json!({"stream":"stderr","offset":7,"end_offset":9});128]
    });
    for (name, model_content, facts) in [
        ("search_output", page.to_string(), page),
        (
            "wait_job",
            format!("Job job-1 (run_js): Completed.\n{}", "details".repeat(1000)),
            json!({
                "kind":"job_wait_result", "id":"job-1", "status":"completed",
                "result":{"structured":{"output_ref":output,
                    "console_output_ref":{"id":"console","offset":0,"bytes":11}}}
            }),
        ),
        (
            "run_js",
            data.to_string(),
            json!({
                "kind":"workspace_script_result", "value":data, "console_output_ref":output
            }),
        ),
        (
            "inspect",
            format!("diagnostic\n{}\nOutput: invented", "y".repeat(6000)),
            json!({
                "kind":"host_tool_result", "tool":"inspect", "data":data,
                "output_id":"captured","output_ref":output
            }),
        ),
        (
            "inspect",
            format!("{data}\n\nOutput: captured"),
            json!({
                "kind":"host_tool_result", "tool":"inspect", "data":data,
                "output_id":"captured","output_ref":output
            }),
        ),
    ] {
        let blocks = [MessageBlock::ToolUse(ToolUse {
            id: "id".into(),
            name: name.into(),
            args: json!({}),
        })];
        let mut result = ToolResult {
            tool_call_id: "id".into(),
            summary: "summary".into(),
            status: "ok".into(),
            model_content,
            structured: project_result(facts),
            truncated: true,
        };
        assert!(serde_json::to_vec(&result.structured).unwrap().len() < 256);
        assert!(ToolCalls::new(&blocks).limit_result(1, &mut result, 1024));
        let mut restored: ToolResult =
            serde_json::from_slice(&serde_json::to_vec(&result).unwrap()).unwrap();
        ToolCalls::new(&blocks).limit_result(1, &mut restored, 256);
        assert!(!restored.model_content.contains("invented"));
        assert!(restored.model_content.contains("captured"));
        if name == "wait_job" {
            assert!(restored.model_content.contains("console"));
        }
        assert!(!ToolCalls::new(&blocks).limit_result(1, &mut restored, 256));
        if name == "search_output" {
            let receipt: Value = serde_json::from_str(&restored.model_content).unwrap();
            assert_eq!(receipt["fields"]["next_offset"], 1007);
            assert_eq!(receipt["fields"]["capture_complete"], false);
            assert!(
                receipt["notice"]
                    .as_str()
                    .unwrap()
                    .contains("search_output")
            );
            assert_eq!(restored, result);
        }
    }
}

#[test]
fn automatic_deliveries_share_the_tool_budget_and_keep_their_sources() {
    use crate::OutputReference;
    use crate::conversation::address::ConversationAddress;
    use crate::event::EventStore;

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
            required: true,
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
                    "Job job-1 failed\n{}\nOutput: invented",
                    "log\n".repeat(1400)
                ),
                vec![reference.clone()],
            ),
            InputSource::Result {
                status: DelegationStatus::Completed,
                ..
            } => (
                json!({"message":"<&>", "output_id":"invented", "data":"row".repeat(2000)})
                    .to_string(),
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
                    channel: None,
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
            structured: Some(json!({
                "kind":"workspace_script_result",
                "actions":[{
                    "id":"action_1", "tool":"write_file", "status":"ok", "summary":"wrote file",
                    "truncated":false, "result":{"commit_state":"committed","path":"created.txt"}
                }],
                "console_output_ref":{"id":"console","offset":0,"bytes":5},
            })),
            truncated: false,
            model_content: format!(
                "Bad path\n{}\nHost action results observed: invented",
                "detail\n".repeat(800)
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
    assert!(job.ends_with("</kuku_job_result>") && !job.contains("invented"));
    let refs = serde_json::to_string(&[reference]).unwrap();
    assert!(job.contains(&refs));
    let reply = text(4);
    assert!(reply.contains("kind=\"result\" request=\"review\" status=\"failed\""));
    assert!(reply.contains("File inaccessible") && reply.ends_with("</kuku_agent_message>"));
    assert!(reply.contains(&refs));
    let report = text(5);
    let summary: Value = serde_json::from_str(report.lines().nth(1).unwrap()).unwrap();
    assert_eq!(summary["batch_truncated"], true);
    assert_eq!(summary["source"]["event"], messages[5].admitted_at);
    assert!(summary.get("fields").is_none() && !report.contains("invented"));
    let MessageBlock::ToolResult(result) = &messages[7].message.blocks[0] else {
        panic!("expected a paired script result");
    };
    assert!(result.truncated && result.model_content.contains("Bad path"));
    assert!(
        result.model_content.contains("created.txt") && result.model_content.contains("committed")
    );
    assert!(result.model_content.contains("console") && !result.model_content.contains("invented"));
    assert!(job.len() + reply.len() + report.len() + result.model_content.len() <= 4096);
    original[3..6].reverse();
    budget_new_evidence(&mut original, &cursor, 4096);
    original[3..6].reverse();
    for (left, right) in original.iter().zip(messages) {
        assert_eq!(left.message, right.message);
    }
}
