use std::path::Path;

use serde_json::Value;

#[cfg(test)]
use sha2::{Digest, Sha256};

use crate::event::{EventPayload, StoredEvent};
use crate::tool::builtin::common::FileScope;
use crate::tool::{ToolResultEnvelope, builtin};

pub(crate) fn is_workspace_file(name: &str) -> bool {
    matches!(
        name,
        "find_files"
            | "read_file"
            | "search_text"
            | "stat_file"
            | "write_file"
            | "edit_file"
            | "remove_file"
    )
}

// NOTE: Direct dispatch and cancellable slots use the same action and event identity.
#[allow(
    clippy::too_many_arguments,
    reason = "the file dispatcher receives explicit workspace, output, and serialization inputs"
)]
pub(crate) fn dispatch_workspace_file(
    name: &str,
    args: &Value,
    scope: FileScope<'_>,
    conversation: &crate::conversation::address::ConversationAddress,
    prior_events: &[StoredEvent],
    result_event_id: u64,
    tool_call_id: Option<&str>,
    limits: &crate::RuntimeLimits,
    cancelled: &builtin::common::FileCancellation<'_>,
) -> Option<ToolResultEnvelope> {
    if matches!(name, "edit_file" | "write_file" | "remove_file")
        && has_denied_permission(prior_events, tool_call_id)
    {
        return Some(permission_denied(name));
    }
    let mut result = match name {
        "find_files" => builtin::find_files(args, scope, limits.workspace_io, cancelled),
        "read_file" => builtin::read_file(
            args,
            scope,
            conversation,
            prior_events,
            result_event_id,
            limits,
            cancelled,
        ),
        "search_text" => builtin::search_text(
            args,
            scope,
            limits.max_preview_bytes,
            limits.workspace_io,
            cancelled,
        ),
        "stat_file" => builtin::stat_file(args, scope, limits.workspace_io.scan_bytes, cancelled),
        "edit_file" => builtin::edit_file(
            args,
            scope,
            conversation,
            prior_events,
            limits.workspace_io.text_bytes,
            cancelled,
        ),
        "write_file" => builtin::write_file(
            args,
            scope,
            conversation,
            prior_events,
            limits.workspace_io,
            cancelled,
        ),
        "remove_file" => builtin::remove_file(
            args,
            scope,
            conversation,
            prior_events,
            limits.workspace_io.scan_bytes,
            cancelled,
        ),
        _ => return None,
    };
    if name == "write_file" && result.status == "ok" {
        result.supplied_full_write =
            supplied_write_content(prior_events, conversation, tool_call_id)
                .is_some_and(|content| args["content"].as_str() == Some(content));
    }
    Some(result)
}

pub(crate) fn uses_prior_events(name: &str) -> bool {
    matches!(
        name,
        "read_file" | "edit_file" | "write_file" | "remove_file" | "run_command"
    )
}

fn supplied_write_content<'a>(
    events: &'a [StoredEvent],
    actor: &crate::conversation::address::ConversationAddress,
    call_id: Option<&str>,
) -> Option<&'a str> {
    let call_id = call_id?;
    let (tool, args) = events.iter().rev().find_map(|event| match &event.payload {
        EventPayload::ToolCall {
            tool,
            tool_call_id,
            conversation,
            args,
            ..
        } if tool_call_id == call_id
            && conversation.as_deref().unwrap_or("main") == actor.as_str() =>
        {
            Some((tool, args))
        }
        _ => None,
    })?;
    if tool == "write_file" {
        args["content"].as_str()
    } else {
        None
    }
}

// Dispatch is the single entry point bridging tool registry, config, and event path;
// splitting would add indirection without reducing cross-cutting complexity.
#[allow(
    clippy::too_many_arguments,
    reason = "dispatch takes explicit action, context, and resource limits"
)]
pub(crate) async fn dispatch(
    name: &str,
    args: &Value,
    workspace: &Path,
    conversation: &crate::conversation::address::ConversationAddress,
    prior_events: &[StoredEvent],
    result_event_id: u64,
    tool_call_id: Option<&str>,
    config: &crate::config::Config,
    catalog: &crate::prompt::PromptCatalog,
    events_path: &Path,
    limits: &crate::RuntimeLimits,
    host: &crate::WorkspaceExecutionHost,
) -> ToolResultEnvelope {
    if let Some(result) = dispatch_workspace_file(
        name,
        args,
        FileScope::Unprepared(workspace),
        conversation,
        prior_events,
        result_event_id,
        tool_call_id,
        limits,
        &|| false,
    ) {
        return result;
    }
    match name {
        "agent" => ToolResultEnvelope::error(
            "agent tool must be executed via agent runtime".to_string(),
            "the agent tool can only be invoked through the normal agent loop".to_string(),
        ),
        "fetch_web" => builtin::fetch_web(args, host, config, catalog).await,
        "run_command" if has_denied_permission(prior_events, tool_call_id) => {
            permission_denied(name)
        }
        "run_command" => builtin::run_command(args, workspace, None, None).await,
        "query_session" => {
            builtin::query_session(args, events_path, limits.workspace_io, &|| false)
        }
        _ => ToolResultEnvelope::error(
            format!("failed: unknown tool: {name}"),
            format!("unknown tool: {name}"),
        ),
    }
}

