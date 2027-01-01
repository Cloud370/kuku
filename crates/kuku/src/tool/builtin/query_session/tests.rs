use super::*;
use crate::event::history::successful_settlement;
use crate::event::types::MessageDelivery;
use crate::event::{EventPayload, EventStore, ModelStopReason};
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

fn message(turn: u64, agent: &str, text: &str, source: crate::InputSource) -> EventPayload {
    EventPayload::MessageUser {
        turn,
        ts: ts("t"),
        conversation: agent.into(),
        text: text.into(),
        source,
        delivery: MessageDelivery {
            command_id: format!("input-{turn}"),
            channel: None,
            steering: false,
            values: Vec::new(),
        },
        images: Vec::new(),
    }
}

fn message_user(turn: u64, text: &str) -> EventPayload {
    message(turn, "main", text, crate::InputSource::User)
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
                stop_reason: ModelStopReason::EndTurn,
                input_tokens_total: None,
                output_tokens_total: None,
            },
            successful_settlement("main", 1, "hi"),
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
            EventPayload::Unknown(json!({
                "kind": SKILL_CATALOG_CHUNK, "part": 0, "data": "private fixture"
            })),
            EventPayload::ContextSkills {
                conversation: "main".into(),
                turn: 1,
                ts: ts("t"),
                catalog_id: "fixture".into(),
            },
            message_user(1, "hello"),
        ],
    );

    let default_result = query_session(&json!({}), &path);
    assert_eq!(default_result.status, "ok");
    assert!(default_result.model_content.contains("hello"));
    assert!(!default_result.model_content.contains("context.skills"));
    assert!(!default_result.model_content.contains(SKILL_CATALOG_CHUNK));
    assert!(!default_result.model_content.contains("fixture"));

    let chunks = query_session(
        &json!({"kind": SKILL_CATALOG_CHUNK, "skip_rolled_back": false}),
        &path,
    );
    assert_eq!(chunks.structured.unwrap()["events"], json!([]));

    let explicit_result = query_session(&json!({"kind": "context.skills"}), &path);
    assert_eq!(explicit_result.status, "ok");
    assert!(explicit_result.model_content.contains("context.skills"));
    assert!(explicit_result.model_content.contains("fixture"));
}

#[test]
fn query_session_text_search() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[message_user(1, "build auth"), message_user(2, "fix bug")],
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
        payloads.push(message_user(i + 1, &format!("msg {i}")));
    }
    let path = write_events(dir.path(), &payloads);
    let result = super::query_session(
        &json!({"limit": 5}),
        &path,
        WorkspaceIoLimits {
            scan_entries: 6,
            ..Default::default()
        },
        &|| false,
    );
    assert_eq!(result.status, "ok");
    let count = result.model_content.matches("\"id\":").count();
    assert_eq!(count, 5);
    let page = result.structured.unwrap();
    assert_eq!(page["scan_complete"], true);
    assert_eq!(page["next_before"], 26);
    assert_eq!(page["has_more"], true);
}

#[test]
fn older_pages_respect_both_exclusive_bounds_and_skip_nonmatches() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "hit"),
            message_user(2, "miss"),
            message_user(3, "hit"),
            message_user(4, "miss"),
            message_user(5, "hit"),
            message_user(6, "hit"),
            message_user(7, "hit"),
        ],
    );
    let mut args = json!({"search":"hit", "before":7, "after":1, "limit":2});
    let page = query_session(&args, &path).structured.unwrap();
    assert_eq!(page["events"][0]["id"], 5);
    assert_eq!(page["events"][1]["id"], 6);
    assert_eq!(page["has_more"], true);
    args["before"] = page["next_before"].clone();
    args["limit"] = json!(1);
    let last = query_session(&args, &path).structured.unwrap();
    assert_eq!(last["events"].as_array().unwrap().len(), 1);
    assert_eq!(last["events"][0]["id"], 3);
    assert_eq!(last["has_more"], false);
    assert!(last["next_before"].is_null());
    for invalid in [
        json!({"before":-1}),
        json!({"after":"2"}),
        json!({"limit":0}),
    ] {
        assert_eq!(query_session(&invalid, &path).status, "error");
    }
}

