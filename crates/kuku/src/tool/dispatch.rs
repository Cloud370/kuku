use serde_json::Value;

use crate::event::{EventPayload, StoredEvent};
use crate::tool::builtin::common::{FileScope, ReadBy};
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
        "find_files" => {
            builtin::find_files(args, scope, ReadBy::Model, limits.workspace_io, cancelled)
        }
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
        "read_file" | "edit_file" | "write_file" | "remove_file"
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
        } if tool_call_id == call_id && conversation.as_str() == actor.as_str() => {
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
            EventPayload::PermissionDeny { tool_call_id: id, .. }
                if id == tool_call_id
        )
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::json;

    use super::*;
    use crate::conversation::address::ConversationAddress;
    use crate::tool::builtin::test_helpers::stored_read_event;

    fn workspace_file(
        workspace: &Path,
        name: &str,
        args: Value,
        events: &[StoredEvent],
        result_event_id: u64,
    ) -> ToolResultEnvelope {
        assert!(is_workspace_file(name));
        dispatch_workspace_file(
            name,
            &args,
            FileScope::Prepared(&workspace.canonicalize().unwrap()),
            &ConversationAddress::MAIN,
            events,
            result_event_id,
            Some("file_call"),
            &crate::RuntimeLimits::default(),
            &|| false,
        )
        .unwrap()
    }

    #[test]
    fn a_host_rewrite_of_the_content_does_not_grant_full_write_evidence() {
        let workspace = tempfile::tempdir().unwrap();
        let call = StoredEvent {
            id: 1,
            payload: EventPayload::ToolCall {
                turn: 1,
                ts: "2026-05-14T00:00:00Z".into(),
                conversation: "main".into(),
                tool_call_id: "file_call".into(),
                request_id: "request".into(),
                index: 0,
                tool: "write_file".into(),
                args: json!({"path":"out.txt","content":"agent text"}),
            },
        };
        let result = workspace_file(
            workspace.path(),
            "write_file",
            json!({"path":"out.txt","content":"host text"}),
            &[call],
            2,
        );
        assert_eq!("ok", result.status);
        assert!(!result.supplied_full_write);
        assert_eq!(
            "host text",
            std::fs::read_to_string(workspace.path().join("out.txt")).unwrap()
        );
    }

    #[test]
    fn dispatches_workspace_reads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "needle\ncontent\n").unwrap();
        let found = workspace_file(dir.path(), "find_files", json!({"path":"."}), &[], 1);
        assert_eq!(found.status, "ok");
        assert_eq!(found.model_content, "a.txt");

        let read = workspace_file(dir.path(), "read_file", json!({"path":"a.txt"}), &[], 2);
        assert_eq!(read.status, "ok");
        assert!(read.model_content.contains("1\tneedle"));
        assert_eq!(read.structured.unwrap()["read_event_id"], 2);

        let searched = workspace_file(
            dir.path(),
            "search_text",
            json!({"pattern":"needle", "view":"lines"}),
            &[],
            3,
        );
        assert_eq!(searched.status, "ok");
        assert_eq!(searched.model_content, "a.txt:1: needle");
    }

    #[test]
    fn workspace_dispatch_forwards_cancellation_and_skips_other_tools() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let cancelled = |name| {
            dispatch_workspace_file(
                name,
                &json!({"path":"."}),
                FileScope::Prepared(&workspace),
                &ConversationAddress::MAIN,
                &[],
                1,
                Some("file_call"),
                &crate::RuntimeLimits::default(),
                &|| true,
            )
        };
        assert_eq!(cancelled("find_files").unwrap().status, "cancelled");
        for name in ["run_command", "query_session", "fetch_url", "missing_tool"] {
            assert!(!is_workspace_file(name));
            assert!(cancelled(name).is_none());
        }
    }

    #[test]
    fn dispatch_executes_edit_and_write_with_current_read_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "hello\nworld\n").unwrap();
        let snapshot = |id| {
            let read = workspace_file(dir.path(), "read_file", json!({"path":"a.txt"}), &[], id);
            assert_eq!(read.status, "ok");
            let mut facts = read.structured.unwrap();
            facts["context_visible"] = true.into();
            stored_read_event(id, &read.model_content, facts)
        };

        let edited = workspace_file(
            dir.path(),
            "edit_file",
            json!({"path":"a.txt", "old_text":"world", "new_text":"kuku"}),
            &[snapshot(17)],
            18,
        );
        assert_eq!(edited.status, "ok");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\nkuku\n");

        let written = workspace_file(
            dir.path(),
            "write_file",
            json!({"path":"a.txt", "content":"done\n"}),
            &[snapshot(19)],
            20,
        );
        assert_eq!(written.status, "ok");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "done\n");
    }

    #[test]
    fn denied_mutations_leave_the_file_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, "hello\nworld\n").unwrap();
        let read = workspace_file(dir.path(), "read_file", json!({"path":"a.txt"}), &[], 17);
        let snapshot = stored_read_event(17, &read.model_content, read.structured.unwrap());
        for (tool, args) in [
            (
                "edit_file",
                json!({"path":"a.txt", "old_text":"world", "new_text":"kuku"}),
            ),
            ("write_file", json!({"path":"a.txt", "content":"done\n"})),
            ("remove_file", json!({"path":"a.txt"})),
        ] {
            let denied = StoredEvent {
                id: 18,
                payload: EventPayload::PermissionDeny {
                    turn: 1,
                    ts: "2026-05-14T00:00:00Z".into(),
                    tool_call_id: "file_call".into(),
                    tool: tool.into(),
                    reason: "permission gate unavailable".into(),
                    source: "runtime".into(),
                },
            };
            let result = workspace_file(dir.path(), tool, args, &[snapshot.clone(), denied], 19);
            assert_eq!(result.status, "blocked");
            assert!(result.model_content.contains("permission gate denied"));
            assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\nworld\n");
        }
    }
}
