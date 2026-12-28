use std::sync::OnceLock;

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::context::{InstructionSource, MemorySource};
use crate::error::Result;
use crate::event::EventPayload;
use crate::session::{global_memory_path, project_memory_path};

use super::types::{PermissionRequest, ToolCall, TurnState};

/// Keep data in runtime notices and Agent tool results from introducing markup.
pub(super) fn model_json(value: &serde_json::Value) -> String {
    let text = value.to_string();
    if text.contains('<') {
        text.replace('<', r"\u003c")
    } else {
        text
    }
}

pub(super) fn is_skill_tool(name: &str) -> bool {
    matches!(name, "list_skills" | "search_skills" | "use_skill")
}

// ---------- Permission helpers ----------

pub(super) fn permission_candidate(name: &str, args: &serde_json::Value) -> String {
    match name {
        "run_command" => crate::tool::builtin::run_command::command_permission_candidate(args),
        _ => args
            .get("path")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
    }
}

pub(super) fn display_summary(
    tool: &str,
    args: &serde_json::Value,
    max_len: Option<usize>,
) -> String {
    let raw = match tool {
        "find_files" => {
            let path = args.get("path").and_then(|v| v.as_str());
            let pattern = args.get("pattern").and_then(|v| v.as_str());
            match (path, pattern) {
                (Some(p), Some(pat)) => format!("path: {:?}, pattern: {:?}", p, pat),
                (Some(p), None) => format!("path: {:?}", p),
                (None, Some(pat)) => format!("path: \"\", pattern: {:?}", pat),
                (None, None) => return tool.to_string(),
            }
        }
        "read_file" => args
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or(tool)
            .to_string(),
        "edit_file" | "write_file" => args
            .get("brief")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| args["path"].as_str())
            .unwrap_or(tool)
            .to_string(),
        "search_text" => {
            let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
            let path = args.get("path").and_then(|v| v.as_str());
            match path {
                Some(p) => format!("{:?} in {}", pattern, p),
                None => format!("{:?}", pattern),
            }
        }
        "run_command" | "run_js" => args
            .get("title")
            .and_then(|v| v.as_str())
            .or_else(|| args["brief"].as_str())
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .or_else(|| args["program"].as_str())
            .or_else(|| args["shell"].as_str())
            .unwrap_or(tool)
            .to_string(),
        "use_skill" => args
            .get("skill_name")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string(),
        "list_skills" => {
            let offset = args.get("offset").and_then(|v| v.as_u64()).unwrap_or(0);
            let limit = args.get("limit").and_then(|v| v.as_u64()).unwrap_or(20);
            format!("offset: {offset}, limit: {limit}")
        }
        "search_skills" => args
            .get("query")
            .and_then(|v| v.as_str())
            .unwrap_or("search skills")
            .to_string(),
        _ => tool.to_string(),
    };
    match max_len {
        Some(max) if raw.chars().count() > max => {
            let truncated: String = raw.chars().take(max).collect();
            format!("{}...", truncated)
        }
        _ => raw,
    }
}

pub(super) fn append_permission_request(
    pending: &TurnState,
    request: &PermissionRequest,
) -> Result<()> {
    pending.session.commit_tool_facts(
        pending.conversation.as_str(),
        pending.execution,
        pending.turn,
        [EventPayload::PermissionRequested {
            turn: request.turn,
            ts: now_timestamp()?,
            tool_call_id: request.tool_call_id.clone(),
            tool: request.tool.clone(),
            risk: request.risk.clone(),
            summary: request.summary.clone(),
            candidate: request.candidate.clone(),
            source: request.source.clone(),
            workspace: request.workspace.clone(),
        }],
    )
}

