mod actions;
mod directories;
mod facts;
pub(crate) mod file_stream;
mod host;
mod outputs;
mod receipts;
mod recovery;
mod runtime;
#[cfg(test)]
mod tests;
mod vm;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tool::ToolDefinition;

pub(crate) use actions::WorkspaceActions;
pub(crate) use facts::WorkspaceScriptOperation as ScriptOperation;
pub use facts::{
    WorkspaceScriptActionFacts, WorkspaceScriptActionStatus, WorkspaceScriptFacts,
    WorkspaceScriptOperation, WorkspaceScriptResultKind,
};
pub(crate) use host::{ScriptCall, ScriptExecution, ScriptFuture, ScriptHost};
pub(crate) use receipts::ReceiptBudget;
pub(crate) use recovery::{
    add_process_observations, append_recovery_evidence, command_failure_evidence,
    project_recovery_evidence,
};
pub(crate) use runtime::{contains_unsafe_integer, execute};

pub(crate) const MAX_SCRIPT_ACTIONS: usize = 2048;
pub(crate) const MAX_ACTION_FACT_BYTES: usize = 8192;
pub(crate) const MAX_RECEIPT_PREVIEW_BYTES: usize = 2048;
pub(crate) const MAX_SAFE_INTEGER: u64 = (1 << f64::MANTISSA_DIGITS) - 1;
const MAX_SCRIPT_RESULT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_OUTPUT_TEXT_BYTES: usize = 1024 * 1024;
pub(crate) const SCRIPT_DESCRIPTION: &str = include_str!("../../../prompts/tools/run-js.md");

/// Bounds one disposable workspace JavaScript worker and its host operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceScriptLimits {
    /// Maximum bytes in the QuickJS heap.
    pub heap_bytes: usize,
    /// Maximum bytes in the QuickJS stack.
    pub stack_bytes: usize,
    /// JavaScript time including timer-only waits, excluding worker admission and host waits.
    pub timeout_ms: u64,
    /// Maximum UTF-8 bytes in one script function body.
    pub source_bytes: usize,
    /// Maximum serialized bytes returned inline. The Session can retain larger or deeply nested JSON.
    pub result_bytes: usize,
    /// Maximum serialized bytes in one host request or response.
    pub host_bytes: usize,
    /// Maximum serialized request bytes waiting for or using host capacity.
    pub queued_bytes: usize,
    /// Maximum bytes in a workspace file read by one host operation.
    pub file_bytes: usize,
    /// Maximum simultaneously executing host operations within one worker.
    pub active_operations: usize,
    /// Maximum pending host operations per worker. The same limit applies separately to pending timers.
    pub queued_operations: usize,
    /// Maximum host operations accepted during one worker's lifetime.
    pub actions: usize,
    /// Maximum derived outputs created by one worker.
    pub derived_outputs: usize,
    /// Maximum captured bytes across derived outputs created by one worker.
    pub derived_bytes: u64,
}

impl Default for WorkspaceScriptLimits {
    fn default() -> Self {
        Self {
            heap_bytes: 32 * 1024 * 1024,
            stack_bytes: 512 * 1024,
            timeout_ms: 30_000,
            source_bytes: 256 * 1024,
            result_bytes: 16 * 1024,
            host_bytes: 4 * 1024 * 1024,
            queued_bytes: 8 * 1024 * 1024,
            file_bytes: 4 * 1024 * 1024,
            active_operations: 4,
            queued_operations: 64,
            actions: 1024,
            derived_outputs: 8,
            derived_bytes: 8 * 1024 * 1024,
        }
    }
}

impl WorkspaceScriptLimits {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if self.heap_bytes < 1024 * 1024
            || self.stack_bytes < 64 * 1024
            || self.stack_bytes > 8 * 1024 * 1024
            || self.timeout_ms == 0
            || self.source_bytes == 0
            || self.result_bytes < 128
            || self.result_bytes > MAX_SCRIPT_RESULT_BYTES
            || self.host_bytes < 1024
            || self.host_bytes > tokio::sync::Semaphore::MAX_PERMITS.min(u32::MAX as usize)
            || self.queued_bytes < self.host_bytes
            || self.file_bytes == 0
            || self.active_operations == 0
            || self.queued_operations < self.active_operations
            || self.queued_operations > tokio::sync::Semaphore::MAX_PERMITS
            || self.actions == 0
            || self.actions > MAX_SCRIPT_ACTIONS
            || self.derived_outputs == 0
            || self.derived_bytes < 4096
        {
            return Err("invalid run_js heap, stack, time, byte or operation limits".into());
        }
        Ok(())
    }
}

