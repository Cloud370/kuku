use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::ToolSchema;
use crate::execution::CommandShell;

use super::builtin;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub read_only: bool,
    pub risk: String,
}

/// Keep the provider's call intact in the journal. Review, authorization and
/// recovery all resolve the same single level of indirection. A projected
/// completed call retains its name and a null argument marker.
pub(crate) fn action<'a>(tool: &'a str, args: &'a Value) -> (&'a str, &'a Value) {
    if tool == "call_tool"
        && let Some(fields) = args.as_object().filter(|fields| fields.len() == 2)
        && let Some(name) = fields.get("name").and_then(Value::as_str)
        && !name.is_empty()
        && name.len() <= 200
        && name != "call_tool"
        && let Some(arguments) = fields.get("arguments")
        && arguments.is_object()
    {
        return (name, arguments);
    }
    (tool, args)
}

pub(crate) fn session_registry(skills_enabled: bool) -> Vec<ToolDefinition> {
    let mut tools = vec![
        tool(
            "find_files",
            "Find files by glob or list immediate entries. Directories come first and end in /. Common build and dependency directories are skipped.",
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {"type": "string", "minLength": 1, "description": "Absolute or workspace-relative search root. Defaults to the workspace root."},
                    "pattern": {"type": "string", "minLength":1, "description": "Glob relative to path. README.md or *.md matches at any depth. Use ./README.md for the root only."},
                    "max_depth": {"type": "integer", "minimum": 0, "maximum": u32::MAX, "description": "Levels below the directory. Defaults to 0 for a listing, recursive with a pattern."},
                    "after": {"type": "string", "minLength": 1, "description": "Continue after the last listed path (next_after). Keep the same search and trailing slash."},
                    "limit": {"type": "integer", "minimum": 1, "description": "Maximum entries shown (default 100). Use 1 for a compact overview with counts."}
                }
            }),
            true,
            "read",
        ),
        tool(
            "read_file",
            "Read file lines, including Skill references. Path alone previews large files. Set start_line or limit for a larger page.",
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {"type": "string", "minLength": 1, "description": "Absolute or workspace-relative file path."},
                    "start_line": {"type": "integer", "minimum": 1, "description": "Starting line, counted from 1. Use start_line=1 for the first full page."},
                    "limit": {"type": "integer", "minimum": 1, "description": "Maximum number of lines to return."},
                    "tail": {"type": "integer", "minimum": 1, "description": "Preview the last N lines without line numbers or a version. Omit start_line and limit."},
                    "reread": {"type": "boolean", "description": "Show unchanged lines again even when still in context."}
                },
                "required": ["path"]
            }),
            true,
            "read",
        ),
        tool(
            "search_text",
            "Find text inside workspace files using a regex.",
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "pattern": {"type": "string", "minLength":1, "description": "Regular expression. Use ^ to match every line."},
                    "path": {"type": "string", "minLength":1, "description": "Folder or file to search. Defaults to the workspace root."},
                    "include": {"type": "string", "minLength":1, "description": "Glob relative to path. Cargo.toml or *.rs matches at any depth. Use ./Cargo.toml for the root only."},
                    "view": {"type": "string", "enum": ["files", "lines", "count"], "description": "lines (default) shows numbered excerpts. files shows paths. count totals matching lines across verified files and shows per-file counts. Check scan_complete for gaps."},
                    "offset": {"type": "integer", "minimum": 0, "description": "Skip N lines for lines view, N matching files for files or count (default 0)."},
                    "limit": {"type": "integer", "minimum": 1, "description": "Maximum matching lines or files for the selected view (default 100). Does not limit the scan."},
                    "context": {"type": "integer", "minimum":0, "description": "Nearby lines before and after each match, as space allows (view=lines only, default: 0)."}
                },
                "required": ["pattern"]
            }),
            true,
            "read",
        ),
        tool(
            "stat_file",
            "Check whether a workspace path is a file, directory, special entry or missing. Use version=true to calculate the SHA-256 version of a file.",
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {"type": "string", "minLength": 1, "description": "Path within the workspace."},
                    "version": {"type": "boolean", "description": "Compute content_hash for regular files. Defaults to false."}
                },
                "required": ["path"]
            }),
            true,
            "read",
        ),
        tool(
            "edit_file",
            "Replace exact text in a file. Include enough surrounding text to identify one occurrence. A unique match needs no preliminary read.",
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {"type": "string", "minLength": 1, "description": "File path relative to the workspace."},
                    "old_text": {"type": "string", "description": "Exact text to replace."},
                    "new_text": {"type": "string", "description": "Replacement text."},
                    "replace_all": {"type": "boolean", "description": "Replace all occurrences of the text. Requires a full read or your own confirmed full write of the current version. Defaults to false."},
                    "expected_version": {"type": "string", "description": "Optional content_hash of the version to edit."},
                    "brief": {"type": "string", "description": "What this edit does, in 3-5 words."}
                },
                "required": ["path", "old_text", "new_text"]
            }),
            false,
            "edit",
        ),
        tool(
            "write_file",
            "Write a complete file, creating missing parent directories. Overwrite an existing file after a full read or your own confirmed full write of the same version.",
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {"type": "string", "minLength": 1, "description": "File path relative to the workspace."},
                    "content": {"type": "string", "description": "Complete file content."},
                    "expected_version": {"type": "string", "description": "Optional content_hash of the version to overwrite."},
                    "brief": {"type": "string", "description": "What this file is for, in 3-5 words."}
                },
                "required": ["path", "content"]
            }),
            false,
            "edit",
        ),
        tool(
            "remove_file",
            "Remove one regular workspace file using an expected version or a full prior read or write of its current version. Use the file's own path.",
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "path": {"type": "string", "minLength": 1, "description": "Path of the regular file inside the workspace."},
                    "expected_version": {"type": "string", "description": "Pass the file's content_hash. Optional after a full read or confirmed write of this version."},
                    "brief": {"type": "string", "description": "Why this file is being removed, in 3-5 words."}
                },
                "required": ["path"]
            }),
            false,
            "edit",
        ),
        run_command_definition(&[], true),
        tool(
            "fetch_url",
            "Download a URL. Use read_output with the returned output ID when available.",
            serde_json::json!({
                "type": "object",
                "additionalProperties": false,
                "properties": {
                    "url": {"type": "string", "description": "The URL to download."}
                },
                "required": ["url"]
            }),
            true,
            "read",
        ),
        builtin::list_models::definition(),
        builtin::query_session::query_session_definition(),
    ];
    if skills_enabled {
        tools.push(builtin::list_skills_definition());
        tools.push(builtin::search_skills_definition());
        tools.push(builtin::use_skill_definition());
    }
    tools
}