#[test]
fn query_session_turn_filtering() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "first turn"),
            successful_settlement("main", 1, "first answer"),
            message_user(2, "second turn"),
            successful_settlement("review", 3, "peer answer"),
            successful_settlement("main", 2, "second answer"),
        ],
    );
    let result = query_session(
        &json!({"conversation": "main", "from_turn": 0, "to_turn": 0}),
        &path,
    );
    assert_eq!(result.status, "ok");
    assert!(result.model_content.contains("second turn"));
    assert!(result.model_content.contains("second answer"));
    assert!(!result.model_content.contains("peer answer"));
    assert!(!result.model_content.contains("first answer"));
    assert!(!result.model_content.contains("first turn"));
    let previous = query_session(
        &json!({"conversation": "main", "from_turn": 1, "to_turn": 1}),
        &path,
    );
    assert!(previous.model_content.contains("first answer"));
    assert!(!previous.model_content.contains("second answer"));
    let mut args = json!({"conversation":"main", "from_turn":1, "to_turn":1, "limit":1});
    let page = query_session(&args, &path).structured.unwrap();
    assert_eq!(page["events"][0]["id"], 2);
    args["before"] = page["next_before"].clone();
    let last = query_session(&args, &path).structured.unwrap();
    assert_eq!(last["events"][0]["id"], 1);
    assert_eq!(last["has_more"], false);
}

#[test]
fn relative_turns_include_the_active_turn_before_filtering_or_paging() {
    let dir = tempdir().unwrap();
    let mut follow_up = message_user(3, "current follow-up");
    if let EventPayload::MessageUser { delivery, .. } = &mut follow_up {
        delivery.command_id = "follow-up".into();
        delivery.steering = true;
    }
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "old request"),
            successful_settlement("main", 1, "old answer"),
            EventPayload::TurnStarted {
                ts: ts("t"),
                conversation: "main".into(),
                turn: 3,
            },
            message_user(3, "current request"),
            message(5, "review", "peer request", crate::InputSource::User),
            successful_settlement("review", 5, "peer answer"),
            follow_up,
            EventPayload::Unknown(json!({
                "kind":"runtime.operation", "ts":"t", "record":{
                    "operation":"job_finished", "agent":"main", "turn":1
                }
            })),
        ],
    );
    let page = |args: Value| query_session(&args, &path).structured.unwrap();
    let latest = page(json!({"conversation":"main","kind":"message.user","to_turn":0}));
    assert_eq!(latest["events"].as_array().unwrap().len(), 2);
    assert_eq!(latest["events"][0]["id"], 4);
    assert_eq!(latest["events"][1]["id"], 7);
    assert_eq!(latest["has_more"], false);
    let previous = page(json!({
        "conversation":"main","search":"old","from_turn":1,"to_turn":1,"before":4
    }));
    assert_eq!(previous["events"].as_array().unwrap().len(), 2);
    assert_eq!(previous["events"][0]["id"], 1);
    assert_eq!(previous["events"][1]["id"], 2);

    // The peer finished between two messages of the newest visible Turn.
    let mut args = json!({"kind":"message.user","to_turn":0,"limit":1});
    let first = page(args.clone());
    assert_eq!(first["events"][0]["id"], 7);
    assert_eq!(first["next_before"], 5);
    args["before"] = first["next_before"].clone();
    let last = page(args);
    assert_eq!(last["events"][0]["id"], 4);
    assert_eq!(last["has_more"], false);
    let peer = page(json!({"kind":"message.user","from_turn":1,"to_turn":1}));
    assert_eq!(peer["events"].as_array().unwrap().len(), 1);
    assert_eq!(peer["events"][0]["id"], 5);
}

