//! Match durable calls, prepared inputs, dispatch and results. Live pipe updates
//! can trail the durable cursor and may never reopen a completed call.

use std::collections::HashMap;
use std::path::Path;

use kuku::ToolEvent;
use serde_json::{Value, json};

use super::{files, script, tool, tool_call_id};

#[derive(Default)]
pub(super) struct Calls {
    pending: HashMap<String, Call>,
    scripts: script::Scripts,
    jobs: HashMap<String, Job>,
}

struct Job {
    turn: u64,
    call: String,
    tool: String,
}

struct Call {
    name: String,
    args: Value,
    // In ACP v1 each content update replaces the previous content. Publish
    // geometrically growing prefixes so a busy pipe costs linear bandwidth.
    preview: String,
    published: usize,
}

impl Calls {
    pub(super) fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub(super) fn cancel_pending(&mut self) -> Vec<Value> {
        let cancelled = self
            .pending
            .keys()
            .map(|id| {
                json!({
                    "sessionUpdate":"tool_call_update","toolCallId":id,"status":"cancelled"
                })
            })
            .collect();
        self.clear();
        cancelled
    }

    pub(super) fn clear(&mut self) {
        for id in self.pending.keys() {
            self.scripts.forget(id);
        }
        self.pending.clear();
    }

    pub(super) fn begin(&mut self, id: String, name: &str, args: &Value, cwd: &Path) -> Value {
        let (name, args) = kuku::tool_action(name, args);
        let update = start(&id, name, args, cwd);
        self.pending.insert(
            id,
            Call {
                name: name.to_owned(),
                args: args.clone(),
                preview: String::new(),
                published: 0,
            },
        );
        update
    }

    pub(super) fn progress(&mut self, turn: u64, value: &Value, cwd: &Path) -> Vec<Value> {
        let prepared = match value["kind"].as_str() {
            Some("workspace.action") => {
                if let Some(call) = value["tool_call_id"].as_str()
                    && (self.pending.contains_key(&tool_call_id(turn, call))
                        || self
                            .jobs
                            .values()
                            .any(|job| job.turn == turn && job.call == call))
                {
                    return self.scripts.observe(value, cwd);
                }
                return Vec::new();
            }
            Some("runtime.tool_prepared") => true,
            Some("runtime.tool_dispatched") => false,
            _ => return Vec::new(),
        };
        let Some(call) = value["tool_call_id"].as_str() else {
            return Vec::new();
        };
        let id = tool_call_id(turn, call);
        let Some(active) = self.pending.get_mut(&id) else {
            return Vec::new();
        };
        let mut update = if prepared {
            let args = &value["args"];
            if args == &active.args && value["binding"].is_null() {
                return Vec::new();
            }
            active.args = args.clone();
            let mut update = start(&id, &active.name, args, cwd);
            if let Some(binding) = value.get("binding") {
                update["_meta"]["kuku.dev/binding"] = binding.clone();
            }
            update
        } else {
            json!({"toolCallId":id, "status":"in_progress"})
        };
        update["sessionUpdate"] = "tool_call_update".into();
        vec![update]
    }

    pub(super) fn output(&mut self, turn: u64, call: &str, event: &ToolEvent) -> Vec<Value> {
        const LIMIT: usize = 64 * 1024;
        let id = tool_call_id(turn, call);
        let Some(active) = self.pending.get_mut(&id) else {
            return Vec::new();
        };
        let text = match event {
            ToolEvent::Stdout { text } | ToolEvent::Stderr { text } => text,
            _ => return Vec::new(),
        };
        let remaining = LIMIT - active.preview.len();
        let len = text.floor_char_boundary(remaining.min(text.len()));
        if len == 0 {
            return Vec::new();
        }
        active.preview.push_str(&text[..len]);
        if active.preview.len() < active.published * 2 && len < remaining {
            return Vec::new();
        }
        active.published = active.preview.len();
        vec![json!({
            "sessionUpdate":"tool_call_update", "toolCallId":id, "status":"in_progress",
            "content":[{"type":"content","content":{"type":"text","text":active.preview}}]
        })]
    }

