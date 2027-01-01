//! Project durable host receipts and the parent run_js result onto the same ACP calls.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use serde_json::{Value, json};

use super::{action_call_id, end, start, tool_call_id};

const UNCONFIRMED: &str = "Host action outcome is unconfirmed";

#[derive(Default)]
pub(super) struct Scripts {
    calls: HashMap<String, BTreeMap<usize, Action>>,
}

// Only in-flight actions need their inputs. Keep the ordinal after completion
// to suppress the same action in the script's final list.
enum Action {
    Dispatched { tool: String, args: Value },
    Finished,
}

impl Scripts {
    pub(super) fn observe(&mut self, event: &Value, cwd: &Path) -> Vec<Value> {
        let (
            Some(turn),
            Some(parent),
            Some(full),
            Some(tool),
            Some(status @ ("dispatched" | "ok" | "error" | "blocked" | "cancelled")),
        ) = (
            event["turn"].as_u64(),
            event["tool_call_id"].as_str(),
            event["action_id"].as_str(),
            event["tool"].as_str(),
            event["status"].as_str(),
        )
        else {
            return vec![];
        };
        let Some((owner, local)) = full.rsplit_once('/') else {
            return vec![];
        };
        if owner != parent || parent.is_empty() || tool.is_empty() {
            return vec![];
        }
        let Some(number) = ordinal(local) else {
            return vec![];
        };
        let parent_id = tool_call_id(turn, parent);
        let actions = self.calls.entry(parent_id.clone()).or_default();
        let facts = &event["facts"];
        let id = action_call_id(turn, parent, local);
        if status == "dispatched" {
            if actions.contains_key(&number) {
                return vec![];
            }
            let (mut update, args) = receipt_start(&id, tool, event, cwd);
            update["status"] = "in_progress".into();
            actions.insert(
                number,
                Action::Dispatched {
                    tool: tool.into(),
                    args,
                },
            );
            return vec![child(update, &parent_id)];
        }
        let mut updates = Vec::new();
        let args = match actions.insert(number, Action::Finished) {
            Some(Action::Finished) => return updates,
            Some(Action::Dispatched { args, .. }) => args,
            None => {
                // Denials have no dispatch. An observer can also join mid-call.
                let (update, args) = receipt_start(&id, tool, event, cwd);
                updates.push(child(update, &parent_id));
                args
            }
        };
        let summary = facts["summary"]
            .as_str()
            .or_else(|| facts["reason"].as_str());
        let (status, summary) = outcome(status, facts, summary);
        let update = end(
            &id,
            tool,
            &args,
            status,
            summary,
            facts["model_content"].as_str().unwrap_or_default(),
            Some(facts),
            facts["truncated"] == true || preview_truncated(facts),
            cwd,
        );
        updates.push(child(update, &parent_id));
        updates
    }

    pub(super) fn finish(
        &mut self,
        turn: u64,
        parent: &str,
        structured: Option<&Value>,
        cwd: &Path,
    ) -> Vec<Value> {
        // A Job handle reports promotion, not the outcome of any running action.
        if structured.is_some_and(|result| result["kind"] == "job") {
            return vec![];
        }
        let parent_id = tool_call_id(turn, parent);
        let mut actions = self.calls.remove(&parent_id).unwrap_or_default();
        let mut updates = Vec::new();
        // Only this host-owned list is authoritative. The script's return value
        // and any data returned by individual tools can contain arbitrary JSON.
        if let Some(records) = structured
            .filter(|result| result["kind"] == "workspace_script_result")
            .and_then(|result| result["actions"].as_array())
        {
            for record in records {
                let (
                    Some(local),
                    Some(tool),
                    Some(status @ ("ok" | "error" | "blocked" | "cancelled" | "unknown")),
                ) = (
                    record["id"].as_str(),
                    record["tool"].as_str().filter(|name| !name.is_empty()),
                    record["status"].as_str(),
                )
                else {
                    continue;
                };
                let Some(number) = ordinal(local) else {
                    continue;
                };
                let previous = actions.insert(number, Action::Finished);
                if matches!(previous, Some(Action::Finished)) {
                    continue;
                }
                let result = &record["result"];
                let id = action_call_id(turn, parent, local);
                let args = if let Some(Action::Dispatched { args, .. }) = previous {
                    args
                } else {
                    let args = result_args(tool, result);
                    updates.push(child(start(&id, tool, &args, cwd), &parent_id));
                    args
                };
                let (status, summary) = outcome(status, result, record["summary"].as_str());
                let preview = if native_read(tool) {
                    result["model_content"].as_str().unwrap_or_default()
                } else {
                    ""
                };
                let update = end(
                    &id,
                    tool,
                    &args,
                    status,
                    summary,
                    preview,
                    record.get("result"),
                    record["truncated"] == true || preview_truncated(result),
                    cwd,
                );
                updates.push(child(update, &parent_id));
            }
        }
        for (number, action) in actions {
            if let Action::Dispatched { tool, args } = action {
                let id = action_call_id(turn, parent, &format!("action_{number}"));
                let update = end(
                    &id,
                    &tool,
                    &args,
                    "unknown",
                    UNCONFIRMED,
                    "",
                    Some(&json!({"outcome_unknown": true})),
                    false,
                    cwd,
                );
                updates.push(child(update, &parent_id));
            }
        }
        updates
    }

