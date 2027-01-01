use super::*;
use crate::event::history::successful_settlement;
use crate::event::types::MessageDelivery;
use crate::event::{EventPayload, EventStore, ModelStopReason};
use serde_json::json;
use tempfile::tempdir;

fn query_session(args: &Value, events_path: &Path) -> ToolResultEnvelope {
    super::query_session(
        args,
        events_path,
        "main",
        None,
        None,
        WorkspaceIoLimits::default(),
        &|| false,
    )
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
fn invalid_queries_explain_the_repair() {
    let dir = tempdir().unwrap();
    let p = write_events(dir.path(), &[message_user(1, "hello")]);
    for (args, hint) in [
        (json!({"kind":"user"}), "view="),
        (json!({"kind":"message.assistant"}), "assistant"),
        (json!({"kind":"message.user","view":"user"}), "or"),
        (json!({"event_id":1,"search":"foo"}), "omit search"),
        (json!({"search":[]}), "array"),
        (json!({"search":["ok",""]}), "non-empty"),
        (json!({"search":"x".repeat(161)}), "shorter"),
    ] {
        let r = query_session(&args, &p);
        assert_eq!(r.status, "error");
        assert!(r.model_content.contains(hint));
    }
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
    assert_eq!(chunks.structured.unwrap()["items"], json!([]));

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
        "main",
        None,
        None,
        WorkspaceIoLimits {
            scan_entries: 6,
            ..Default::default()
        },
        &|| false,
    );
    assert_eq!(result.status, "ok");
    let count = result.model_content.matches("\"event_id\":").count();
    assert_eq!(count, 5);
    let page = result.structured.unwrap();

    assert_eq!(page["next_before"], 26);
    assert_eq!(page["page"], "more");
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
    assert_eq!(page["items"][0]["event_id"], 5);
    assert_eq!(page["items"][1]["event_id"], 6);
    assert_eq!(page["page"], "more");
    args["before"] = page["next_before"].clone();
    args["limit"] = json!(1);
    let last = query_session(&args, &path).structured.unwrap();
    assert_eq!(last["items"].as_array().unwrap().len(), 1);
    assert_eq!(last["items"][0]["event_id"], 3);
    assert_eq!(last["page"], "end");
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
fn history_snapshot_is_shared_and_agent_scoped() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "first"),
            message(2, "review", "peer", crate::InputSource::User),
            message_user(1, "steered"),
            message_user(1, "later"),
        ],
    );
    let query = |args: Value, agent: &str| {
        super::query_session(
            &args,
            &path,
            agent,
            Some(4),
            None,
            WorkspaceIoLimits::default(),
            &|| false,
        )
        .structured
        .unwrap()
    };
    let page = query(json!({"before":100}), "main");
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][1]["text"], "steered");
    assert_eq!(query(json!({"event_id":4}), "main")["items"], json!([]));
    assert_eq!(query(json!({}), "review")["items"][0]["text"], "peer");
    assert_eq!(
        query(json!({"conversation":"review"}), "main")["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn history_browse_obeys_rewind_and_resumes_from_a_returned_id() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "kept"),
            message_user(2, "removed"),
            EventPayload::Unknown(json!({"kind":"runtime.operation","ts":"t","record":{
 "operation":"message_rewind","address":"main","target_event_id":2,"target_turn":2}})),
        ],
    );
    let page = |args: Value| query_session(&args, &path).structured.unwrap();
    assert_eq!(page(json!({}))["items"][0]["event_id"], 1);
    let raw = page(json!({"limit":1,"skip_rolled_back":false}));
    assert_eq!(raw["items"][0]["event_id"], 2);
    assert_eq!(
        page(json!({"before":raw["next_before"]}))["items"][0]["event_id"],
        1
    );
}