pub(crate) fn definition() -> ToolDefinition {
    ToolDefinition {
        name: "run_js".into(),
        description: SCRIPT_DESCRIPTION.trim().into(),
        input_schema: json!({
            "type":"object",
            "properties":{
                "code":{"type":"string","minLength":1,"description":"JavaScript async function body with a JSON return value."},
                "background":{"type":"boolean","default":false,"description":"After the script worker starts, return a Job handle if it is still running after one second."},
                "timeout":{"type":"integer","minimum":1,"maximum":u32::MAX,"description":"Optional total lifetime in seconds including time waiting for the worker or host operations. Defaults to 300 within the host limit."},
                "title":crate::tool::registry::action_title_schema()
            },
            "required":["code"],
            "additionalProperties":false
        }),
        read_only: false,
        risk: "execute".into(),
    }
}

pub(crate) fn method_definitions(
    mut lookup: impl FnMut(ScriptOperation) -> Option<ToolDefinition>,
) -> Vec<ToolDefinition> {
    let mut methods: Vec<_> = ScriptOperation::ALL
        .iter()
        .filter(|op| !op.is_output_writer())
        .filter_map(|op| {
            let mut method = lookup(op.clone())?;
            if matches!(op, ScriptOperation::ReadFile | ScriptOperation::ReadOutput) {
                // These calls return readers by default, unlike their top-level counterparts.
                method.description = format!("tools.{}", method_result(op));
            }
            Some(method)
        })
        .collect();
    methods.extend(outputs::definitions());
    let can_read = methods.iter().any(|method| method.name == "read_output");
    if let Some(command) = methods
        .iter_mut()
        .find(|method| method.name == "run_command")
    {
        outputs::describe_script_command(command, can_read);
    }
    if let Some(file) = methods.iter_mut().find(|method| method.name == "read_file") {
        // The script always receives the requested bytes. Only a direct model
        // call can substitute a pointer to a previously admitted page.
        if let Some(fields) = file.input_schema["properties"].as_object_mut() {
            fields.remove("reread");
        }
        file.input_schema["properties"]["stream"] = json!({
            "type":"boolean",
            "description":"Use whole-file readers without raw_text or content_hash. Omit start_line, limit and tail."
        });
    }
    methods
}

pub(crate) fn describe_selected_tools(tools: &mut [ToolDefinition]) {
    let Some(index) = tools.iter().position(|tool| tool.name == "run_js") else {
        return;
    };
    tools[index].description = script_description(SCRIPT_DESCRIPTION, |name| {
        tools
            .iter()
            .find(|tool| tool.name == name)
            .map(|tool| &tool.input_schema)
    });
}

/// Only borrow the selected schemas. The VM builds its own callable definitions
/// when a script runs, independently of the host's choice of introduction.
pub(crate) fn script_description<'a>(
    intro: &str,
    schema: impl Fn(&str) -> Option<&'a Value>,
) -> String {
    let mut description = intro.trim().to_owned();
    if !description.is_empty() {
        description.push('\n');
    }
    let enabled = |name: &str| schema(name).is_some();
    if let Some(command) = schema("run_command") {
        description.push_str(&outputs::command_description(
            command,
            enabled("read_output"),
        ));
    }
    if enabled("read_file") || enabled("read_output") || enabled("run_command") {
        description.push_str(concat!(
            "For whole inputs use await reader.text() or await reader.json() up to 1 MiB, ",
            "or for await (const line of reader.lines()) up to 128 KiB per line. ",
            "These readers throw on gaps or lossy data.\n",
        ));
    }
    if enabled("edit_file") || enabled("write_file") || enabled("remove_file") {
        description.push_str("Pass a verified content_hash as expected_version. Omit it only when no check is intended. Explicit expected_version:undefined is rejected.\n");
    }
    for op in ScriptOperation::ALL {
        let contract = method_result(op);
        if !contract.is_empty() && (op.is_output_writer() || enabled(op.name())) {
            description.push_str("tools.");
            description.push_str(contract);
            description.push('\n');
        }
    }
    description
}

