mod actions;
mod facts;
mod file_stream;
mod host;
mod outputs;
mod recovery;
mod runtime;
#[cfg(test)]
mod tests;
mod vm;

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::tool::ToolDefinition;

pub(crate) use actions::WorkspaceActions;
pub(crate) use facts::WorkspaceScriptOperation as ScriptOperation;
pub use facts::{
    WorkspaceScriptActionFacts, WorkspaceScriptActionStatus, WorkspaceScriptFacts,
    WorkspaceScriptOperation, WorkspaceScriptResultKind,
};
pub(crate) use host::{ScriptCall, ScriptExecution, ScriptFuture, ScriptHost};
pub(crate) use recovery::{append_recovery_evidence, project_recovery_evidence};
pub(crate) use runtime::execute;

const MAX_SCRIPT_ACTIONS: usize = 2048;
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
    /// Maximum serialized bytes returned inline. Larger JSON can be retained by the Session.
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
    let derived = outputs::definitions();
    let mut methods: Vec<_> = ScriptOperation::ALL
        .iter()
        .filter(|op| !derived.iter().any(|method| method.name == op.name()))
        .cloned()
        .filter_map(&mut lookup)
        .collect();
    methods.extend(derived);
    let can_read = methods.iter().any(|method| method.name == "read_output");
    if let Some(command) = methods
        .iter_mut()
        .find(|method| method.name == "run_command")
    {
        outputs::describe_script_command(command, can_read);
    }
    if let Some(file) = methods.iter_mut().find(|method| method.name == "read_file") {
        file.input_schema["properties"]["stream"] = json!({
            "type":"boolean",
            "description":"Set true to read a large file incrementally with the JavaScript readers."
        });
    }
    methods
}

pub(crate) fn describe_selected_tools(
    tools: &mut [ToolDefinition],
    managed_cli: Option<&std::path::Path>,
    data_dir: &std::path::Path,
) {
    if let Some(command) = tools.iter_mut().find(|tool| tool.name == "run_command") {
        outputs::describe_config_cli(command, managed_cli, data_dir);
    }
    let Some(index) = tools.iter().position(|tool| tool.name == "run_js") else {
        return;
    };
    let methods =
        method_definitions(|op| tools.iter().find(|tool| tool.name == op.name()).cloned());
    let mut description = SCRIPT_DESCRIPTION.to_owned();
    description.push_str("File and output page calls return {status,result,truncated,error?}. Check status === 'ok' and truncated.\n");
    if let Some(command) = methods.iter().find(|method| method.name == "run_command") {
        description.push_str(&command.description);
    }
    if methods.iter().any(|method| method.name == "read_output") {
        description.push_str("Reuse output_ref.id for saved data. ");
    }
    for op in ScriptOperation::ALL {
        let contract = method_result(op);
        if !contract.is_empty() && methods.iter().any(|method| method.name == op.name()) {
            description.push_str("tools.");
            description.push_str(contract);
        }
    }
    tools[index].description = description;
}

fn method_result(operation: &ScriptOperation) -> &'static str {
    use ScriptOperation as Op;
    match operation {
        Op::FindFiles => {
            "find_files({path?,pattern?,max_depth?,after?,limit?}) returns result.entries, entry_count, scan_complete, has_more and next_after. "
        }
        Op::ReadFile => concat!(
            "read_file({path,start_line?,limit?}) returns result.raw_text, content_hash, start_byte, end_byte, next_start_line, is_full_file_snapshot. For log previews use {path,tail:N} (no hash). ",
            "Use const f = await tools.read_file({path}) for a whole file, or pass {path,stream:true} for large files. Use await f.text(), await f.json() (1 MiB) or for await (const line of f.lines()) for strings (128 KiB per line). Readers throw on incomplete data. ",
        ),
        Op::SearchText => concat!(
            "search_text({pattern,path?,include?,view?,offset?,limit?,context?}) returns result.matches (path,line_number,line,line_truncated), scan_complete, unchecked_file?, has_more and next_offset. ",
            "With view:'files' or 'count', offset counts files and matches contains {path,match_count}. total_match_count counts matching lines across all verified files. Check scan_complete. ",
        ),
        Op::EditFile => {
            "edit_file({path,old_text,new_text,replace_all?,expected_version?,brief?}) returns result.replacement_count and content_hash_after. "
        }
        Op::WriteFile => {
            "write_file({path,content,expected_version?,brief?}) returns result.content_hash_after and bytes_written. "
        }
        Op::StatFile => {
            "stat_file({path,version?}) returns result.exists and entry_kind. Set version:true for a regular file's result.content_hash. "
        }
        Op::RemoveFile => {
            "remove_file({path,expected_version?,brief?}) returns result.bytes_removed. Needs expected_version or a full read here. "
        }
        Op::RunCommand | Op::External(_) => "",
        Op::ToolSearch => {
            "tool_search({names:[exactName]}) or tools.tool_search({query,source?,limit?}) returns result.tools (name, description, input_schema, scriptable, deferred) and has_more. "
        }
        Op::ReadOutput => concat!(
            "read_output({id or name,offset?,limit?}) reads a byte range and returns result.segments, next_offset and has_more. ",
            "tools.output_chunks({id}) yields pages. tools.output_lines({id or name,stream?,offset?,limit?}) yields line records with text, stream, offset and next_offset. ",
            "With const out = await tools.read_output({id}), use await out.text(), await out.json() (1 MiB) or for await (const line of out.lines()) for strings (128 KiB per line). Each defaults to stdout, accepts 'stderr' and throws on incomplete or lossy data. ",
        ),
        Op::SearchOutput => {
            "search_output({id or name,text,stream?,offset?,limit?}) finds literal text within each stream. Each entry in result.matches has stream, offset and end_offset in capture bytes. Follow result.next_offset while result.has_more, even on empty pages. "
        }
        Op::SaveValue => {
            "save_value({name,output_id or value,replace?}) returns result.reference. "
        }
        Op::ListValues => {
            "list_values({prefix?,after?,limit?}) returns result.values and next_after. "
        }
        Op::CreateOutput => "create_output({}) returns result.id. ",
        Op::AppendOutput => "append_output({id,text}) returns result.submitted_bytes. ",
        Op::FinishOutput => "finish_output({id}) returns result.output_ref and capture_complete. ",
    }
}