#[test]
fn query_session_empty_events() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let result = query_session(&json!({}), &path);
    assert_eq!(result.status, "ok");
    assert_eq!(result.structured.unwrap()["items"], json!([]));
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
    let found = &result.structured.unwrap()["items"][0];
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
    assert!(parsed["items"][0]["excerpt"].is_string());
    assert_eq!(parsed["items"][0]["role"], "user");
    assert_eq!(parsed["items"][0]["event_id"], 1);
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
    let result = query_session(&json!({"view":"agent","conversation":"developer"}), &path);
    let value = result.structured.unwrap();
    let event = &value["items"][0];
    assert_eq!(value["conversation"], "developer");
    assert_eq!(event["source"], json!(source));
    assert!(
        event["excerpt"]
            .as_str()
            .unwrap()
            .starts_with("review notes")
    );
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
    let events = parsed["items"].as_array().unwrap();
    assert_eq!(parsed["page"], "more");
    assert_eq!(parsed["next_before"], events[0]["event_id"]);
    assert!(events.first().unwrap()["event_id"].as_u64().unwrap() > 1);
    assert_eq!(events.last().unwrap()["event_id"], 20);
    assert!(result.truncated);
    let next = query_session(&json!({"before":parsed["next_before"]}), &path);
    let next: Value = serde_json::from_str(&next.model_content).unwrap();
    assert_eq!(next["items"].as_array().unwrap().len(), 20 - events.len());
    assert_eq!(next["items"][0]["event_id"], 1);
    assert_eq!(next["page"], "end");
}

#[test]
fn incomplete_scan_keeps_items_and_explains_the_gap() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[message_user(1, "older"), message_user(2, "newer")],
    );
    let r = super::query_session(
        &json!({"search":["newer","older"]}),
        &path,
        "main",
        None,
        None,
        WorkspaceIoLimits {
            scan_entries: 1,
            ..Default::default()
        },
        &|| false,
    );
    let p: Value = serde_json::from_str(&r.model_content).unwrap();
    assert_eq!(p["page"], "incomplete");
    assert_eq!(p["items"][0]["text"], "newer");
    assert!(p.get("not_found").is_none());
    assert_eq!(p["resume"][1]["before"], 2);
    assert!(p["scan_limit"].is_string());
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
            "main",
            None,
            None,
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
    assert_eq!(first["items"], json!([]));
    assert_eq!(first["page"], "incomplete");
    assert!(first.get("not_found").is_none());
    args["before"] = first["next_before"].clone();
    let last = scan(&args);
    assert_eq!(last["items"][0]["event_id"], 1);
    assert_eq!(last["page"], "end");
}