#[test]
fn relative_turns_respect_rewinds_and_charge_the_visible_head_on_later_pages() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "kept"),
            successful_settlement("main", 1, "done"),
            EventPayload::TurnStarted {
                ts: ts("t"),
                conversation: "main".into(),
                turn: 3,
            },
            message_user(3, "removed"),
            EventPayload::Unknown(json!({
                "kind":"runtime.operation", "ts":"t", "record":{
                    "operation":"message_rewind","address":"main","target_event_id":4,"target_turn":3
                }
            })),
        ],
    );
    let mut args = json!({"conversation":"main","kind":"message.user","to_turn":0});
    let visible = query_session(&args, &path).structured.unwrap();
    assert_eq!(visible["events"][0]["id"], 1);
    args["skip_rolled_back"] = json!(false);
    let raw = query_session(&args, &path).structured.unwrap();
    assert_eq!(raw["events"].as_array().unwrap().len(), 1);
    assert_eq!(raw["events"][0]["id"], 4);
    args["before"] = json!(4);
    let limited = super::query_session(
        &args,
        &path,
        WorkspaceIoLimits {
            scan_entries: 2,
            ..Default::default()
        },
        &|| false,
    )
    .structured
    .unwrap();
    assert_eq!(limited["scan_complete"], false);
    assert_eq!(limited["events"], json!([]));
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
fn abbreviated_settlement_preserves_the_agent_and_turn() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[successful_settlement("review", 7, &"x".repeat(1000))],
    );
    let result = query_session(
        &json!({"conversation":"review","kind":"runtime.operation"}),
        &path,
    );
    let found = &result.structured.unwrap()["events"][0];
    assert_eq!(found["abbreviated"], true);
    assert_eq!(
        found["record"],
        json!({
            "operation":"turn_settled", "address":"review", "turn":7, "status":"idle"
        })
    );
    assert!(found.to_string().len() <= MAX_EVENT_BYTES);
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
        &[message(
            1,
            "developer",
            &"review notes ".repeat(100),
            source.clone(),
        )],
    );
    let result = query_session(&json!({}), &path);
    let event = &result.structured.unwrap()["events"][0];
    assert_eq!(event["conversation"], "developer");
    assert_eq!(event["source"], json!(source));
    assert!(event["text"].as_str().unwrap().starts_with("review notes"));
    assert!(event.to_string().len() <= super::MAX_EVENT_BYTES);
}

#[test]
fn query_session_output_cap_defers_earliest_events_to_the_next_page() {
    let dir = tempdir().unwrap();
    let big_text = "y".repeat(3000);
    let mut payloads = Vec::new();
    for i in 0..20 {
        payloads.push(message_user(i + 1, &format!("msg_{i}_{big_text}")));
    }
    let path = write_events(dir.path(), &payloads);
    let result = query_session(&json!({}), &path);
    assert_eq!(result.status, "ok");
    assert!(result.model_content.len() <= MAX_RESULT_BYTES);
    let parsed: Value = serde_json::from_str(&result.model_content).unwrap();
    let events = parsed["events"].as_array().unwrap();
    assert_eq!(parsed["has_more"], true);
    assert_eq!(parsed["next_before"], events[0]["id"]);
    assert!(events.first().unwrap()["id"].as_u64().unwrap() > 1);
    assert_eq!(events.last().unwrap()["id"], 20);
    assert!(result.truncated);
    let next = query_session(&json!({"before":parsed["next_before"]}), &path);
    let next: Value = serde_json::from_str(&next.model_content).unwrap();
    assert_eq!(next["events"].as_array().unwrap().len(), 20 - events.len());
    assert_eq!(next["events"][0]["id"], 1);
    assert_eq!(next["has_more"], false);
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
                "agent": "main",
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
    assert_eq!(parsed["next_before"], 2);
}

#[test]
fn limited_scan_advances_even_when_no_match_was_returned() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[message_user(1, "older"), message_user(2, "newer")],
    );
    let scan = |args: &Value| {
        super::query_session(
            args,
            &path,
            WorkspaceIoLimits {
                scan_entries: 1,
                ..Default::default()
            },
            &|| false,
        )
        .structured
        .unwrap()
    };
    let mut args = json!({"search":"older"});
    let first = scan(&args);
    assert_eq!(first["events"], json!([]));
    assert_eq!(first["scan_complete"], false);
    assert_eq!(first["has_more"], true);
    args["before"] = first["next_before"].clone();
    let last = scan(&args);
    assert_eq!(last["events"][0]["id"], 1);
    assert_eq!(last["scan_complete"], true);
    assert_eq!(last["has_more"], false);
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
    assert_eq!(
        allow.structured.unwrap()["events"][0]["tool_call_id"],
        "toolu_allow"
    );
    assert!(!allow.model_content.contains("permission.deny"));
    assert!(!allow.model_content.contains("hello"));
    assert_eq!(deny.status, "ok");
    assert!(deny.model_content.contains("permission.deny"));
    assert!(deny.model_content.contains("too risky"));
    assert!(!deny.model_content.contains("permission.allow"));
    assert!(!deny.model_content.contains("hello"));
}

