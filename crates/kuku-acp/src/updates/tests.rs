use kuku::{ModelPhase, ReplyPreview};

use super::*;

fn stored(value: Value) -> StoredEvent {
    serde_json::from_value(value).unwrap()
}

fn input(source: InputSource, text: &str) -> StoredEvent {
    stored(json!({
        "id": 2, "ts": "t", "turn": 1, "kind": "message.user", "conversation": "main",
        "text": text, "source": source,
        "delivery": {"command_id": "private", "channel": "private", "steering": false},
    }))
}

fn response(id: u64, agent: &str, text: &str) -> StoredEvent {
    stored(json!({
        "id": id, "ts": "t", "turn": 1, "kind": "model.response", "conversation": agent,
        "request_id": "private", "text": text, "thinking": null, "stop_reason": "end_turn",
    }))
}

fn settlement(text: &str) -> StoredEvent {
    stored(json!({
        "id": 12, "kind": "runtime.operation", "record": {
            "operation": "turn_settled", "address": "main", "turn": 1, "status": "idle",
            "output": text, "usage": "private",
        },
    }))
}

fn live(agent: &str, after: u64, event: UiEvent) -> Observation {
    Observation::Live {
        agent: agent.into(),
        after,
        turn: 1,
        execution_id: 1,
        event: Box::new(event),
    }
}

fn delta(after: u64, text: &str) -> Observation {
    live("main", after, UiEvent::TextDelta { text: text.into() })
}

fn preview(text: &str, truncated: bool) -> Observation {
    Observation::ReplyPreview {
        agent: "main".into(),
        after: 4,
        reply: Box::new(ReplyPreview {
            execution_id: 1,
            turn: 1,
            phase: ModelPhase::Streaming,
            preparing_file_contents: false,
            text: text.into(),
            reasoning_preview: String::new(),
            reasoning_preview_truncated: false,
            truncated,
            output_bytes: text.len() as u64,
            output_tokens: None,
        }),
    }
}

