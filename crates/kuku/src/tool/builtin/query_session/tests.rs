use super::*;
use crate::event::{EventPayload, EventStore};
use serde_json::json;
use tempfile::tempdir;

fn query_session(args: &Value, events_path: &Path) -> ToolResultEnvelope {
    super::query_session(args, events_path, WorkspaceIoLimits::default(), &|| false)
}

fn write_events(dir: &Path, payloads: &[EventPayload]) -> std::path::PathBuf {
    let path = dir.join("events.jsonl");
    let mut store = EventStore::open(&path).unwrap();
    for payload in payloads {
        store.append(payload.clone()).unwrap();
    }
    path
}

fn ts(s: &str) -> String {
    s.to_string()
}

fn message_user(turn: u64, text: &str) -> EventPayload {
    EventPayload::MessageUser {
        turn,
        ts: ts("t"),
        conversation: "main".into(),
        text: text.into(),
        source: crate::InputSource::User,
        delivery: None,
        images: Vec::new(),
    }
}

#[test]
fn query_session_filters_by_kind() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "hello"),
            EventPayload::ModelResponse {
                conversation: "main".into(),
                turn: 1,
                ts: ts("t"),
                request_id: "r1".into(),
                text: "hi".into(),
                thinking: None,
                stop_reason: None,
                input_tokens_total: None,
                output_tokens_total: None,
            },
            EventPayload::TurnCompleted {
                turn: 1,
                ts: ts("t"),
                conversation: "main".into(),
            },
        ],
    );
    let result = query_session(&json!({"kind": "message.user"}), &path);
    assert_eq!(result.status, "ok");
    assert!(result.model_content.contains("hello"));
    assert!(!result.model_content.contains("\"hi\""));
}

#[test]
fn query_session_rejects_non_canonical_kind_aliases() {
    let dir = tempdir().unwrap();
    let path = write_events(dir.path(), &[message_user(1, "hello")]);

    let result = query_session(&json!({"kind": "MessageUser"}), &path);

    assert_eq!(result.status, "ok");
    assert_eq!(result.structured.unwrap()["events"], json!([]));
}

#[test]
fn query_session_default_results_exclude_context_skills() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            EventPayload::ContextSkills {
                conversation: "main".into(),
                turn: 1,
                ts: ts("t"),
                catalog_id: "fixture".into(),
                bootstrap_loaded: vec!["bootstrap-alpha".into()],
            },
            message_user(1, "hello"),
        ],
    );

    let default_result = query_session(&json!({}), &path);
    assert_eq!(default_result.status, "ok");
    assert!(default_result.model_content.contains("hello"));
    assert!(!default_result.model_content.contains("context.skills"));
    assert!(!default_result.model_content.contains("bootstrap-alpha"));

    let explicit_result = query_session(&json!({"kind": "context.skills"}), &path);
    assert_eq!(explicit_result.status, "ok");
    assert!(explicit_result.model_content.contains("context.skills"));
    assert!(explicit_result.model_content.contains("bootstrap-alpha"));
}

#[test]
fn query_session_text_search() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[message_user(1, "build auth"), message_user(1, "fix bug")],
    );
    let result = query_session(&json!({"search": "auth"}), &path);
    assert_eq!(result.status, "ok");
    assert!(result.model_content.contains("build auth"));
    assert!(!result.model_content.contains("fix bug"));
}

#[test]
fn query_session_respects_limit() {
    let dir = tempdir().unwrap();
    let mut payloads = Vec::new();
    for i in 0..30 {
        payloads.push(message_user(1, &format!("msg {i}")));
    }
    let path = write_events(dir.path(), &payloads);
    let result = query_session(&json!({"limit": 5}), &path);
    assert_eq!(result.status, "ok");
    let count = result.model_content.matches("\"id\":").count();
    assert_eq!(count, 5);
}

