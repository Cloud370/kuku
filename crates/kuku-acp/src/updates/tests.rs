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
        "request_id": "private", "text": text, "thinking": "private", "stop_reason": "end_turn",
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
            reasoning_preview: "private".into(),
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
    assert!(updates.live(&thought).is_empty());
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
fn tools_have_paired_bounded_updates_without_arguments_or_results() {
    let mut updates = Updates::default();
    let id = "private".repeat(1024);
    let call = stored(json!({
        "id": 3, "ts": "t", "turn": 1, "kind": "tool.call", "conversation": "main",
        "tool_call_id": id, "request_id": "private", "index": 0,
        "tool": "run_command", "args": {"program": "private", "args": ["private"]},
    }));
    let start = updates.event(&call, true);
    assert_eq!(start, updates.event(&call, false));
    assert_eq!(start[0]["sessionUpdate"], "tool_call");
    assert_eq!(start[0]["kind"], "execute");
    assert_eq!(start[0]["toolCallId"], tool_call_id(1, &id));
    assert_ne!(start[0]["toolCallId"], tool_call_id(2, &id));
    assert!(!start[0].to_string().contains("private"));
    assert!(start[0].to_string().len() < 512);
    assert_eq!(tool_name(&id), "Tool");
    for (status, expected) in [
        ("ok", "completed"),
        ("blocked", "failed"),
        ("error", "failed"),
    ] {
        let result = stored(json!({
            "id": 4, "ts": "t", "turn": 1, "kind": "tool.result", "conversation": "main",
            "tool_call_id": id, "status": status, "summary": "private", "model_content": "private",
            "structured": {"password": "private"}, "truncated": false,
        }));
        let end = updates.event(&result, false);
        assert_eq!(end, updates.event(&result, true));
        assert_eq!(
            end[0],
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": start[0]["toolCallId"],
                "status": expected,
            })
        );
    }
}
