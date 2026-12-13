use std::sync::OnceLock;

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::context::{InstructionSource, MemorySource};
use crate::conversation::address::ConversationAddress;
use crate::error::Result;
use crate::event::{EventPayload, EventStore};
use crate::provider::types::ProviderKind;
use crate::session::{global_memory_path, project_memory_path};

use super::types::{PendingRun, PermissionChoice, PermissionRequest};

pub(super) fn is_skill_tool(name: &str) -> bool {
    matches!(name, "list_skills" | "search_skills" | "use_skill")
}

pub(super) fn resolved_tool_available(pending: &PendingRun, name: &str) -> bool {
    if is_skill_tool(name) && pending.query.disable_skills {
        return false;
    }
    if let Some(resolved) = pending.resolved.as_ref() {
        return resolved.registry.iter().any(|tool| tool.name == name);
    }
    if let Some(registry) = pending.tool_registry_override.as_ref() {
        return registry.iter().any(|tool| tool.name == name);
    }
    crate::tool::builtin_registry(!pending.query.disable_skills)
        .iter()
        .any(|tool| tool.name == name)
}

// ---------- Permission helpers ----------

pub(super) fn permission_rule(name: &str, args: &serde_json::Value) -> String {
    format!("{}({})", name, permission_candidate(name, args))
}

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
        "agent" => args
            .get("to")
            .and_then(|v| v.as_str())
            .unwrap_or("agent")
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

fn append_event(events_path: &std::path::Path, payload: EventPayload) -> Result<()> {
    let mut store = EventStore::open(events_path)?;
    store.append(payload)?;
    Ok(())
}

pub(super) fn append_permission_request(
    events_path: &std::path::Path,
    _conversation: &ConversationAddress,
    turn: u64,
    request: &PermissionRequest,
) -> Result<()> {
    append_event(
        events_path,
        EventPayload::PermissionRequested {
            turn,
            ts: now_timestamp()?,
            tool_call_id: request.tool_call_id.clone(),
            tool: request.tool.clone(),
            risk: request.risk.clone(),
            summary: request.summary.clone(),
            candidate: request.candidate.clone(),
            source: request.source.clone(),
            workspace: request.workspace.clone(),
        },
    )
}

pub(super) fn append_turn_started(
    events_path: &std::path::Path,
    conversation: &ConversationAddress,
    turn: u64,
) -> Result<()> {
    append_event(
        events_path,
        EventPayload::TurnStarted {
            ts: now_timestamp()?,
            conversation: conversation.as_str().to_string(),
            turn,
        },
    )
}

pub(super) fn append_message_user_with_sender(
    events_path: &std::path::Path,
    conversation: &ConversationAddress,
    turn: u64,
    text: &str,
    source: &crate::session::InputSource,
    delivery: Option<crate::event::types::MessageDelivery>,
    images: Vec<crate::execution::InputImage>,
) -> Result<()> {
    append_event(
        events_path,
        EventPayload::MessageUser {
            turn,
            ts: now_timestamp()?,
            conversation: conversation.as_str().to_string(),
            text: text.to_owned(),
            source: source.clone(),
            delivery,
            images,
        },
    )
}

pub(super) fn append_permission_decision(
    events_path: &std::path::Path,
    turn: u64,
    tool_call_id: &str,
    choice: PermissionChoice,
    source: &str,
    rule: &str,
) -> Result<()> {
    let payload = match choice {
        PermissionChoice::Deny => EventPayload::PermissionDeny {
            turn,
            ts: now_timestamp()?,
            tool_call_id: tool_call_id.to_string(),
            tool: rule.split('(').next().unwrap_or("").trim().to_string(),
            reason: rule.to_string(),
            source: source.to_string(),
        },
        PermissionChoice::Once => EventPayload::PermissionAllow {
            turn,
            ts: now_timestamp()?,
            tool_call_id: tool_call_id.to_string(),
            tool: rule.split('(').next().unwrap_or("").trim().to_string(),
            scope: "once".to_owned(),
            matcher: rule.to_string(),
            source: source.to_string(),
        },
    };
    append_event(events_path, payload)
}