#[test]
fn replay_only_shows_public_messages_and_separates_user_inputs() {
    let mut updates = Updates::default();
    let prompt = input(InputSource::User, "hello");
    assert!(updates.event(&prompt, false).is_empty());
    let user = updates.event(&prompt, true);
    assert_eq!(user[0]["sessionUpdate"], "user_message_chunk");
    assert_eq!(user[0]["content"], json!({"type":"text", "text":"hello"}));
    assert!(!user[0].to_string().contains("private"));
    let mut second = input(InputSource::User, "follow-up");
    second.id = 3;
    assert_ne!(
        updates.event(&second, true)[0]["messageId"],
        user[0]["messageId"]
    );
    let internal = stored(json!({
        "id": 4, "kind": "runtime.step_prepared", "agent": "main", "text": "private",
    }));
    assert!(updates.event(&internal, true).is_empty());
    assert!(
        updates
            .event(&response(5, "peer", "private"), true)
            .is_empty()
    );
    let answer = updates.event(&response(6, "main", "hi"), true);
    assert_eq!(answer[0]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(answer[0]["content"]["text"], "hi");
    assert!(!answer[0].to_string().contains("private"));
    assert!(updates.event(&settlement("hi"), true).is_empty());
    let direct = Updates::default().event(&settlement("from harness"), true);
    assert_eq!(direct[0]["content"]["text"], "from harness");
}

#[test]
fn background_deliveries_do_not_start_public_conversations() {
    for source in [
        InputSource::Job("private".into()),
        InputSource::Agent("private".into()),
        InputSource::Host("private".into()),
        InputSource::External("private".into()),
    ] {
        let mut updates = Updates::default();
        assert!(updates.event(&input(source, "private"), true).is_empty());
        assert!(updates.live(&delta(3, "private")).is_empty());
        assert!(
            updates
                .event(&response(4, "main", "private"), true)
                .is_empty()
        );
        assert!(updates.event(&settlement("private"), true).is_empty());
    }
    let mut updates = Updates::default();
    assert!(
        updates
            .event(&input(InputSource::User, "start"), false)
            .is_empty()
    );
    let job = input(InputSource::Job("private".into()), "private");
    assert!(updates.event(&job, true).is_empty());
    assert_eq!(
        updates.live(&delta(4, "visible"))[0]["content"]["text"],
        "visible"
    );
}

#[test]
fn only_unseen_text_is_emitted_across_steps_and_late_broadcasts() {
    let mut updates = Updates::default();
    let peer = live(
        "peer",
        3,
        UiEvent::TextDelta {
            text: "private".into(),
        },
    );
    let thought = live(
        "main",
        3,
        UiEvent::ThinkingDelta {
            text: "private".into(),
        },
    );
    assert!(updates.live(&peer).is_empty());
    let summary = updates.live(&thought);
    assert_eq!(summary[0]["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(summary[0]["content"]["text"], "private");
    assert_eq!(updates.live(&delta(3, "你"))[0]["content"]["text"], "你");
    let first = Observation::Committed(Box::new(response(5, "main", "你好")));
    assert_eq!(updates.live(&first)[0]["content"]["text"], "好");
    assert!(updates.live(&delta(4, "好")).is_empty());
    assert!(updates.live(&preview("你好", false)).is_empty());
    assert_eq!(
        updates.live(&delta(6, "next"))[0]["content"]["text"],
        "next"
    );
    assert!(
        updates
            .event(&response(7, "main", "next"), false)
            .is_empty()
    );
    assert!(updates.event(&settlement("next"), false).is_empty());
}

#[test]
fn lag_uses_replacement_prefix_then_waits_for_missing_text_if_truncated() {
    let mut updates = Updates::default();
    assert_eq!(updates.live(&delta(3, "a"))[0]["content"]["text"], "a");
    assert!(
        updates
            .live(&Observation::Lagged { skipped: 10 })
            .is_empty()
    );
    assert!(updates.live(&delta(4, "c")).is_empty());
    let repair = updates.live(&preview("abc", false));
    assert_eq!(repair[0]["content"]["text"], "bc");
    assert!(!repair[0].to_string().contains("private"));
    assert_eq!(updates.live(&delta(4, "d"))[0]["content"]["text"], "d");
    assert!(
        updates
            .live(&Observation::Lagged { skipped: 10 })
            .is_empty()
    );
    assert!(updates.live(&preview("abc", true)).is_empty());
    assert!(updates.live(&delta(4, "f")).is_empty());
    let rest = updates.event(&response(5, "main", "abcdef"), false);
    assert_eq!(rest[0]["content"]["text"], "ef");
}

#[test]
fn interrupted_reply_completes_the_prefix_without_exposing_diagnostics() {
    let mut updates = Updates::default();
    let interrupted = stored(json!({
        "id": 8, "ts": "t", "turn": 1, "kind": "turn.interrupted", "conversation": "main",
        "reason": "private", "partial_reply": {"text":"partial", "truncated":false},
    }));
    assert_eq!(
        updates.live(&delta(3, "part"))[0]["content"]["text"],
        "part"
    );
    let rest = updates.event(&interrupted, false);
    assert_eq!(rest[0]["content"]["text"], "ial");
    assert!(!rest[0].to_string().contains("private"));
    assert!(updates.live(&delta(4, "ial")).is_empty());
    let replay = Updates::default().event(&interrupted, true);
    assert_eq!(replay[0]["content"]["text"], "partial");
}

#[test]
fn replay_chunks_large_messages_on_utf8_boundaries() {
    let text = "界".repeat(CHUNK_BYTES);
    let chunks = Updates::default().event(&response(4, "main", &text), true);
    let mut joined = String::new();
    for chunk in &chunks {
        let part = chunk["content"]["text"].as_str().unwrap();
        assert!(part.len() <= CHUNK_BYTES);
        assert_eq!(chunk["messageId"], chunks[0]["messageId"]);
        joined.push_str(part);
    }
    assert_eq!(joined, text);
}

#[test]
fn tool_details_match_on_replay_and_late_output_cannot_reopen_a_call() {
    let mut live_updates = Updates::default();
    let mut replay = Updates::default();
    let id = "provider-id".repeat(1024);
    let call = stored(json!({
        "id": 3, "ts": "t", "turn": 1, "kind": "tool.call", "conversation": "main",
        "tool_call_id": id, "request_id": "internal", "index": 0,
        "tool": "run_command", "args": {"program": "echo", "args": ["test-value"]},
    }));
    let start = replay.event(&call, true);
    assert_eq!(start, live_updates.event(&call, false));
    assert_eq!(start[0]["sessionUpdate"], "tool_call");
    assert_eq!(start[0]["kind"], "execute");
    assert_eq!(start[0]["rawInput"]["command"], "echo test-value");
    assert_eq!(start[0]["toolCallId"], tool_call_id(1, &id));
    assert_ne!(start[0]["toolCallId"], tool_call_id(2, &id));
    assert!(start[0].to_string().len() < 512);
    let progress = live(
        "main",
        4,
        UiEvent::ToolOutput {
            id: id.clone(),
            event: kuku::ToolEvent::Stdout {
                text: "test-value".into(),
            },
        },
    );
    let preview = live_updates.live(&progress);
    assert_eq!(preview[0]["status"], "in_progress");
    assert_eq!(preview[0]["content"][0]["content"]["text"], "test-value");
    let result = stored(json!({
        "id": 5, "ts": "t", "turn": 1, "kind": "tool.result", "conversation": "main",
        "tool_call_id": id, "status": "ok", "summary": "echo", "model_content": "test-value",
        "structured": {"exit_code": 0, "password":"fixture"}, "truncated": false,
    }));
    let end = live_updates.event(&result, false);
    assert_eq!(end, replay.event(&result, true));
    assert_eq!(end[0]["sessionUpdate"], "tool_call_update");
    assert_eq!(end[0]["toolCallId"], start[0]["toolCallId"]);
    assert_eq!(end[0]["status"], "completed");
    assert_eq!(end[0]["rawOutput"]["exitCode"], 0);
    assert_eq!(end[0]["rawOutput"]["structured"]["password"], "fixture");
    assert!(live_updates.live(&progress).is_empty());
}

#[test]
fn public_reasoning_has_independent_replay_and_lag_repair() {
    let mut updates = Updates::default();
    let mut response = response(8, "main", "answer");
    if let EventPayload::ModelResponse { thinking, .. } = &mut response.payload {
        *thinking = Some("先检查状态".into());
    }
    let mut partial = preview("an", false);
    if let Observation::ReplyPreview { reply, .. } = &mut partial {
        reply.reasoning_preview = "先检查".into();
        reply.reasoning_preview_truncated = true;
    }
    let first = updates.live(&partial);
    assert_eq!(first[0]["sessionUpdate"], "agent_thought_chunk");
    assert_eq!(first[0]["content"]["text"], "先检查");
    assert_eq!(first[1]["content"]["text"], "an");
    let rest = updates.event(&response, false);
    assert_eq!(rest[0]["content"]["text"], "状态");
    assert_eq!(rest[1]["content"]["text"], "swer");
    let history = Updates::default().event(&response, true);
    assert_eq!(history[0]["content"]["text"], "先检查状态");
    assert_eq!(history[1]["content"]["text"], "answer");
}

#[test]
fn process_failure_is_distinct_from_successfully_observing_an_exit() {
    for facts in [
        json!({"signal":15,"output_preview":"starting"}),
        json!({"exit_code":7}),
    ] {
        let update = end(
            "c",
            "run_command",
            &Value::Null,
            "ok",
            "stopped by signal 15",
            "",
            Some(&facts),
            false,
            Path::new("."),
        );
        assert_eq!(update["status"], "failed");
        assert_eq!(update["rawOutput"]["status"], "ok");
        if facts["signal"] == 15 {
            assert!(
                update["rawOutput"]["output"]
                    .as_str()
                    .unwrap()
                    .contains("signal 15")
            );
            assert!(update["rawOutput"].get("exitCode").is_none());
        } else {
            assert_eq!(update["rawOutput"]["exitCode"], 7);
        }
    }
}

#[test]
fn a_promoted_script_keeps_its_children_across_prompts_and_settles_once() {
    let mut updates = Updates::default();
    let mut emit = |mut event: Value| {
        event["id"] = 1.into();
        event["ts"] = "t".into();
        updates.event(&stored(event), true)
    };
    let call = emit(json!({"kind":"tool.call","conversation":"main","turn":1,
        "tool_call_id":"js","tool":"run_js","args":{},"request_id":"r","index":0}));
    let child = emit(json!({"kind":"workspace.action","agent":"main","turn":1,
        "tool_call_id":"js","action_id":"js/action_1","status":"dispatched",
        "tool":"run_command","facts":{"arguments":{"program":"pwd"}}}));
    let promoted = emit(json!({"kind":"tool.result","conversation":"main","turn":1,
        "tool_call_id":"js","status":"ok","summary":"job running","model_content":"","truncated":false,
        "structured":{"kind":"job","job_id":"job-1","tool":"run_js","status":"running"}}));
    assert_eq!(promoted[0]["status"], "in_progress");
    assert_eq!(promoted[0]["toolCallId"], call[0]["toolCallId"]);
    emit(json!({"kind":"turn.started","conversation":"main","turn":2}));
    updates.begin_prompt("second");
    let finished = stored(
        json!({"id":5,"ts":"t","kind":"workspace.action","agent":"main","turn":1,
        "tool_call_id":"js","action_id":"js/action_1","status":"ok","tool":"run_command","facts":{"exit_code":0}}),
    );
    let close = updates.event(&finished, false);
    assert_eq!(close.len(), 1);
    assert_eq!(close[0]["toolCallId"], child[0]["toolCallId"]);
    let job = stored(json!({"id":6,"ts":"t","kind":"runtime.operation","record":{
        "operation":"job_finished","job_id":"job-1","turn":1,"agent":"main","status":"completed",
        "result":{"status":"ok","summary":"done","structured":{"kind":"workspace_script_result","actions":[
            {"id":"action_1","status":"ok","tool":"run_command"},
            {"id":"action_2","status":"ok","tool":"read_file","result":{"path":"notes.txt","model_content":"example"}}
        ]}},"delivery":{"text":"background result"}
    }}));
    let end = updates.event(&job, false);
    assert_eq!(end.len(), 3);
    assert_eq!(end[0]["name"], "read_file");
    assert_eq!(end[1]["rawOutput"]["output"], "example");
    assert_eq!(end[2]["toolCallId"], call[0]["toolCallId"]);
    assert_eq!(end[2]["status"], "completed");
    assert!(updates.event(&job, false).is_empty());
    assert!(updates.event(&finished, false).is_empty());
}

#[test]
fn job_wake_reports_only_the_public_reply() {
    for (source, expected) in [
        (InputSource::Job("job-1".into()), true),
        (InputSource::Host("host".into()), false),
        (InputSource::Agent("other".into()), false),
    ] {
        let mut updates = Updates {
            v2: true,
            ..Updates::default()
        };
        assert!(updates.event(&input(source, "private"), true).is_empty());
        let batch = updates.event(&response(4, "main", "summary"), true);
        assert_eq!(!batch.is_empty(), expected);
    }
}