fn method_result(operation: &ScriptOperation) -> &'static str {
    use ScriptOperation as Op;
    match operation {
        Op::FindFiles => concat!(
            "find_files({path?,pattern?,max_depth?,after?,limit?}) returns paths (string[]), entry_count, scan_complete, has_more and next_after. ",
            "Page with after:next_after while has_more. Check scan_complete for totals.",
        ),
        Op::ReadFile => concat!(
            "read_file({path,start_line?,limit?,tail?,stream?}) with path alone returns full raw_text, content_hash and whole-file readers. ",
            "With start_line or limit, raw_text covers the page and content_hash covers the entire file. A page alone may be a partial read. Continue at next_start_line. ",
            "A tail:N preview has raw_text but no hash. Pages and tails have no whole-file readers. ",
            "Oversized snapshots throw. Use {path,stream:true} for whole-file readers without raw_text, hash or edit evidence.",
        ),
        Op::SearchText => concat!(
            "search_text({pattern,path?,include?,view?,offset?,limit?,context?}) returns matches (path,line_number,line,line_truncated), scan_complete, has_more and next_offset. ",
            "With context:2, read nearby lines separately from context_lines. Check context_truncated for gaps. ",
            "For view:'files' or 'count', offset counts files and matches contains {path,match_count}. total_match_count counts matching lines in verified files. Check scan_complete separately.",
        ),
        Op::EditFile => {
            "edit_file({path,old_text,new_text,replace_all?,expected_version?,brief?}) returns replacement_count and content_hash_after."
        }
        Op::WriteFile => {
            "write_file({path,content,expected_version?,brief?}) returns content_hash_after and bytes_written."
        }
        Op::StatFile => {
            "stat_file({path,version?}) returns exists and entry_kind. Set version:true for a regular file's content_hash."
        }
        Op::RemoveFile => {
            "remove_file({path,expected_version?,brief?}) returns bytes_removed. Requires expected_version or a full read here."
        }
        Op::RunCommand | Op::External(_) => "",
        Op::ToolSearch => concat!(
            "tool_search({names:[exactName]}) or tools.tool_search({query,source?,offset?,limit?}) returns tools (name, input_schema, scriptable, deferred), has_more and next_offset. ",
            "If external .data is absent, check capture_complete and use only the .output_ref byte range [offset, offset + bytes).",
        ),
        Op::ReadOutput => concat!(
            "read_output({id or name,offset?,limit?}) with offset or limit returns a byte page with segments, next_offset and has_more, without whole-output readers. ",
            "Byte pages can split UTF-8 characters. Use line_records() for text or reassemble segments using raw_bytes when present. ",
            "With just {id} or {name}, out.text(), out.json() and out.lines() default to stdout and accept 'stderr'. ",
            "Iterate out.chunks() for raw pages or out.line_records() for text, stream, offset, next_offset and flags from both streams (optionally pass 'stdout' or 'stderr'). ",
            "On pages, complete means the writer finished. Check capture_truncated and cleanup_incomplete separately.",
        ),
        Op::SearchOutput => {
            "search_output({id or name,text,stream?,offset?,limit?}) finds literal text per stream. matches contains {stream,offset,end_offset} in capture bytes. Follow next_offset while has_more, even on empty pages. Check capture_complete."
        }
        Op::SaveValue => "save_value({name,output_id or value,replace?}) returns reference.",
        Op::ListValues => "list_values({prefix?,after?,limit?}) returns values and next_after.",
        Op::CreateOutput => "create_output({}) returns id.",
        Op::AppendOutput => "append_output({id,text}) returns submitted_bytes.",
        Op::FinishOutput => "finish_output({id}) returns output_ref and capture_complete.",
    }
}
