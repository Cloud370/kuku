use super::*;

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
            stop_reason: Some(ModelStopReason::Length),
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
fn model_recovery_round_trips_prompt_provenance_and_zero_usage() {
    let event = StoredEvent {
        id: 8,
        payload: EventPayload::ModelRecovery {
            conversation: "review".to_string(),
            turn: 4,
            ts: "t".to_string(),
            from_request_id: "req_1".to_string(),
            to_request_id: "req_2".to_string(),
            reason: ModelStopReason::Length,
            attempt: 1,
            max_attempts: 1,
            failed_max_output_tokens: Some(32_768),
            retry_max_output_tokens: Some(32_768),
            output_tokens_total: Some(0),
            discarded_tool_calls: 2,
            notice: "notice".to_string(),
            prompt_path: "runtime/recovery.md".to_string(),
            prompt_hash: "sha256:abc".to_string(),
        },
    };

    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["kind"], "model.recovery");
    assert_eq!(json["output_tokens_total"], 0);
    assert_eq!(32_768, json["failed_max_output_tokens"]);
    assert_eq!(32_768, json["retry_max_output_tokens"]);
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
            stop_reason: Some(ModelStopReason::Unknown(ref reason)),
            ..
        } if conversation == "main" && reason == "provider_limit"
    ));
}

#[test]
fn empty_stop_reason_is_treated_as_missing() {
    let event: StoredEvent = serde_json::from_value(serde_json::json!({
        "id": 1,
        "kind": "model.response",
        "conversation": "main",
        "turn": 7,
        "ts": "t",
        "request_id": "req_1",
        "text": "partial",
        "stop_reason": "",
    }))
    .unwrap();

    assert!(matches!(
        event.payload,
        EventPayload::ModelResponse {
            stop_reason: None,
            ..
        }
    ));
}

#[test]
fn handoff_round_trip() {
    let event = StoredEvent {
        id: 43,
        payload: EventPayload::Handoff {
            turn: 3,
            ts: "2026-05-27T00:00:01Z".to_string(),
            request_id: "req_3".to_string(),
            summary: "## Goal\nBuild feature X".to_string(),
            keep_turns: 2,
        },
    };
    let json = serde_json::to_string(&event).unwrap();
    let back: StoredEvent = serde_json::from_str(&json).unwrap();
    assert_eq!(event, back);
}

#[test]
fn handoff_event_type_tag_is_handoff() {
    let event = StoredEvent {
        id: 1,
        payload: EventPayload::Handoff {
            turn: 1,
            ts: "t".to_string(),
            request_id: "req_1".to_string(),
            summary: "s".to_string(),
            keep_turns: 0,
        },
    };
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["kind"], "handoff");
}