#[test]
fn query_session_kind_filter_permission_requested() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            admitted_main(),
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
            admitted_main(),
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
        allow.structured.unwrap()["items"][0]["tool_call_id"],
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
        query_session(&args, &path).structured.unwrap()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event["turn"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert!(permissions(json!({})).is_empty());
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

    let result = query_session(&json!({"conversation": "review","view":"agent"}), &path);
    assert_eq!(result.status, "ok");
    assert!(result.model_content.contains("agent"));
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
    let event = &page["items"][0];
    let start = event["offset"].as_u64().unwrap() as usize;
    let end = event["next_offset"].as_u64().unwrap() as usize;
    assert_eq!(event["excerpt"], &text[start..end]);
    assert!(text[start..end].contains(&format!("{needle} 首次😊")));
    assert!(start > 0);

    assert_eq!(event["role"], "user");
    assert_eq!(page["conversation"], "main");
    assert!(event.to_string().len() <= MAX_EVENT_BYTES);
    assert_eq!(page["page"], "end");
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
    let preview = &first["items"][0];
    assert!(preview["excerpt"].as_str().unwrap().contains("needle"));
    assert!(preview.to_string().len() <= MAX_EVENT_BYTES);
    let mut args = json!({"offset":preview["offset"],"event_id":preview["event_id"]});
    let expanded = query_session(&args, &path).structured.unwrap();
    let part = &expanded["items"][0];
    assert!(part["excerpt"].as_str().unwrap().contains("needle"));
    assert!(part.to_string().len() > MAX_EVENT_BYTES);
    let mut read = String::new();
    loop {
        args["offset"] = json!(read.len());
        let result = query_session(&args, &path);
        assert!(result.model_content.len() <= MAX_RESULT_BYTES);
        let page = result.structured.unwrap();
        let event = &page["items"][0];
        assert_eq!(event["event_id"], 1);
        assert_eq!(event["offset"], read.len());
        let chunk = event["excerpt"].as_str().unwrap();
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
fn exact_read_returns_a_whole_event_or_a_utf8_aligned_suffix() {
    let dir = tempdir().unwrap();
    let short = format!("{}receipt", "中文".repeat(200));
    let long = format!("{}receipt", "中文".repeat(2000));
    let path = write_events(
        dir.path(),
        &[message_user(1, &short), message_user(2, &long)],
    );

    let result = query_session(&json!({"event_id":1}), &path);
    assert!(!result.truncated);
    let page = result.structured.unwrap();
    assert_eq!(page["items"][0]["text"], short);
    assert!(page["items"][0].get("abbreviated").is_none());

    let result = query_session(&json!({"event_id":2,"offset":5500}), &path);
    assert!(result.truncated);
    assert!(result.model_content.len() <= MAX_RESULT_BYTES);
    let page = result.structured.unwrap();
    let event = &page["items"][0];
    let start = event["offset"].as_u64().unwrap() as usize;
    assert_eq!(start, 5499);
    assert_eq!(event["excerpt"], &long[start..]);
    assert!(event.get("next_offset").is_none());
}

#[test]
fn tool_result_uses_the_matching_field_and_preserves_call_id() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            tool_call("call-7", "run_command"),
            EventPayload::ToolResult {
                turn: 1,
                ts: ts("t"),
                conversation: "main".into(),
                tool_call_id: "call-7".into(),
                status: "ok".into(),
                model_content: "many other rows ".repeat(300),
                summary: format!("{}receipt 108", "summary ".repeat(300)),
                truncated: false,
                structured: None,
            },
        ],
    );
    let page = query_session(&json!({"view":"tools","search":"RECEIPT"}), &path)
        .structured
        .unwrap();
    let event = &page["items"][0];
    assert_eq!(event["tool_call_id"], "call-7");
    assert!(event["excerpt"].as_str().unwrap().contains("receipt 108"));
    assert_eq!(event["tool"], "run_command");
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
            query_session(&args, &path).structured.unwrap()["items"],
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
    assert_eq!(page["items"][0]["offset"], 4);
    assert_eq!(page["items"][0]["excerpt"], &"sensitive".repeat(800)[4..]);
}

fn tool_call(id: &str, tool: &str) -> EventPayload {
    EventPayload::ToolCall {
        turn: 1,
        ts: ts("t"),
        conversation: "main".into(),
        tool_call_id: id.into(),
        request_id: "r".into(),
        index: 0,
        tool: tool.into(),
        args: json!({"search":"example"}),
    }
}

#[test]
fn long_call_ids_remain_searchable_without_crowding_out_matches_or_stalling_reads() {
    for size in [1024, 7400, 8200] {
        let dir = tempdir().unwrap();
        let id = format!("{}-unique-tail", "t".repeat(size));
        let text = format!("needle{}", "证据".repeat(3000));
        let receipt = EventPayload::ToolResult {
            turn: 1,
            ts: ts("t"),
            conversation: "main".into(),
            tool_call_id: id.clone(),
            status: "ok".into(),
            summary: "needle".into(),
            model_content: text.clone(),
            truncated: false,
            structured: None,
        };
        let path = write_events(dir.path(), &[tool_call(&id, "read_file"), receipt]);
        let page = |args: Value| query_session(&args, &path).structured.unwrap();
        let search = page(json!({"view":"tools","search":"unique-tail"}));
        let items = search["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        for item in items {
            assert!(item.to_string().len() <= MAX_EVENT_BYTES);
            assert_eq!(item["metadata_truncated"], true);
            assert!(item.get("tool_call_id").is_none());
        }
        assert_eq!(items[0]["result_event_id"], 2);
        assert!(items[1]["excerpt"].as_str().unwrap().starts_with("needle"));

        let mut recovered = String::new();
        loop {
            let result = page(json!({"event_id":2,"offset":recovered.len()}));
            let row = &result["items"][0];
            let chunk = row["excerpt"].as_str().unwrap();
            assert!(!chunk.is_empty());
            recovered.push_str(chunk);
            if row.get("next_offset").is_none() {
                break;
            }
            assert_eq!(row["next_offset"], recovered.len());
        }
        assert_eq!(recovered, text);
    }
}

