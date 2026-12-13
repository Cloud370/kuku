use super::{ToolSummary, resumed_model_request_count, resumed_request_num, resumed_tools};
use crate::conversation::address::ConversationAddress;
use crate::event::{EventPayload, ModelStopReason, StoredEvent};

fn response(id: u64, conversation: &str, request_id: &str) -> StoredEvent {
    StoredEvent {
        id,
        payload: EventPayload::ModelResponse {
            conversation: conversation.into(),
            turn: 4,
            ts: "t".to_string(),
            request_id: request_id.to_string(),
            text: String::new(),
            thinking: None,
            stop_reason: Some(ModelStopReason::Length),
            input_tokens_total: None,
            output_tokens_total: None,
        },
    }
}

fn recovery(id: u64, conversation: &str, from: &str, to: &str) -> StoredEvent {
    StoredEvent {
        id,
        payload: EventPayload::ModelRecovery {
            conversation: conversation.to_string(),
            turn: 4,
            ts: "t".to_string(),
            from_request_id: from.to_string(),
            to_request_id: to.to_string(),
            reason: ModelStopReason::Length,
            attempt: 1,
            max_attempts: 1,
            failed_max_output_tokens: Some(32),
            retry_max_output_tokens: Some(32),
            output_tokens_total: None,
            discarded_tool_calls: 0,
            notice: "notice".to_string(),
            prompt_path: "runtime/recovery.md".to_string(),
            prompt_hash: "sha256:test".to_string(),
        },
    }
}

fn tool_call(id: u64, conversation: Option<&str>, request_id: &str) -> StoredEvent {
    StoredEvent {
        id,
        payload: EventPayload::ToolCall {
            turn: 4,
            ts: "t".to_string(),
            conversation: conversation.map(str::to_string),
            tool_call_id: format!("tool_{id}"),
            request_id: request_id.to_string(),
            index: 0,
            tool: "read_file".to_string(),
            args: serde_json::json!({}),
        },
    }
}

#[test]
fn resumed_request_identity_is_scoped_to_conversation() {
    let events = vec![
        response(1, "main", "req_9"),
        response(2, "review", "req_1"),
        recovery(3, "review", "req_1", "req_2"),
        tool_call(4, None, "req_9"),
        tool_call(5, Some("review"), "req_1"),
    ];
    let main = ConversationAddress::MAIN;
    let review = ConversationAddress::parse("review").unwrap();

    assert_eq!(1, resumed_model_request_count(&events, 4, &main));
    assert_eq!(9, resumed_request_num(&events, 4, &main));
    assert_eq!(
        (
            ["tool_4".into()].into_iter().collect(),
            ToolSummary {
                rounds: 1,
                ..Default::default()
            }
        ),
        resumed_tools(&events, 4, &main)
    );

    assert_eq!(2, resumed_model_request_count(&events, 4, &review));
    assert_eq!(2, resumed_request_num(&events, 4, &review));
    assert_eq!(
        (
            ["tool_5".into()].into_iter().collect(),
            ToolSummary {
                rounds: 1,
                ..Default::default()
            }
        ),
        resumed_tools(&events, 4, &review)
    );
    assert_eq!(
        (Default::default(), ToolSummary::default()),
        resumed_tools(&events, 5, &main)
    );
}

#[test]
fn resumed_tools_count_only_completed_calls_in_the_current_turn() {
    let result = |id, call: &str, status: &str| StoredEvent {
        id,
        payload: EventPayload::ToolResult {
            turn: 4,
            ts: "t".into(),
            conversation: Some("main".into()),
            tool_call_id: call.into(),
            status: status.into(),
            summary: String::new(),
            model_content: String::new(),
            truncated: false,
            files_read: vec![],
            files_changed: vec![],
            commands_run: vec![],
            structured: None,
        },
    };
    let events = [
        tool_call(1, None, "req_1"),
        tool_call(2, None, "req_1"),
        StoredEvent {
            id: 3,
            payload: EventPayload::PermissionDeny {
                turn: 4,
                ts: "t".into(),
                tool_call_id: "tool_2".into(),
                tool: "read_file".into(),
                reason: "denied".into(),
                source: "host".into(),
            },
        },
        result(4, "tool_2", "blocked"),
        result(5, "tool_1", "error"),
        tool_call(6, None, "req_2"),
    ];
    let (ids, summary) = resumed_tools(&events, 4, &ConversationAddress::MAIN);
    assert_eq!(ids.len(), 3);
    assert_eq!(
        summary,
        ToolSummary {
            total_calls: 2,
            names: vec!["read_file".into()],
            denied: 1,
            errors: 1,
            rounds: 2,
        }
    );
}