fn permission_denied(name: &str) -> ToolResultEnvelope {
    ToolResultEnvelope::blocked(
        format!("blocked by permission: {name} requires a permission gate"),
        format!("{name} was not executed because the permission gate denied this tool call"),
    )
}

fn has_denied_permission(events: &[StoredEvent], tool_call_id: Option<&str>) -> bool {
    let Some(tool_call_id) = tool_call_id else {
        return false;
    };
    events.iter().any(|event| {
        matches!(
            &event.payload,
            crate::event::EventPayload::PermissionDeny { tool_call_id: id, .. }
                if id == tool_call_id
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(
        clippy::too_many_arguments,
        reason = "this fixture mirrors the dispatcher arguments while filling optional inputs"
    )]
    async fn dispatch(
        name: &str,
        args: &Value,
        workspace: &Path,
        prior_events: &[StoredEvent],
        result_event_id: u64,
        tool_call_id: Option<&str>,
        config: &crate::config::Config,
        catalog: &crate::prompt::PromptCatalog,
        events_path: &Path,
    ) -> ToolResultEnvelope {
        super::dispatch(
            name,
            args,
            workspace,
            &crate::conversation::address::ConversationAddress::MAIN,
            prior_events,
            result_event_id,
            tool_call_id,
            config,
            catalog,
            events_path,
            &crate::RuntimeLimits::default(),
            &crate::WorkspaceExecutionHost::default(),
        )
        .await
    }

    fn test_config_and_catalog() -> (crate::config::Config, crate::prompt::PromptCatalog) {
        let catalog = crate::prompt::catalog::builtin_prompt_catalog();
        let config = crate::config::test_config();
        (config, catalog)
    }

    fn read_event(id: u64, dir: &std::path::Path, path: &str, content: &[u8]) -> StoredEvent {
        let canonical = dir.join(path).canonicalize().unwrap();
        let digest = Sha256::digest(content);
        StoredEvent {
            id,
            payload: EventPayload::ToolResult {
                turn: 1,
                ts: "2026-05-14T00:00:00Z".to_string(),
                conversation: None,
                tool_call_id: format!("read_{id}"),
                status: "ok".to_string(),
                summary: "read".to_string(),
                model_content: String::from_utf8_lossy(content)
                    .lines()
                    .enumerate()
                    .map(|(index, line)| format!("{}\t{}", index + 1, line))
                    .collect::<Vec<_>>()
                    .join("\n"),
                truncated: false,
                files_read: Vec::new(),
                files_changed: Vec::new(),
                commands_run: Vec::new(),
                structured: Some(serde_json::json!({
                    "kind": "file_content",
                    "path": path,
                    "canonical_path": canonical.to_string_lossy(),
                    "content_hash": format!("sha256:{digest:x}"),
                    "read_event_id": id,
                    "start_line": 1,
                    "line_count": String::from_utf8_lossy(content).lines().count(),
                    "total_lines": String::from_utf8_lossy(content).lines().count(),
                    "is_full_file_snapshot": true,
                    "cached": false,
                })),
            },
        }
    }

    #[test]
    fn a_host_rewrite_of_the_content_does_not_grant_full_write_evidence() {
        let workspace = tempfile::tempdir().unwrap();
        let call = StoredEvent {
            id: 1,
            payload: EventPayload::ToolCall {
                turn: 1,
                ts: "2026-05-14T00:00:00Z".into(),
                conversation: Some("main".into()),
                tool_call_id: "write".into(),
                request_id: "request".into(),
                index: 0,
                tool: "write_file".into(),
                args: serde_json::json!({"path":"out.txt","content":"agent text"}),
            },
        };
        let result = dispatch_workspace_file(
            "write_file",
            &serde_json::json!({"path":"out.txt","content":"host text"}),
            FileScope::Unprepared(workspace.path()),
            &crate::conversation::address::ConversationAddress::MAIN,
            &[call],
            2,
            Some("write"),
            &crate::RuntimeLimits::default(),
            &|| false,
        )
        .unwrap();
        assert_eq!("ok", result.status);
        assert!(!result.supplied_full_write);
        assert_eq!(
            "host text",
            std::fs::read_to_string(workspace.path().join("out.txt")).unwrap()
        );
    }

    fn denied_event(tool_call_id: &str) -> StoredEvent {
        StoredEvent {
            id: 99,
            payload: EventPayload::PermissionDeny {
                turn: 1,
                ts: "2026-05-14T00:00:00Z".to_string(),
                tool_call_id: tool_call_id.to_string(),
                tool: "run_command".to_string(),
                reason: "permission gate unavailable".to_string(),
                source: "runtime".to_string(),
            },
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dispatches_read_tools_and_rejects_gated_or_unknown_tools() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "needle\ncontent\n").unwrap();
        let (config, catalog) = test_config_and_catalog();

        let found = dispatch(
            "find_files",
            &serde_json::json!({"path": "."}),
            dir.path(),
            &[],
            1,
            None,
            &config,
            &catalog,
            dir.path(),
        )
        .await;
        assert_eq!(found.status, "ok");
        assert_eq!(found.model_content, "a.txt");

        let read = dispatch(
            "read_file",
            &serde_json::json!({"path": "a.txt"}),
            dir.path(),
            &[],
            2,
            None,
            &config,
            &catalog,
            dir.path(),
        )
        .await;
        assert_eq!(read.status, "ok");
        assert!(read.model_content.contains("1\tneedle"));
        assert_eq!(read.structured.as_ref().unwrap()["read_event_id"], 2);

        let searched = dispatch(
            "search_text",
            &serde_json::json!({"pattern": "needle", "view": "lines"}),
            dir.path(),
            &[],
            3,
            None,
            &config,
            &catalog,
            dir.path(),
        )
        .await;
        assert_eq!(searched.status, "ok");
        assert_eq!(searched.model_content, "a.txt:1: needle");

        let denied = denied_event("tool_command");
        let gated = dispatch(
            "run_command",
            &serde_json::json!({"program": "cargo", "args": ["test"], "cwd": ".", "timeout": 1, "brief": "run tests"}),
            dir.path(),
            &[denied],
            4,
            Some("tool_command"),
            &config,
            &catalog,
            dir.path(),
        )
        .await;
        assert_eq!(gated.status, "blocked");
        assert!(gated.model_content.contains("permission gate denied"));

        let unknown = dispatch(
            "missing_tool",
            &serde_json::json!({}),
            dir.path(),
            &[],
            5,
            None,
            &config,
            &catalog,
            dir.path(),
        )
        .await;
        assert_eq!(unknown.status, "error");
        assert!(unknown.model_content.contains("unknown tool"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dispatch_executes_edit_and_write_when_not_denied() {
        let dir = tempfile::tempdir().unwrap();
        let original = b"hello\nworld\n";
        std::fs::write(dir.path().join("a.txt"), original).unwrap();
        let read = read_event(17, dir.path(), "a.txt", original);
        let (config, catalog) = test_config_and_catalog();

        let edited = dispatch(
            "edit_file",
            &serde_json::json!({"path": "a.txt", "old_text": "world", "new_text": "kuku", "brief": "edit a.txt"}),
            dir.path(),
            std::slice::from_ref(&read),
            18,
            None,
            &config,
            &catalog,
            dir.path(),
        )
        .await;
        assert_eq!(edited.status, "ok");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello\nkuku\n"
        );

        let after_edit = b"hello\nkuku\n";
        let read_after_edit = read_event(19, dir.path(), "a.txt", after_edit);
        let written = dispatch(
            "write_file",
            &serde_json::json!({"path": "a.txt", "content": "done\n", "brief": "write done"}),
            dir.path(),
            &[read_after_edit],
            20,
            None,
            &config,
            &catalog,
            dir.path(),
        )
        .await;
        assert_eq!(written.status, "ok");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "done\n"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn dispatch_blocks_edit_write_when_runtime_permission_denied() {
        let dir = tempfile::tempdir().unwrap();
        let original = b"hello\nworld\n";
        std::fs::write(dir.path().join("a.txt"), original).unwrap();
        let read = read_event(17, dir.path(), "a.txt", original);
        let denied = denied_event("tool_edit");
        let (config, catalog) = test_config_and_catalog();

        let result = dispatch(
            "edit_file",
            &serde_json::json!({"path": "a.txt", "old_text": "world", "new_text": "kuku", "brief": "edit a.txt"}),
            dir.path(),
            &[read, denied],
            18,
            Some("tool_edit"),
            &config,
            &catalog,
            dir.path(),
        )
        .await;
        assert_eq!(result.status, "blocked");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).unwrap(),
            "hello\nworld\n"
        );
    }
}