pub(super) fn append_model_error(
    events_path: &std::path::Path,
    conversation: &ConversationAddress,
    turn: u64,
    request_id: String,
    kind: &str,
    message: &str,
) -> Result<()> {
    append_event(
        events_path,
        EventPayload::ModelError {
            conversation: conversation.as_str().to_string(),
            turn,
            ts: now_timestamp()?,
            request_id,
            kind: kind.to_string(),
            message: message.to_string(),
        },
    )
}

fn has_terminal_event(
    events_path: &std::path::Path,
    conversation: &ConversationAddress,
    turn: u64,
) -> Result<bool> {
    Ok(turn_terminal_facts(events_path, conversation, turn)?.0)
}

fn turn_terminal_facts(
    events_path: &std::path::Path,
    conversation: &ConversationAddress,
    turn: u64,
) -> Result<(bool, Option<u64>)> {
    EventStore::open(events_path)?.turn_terminal(conversation.as_str(), turn)
}

pub(super) fn append_turn_completed(
    events_path: &std::path::Path,
    conversation: &ConversationAddress,
    turn: u64,
) -> Result<()> {
    if has_terminal_event(events_path, conversation, turn)? {
        return Ok(());
    }
    append_event(
        events_path,
        EventPayload::TurnCompleted {
            ts: now_timestamp()?,
            conversation: conversation.as_str().to_string(),
            turn,
        },
    )
}

pub(super) fn append_turn_cancelled(
    events_path: &std::path::Path,
    conversation: &ConversationAddress,
    turn: u64,
    reason: &str,
) -> Result<()> {
    let (terminal, stop_event_id) = turn_terminal_facts(events_path, conversation, turn)?;
    if terminal {
        return Ok(());
    }
    append_event(
        events_path,
        EventPayload::TurnCancelled {
            ts: now_timestamp()?,
            conversation: conversation.as_str().to_string(),
            turn,
            reason: reason.to_string(),
            stop_event_id,
        },
    )
}

pub(super) fn append_turn_interrupted(
    events_path: &std::path::Path,
    conversation: &ConversationAddress,
    turn: u64,
    reason: &str,
) -> Result<()> {
    if has_terminal_event(events_path, conversation, turn)? {
        return Ok(());
    }
    append_event(
        events_path,
        EventPayload::TurnInterrupted {
            ts: now_timestamp()?,
            conversation: conversation.as_str().to_string(),
            turn,
            partial_reply: None,
            reason: reason.to_string(),
        },
    )
}

pub(super) fn append_interrupted_active_turn(
    events_path: &std::path::Path,
    events: &[crate::event::StoredEvent],
    conversation: &ConversationAddress,
    reason: &str,
) -> Result<()> {
    if let Some(active_turn) = crate::conversation::active_turn(events, conversation) {
        append_turn_interrupted(events_path, conversation, active_turn.turn, reason)?;
    }
    Ok(())
}

// ---------- Env / utility helpers ----------

pub(super) fn validate_existing_session(events: &[crate::event::StoredEvent]) -> Result<()> {
    if events.is_empty() {
        return Ok(());
    }

    let mut events = events.iter();
    let first = events.next();
    let metadata = match first.map(|event| &event.payload) {
        Some(EventPayload::Unknown(value))
            if value["kind"] == "runtime.operation"
                && value["record"]["operation"] == "session_claimed" =>
        {
            events.next()
        }
        _ => first,
    };
    match metadata.map(|event| &event.payload) {
        Some(EventPayload::SessionCreated { .. }) => Ok(()),
        _ => Err(crate::error::Error::InvalidEventStream(
            "first event must be session.created".to_string(),
        )),
    }
}