#[test]
fn query_session_turn_filtering() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            EventPayload::MessageUser {
                turn: 1,
                ts: ts("t"),
                conversation: "main".into(),
                text: "first turn".into(),
                source: crate::InputSource::User,
                delivery: None,
                images: Vec::new(),
            },
            EventPayload::TurnCompleted {
                turn: 1,
                ts: ts("t"),
                conversation: "main".into(),
            },
            EventPayload::MessageUser {
                turn: 2,
                ts: ts("t"),
                conversation: "main".into(),
                text: "second turn".into(),
                source: crate::InputSource::User,
                delivery: None,
                images: Vec::new(),
            },
            EventPayload::TurnCompleted {
                turn: 2,
                ts: ts("t"),
                conversation: "main".into(),
            },
        ],
    );
    let result = query_session(&json!({"from_turn": 0, "to_turn": 0}), &path);
    assert_eq!(result.status, "ok");
    assert!(result.model_content.contains("second turn"));
    assert!(!result.model_content.contains("first turn"));
}

#[test]
fn query_session_empty_events() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let result = query_session(&json!({}), &path);
    assert_eq!(result.status, "ok");
    assert_eq!(result.structured.unwrap()["events"], json!([]));
}

#[test]
fn query_session_truncates_long_content() {
    let dir = tempdir().unwrap();
    let long_text = "x".repeat(1000);
    let path = write_events(dir.path(), &[message_user(1, &long_text)]);
    let result = query_session(&json!({}), &path);
    assert_eq!(result.status, "ok");
    let parsed: Value = serde_json::from_str(&result.model_content).unwrap();
    assert_eq!(parsed["events"][0]["abbreviated"], true);
    assert_eq!(parsed["events"][0]["kind"], "message.user");
    assert_eq!(parsed["events"][0]["id"], 1);
    let full = "x".repeat(1000);
    assert!(!result.model_content.contains(&full));
}

#[test]
fn long_input_previews_keep_the_author_recipient_and_request() {
    let dir = tempdir().unwrap();
    let source = crate::InputSource::Result {
        agent: "reviewer".into(),
        request: "request-123".into(),
        status: crate::DelegationStatus::Completed,
    };
    let path = write_events(
        dir.path(),
        &[EventPayload::MessageUser {
            ts: ts("t"),
            conversation: "developer".into(),
            turn: 1,
            text: "review notes ".repeat(100),
            source: source.clone(),
            delivery: None,
            images: Vec::new(),
        }],
    );
    let result = query_session(&json!({}), &path);
    let event = &result.structured.unwrap()["events"][0];
    assert_eq!(event["conversation"], "developer");
    assert_eq!(event["source"], json!(source));
    assert!(event["text"].as_str().unwrap().starts_with("review notes"));
    assert!(event.to_string().len() <= super::MAX_EVENT_BYTES);
}

#[test]
fn query_session_output_cap_drops_earliest_events() {
    let dir = tempdir().unwrap();
    let big_text = "y".repeat(3000);
    let mut payloads = Vec::new();
    for i in 0..20 {
        payloads.push(message_user(1, &format!("msg_{i}_{big_text}")));
    }
    let path = write_events(dir.path(), &payloads);
    let result = query_session(&json!({}), &path);
    assert_eq!(result.status, "ok");
    assert!(result.model_content.len() <= MAX_RESULT_CHARS);
    let parsed: Value = serde_json::from_str(&result.model_content).unwrap();
    let events = parsed["events"].as_array().unwrap();
    assert_eq!(parsed["omitted_events"], 20 - events.len());
    assert!(events.first().unwrap()["id"].as_u64().unwrap() > 1);
    assert_eq!(events.last().unwrap()["id"], 20);
    assert!(result.truncated);
}

#[test]
fn nested_event_and_incomplete_scan_keep_valid_json_and_identifiers() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "older input"),
            EventPayload::Unknown(json!({
                "kind": "runtime.tool_prepared",
                "turn": 2,
                "tool_call_id": "tool_2",
                "definition": {"schema": "文".repeat(1000)}
            })),
        ],
    );
    let result = super::query_session(
        &json!({}),
        &path,
        WorkspaceIoLimits {
            scan_entries: 1,
            ..Default::default()
        },
        &|| false,
    );
    let parsed: Value = serde_json::from_str(&result.model_content).unwrap();
    assert_eq!(
        parsed["events"],
        json!([{
            "id": 2, "kind": "runtime.tool_prepared", "turn": 2, "tool_call_id": "tool_2",
            "abbreviated": true,
        }])
    );
    assert_eq!(parsed["scan_complete"], false);
    assert!(parsed["scan_limit"].is_string());
}