pub(crate) fn to_tool_schemas(registry: &[ToolDefinition]) -> Vec<ToolSchema> {
    registry
        .iter()
        .map(|tool| ToolSchema {
            name: tool.name.clone(),
            description: tool.description.clone(),
            input_schema: tool.input_schema.clone(),
        })
        .collect()
}

pub(crate) fn run_command_definition(shells: &[CommandShell], session: bool) -> ToolDefinition {
    let mut schema = serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "program": {"type": "string", "description": "Executable name on the service PATH or a path. Prefix cwd-relative paths with './'."},
            "args": {"type": "array", "items": {"type": "string"}, "default": [], "description": "Literal arguments to program."},
            "timeout": {"type": "integer", "minimum": 1, "maximum": u32::MAX, "description": "Optional deadline in seconds. The Session budget includes time spent waiting to start."},
            "cwd": {"type": "string", "default": ".", "description": "Optional absolute or workspace-relative working directory."}
        },
        "required": ["program"]
    });
    if session {
        schema["properties"]["background"] = serde_json::json!({
            "type":"boolean",
            "description":"After the command starts, return a Job handle if it is still running after one second."
        });
        schema["properties"]["title"] = action_title_schema();
        return tool(
            "run_command",
            r#"Run a program directly, e.g. {"program":"git","args":["status"]}. The default deadline is 300 seconds including admission. Check the exit code and reuse the output ID for more data."#,
            schema,
            false,
            "command",
        );
    }
    let mut description = "Run a command in the Agent workspace.".to_string();
    schema["properties"]["timeout"] = serde_json::json!({
        "type":"integer","minimum":1,"maximum":u32::MAX,
        "description":"Optional process deadline in seconds."
    });
    schema["properties"]["brief"] = serde_json::json!({
        "type":"string","description":"Optional short description of the action."
    });
    if !shells.is_empty() {
        description.push_str(
            " Use shell command text only when shell syntax is needed or explicitly requested.",
        );
        let platform_shell = if cfg!(windows) {
            CommandShell::Powershell
        } else {
            CommandShell::Sh
        };
        let mut command_fields = vec!["command"];
        schema["properties"]["shell"] = serde_json::json!({
            "type": "string", "enum": shells, "description": "Interpreter for command text."
        });
        if shells.contains(&platform_shell) {
            let default = serde_json::json!(platform_shell);
            description.push_str(&format!(" When omitted, shell defaults to {default}."));
            schema["properties"]["shell"]["default"] = default;
        } else {
            description.push_str(" For shell syntax, supply command and a listed shell.");
            command_fields.push("shell");
        }
        if shells.contains(&CommandShell::Cmd) {
            description.push_str(" Use shell='cmd' for .bat or .cmd files.");
        }
        schema["properties"]["command"] = serde_json::json!({
            "type": "string", "description": "Shell text evaluated by the selected interpreter. The result reports the outer shell's exit code."
        });
        schema.as_object_mut().unwrap().remove("required");
        schema["oneOf"] = serde_json::json!([
            {"required": ["program"], "not": {"anyOf": [{"required": ["shell"]}, {"required": ["command"]}]}},
            {"required": command_fields, "not": {"required": ["program"]}, "properties": {"args": {"maxItems": 0}}}
        ]);
    }
    description.push_str(r#" For literal arguments use {"program":"git","args":["status"]}. Prefix a workspace-relative program with './'. Reports exit status, elapsed time and the retained output ID."#);
    tool("run_command", &description, schema, false, "command")
}