#[test]
fn permission_queries_follow_the_admitted_agent_across_rewind_and_jump() {
    let dir = tempdir().unwrap();
    let admission = |turn: u64, agent: &str| {
        EventPayload::Unknown(json!({
            "kind":"runtime.operation", "ts":"t", "record":{
                "operation":"inputs_accepted", "address":agent,
                "receipt_ids":[turn], "message_indices":[0]
            }
        }))
    };
    let start = |turn, agent: &str| EventPayload::TurnStarted {
        ts: ts("t"),
        conversation: agent.into(),
        turn,
    };
    let allow = |turn| EventPayload::PermissionAllow {
        turn,
        ts: ts("t"),
        tool_call_id: "same-call-id".into(),
        tool: "run_command".into(),
        source: "user".into(),
    };
    let change = |operation: &str, target_event_id: u64| {
        EventPayload::Unknown(json!({
            "kind":"runtime.operation", "ts":"t", "record":{
                "operation":operation, "address":"main",
                "target_event_id":target_event_id, "target_turn":1
            }
        }))
    };
    let path = write_events(
        dir.path(),
        &[
            admission(1, "main"),
            start(1, "main"),
            message_user(1, "main work"),
            admission(4, "review"),
            start(4, "review"),
            message(4, "review", "review work", crate::InputSource::User),
            allow(1),
            allow(4),
            successful_settlement("main", 1, "done"),
            successful_settlement("review", 4, "reviewed"),
            change("message_rewind", 3),
        ],
    );
    let permissions = |mut args: Value| {
        args["kind"] = json!("permission.allow");
        query_session(&args, &path).structured.unwrap()["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["turn"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(permissions(json!({})), [4]);
    assert!(permissions(json!({"before":8})).is_empty());
    assert_eq!(permissions(json!({"conversation":"review"})), [4]);
    assert!(permissions(json!({"conversation":"main"})).is_empty());
    assert_eq!(
        permissions(json!({"conversation":"main", "skip_rolled_back":false})),
        [1]
    );

    let mut store = EventStore::open(&path).unwrap();
    store.append(change("history_jump", 9)).unwrap();
    assert_eq!(permissions(json!({"before":8})), [1]);
    assert_eq!(permissions(json!({"conversation":"main"})), [1]);
    assert_eq!(permissions(json!({"conversation":"review"})), [4]);
}

#[test]
fn query_session_filters_single_conversation() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message(
                1,
                "review",
                "review text",
                crate::InputSource::Agent("main".into()),
            ),
            message(
                2,
                "explore",
                "explore text",
                crate::InputSource::Agent("main".into()),
            ),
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
                stop_reason: ModelStopReason::EndTurn,
                input_tokens_total: None,
                output_tokens_total: None,
            },
            successful_settlement("main", 1, "main answer"),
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
        &[message_user(1, "first"), message_user(2, "second")],
    );

    let result = query_session(&json!({"after": 1}), &path);
    assert_eq!(result.status, "ok");
    assert!(!result.model_content.contains("first"));
    assert!(result.model_content.contains("second"));
}

#[test]
fn excerpt_tracks_the_first_literal_hit_in_original_utf8_bytes() {
    let dir = tempdir().unwrap();
    let needle = "Ä[.]*\n\"中文\"\\";
    let text = format!(
        "{}{needle} 首次😊 {}{needle} 第二次",
        "无关K".repeat(400),
        "后文".repeat(200)
    );
    let path = write_events(dir.path(), &[message_user(1, &text)]);
    let result = query_session(&json!({"search":needle.to_lowercase()}), &path);
    let page = result.structured.unwrap();
    let event = &page["events"][0];
    let start = event["offset"].as_u64().unwrap() as usize;
    let end = event["next_offset"].as_u64().unwrap() as usize;
    assert_eq!(event["text"], &text[start..end]);
    assert!(text[start..end].contains(&format!("{needle} 首次😊")));
    assert!(start > 0);
    assert_eq!(event["total_bytes"], text.len());
    assert_eq!(event["source"]["kind"], "user");
    assert_eq!(event["conversation"], "main");
    assert!(event.to_string().len() <= MAX_EVENT_BYTES);
    assert_eq!(page["has_more"], false);
    assert!(result.truncated);
}

