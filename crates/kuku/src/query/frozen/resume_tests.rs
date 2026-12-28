use std::collections::HashSet;

use super::select_turns;
use crate::context::CanonicalMessage;
use crate::context::runtime::{AdmittedMessage, MessageOrigin};

#[test]
fn route_change_keeps_whole_recent_turns_and_all_active_input_turns() {
    let mut messages = [
        (1, MessageOrigin::Input, "older"),
        (4, MessageOrigin::Checkpoint, "checkpoint"),
        (4, MessageOrigin::Input, "continued"),
        (9, MessageOrigin::Input, "recent"),
        (9, MessageOrigin::Runtime, "notice"),
        (11, MessageOrigin::Input, "goal"),
        (11, MessageOrigin::Input, "constraint"),
        (11, MessageOrigin::Response, "request"),
        (11, MessageOrigin::ToolResults, "result"),
        (14, MessageOrigin::Input, "clarification"),
        (17, MessageOrigin::Input, "active"),
    ]
    .into_iter()
    .map(|(turn, origin, text)| AdmittedMessage {
        turn,
        origin,
        message: CanonicalMessage::user_text(text),
        admitted_at: turn,
    })
    .collect::<Vec<_>>();
    let history =
        |messages: &[AdmittedMessage]| messages.iter().map(|entry| entry.turn).collect::<Vec<_>>();
    let accepted = HashSet::from([11, 14]);
    select_turns(&mut messages, 17, &accepted, 2);
    assert_eq!(history(&messages), [4, 4, 9, 9, 11, 11, 11, 11, 14, 17]);
    assert_eq!(messages[0].origin, MessageOrigin::Checkpoint);
    select_turns(&mut messages, 17, &accepted, 0);
    assert_eq!(history(&messages), [11, 11, 11, 11, 14, 17]);
    select_turns(&mut messages, 17, &HashSet::new(), 0);
    assert_eq!(history(&messages), [17]);
}
