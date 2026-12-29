use super::insert_runtime_notice;
use crate::context::CanonicalMessage;
use crate::context::runtime::{AdmittedMessage, MessageOrigin};

#[test]
fn midnight_date_change_does_not_reorder_admitted_tool_turn_input() {
    let old_date = CanonicalMessage::user_text("Current date: 2026-05-18");
    let user_input = CanonicalMessage::user_text("continue after tool result");
    let mut messages = vec![
        AdmittedMessage {
            instructions: None,
            turn: 3,
            origin: MessageOrigin::Runtime,
            message: old_date,
            admitted_at: 1,
        },
        AdmittedMessage {
            instructions: None,
            turn: 3,
            origin: MessageOrigin::Input,
            message: user_input,
            admitted_at: 2,
        },
    ];
    let frozen_prefix: Vec<_> = messages
        .iter()
        .map(|admitted| admitted.message.clone())
        .collect();
    let next_date = CanonicalMessage::user_text("Current date: 2026-05-19");

    insert_runtime_notice(
        &mut messages,
        3,
        &next_date,
        MessageOrigin::Runtime,
        frozen_prefix.len(),
        2,
    );

    assert_eq!(
        frozen_prefix,
        messages
            .iter()
            .take(frozen_prefix.len())
            .map(|admitted| admitted.message.clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(next_date, messages.last().unwrap().message);
    assert_eq!(MessageOrigin::Runtime, messages.last().unwrap().origin);
    assert_eq!(2, messages.last().unwrap().admitted_at);
}

#[test]
fn changed_facts_follow_prior_steps_and_belong_to_the_first_affected_input() {
    let input = |at| AdmittedMessage {
        instructions: None,
        turn: 1,
        origin: MessageOrigin::Input,
        message: CanonicalMessage::user_text(format!("input {at}")),
        admitted_at: at,
    };
    let notice = |messages: &mut Vec<_>, model, frozen| {
        super::append_changed_notice(
            messages,
            1,
            &CanonicalMessage::user_text(model),
            MessageOrigin::RuntimeSettings,
            frozen,
        );
    };
    let mut batch = vec![input(10), input(20)];
    notice(&mut batch, "A", 0);
    assert_eq!(batch[0].admitted_at, 10);
    batch.retain(|entry| entry.admitted_at < 20);
    assert_eq!(batch.len(), 2);
    notice(&mut batch, "A high", 2);
    notice(&mut batch, "B", 0);
    notice(&mut batch, "B", 0);
    assert_eq!(batch.len(), 4);
    assert_eq!(
        batch.last().unwrap().message,
        CanonicalMessage::user_text("B")
    );
}