#[test]
fn event_read_expands_and_pages_across_escaped_text_without_gaps() {
    let dir = tempdir().unwrap();
    let text = format!(
        "{}needle{}",
        "字\u{0000}\"\\\r\t".repeat(2000),
        "正文🙂\n".repeat(1500)
    );
    let path = write_events(
        dir.path(),
        &[message_user(1, &text), message_user(2, "other")],
    );
    let first = query_session(&json!({"search":"needle"}), &path)
        .structured
        .unwrap();
    let preview = &first["events"][0];
    assert!(preview["text"].as_str().unwrap().contains("needle"));
    assert!(preview.to_string().len() <= MAX_EVENT_BYTES);
    let mut args = json!({"search":"needle","event_id":preview["id"]});
    let expanded = query_session(&args, &path).structured.unwrap();
    let part = &expanded["events"][0];
    assert!(part["text"].as_str().unwrap().contains("needle"));
    assert!(part.to_string().len() > MAX_EVENT_BYTES);
    let mut read = String::new();
    loop {
        args["offset"] = json!(read.len());
        let result = query_session(&args, &path);
        assert!(result.model_content.len() <= MAX_RESULT_BYTES);
        let page = result.structured.unwrap();
        let event = &page["events"][0];
        assert_eq!(event["id"], 1);
        assert_eq!(event["offset"], read.len());
        let chunk = event["text"].as_str().unwrap();
        assert!(!chunk.is_empty());
        read.push_str(chunk);
        if event.get("next_offset").is_none() {
            break;
        }
        assert_eq!(event["next_offset"], read.len());
    }
    assert_eq!(read, text);
}

#[test]
fn exact_read_returns_a_whole_event_or_uses_spare_space_before_a_late_hit() {
    let dir = tempdir().unwrap();
    let short = format!("{}receipt", "中文".repeat(200));
    let long = format!("{}receipt", "中文".repeat(2000));
    let path = write_events(
        dir.path(),
        &[message_user(1, &short), message_user(2, &long)],
    );

    let result = query_session(&json!({"event_id":1,"search":"receipt"}), &path);
    assert!(!result.truncated);
    let page = result.structured.unwrap();
    assert_eq!(page["events"][0]["text"], short);
    assert!(page["events"][0].get("abbreviated").is_none());

    let result = query_session(&json!({"event_id":2,"search":"receipt"}), &path);
    assert!(result.truncated);
    assert!(result.model_content.len() <= MAX_RESULT_BYTES);
    let page = result.structured.unwrap();
    let event = &page["events"][0];
    let start = event["offset"].as_u64().unwrap() as usize;
    assert!(long.len() - start > 6000);
    assert_eq!(event["text"], &long[start..]);
    assert!(event.get("next_offset").is_none());
}

#[test]
fn tool_result_uses_the_matching_field_and_preserves_call_id() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[EventPayload::ToolResult {
            turn: 1,
            ts: ts("t"),
            conversation: "main".into(),
            tool_call_id: "call-7".into(),
            status: "ok".into(),
            model_content: "many other rows ".repeat(300),
            summary: format!("{}receipt 108", "summary ".repeat(300)),
            truncated: false,
            structured: None,
        }],
    );
    let page = query_session(&json!({"search":"RECEIPT"}), &path)
        .structured
        .unwrap();
    let event = &page["events"][0];
    assert_eq!(event["tool_call_id"], "call-7");
    assert!(event["summary"].as_str().unwrap().ends_with("receipt 108"));
    assert!(event.get("next_offset").is_none());
}

#[test]
fn exact_read_respects_visibility_and_rejects_an_unbound_offset() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "before"),
            message_user(2, &"sensitive".repeat(800)),
            EventPayload::Unknown(json!({"kind":"runtime.operation","ts":"t","record":{
                "operation":"message_rewind","address":"main","target_event_id":2,"target_turn":2
            }})),
        ],
    );
    for args in [
        json!({"event_id":2,"offset":32}),
        json!({"event_id":1,"after":1}),
        json!({"event_id":1,"conversation":"other"}),
        json!({"event_id":1,"kind":"model.response"}),
    ] {
        assert_eq!(
            query_session(&args, &path).structured.unwrap()["events"],
            json!([])
        );
    }
    for args in [
        json!({"event_id":0}),
        json!({"offset":0}),
        json!({"event_id":1,"offset":-1}),
    ] {
        assert_ne!(query_session(&args, &path).status, "ok");
    }
    let page = query_session(
        &json!({"event_id":2,"offset":4,"skip_rolled_back":false}),
        &path,
    )
    .structured
    .unwrap();
    assert_eq!(page["events"][0]["offset"], 4);
    assert_eq!(page["events"][0]["text"], &"sensitive".repeat(800)[4..]);
}