#[test]
fn speaker_views_search_only_authored_text() {
    use crate::InputSource;
    let dir = tempdir().unwrap();
    let p = write_events(
        dir.path(),
        &[
            message(
                1,
                "main",
                "yes",
                InputSource::QuestionReply {
                    question: format!("ship on Friday?{}", "more ".repeat(300)),
                    turn: 1,
                    request: "q".into(),
                    required: false,
                },
            ),
            message(2, "main", "Friday", InputSource::Host("human".into())),
            message(3, "main", "Friday", InputSource::External("other".into())),
            message(4, "main", "Friday", InputSource::Agent("sam".into())),
            message(5, "main", "Friday", InputSource::Job("job".into())),
            EventPayload::ModelResponse {
                conversation: "main".into(),
                turn: 6,
                ts: ts("t"),
                request_id: "r".into(),
                text: "commentary".into(),
                thinking: Some("Friday".into()),
                stop_reason: ModelStopReason::ToolUse,
                input_tokens_total: None,
                output_tokens_total: None,
            },
            EventPayload::ModelResponse {
                conversation: "main".into(),
                turn: 6,
                ts: ts("t"),
                request_id: "draft".into(),
                text: "Friday draft".into(),
                thinking: None,
                stop_reason: ModelStopReason::EndTurn,
                input_tokens_total: None,
                output_tokens_total: None,
            },
            successful_settlement("main", 6, "answer"),
            successful_settlement("other", 7, "Friday"),
        ],
    );
    let page = |args: Value| query_session(&args, &p).structured.unwrap();
    let search = page(json!({"search":"Friday"}));
    assert_eq!(search["items"], json!([]));
    assert_eq!(search["not_found"], json!(["Friday"]));
    assert_eq!(
        page(json!({"view":"agent","search":"friday"}))["items"][0]["event_id"],
        4
    );
    let reply = page(json!({"view":"user"}));
    assert_eq!(reply["items"].as_array().unwrap().len(), 1);
    assert_eq!(reply["items"][0]["text"], "yes");
    assert!(
        reply["items"][0]["question_excerpt"]
            .as_str()
            .unwrap()
            .starts_with("ship")
    );
    assert_eq!(
        page(json!({"event_id":6}))["items"][0]["text"],
        "commentary"
    );
    assert_eq!(page(json!({"event_id":7}))["items"], json!([]));
    assert_eq!(
        page(json!({"kind":"model.response","event_id":7}))["items"][0]["text"],
        "Friday draft"
    );
    let hit = page(json!({"search":"answer","view":"assistant"}));
    assert_eq!(hit["items"][0]["event_id"], 8);
    let answer = page(json!({"event_id":8}));
    assert_eq!(answer["items"][0]["text"], "answer");
    assert!(!answer.to_string().contains("Friday"));
}

#[test]
fn adjacent_corrections_stay_with_the_match_and_the_returned_cursor() {
    let dir = tempdir().unwrap();
    let decision = "发布安排\n周五发布\n更正，先不要发布，等我确认。\n";
    let text = format!("{decision}{}", "背景材料".repeat(500));
    let path = write_events(dir.path(), &[message_user(1, &text)]);
    for args in [
        json!({"view":"user"}),
        json!({"search":"周五"}),
        json!({"search":["发布安排","发布安排\n周五发布","更正"]}),
    ] {
        let page = query_session(&args, &path).structured.unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["excerpt"], decision);
        assert_eq!(items[0]["offset"], 0);
        assert_eq!(items[0]["next_offset"], decision.len());
        if args["search"].is_array() {
            assert_eq!(items[0]["matched"], args["search"]);
        }
    }
}