pub(super) fn next_turn(events: &[crate::event::StoredEvent]) -> u64 {
    events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::TurnStarted { turn, .. } => Some(*turn),
            _ => None,
        })
        .max()
        .unwrap_or(0)
        + 1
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
    pending: &PendingRun,
    previous: Option<&crate::context::runtime::FrozenSegment>,
) -> impl Future<Output = Result<Notes>> + Send + use<> {
    use crate::memory::MemoryScope;

    let home = pending.kuku_home.to_path_buf();
    let workspace = pending.workspace.to_path_buf();
    let limit = pending.query.runtime_limits.workspace_io.context_file_bytes;
    let main = pending.conversation.is_main();
    let prior =
        previous.map(|segment| (segment.memory.clone(), segment.memory_unavailable.clone()));
    async move {
        tokio::task::spawn_blocking(move || {
            let store = crate::memory::store::MemoryStore::new(&home, &workspace, limit);
            let mut supplied = Vec::new();
            let mut unavailable = Vec::new();
            let mut read = |scope, path: std::path::PathBuf| -> Result<Option<MemorySource>> {
                // Keep unrelated, hand-written files frozen with their original prelude.
                // A managed file must also recheck references when only the workspace changed.
                let old = prior
                    .as_ref()
                    .and_then(|(docs, _)| docs.iter().find(|doc| doc.scope == scope));
                let detached = prior
                    .as_ref()
                    .is_some_and(|(_, skipped)| !skipped.contains(&scope))
                    && !old
                        .is_some_and(|doc| doc.entries.iter().any(|entry| entry.origin.is_some()))
                    && path
                        .with_extension("json")
                        .try_exists()
                        .is_ok_and(|present| !present);
                let mut document = if detached {
                    let Some(doc) = old else { return Ok(None) };
                    doc.clone()
                } else {
                    match store.read(scope) {
                        Ok(document) => document,
                        Err(_) => {
                            // Unverified text may contain stale commands. Leave this scope out.
                            unavailable.push(scope);
                            return Ok(None);
                        }
                    }
                };
                if !main {
                    // The human can inspect full source context on main. A subagent must
                    // not receive other clauses of a message containing private requests.
                    for item in &mut document.entries {
                        if let Some(origin) = &mut item.origin {
                            origin.excerpt = String::new();
                        }
                    }
                }
                if crate::util::json::write_bounded_json(&document, 160 * 1024, Vec::new()).is_err()
                {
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

pub(super) fn last_input_tokens(
    kind: &ProviderKind,
    events: &[crate::event::StoredEvent],
    conversation: &str,
) -> Option<u32> {
    let _ = kind;
    events.iter().rev().find_map(|event| match &event.payload {
        EventPayload::ModelResponse {
            input_tokens_total,
            conversation: response_conversation,
            ..
        } if response_conversation == conversation => {
            input_tokens_total.and_then(|value| u32::try_from(value).ok())
        }
        _ => None,
    })
}

#[cfg(test)]
pub(super) fn extract_input_tokens(kind: &ProviderKind, usage: &serde_json::Value) -> Option<u32> {
    let total = match kind {
        ProviderKind::Anthropic | ProviderKind::OpenAiResponses => {
            let input = usage
                .get("input_tokens")
                .and_then(serde_json::Value::as_u64)?;
            let cache_read = usage
                .get("cache_read_input_tokens")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let cache_creation = usage
                .get("cache_creation_input_tokens")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            input + cache_read + cache_creation
        }
        ProviderKind::OpenAiCompatible => usage
            .get("prompt_tokens")
            .and_then(serde_json::Value::as_u64)?,
    };
    u32::try_from(total).ok().filter(|&v| v > 0)
}

#[cfg(test)]
mod tests {
    use super::extract_input_tokens;
    use crate::provider::types::ProviderKind;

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
    fn extract_input_tokens_sums_anthropic_cache_fields() {
        let usage = serde_json::json!({
            "input_tokens": 845,
            "output_tokens": 106,
            "cache_read_input_tokens": 181888,
            "cache_creation_input_tokens": 0,
        });
        let result = extract_input_tokens(&ProviderKind::Anthropic, &usage);
        assert_eq!(result, Some(845 + 181888));
    }

    #[test]
    fn extract_input_tokens_uses_openai_prompt_tokens() {
        let usage = serde_json::json!({
            "prompt_tokens": 500,
            "completion_tokens": 100,
            "total_tokens": 600,
        });
        let result = extract_input_tokens(&ProviderKind::OpenAiCompatible, &usage);
        assert_eq!(result, Some(500));
    }

    #[test]
    fn extract_input_tokens_returns_none_for_empty_usage() {
        let usage = serde_json::json!({});
        assert_eq!(extract_input_tokens(&ProviderKind::Anthropic, &usage), None);
        assert_eq!(
            extract_input_tokens(&ProviderKind::OpenAiCompatible, &usage),
            None
        );
    }

    use super::display_summary;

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
