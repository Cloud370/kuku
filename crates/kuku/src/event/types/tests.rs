use super::*;

#[test]
fn only_a_successful_settlement_completes_a_turn() {
    use super::history::{event_conversation, event_turn, successful_settlement};
    use serde_json::json;

    let payload = successful_settlement("review", 7, "");
    assert_eq!(payload.kind_name(), "runtime.operation");
    assert_eq!(payload.completed_turn(), Some(("review", 7)));
    assert_eq!(payload.agent_address(), Some("review"));
    assert_eq!(event_conversation(&payload), Some("review"));
    assert_eq!(event_turn(&payload), Some(7));

    let EventPayload::Unknown(value) = payload else {
        unreachable!()
    };
    for (field, invalid) in [
        ("operation", json!("inputs_accepted")),
        ("address", json!(null)),
        ("turn", json!(null)),
        ("output", json!(null)),
        ("output", json!(false)),
        ("status", json!("stopped")),
        ("status", json!("interrupted")),
    ] {
        let mut changed = value.clone();
        changed["record"][field] = invalid;
        let payload = EventPayload::Unknown(changed);
        assert_eq!(payload.completed_turn(), None);
        assert_eq!(payload.terminal_turn(), None);
    }
    let mut changed = value;
    changed["kind"] = json!("another.operation");
    assert_eq!(EventPayload::Unknown(changed).completed_turn(), None);
}

#[test]
fn model_response_round_trips_scoped_terminal_state_and_u64_usage() {
    let event = StoredEvent {
        id: 1,
        payload: EventPayload::ModelResponse {
            conversation: "delegate".to_string(),
            turn: 7,
            ts: "t".to_string(),
            request_id: "req_1".to_string(),
            text: "partial".to_string(),
            thinking: None,
            stop_reason: ModelStopReason::Length,
            input_tokens_total: Some(u64::from(u32::MAX) + 1),
            output_tokens_total: Some(0),
        },
    };

    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(Some("delegate"), json["conversation"].as_str());
    assert_eq!(Some("length"), json["stop_reason"].as_str());
    assert_eq!(
        Some(u64::from(u32::MAX) + 1),
        json["input_tokens_total"].as_u64()
    );
    assert_eq!(Some(0), json["output_tokens_total"].as_u64());
    assert_eq!(event, serde_json::from_value(json).unwrap());
}

#[test]
fn model_response_preserves_unknown_upstream_stop_reason() {
    let event: StoredEvent = serde_json::from_value(serde_json::json!({
        "id": 1,
        "kind": "model.response",
        "conversation": "main",
        "turn": 7,
        "ts": "t",
        "request_id": "req_1",
        "text": "partial",
        "stop_reason": "provider_limit",
    }))
    .unwrap();

    assert!(matches!(
        event.payload,
        EventPayload::ModelResponse {
            conversation,
            stop_reason: ModelStopReason::Unknown(ref reason),
            ..
        } if conversation == "main" && reason == "provider_limit"
    ));
}

#[test]
fn malformed_known_facts_cannot_hide_as_unknown_events() {
    let response = serde_json::json!({
        "id": 1, "kind": "model.response", "conversation": "main",
        "turn": 7, "ts": "t", "request_id": "req_1", "text": "partial"
    });
    let mut empty = response.clone();
    empty["stop_reason"] = "".into();
    for invalid in [
        response,
        empty,
        serde_json::json!({"id":2, "kind":"tool.call", "turn":7, "ts":"t",
            "tool_call_id":"read", "request_id":"req_1", "index":0, "tool":"read_file", "args":{}}),
        serde_json::json!({"id":3, "kind":"message.user", "turn":7, "ts":"t", "conversation":"main",
            "text":"hello", "source":crate::InputSource::User}),
        serde_json::json!({"id":4, "kind":"runtime.tool_batch_submitted", "turn":7, "agent":""}),
        serde_json::json!({"id":5, "kind":"runtime.tool_prepared", "turn":7, "agent":"main"}),
        serde_json::json!({"id":6, "kind":"runtime.tool_dispatched", "turn":0, "agent":"main",
            "tool_call_id":"read", "tool":"read_file"}),
    ] {
        assert!(serde_json::from_value::<StoredEvent>(invalid).is_err());
    }
    let future = serde_json::json!({"id":4, "kind":"another.event", "key":"value"});
    let decoded: StoredEvent = serde_json::from_value(future.clone()).unwrap();
    assert_eq!(decoded.payload, EventPayload::Unknown(future));
}