    pub(super) fn forget(&mut self, parent: &str) {
        self.calls.remove(parent);
    }
}

fn ordinal(local: &str) -> Option<usize> {
    let digits = local.strip_prefix("action_")?;
    if digits.starts_with(['0', '+']) {
        return None;
    }
    digits.parse().ok()
}

fn child(mut update: Value, parent_id: &str) -> Value {
    update["_meta"]["kuku.dev/parentToolCallId"] = parent_id.into();
    update
}

fn preview_truncated(facts: &Value) -> bool {
    facts["model_content_truncated"] == true || facts["data_truncated"] == true
}

fn outcome<'a>(status: &'a str, facts: &Value, summary: Option<&'a str>) -> (&'a str, &'a str) {
    let summary = summary.filter(|text| !text.is_empty());
    if facts["outcome_unknown"] == true || status == "unknown" {
        ("unknown", summary.unwrap_or(UNCONFIRMED))
    } else {
        (status, summary.unwrap_or(status))
    }
}

fn receipt_start(id: &str, tool: &str, event: &Value, cwd: &Path) -> (Value, Value) {
    let facts = &event["facts"];
    let mut args = facts
        .get("arguments")
        .filter(|args| args.is_object())
        .cloned()
        .unwrap_or_else(|| json!({}));
    if let Some(target) = event["target"].as_str() {
        let field = match tool {
            "save_value" => "name",
            "read_output" | "search_output" | "append_output" | "finish_output" => "id",
            _ => "path",
        };
        args[field] = target.into();
    }
    let truncated = facts["arguments_truncated"] == true;
    if truncated
        && tool == "run_command"
        && let Some(input) = args.as_object_mut()
    {
        input.remove("args");
    }
    let mut update = start(id, tool, &args, cwd);
    if facts["binding"].is_object() {
        update["_meta"]["kuku.dev/binding"] = facts["binding"].clone();
    }
    if truncated {
        update["_meta"]["kuku.dev/argumentsTruncated"] = true.into();
        // The SDK may keep just the executable. Don't let the client treat
        // that selector as a complete, repeatable command line.
        if tool == "run_command"
            && let Some(input) = update["rawInput"].as_object_mut()
        {
            input.remove("command");
        }
        if let Some(title) = update["title"].as_str() {
            update["title"] = format!("{title} · arguments truncated").into();
        }
    }
    (update, args)
}

// Only these builtins get their prepared arguments and preview in the parent
// action list. Never promote response data from external tools to call inputs.
fn native_read(tool: &str) -> bool {
    matches!(
        tool,
        "read_file"
            | "stat_file"
            | "find_files"
            | "search_text"
            | "read_output"
            | "search_output"
            | "list_values"
            | "tool_search"
    )
}

fn result_args(tool: &str, result: &Value) -> Value {
    if native_read(tool) && result["arguments"].is_object() {
        return result["arguments"].clone();
    }
    let fields: &[&str] = match tool {
        "read_file" => &["path", "start_line"],
        "stat_file" | "write_file" | "edit_file" | "remove_file" => &["path"],
        "find_files" => &["path", "pattern"],
        "search_text" => &["path", "pattern", "include", "view", "offset", "limit"],
        "save_value" => &["name"],
        "append_output" | "finish_output" => &["id"],
        "read_output" | "search_output" => &["offset"],
        "run_command" if result["invocation"]["args"].is_array() => {
            return result["invocation"].clone();
        }
        _ => &[],
    };
    let mut args = json!({});
    for &key in fields {
        if !result[key].is_null() {
            args[key] = result[key].clone();
        }
    }
    if matches!(tool, "read_output" | "search_output") && result["output_id"].is_string() {
        args["id"] = result["output_id"].clone();
    }
    args
}

#[cfg(test)]
mod tests;
