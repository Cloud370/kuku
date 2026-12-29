use serde_json::json;

use crate::context::runtime::MessageOrigin;
use crate::context::{CanonicalMessage, MessageBlock};
use crate::conversation::address::ConversationAddress;
use crate::event::{EventPayload, ModelStopReason};

use super::{event, model_response, model_response_for, rebuild_history, turn_end, user_input};

#[test]
fn only_an_unchanged_answer_keeps_the_native_response_and_its_provenance() {
    let mut events = vec![
        user_input(1, 1, "choose a format"),
        event(
            2,
            EventPayload::Unknown(json!({
                "kind": "runtime.provider_replay", "agent": "main", "turn": 1,
                "request_id": "req_1", "protocol": "anthropic",
                "value": {"role": "assistant", "content": [{"type": "text", "text": "csv"}]}
            })),
        ),
        event(
            3,
            EventPayload::ModelResponse {
                conversation: "main".into(),
                turn: 1,
                ts: "t".into(),
                request_id: "req_1".into(),
                text: "csv".into(),
                thinking: Some("draft reasoning".into()),
                stop_reason: ModelStopReason::EndTurn,
                input_tokens_total: None,
                output_tokens_total: None,
            },
        ),
        turn_end(4, 1, "csv"),
    ];
    let replay = |events: &[crate::event::StoredEvent]| {
        super::super::rebuild_history_with_provenance(events, &ConversationAddress::MAIN, &mut None)
    };
    let unchanged = replay(&events);
    assert_eq!(unchanged.len(), 2);
    assert_eq!(unchanged[1].1, 3);
    assert!(matches!(&unchanged[1].0.blocks[..],
        [MessageBlock::ProviderReplay { .. }, MessageBlock::Thinking(_), MessageBlock::Text(text)]
            if text == "csv"
    ));

    // A required reply can arrive after the candidate, before delivery.
    events.pop();
    events.push(user_input(4, 1, "use plain text"));
    events.push(turn_end(5, 1, "txt"));
    assert_eq!(
        replay(&events),
        [
            (
                CanonicalMessage::user_text("choose a format"),
                1,
                MessageOrigin::Input
            ),
            (
                CanonicalMessage::user_text("use plain text"),
                4,
                MessageOrigin::Input
            ),
            (
                CanonicalMessage::assistant(vec![MessageBlock::Text("txt".into())]),
                5,
                MessageOrigin::Response
            ),
        ]
    );
}

#[test]
fn interrupted_turn_keeps_the_input_and_stop_notice_but_excludes_partial_responses() {
    for reason in [ModelStopReason::Length, ModelStopReason::InvalidResponse] {
        let events = vec![
            user_input(1, 1, "continue"),
            event(
                2,
                EventPayload::Unknown(json!({
                    "kind":"runtime.provider_replay", "agent":"main", "turn":1,
                    "request_id":"incomplete", "protocol":"openai-responses",
                    "value":{"type":"reasoning", "id":"discard-this"}
                })),
            ),
            event(
                3,
                EventPayload::ModelResponse {
                    conversation: "main".into(),
                    turn: 1,
                    ts: "t".into(),
                    request_id: "incomplete".into(),
                    text: "partial output".into(),
                    thinking: Some("partial reasoning".into()),
                    stop_reason: reason,
                    input_tokens_total: Some(10),
                    output_tokens_total: Some(5),
                },
            ),
            event(
                4,
                EventPayload::TurnInterrupted {
                    turn: 1,
                    ts: "t".into(),
                    conversation: "main".into(),
                    partial_reply: None,
                    reason: "interrupted".into(),
                },
            ),
        ];

        let messages = super::super::rebuild_history_with_provenance(
            &events,
            &ConversationAddress::MAIN,
            &mut None,
        );
        assert_eq!(2, messages.len());
        assert_eq!(
            (
                CanonicalMessage::user_text("continue"),
                1,
                MessageOrigin::Input
            ),
            messages[0]
        );
        assert_eq!(4, messages[1].1);
        assert!(
            matches!(&messages[1].0.blocks[..], [MessageBlock::Text(text)]
            if text.contains("Turn interrupted.") && !text.contains("partial"))
        );
    }
}

#[test]
fn cancellation_preserves_completed_work_and_attributes_the_notice_to_its_owner() {
    let events = vec![
        user_input(1, 1, "inspect"),
        model_response(2, 1, "first", "checked"),
        event(
            3,
            EventPayload::TurnCancelled {
                turn: 1,
                ts: "t".into(),
                conversation: "main".into(),
                stop_source: crate::StopSource::User,
                stop_event_id: None,
            },
        ),
    ];
    let history = rebuild_history(&events, &ConversationAddress::MAIN);
    assert_eq!(3, history.len());
    assert_eq!(CanonicalMessage::user_text("inspect"), history[0]);
    assert_eq!(
        CanonicalMessage::assistant(vec![MessageBlock::Text("checked".into())]),
        history[1]
    );
    assert!(matches!(&history[2].blocks[..], [MessageBlock::Text(text)]
        if text.contains("Turn cancelled. Stop source: user.")));
    assert!(rebuild_history(&events, &ConversationAddress::parse("review").unwrap()).is_empty());
}

#[test]
fn rewind_excludes_only_the_target_agents_hidden_history() {
    let events = vec![
        user_input(1, 1, "first"),
        model_response(2, 1, "req_1", "answer"),
        turn_end(3, 1, "answer"),
        user_input(4, 2, "discard"),
        model_response_for(5, "review", 3, "req_2", "reviewed"),
        model_response(6, 2, "req_2", "discarded answer"),
        event(
            7,
            EventPayload::Unknown(json!({
                "kind":"runtime.operation",
                "record":{"operation":"message_rewind","address":"main","target_event_id":4}
            })),
        ),
        user_input(8, 4, "replacement"),
    ];
    assert_eq!(
        rebuild_history(&events, &ConversationAddress::MAIN),
        vec![
            CanonicalMessage::user_text("first"),
            CanonicalMessage::assistant(vec![MessageBlock::Text("answer".into())]),
            CanonicalMessage::user_text("replacement"),
        ]
    );
    assert_eq!(
        rebuild_history(&events, &ConversationAddress::parse("review").unwrap()),
        vec![CanonicalMessage::assistant(vec![MessageBlock::Text(
            "reviewed".into()
        )])]
    );
}