pub(super) fn append_permission_decision(
    pending: &TurnState,
    call: &ToolCall,
    source: &str,
    rejection: Option<&str>,
) -> Result<()> {
    let payload = match rejection {
        Some(reason) => EventPayload::PermissionDeny {
            turn: pending.turn,
            ts: now_timestamp()?,
            tool_call_id: call.id.clone(),
            tool: call.name.clone(),
            reason: reason.to_owned(),
            source: source.to_string(),
        },
        None => EventPayload::PermissionAllow {
            turn: pending.turn,
            ts: now_timestamp()?,
            tool_call_id: call.id.clone(),
            tool: call.name.clone(),
            source: source.to_string(),
        },
    };
    pending.session.commit_tool_facts(
        pending.conversation.as_str(),
        pending.execution,
        pending.turn,
        [payload],
    )
}

pub(super) fn platform_label() -> &'static str {
    static LABEL: OnceLock<String> = OnceLock::new();
    LABEL.get_or_init(|| {
        let linux_release = if cfg!(target_os = "linux") {
            std::fs::read_to_string("/etc/os-release")
                .or_else(|_| std::fs::read_to_string("/usr/lib/os-release"))
                .ok()
        } else {
            None
        };
        format_platform(
            std::env::consts::OS,
            std::env::consts::ARCH,
            linux_release.as_deref(),
        )
    })
}

fn format_platform(os: &str, arch: &str, linux_release: Option<&str>) -> String {
    if let Some((release, distribution)) =
        linux_release.and_then(|release| release_value(release, "ID=").map(|id| (release, id)))
    {
        if let Some(version) = release_value(release, "VERSION_ID=") {
            return format!("{os} ({arch}, {distribution} {version})");
        }
        return format!("{os} ({arch}, {distribution})");
    }
    format!("{os} ({arch})")
}

fn release_value<'a>(release: &'a str, key: &str) -> Option<&'a str> {
    release
        .lines()
        .find_map(|line| line.strip_prefix(key))
        .map(|value| value.trim().trim_matches(['"', '\'']))
        .filter(|value| {
            !value.is_empty()
                && value.len() <= 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        })
}

pub(super) fn current_date_string() -> String {
    OffsetDateTime::now_utc().date().to_string()
}

pub(super) fn now_timestamp() -> Result<String> {
    Ok(OffsetDateTime::now_utc().format(&Rfc3339)?)
}

pub(super) fn load_project_instruction_sources(
    workspace: &std::path::Path,
    max_bytes: usize,
) -> Result<Vec<InstructionSource>> {
    let load = |name, kind: &str| -> Result<_> {
        let path = workspace.join(name);
        Ok(
            load_context_text(&path, max_bytes)?.map(|content| InstructionSource {
                path: path.display().to_string(),
                kind: kind.to_owned(),
                hash: crate::tool::builtin::common::content_hash(content.as_bytes()),
                content,
            }),
        )
    };
    if let Some(source) =
        load("AGENTS.override.md", "agents")?.filter(|source| !source.content.trim().is_empty())
    {
        return Ok(vec![source]);
    }
    Ok([load("AGENTS.md", "agents")?, load("CLAUDE.md", "claude")?]
        .into_iter()
        .flatten()
        .collect())
}

pub(super) struct Notes {
    pub global: Option<MemorySource>,
    pub project: Option<MemorySource>,
    pub supplied: Vec<crate::memory::MemoryDocument>,
    pub unavailable: Vec<crate::memory::MemoryScope>,
}

pub(super) fn load_memory_sources(
    pending: &TurnState,
) -> impl Future<Output = Result<Notes>> + Send + use<> {
    use crate::memory::MemoryScope;

    let home = pending.kuku_home.to_path_buf();
    let workspace = pending.workspace.to_path_buf();
    let limit = pending
        .session
        .inner
        .options
        .limits
        .workspace_io
        .context_file_bytes;
    let main = pending.conversation.is_main();
    async move {
        tokio::task::spawn_blocking(move || {
            let store = crate::memory::store::MemoryStore::new(&home, &workspace, limit);
            let mut supplied = Vec::new();
            let mut unavailable = Vec::new();
            let mut read = |scope, path: std::path::PathBuf| -> Result<Option<MemorySource>> {
                let mut document = match store.read(scope) {
                    Ok(document) => document,
                    Err(_) => {
                        // Unverified text may contain stale commands. Leave this scope out.
                        unavailable.push(scope);
                        return Ok(None);
                    }
                };
                if !main {
                    document.redact_private_excerpts();
                }
                if document.check_context_size().is_err() {
                    unavailable.push(scope);
                    return Ok(None);
                }
                if document.content.trim().is_empty() {
                    return Ok(None);
                }
                let source = MemorySource {
                    path: path.display().to_string(),
                    hash: crate::tool::builtin::common::content_hash(document.content.as_bytes()),
                    content: document.content.clone(),
                };
                supplied.push(document);
                Ok(Some(source))
            };
            let global = if main {
                read(MemoryScope::Global, global_memory_path(&home))?
            } else {
                None
            };
            let project = read(
                MemoryScope::Project,
                project_memory_path(&home, &workspace)?,
            )?;
            Ok(Notes {
                global,
                project,
                supplied,
                unavailable,
            })
        })
        .await
        .map_err(std::io::Error::other)?
    }
}