    pub(super) fn finish(&mut self, payload: &kuku::event::EventPayload, cwd: &Path) -> Vec<Value> {
        let kuku::event::EventPayload::ToolResult {
            turn,
            tool_call_id: call,
            status,
            summary,
            model_content,
            structured,
            truncated,
            ..
        } = payload
        else {
            unreachable!("only called for tool results")
        };
        let id = tool_call_id(*turn, call);
        let active = self.pending.remove(&id);
        // A resumed Session may return a result for an earlier unobserved call.
        let (name, args) = active.as_ref().map_or(("", &Value::Null), |entry| {
            (entry.name.as_str(), &entry.args)
        });
        if let Some(handle) = structured
            && matches!(name, "run_js" | "run_command")
            && handle["kind"] == "job"
            && handle["tool"] == name
            && handle["status"] == "running"
            && let Some(job_id) = handle["job_id"].as_str()
        {
            self.jobs.insert(
                job_id.to_owned(),
                Job {
                    turn: *turn,
                    call: call.clone(),
                    tool: name.to_owned(),
                },
            );
            return vec![json!({
                "sessionUpdate":"tool_call_update", "toolCallId":id, "status":"in_progress",
                "content":[{"type":"content","content":{"type":"text","text":summary}}],
                "rawOutput":{"structured":handle}
            })];
        }
        let mut updates = if name == "run_js" {
            self.scripts.finish(*turn, call, structured.as_ref(), cwd)
        } else {
            Vec::new()
        };
        updates.push(end(
            &id,
            name,
            args,
            status,
            summary,
            model_content,
            structured.as_ref(),
            *truncated,
            cwd,
        ));
        updates
    }

    pub(super) fn job_finished(&mut self, record: &Value, cwd: &Path) -> Vec<Value> {
        let Some(job_id) = record["job_id"].as_str() else {
            return Vec::new();
        };
        let Some(job) = self.jobs.remove(job_id) else {
            return Vec::new();
        };
        let result = &record["result"];
        let facts = result.get("structured").filter(|v| !v.is_null());
        let mut updates = if job.tool == "run_js" {
            self.scripts.finish(job.turn, &job.call, facts, cwd)
        } else {
            Vec::new()
        };
        let mut update = end(
            &tool_call_id(job.turn, &job.call),
            &job.tool,
            &Value::Null,
            result["status"].as_str().unwrap_or("unknown"),
            result["summary"].as_str().unwrap_or_default(),
            record["delivery"]["text"].as_str().unwrap_or_default(),
            facts,
            result["truncated"] == true,
            cwd,
        );
        if record["status"] != "completed" {
            update["status"] = "failed".into();
        }
        update["rawOutput"]["jobId"] = job_id.into();
        updates.push(update);
        updates
    }
}

pub(crate) fn start(id: &str, name: &str, args: &Value, cwd: &Path) -> Value {
    let mut update = tool::describe(name, args);
    update["sessionUpdate"] = "tool_call".into();
    update["toolCallId"] = id.into();
    update["status"] = "pending".into();
    files::annotate(&mut update, name, args, None, cwd);
    update
}

#[expect(
    clippy::too_many_arguments,
    reason = "Direct and script receipts share these borrowed result fields"
)]
pub(super) fn end(
    id: &str,
    name: &str,
    args: &Value,
    status: &str,
    summary: &str,
    model_content: &str,
    structured: Option<&Value>,
    truncated: bool,
    cwd: &Path,
) -> Value {
    let mut update = tool::result(name, status, summary, model_content, structured, truncated);
    update["sessionUpdate"] = "tool_call_update".into();
    update["toolCallId"] = id.into();
    // Observing a process exit can succeed even when the process itself failed.
    let failed = status != "ok"
        || (name == "run_command"
            && structured.is_some_and(|facts| {
                facts["signal"].is_number()
                    || facts["exit_code"].as_i64().is_some_and(|code| code != 0)
            }));
    update["status"] = if failed { "failed" } else { "completed" }.into();
    files::annotate(&mut update, name, args, structured, cwd);
    update
}