#[test]
fn query_session_kind_filter_permission_requested() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "hello"),
            EventPayload::PermissionRequested {
                turn: 1,
                ts: ts("t"),
                tool_call_id: "toolu_cmd".into(),
                tool: "run_command".into(),
                risk: "command".into(),
                summary: "run tests".into(),
                candidate: "cargo test".into(),
                source: "default_ask".into(),
                workspace: None,
            },
        ],
    );

    let result = query_session(&json!({"kind": "permission.requested"}), &path);

    assert_eq!(result.status, "ok");
    assert!(result.model_content.contains("permission.requested"));
    assert!(result.model_content.contains("cargo test"));
    assert!(!result.model_content.contains("hello"));
}

#[test]
fn query_session_type_filter_permission_allow_and_deny() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "hello"),
            EventPayload::PermissionAllow {
                turn: 1,
                ts: ts("t"),
                tool_call_id: "toolu_allow".into(),
                tool: "run_command".into(),
                scope: "session".into(),
                matcher: "cargo test".into(),
                source: "user".into(),
            },
            EventPayload::PermissionDeny {
                turn: 1,
                ts: ts("t"),
                tool_call_id: "toolu_deny".into(),
                tool: "run_command".into(),
                reason: "too risky".into(),
                source: "user".into(),
            },
        ],
    );

    let allow = query_session(&json!({"kind": "permission.allow"}), &path);
    let deny = query_session(&json!({"kind": "permission.deny"}), &path);

    assert_eq!(allow.status, "ok");
    assert!(allow.model_content.contains("permission.allow"));
    assert!(allow.model_content.contains("cargo test"));
    assert!(!allow.model_content.contains("permission.deny"));
    assert!(!allow.model_content.contains("hello"));
    assert_eq!(deny.status, "ok");
    assert!(deny.model_content.contains("permission.deny"));
    assert!(deny.model_content.contains("too risky"));
    assert!(!deny.model_content.contains("permission.allow"));
    assert!(!deny.model_content.contains("hello"));
}

#[test]
fn query_session_filters_single_conversation() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            EventPayload::MessageUser {
                ts: ts("t"),
                conversation: "review".into(),
                turn: 1,
                text: "review text".into(),
                source: crate::InputSource::Agent("main".into()),
                delivery: None,
                images: Vec::new(),
            },
            EventPayload::MessageUser {
                ts: ts("t"),
                conversation: "explore".into(),
                turn: 1,
                text: "explore text".into(),
                source: crate::InputSource::Agent("main".into()),
                delivery: None,
                images: Vec::new(),
            },
        ],
    );

    let result = query_session(&json!({"conversation": "review"}), &path);
    assert_eq!(result.status, "ok");
    assert!(result.model_content.contains("message.user"));
    assert!(result.model_content.contains("review"));
    assert!(result.model_content.contains("review text"));
    assert!(!result.model_content.contains("explore text"));
}

#[test]
fn query_session_main_conversation_includes_main_model_response() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "hello"),
            EventPayload::ModelResponse {
                conversation: "main".into(),
                turn: 1,
                ts: ts("t"),
                request_id: "r1".into(),
                text: "main answer".into(),
                thinking: None,
                stop_reason: None,
                input_tokens_total: None,
                output_tokens_total: None,
            },
            EventPayload::TurnCompleted {
                turn: 1,
                ts: ts("t"),
                conversation: "main".into(),
            },
        ],
    );

    let result = query_session(&json!({"conversation": "main"}), &path);

    assert_eq!(result.status, "ok");
    assert!(result.model_content.contains("hello"));
    assert!(result.model_content.contains("main answer"));
}

#[test]
fn query_session_filters_after_event_id() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[message_user(1, "first"), message_user(1, "second")],
    );

    let result = query_session(&json!({"after": 1}), &path);
    assert_eq!(result.status, "ok");
    assert!(!result.model_content.contains("first"));
    assert!(result.model_content.contains("second"));
}