pub(crate) fn action_title_schema() -> Value {
    serde_json::json!({
        "type":"string",
        "maxLength":80,
        "description":"Optional short purpose shown to the user. Omit when the action is self-explanatory."
    })
}

fn tool(
    name: &str,
    description: &str,
    input_schema: Value,
    read_only: bool,
    risk: &str,
) -> ToolDefinition {
    ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        input_schema,
        read_only,
        risk: risk.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{ToolDefinition, run_command_definition, session_registry};
    use crate::execution::CommandShell;
    use crate::tool::builtin::run_command::{command_permission_candidate, prepare_command_args};
    use crate::tool::run_js::{ScriptOperation, method_definitions};

    #[test]
    fn session_command_defaults_are_applied_before_authorization() {
        let workspace = tempfile::tempdir().unwrap();
        let session = session_registry(false)
            .into_iter()
            .find(|tool| tool.name == "run_command")
            .unwrap();
        let minimal = json!({"program":"git"});
        let mut resolved = minimal.clone();
        prepare_command_args(&mut resolved, workspace.path(), &session).unwrap();
        assert_eq!(resolved["args"], json!([]));
        assert!(resolved.get("timeout").is_none());
        assert_eq!(
            command_permission_candidate(&resolved),
            json!({
                "cwd": workspace.path().canonicalize().unwrap(),
                "invocation": {"mode":"program", "program":"git", "args":[]}
            })
            .to_string()
        );
        let methods =
            method_definitions(|op| (op == ScriptOperation::RunCommand).then(|| session.clone()));
        let nested = methods
            .iter()
            .find(|tool| tool.name == "run_command")
            .unwrap();
        let mut background = json!({"program":"git","background":true});
        let error = prepare_command_args(&mut background, workspace.path(), nested).unwrap_err();
        assert!(
            error
                .model_content
                .contains("background on the outer run_js call")
        );
        assert!(prepare_command_args(&mut background, workspace.path(), &session).is_ok());
        let mut bounded = json!({"program":"git","timeout":1});
        assert!(prepare_command_args(&mut bounded, workspace.path(), &session).is_ok());
        background["background"] = json!("yes");
        assert!(prepare_command_args(&mut background, workspace.path(), &session).is_err());
        for (field, value) in [
            ("command", json!("git status")),
            ("shell", json!("sh")),
            ("brief", json!("Git status")),
        ] {
            let mut args = minimal.clone();
            args[field] = value;
            let result = prepare_command_args(&mut args, workspace.path(), &session).unwrap_err();
            assert!(
                result
                    .model_content
                    .contains(&format!("does not accept {field:?}"))
            );
        }
    }

    #[test]
    fn shell_text_requires_a_listed_interpreter_when_the_platform_default_is_absent() {
        let workspace = tempfile::tempdir().unwrap();
        let definition = run_command_definition(&[CommandShell::Bash], false);
        assert!(
            definition
                .description
                .contains("only when shell syntax is needed")
        );
        assert!(
            definition
                .description
                .contains(r#"{"program":"git","args":["status"]}"#)
        );
        let schema = &definition.input_schema;
        assert!(schema["properties"]["shell"].get("default").is_none());
        assert_eq!(schema["oneOf"][1]["required"], json!(["command", "shell"]));
        let mut args = json!({"command":"echo ready", "cwd":".", "timeout":5});
        assert!(prepare_command_args(&mut args, workspace.path(), &definition).is_err());
        args["shell"] = json!("bash");
        assert!(prepare_command_args(&mut args, workspace.path(), &definition).is_ok());
        for conflict in [
            json!({"args":["-c", "other"]}),
            json!({"program":"other","args":[]}),
        ] {
            let mut mixed = args.clone();
            mixed
                .as_object_mut()
                .unwrap()
                .extend(conflict.as_object().unwrap().clone());
            assert!(prepare_command_args(&mut mixed, workspace.path(), &definition).is_err());
        }
    }

    fn tool_names(registry: &[ToolDefinition]) -> Vec<&str> {
        registry.iter().map(|tool| tool.name.as_str()).collect()
    }

    #[test]
    fn session_registry_matches_documented_public_tool_surface() {
        let registry = session_registry(false);

        assert_eq!(
            tool_names(&registry),
            vec![
                "find_files",
                "read_file",
                "search_text",
                "stat_file",
                "edit_file",
                "write_file",
                "remove_file",
                "run_command",
                "fetch_url",
                "list_models",
                "query_session",
            ]
        );
        assert_eq!(registry[0].risk, "read");
        assert!(registry[0].read_only);
        assert_eq!(registry, session_registry(false));
    }

    #[test]
    fn session_registry_appends_skill_tools_when_enabled() {
        let registry = session_registry(true);
        let names = tool_names(&registry);
        let base = session_registry(false);
        let base_count = base.len();
        assert_eq!(registry[..base_count], base[..]);
        assert_eq!(
            names[base_count..],
            ["list_skills", "search_skills", "use_skill"]
        );
        let resources = &registry[base_count + 2];
        assert!(resources.read_only);
        assert_eq!(resources.risk, "read");
    }
}