fn load_context_text(path: &std::path::Path, max_bytes: usize) -> Result<Option<String>> {
    use crate::tool::builtin::common::{is_io_limit, read_context_file};

    match read_context_file(path, max_bytes) {
        Ok(content) => Ok(Some(content)),
        Err(error) if is_io_limit(&error) => Err(crate::Error::InvalidArgument(format!(
            "context file {} exceeds its {max_bytes}-byte budget",
            path.display(),
        ))),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::{EventPayload, ToolCall, append_permission_decision, display_summary};

    #[tokio::test]
    async fn permission_events_keep_the_tool_name_and_the_actual_denial_reason() {
        let dir = tempfile::tempdir().unwrap();
        let session = crate::Session::open(crate::SessionOptions::new(
            dir.path(),
            dir.path().join("data"),
            crate::config::test_config(),
        ))
        .await
        .unwrap();
        let (execution, turn) = session.begin_test_turn("main");
        let setup = session
            .turn_setup(
                "main",
                crate::AgentConfig {
                    no_skills: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let (_stop, cancel) = tokio::sync::watch::channel(None);
        let pending = setup
            .start_turn(execution, turn, &cancel)
            .await
            .unwrap()
            .work;
        let call = |id: &str, name: &str| ToolCall {
            id: id.into(),
            name: name.into(),
            index: 0,
            args: serde_json::json!({}),
        };
        append_permission_decision(&pending, &call("read", "read_file"), "host", None).unwrap();
        let reason = "the host denied this action";
        append_permission_decision(&pending, &call("write", "write_file"), "host", Some(reason))
            .unwrap();
        let events = session.events(execution, 2).unwrap();
        assert!(matches!(
            &events[0].payload,
            EventPayload::PermissionAllow { tool, tool_call_id, source, .. }
                if tool == "read_file" && tool_call_id == "read" && source == "host"
        ));
        assert!(matches!(
            &events[1].payload,
            EventPayload::PermissionDeny { tool, tool_call_id, source, reason: recorded, .. }
                if tool == "write_file" && tool_call_id == "write" && source == "host" && recorded == reason
        ));
    }

    #[test]
    fn platform_label_adds_architecture_and_only_the_reported_linux_release_fields() {
        for (os, arch, release, expected) in [
            (
                "linux",
                "aarch64",
                Some("NAME=\"Alpine Linux\"\nID=alpine\nVERSION_ID=3.23.8"),
                "linux (aarch64, alpine 3.23.8)",
            ),
            (
                "linux",
                "x86_64",
                Some("ID='ubuntu'\nVERSION_ID=\"24.04\""),
                "linux (x86_64, ubuntu 24.04)",
            ),
            (
                "linux",
                "x86_64",
                Some("ID=arch\nVERSION_ID=\"invalid value\""),
                "linux (x86_64, arch)",
            ),
            ("macos", "aarch64", None, "macos (aarch64)"),
        ] {
            assert_eq!(super::format_platform(os, arch, release), expected);
        }
    }

    #[test]
    fn missing_blank_or_unreadable_override_restores_base_files() {
        let workspace = tempfile::tempdir().unwrap();
        let agents = workspace.path().join("AGENTS.md");
        let claude = workspace.path().join("CLAUDE.md");
        let override_path = workspace.path().join("AGENTS.override.md");
        std::fs::write(agents, "agents baseline").unwrap();
        std::fs::write(claude, "claude baseline").unwrap();
        for override_body in [None, Some(b" \n".as_slice()), Some(b"\xff".as_slice())] {
            if let Some(body) = override_body {
                std::fs::write(&override_path, body).unwrap();
            }
            let sources = super::load_project_instruction_sources(
                workspace.path(),
                crate::WorkspaceIoLimits::default().context_file_bytes,
            )
            .unwrap();
            assert_eq!(
                sources
                    .iter()
                    .map(|source| source.content.as_str())
                    .collect::<Vec<_>>(),
                ["agents baseline", "claude baseline"]
            );
        }
    }

    #[test]
    fn display_summary_find_files_with_path() {
        let args = serde_json::json!({"path": "."});
        let s = display_summary("find_files", &args, None);
        assert_eq!(s, "path: \".\"");
    }

    #[test]
    fn display_summary_find_files_with_pattern() {
        let args = serde_json::json!({"path": ".", "pattern": "*.rs"});
        let s = display_summary("find_files", &args, None);
        assert_eq!(s, "path: \".\", pattern: \"*.rs\"");
    }

    #[test]
    fn display_summary_read_file() {
        let args = serde_json::json!({"path": "src/main.rs"});
        let s = display_summary("read_file", &args, None);
        assert_eq!(s, "src/main.rs");
    }

    #[test]
    fn display_summary_search_text() {
        let args = serde_json::json!({"pattern": "fn query", "path": "crates/"});
        let s = display_summary("search_text", &args, None);
        assert_eq!(s, "\"fn query\" in crates/");
    }

    #[test]
    fn display_summary_run_command() {
        let args = serde_json::json!({"program": "cargo", "args": ["build", "--release"], "cwd": ".", "timeout": 60, "brief": "build release"});
        let s = display_summary("run_command", &args, None);
        assert_eq!(s, "build release");
    }

    #[test]
    fn display_summary_run_command_truncated() {
        let args = serde_json::json!({"program": "echo", "args": ["hi"], "cwd": ".", "timeout": 60, "brief": "cargo build --release --features=full,test --target=x86_64-unknown-linux-gnu"});
        let s = display_summary("run_command", &args, Some(30));
        assert!(s.ends_with("..."), "should end with ...");
        let cjk_args = serde_json::json!({"program": "echo", "args": ["hi"], "cwd": ".", "timeout": 60, "brief": "构建项目/src/文件.txt"});
        let s2 = display_summary("run_command", &cjk_args, Some(5));
        assert!(s2.ends_with("..."), "CJK truncation should not panic: {s2}");
    }

    #[test]
    fn display_summary_edit_file() {
        let args = serde_json::json!({"path": "src/main.rs", "old_text": "old", "new_text": "new", "brief": "rename main"});
        let s = display_summary("edit_file", &args, None);
        assert_eq!(s, "rename main");
    }

    #[test]
    fn display_summary_write_file() {
        let args = serde_json::json!({"path": "src/lib.rs", "content": "fn main() {}", "brief": "create lib"});
        let s = display_summary("write_file", &args, None);
        assert_eq!(s, "create lib");
    }

    #[test]
    fn display_summary_unknown_tool() {
        let args = serde_json::json!({"foo": "bar"});
        let s = display_summary("unknown_tool", &args, None);
        assert_eq!(s, "unknown_tool");
    }

    #[test]
    fn display_summary_empty_args() {
        let args = serde_json::json!({});
        let s = display_summary("find_files", &args, None);
        assert_eq!(s, "find_files");
    }

    #[test]
    fn display_summary_find_files_with_only_pattern() {
        let args = serde_json::json!({"pattern": "*.rs"});
        let s = display_summary("find_files", &args, None);
        assert_eq!(
            s, "path: \"\", pattern: \"*.rs\"",
            "missing path defaults to empty"
        );
    }
}