#[test]
fn shared_start_does_not_hide_a_phrase_in_a_long_second_line() {
    let dir = tempdir().unwrap();
    let text = format!("release\nblocked {}", "details".repeat(300));
    let path = write_events(dir.path(), &[message_user(1, &text)]);
    let page = query_session(&json!({"search":["release", "blocked"]}), &path)
        .structured
        .unwrap();
    for phrase in ["release", "blocked"] {
        assert!(page["items"].as_array().unwrap().iter().any(|row| {
            row["matched"]
                .as_array()
                .unwrap()
                .iter()
                .any(|term| term == phrase)
                && row["excerpt"].as_str().unwrap().contains(phrase)
        }));
    }
}

#[test]
fn multi_phrase_merges_neighbors_and_preserves_distant_evidence() {
    let dir = tempdir().unwrap();
    let text = format!(
        "{}\nalpha … bravo\n{}\ndelta at end",
        "前文".repeat(500),
        "unrelated ".repeat(500)
    );
    let p = write_events(dir.path(), &[message_user(1, &text)]);
    let r = query_session(&json!({"search":["bravo","Alpha","delta","missing"]}), &p);
    let data = r.structured.unwrap();
    assert_eq!(data["page"], "end");
    assert_eq!(data["not_found"], json!(["missing"]));
    let items = data["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["matched"], json!(["bravo", "Alpha"]));
    assert_eq!(items[1]["matched"], json!(["delta"]));
    for row in items {
        let start = row["offset"].as_u64().unwrap() as usize;
        assert!(text[start..].starts_with(row["excerpt"].as_str().unwrap()));
    }
}

#[test]
fn per_phrase_resume_does_not_skip_common_matches() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            message_user(1, "old rare"),
            message_user(2, "rare"),
            message_user(3, "common"),
            message_user(4, "common"),
            message_user(5, "common"),
        ],
    );
    let page = |a: Value| query_session(&a, &path).structured.unwrap();
    let first = page(json!({"search":["common","rare"],"limit":2}));
    assert_eq!(first["items"][0]["event_id"], 2);
    assert_eq!(first["items"][1]["event_id"], 5);
    assert_eq!(first["page"], "more");
    let resumes = first["resume"].as_array().unwrap();
    assert_eq!(resumes.len(), 2);
    let ids = |a: &Value| {
        page(a.clone())["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["event_id"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&resumes[0]), [3, 4]);
    assert_eq!(ids(&resumes[1]), [1]);
}

#[test]
fn tools_view_pairs_wrapped_receipts_without_search_echo() {
    let dir = tempdir().unwrap();
    let mut wrapped = tool_call("lookup", "call_tool");
    if let EventPayload::ToolCall { args, .. } = &mut wrapped {
        *args = json!({"name":"query_session","arguments":{"search":"needle"}});
    }
    let receipt = |id: &str| EventPayload::ToolResult {
        turn: 1,
        ts: ts("t"),
        conversation: "main".into(),
        tool_call_id: id.into(),
        status: "ok".into(),
        summary: "done".into(),
        model_content: "needle".into(),
        truncated: false,
        structured: Some(json!({"output_id":"out_42"})),
    };
    let path = write_events(
        dir.path(),
        &[
            wrapped,
            tool_call("exec", "run_command"),
            receipt("exec"),
            receipt("lookup"),
        ],
    );
    let page = |a: Value| query_session(&a, &path).structured.unwrap();
    let r = page(json!({"view":"tools","search":"needle"}));
    assert_eq!(r["items"].as_array().unwrap().len(), 1);
    assert_eq!(r["items"][0]["event_id"], 3);
    assert_eq!(r["items"][0]["tool"], "run_command");
    assert_eq!(r["items"][0]["output_id"], "out_42");
    let proposal = page(json!({"view":"tools","search":"run_command"}));
    assert_eq!(proposal["items"][0]["result_event_id"], 3);
    assert_eq!(proposal["items"][0]["status"], "ok");
    assert_eq!(page(json!({"event_id":3}))["items"][0]["status"], "ok");
    assert_eq!(page(json!({"event_id":4}))["items"], json!([]));
    assert_eq!(
        page(json!({"kind":"tool.result","event_id":4}))["items"][0]["tool_call_id"],
        "lookup"
    );
}

fn admitted_main() -> EventPayload {
    EventPayload::Unknown(json!({"kind":"runtime.operation","ts":"t","record":{
  "operation":"inputs_accepted","address":"main","receipt_ids":[1],"message_indices":[0]}}))
}

#[test]
fn current_question_never_uses_a_history_slot_and_the_previous_steering_remains_visible() {
    let dir = tempdir().unwrap();
    let p = write_events(
        dir.path(),
        &[
            message_user(1, "name is Anne"),
            message_user(1, "name is now Anna"),
            message_user(1, "what is the name?"),
        ],
    );
    let page = |a: Value| {
        super::query_session(
            &a,
            &p,
            "main",
            Some(4),
            Some(3),
            WorkspaceIoLimits::default(),
            &|| false,
        )
        .structured
        .unwrap()
    };
    let data = page(json!({"view":"user","search":"name","limit":1}));
    assert_eq!(data["items"][0]["event_id"], 2);
    assert_eq!(data["current_input_match"], 3);
    assert_eq!(
        page(json!({"event_id":3}))["items"][0]["text"],
        "what is the name?"
    );
    assert_eq!(page(json!({}))["items"].as_array().unwrap().len(), 3);
}

#[test]
fn all_terms_have_bounded_usable_continuations_under_the_output_cap() {
    let dir = tempdir().unwrap();
    let terms: Vec<_> = (0..8).map(|i| format!("{i}{}", "语".repeat(50))).collect();
    let mut events = vec![];
    for i in 0..32 {
        events.push(message_user(
            i + 1,
            &format!(
                "{}{}{}",
                "x".repeat(500),
                terms[i as usize % 8],
                "y".repeat(600)
            ),
        ));
    }
    let path = write_events(dir.path(), &events);
    let result = query_session(&json!({"search":terms}), &path);
    assert!(result.model_content.len() <= MAX_RESULT_BYTES);
    let page = result.structured.unwrap();
    assert_eq!(page["page"], "more");
    let mut ids = std::collections::BTreeSet::new();
    let mut record = |row: &Value| {
        assert!(ids.insert(row["event_id"].as_u64().unwrap()));
    };
    for row in page["items"].as_array().unwrap() {
        record(row);
    }
    for next in page["resume"].as_array().unwrap() {
        let rest = query_session(next, &path).structured.unwrap();
        assert_eq!(rest["page"], "end");
        for row in rest["items"].as_array().unwrap() {
            record(row);
        }
    }
    assert_eq!(ids.len(), events.len());
}

#[test]
fn diagnostic_extensions_remain_exact_and_agent_scoped() {
    let dir = tempdir().unwrap();
    let path = write_events(
        dir.path(),
        &[
            EventPayload::Unknown(json!({"kind":"vendor.trace","agent":"main","text":"a"})),
            EventPayload::Unknown(json!({"kind":"vendor.trace","agent":"peer","text":"b"})),
        ],
    );
    let r = query_session(&json!({"kind":"vendor.trace"}), &path);
    assert_eq!(r.structured.unwrap()["items"][0]["text"], "a");
    assert_eq!(
        query_session(&json!({}), &path).structured.unwrap()["items"],
        json!([])
    );
}
