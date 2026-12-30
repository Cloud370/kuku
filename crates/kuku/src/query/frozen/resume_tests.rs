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
        instructions: None,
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

#[test]
fn handoff_and_checkpoint_keep_channels_next_to_surviving_user_messages() {
    use std::sync::Arc;

    use super::{ContextCommit, OwnedRequestBase, model_history, snapshot_fixture};

    let tui = "<kuku_channel>Input channel for this message: TUI</kuku_channel>";
    let web = "<kuku_channel>Input channel for this message: Web</kuku_channel>";
    let messages = [
        (1, MessageOrigin::InputChannel, tui),
        (1, MessageOrigin::Input, "old"),
        (2, MessageOrigin::Delivery, "job"),
        (2, MessageOrigin::Input, "retained"),
        (3, MessageOrigin::InputChannel, web),
        (3, MessageOrigin::Input, "discarded switch"),
        (4, MessageOrigin::InputChannel, tui),
        (4, MessageOrigin::Input, "same visible channel"),
        (5, MessageOrigin::InputChannel, web),
        (5, MessageOrigin::Input, "new channel"),
    ]
    .into_iter()
    .map(|(turn, origin, text)| AdmittedMessage {
        instructions: None,
        turn,
        origin,
        message: CanonicalMessage::user_text(text),
        admitted_at: turn + 10,
    })
    .collect::<Vec<_>>();
    let check = |selected: &[AdmittedMessage]| {
        assert_eq!(selected.len(), 6);
        assert_eq!(selected[0].origin, MessageOrigin::Delivery);
        assert_eq!(selected[1].input_channel(), Some("TUI"));
        assert_eq!(selected[1].admitted_at, selected[2].admitted_at);
        assert_eq!(selected[1].turn, 2);
        assert_eq!(selected[2].message, messages[3].message);
        assert_eq!(selected[3].message, messages[7].message);
        assert_eq!(selected[4].input_channel(), Some("Web"));
        assert_eq!(selected[5].message, messages[9].message);
    };
    let mut handoff = messages.clone();
    select_turns(&mut handoff, 5, &HashSet::from([2, 4]), 0);
    check(&handoff);

    let segment = Arc::new(snapshot_fixture().0);
    let task = OwnedRequestBase::new(
        Arc::clone(&segment),
        model_history(&messages, 5),
        &messages[9].message,
        None,
        9,
    )
    .unwrap();
    let mut commit = ContextCommit {
        recent_dirs: Default::default(),
        segment,
        messages: Arc::new(messages.clone()),
        source_head: 15,
        current_input: 9,
        runtime_date_index: None,
        prefix_context_head: 8,
        new_segment: false,
        memory_reused: true,
        reason: "initial",
        checkpointed_messages: 0,
        checkpoint_file_delta: Default::default(),
        estimated_input_tokens: 0,
        context_prepare_us: 0,
        events_read: 0,
        input_skills: vec![],
        confirmed_skills: None,
        confirmed_tools: None,
        catalog_changes: vec![],
    };
    commit.apply_checkpoint(
        5,
        "summary".into(),
        &HashSet::from([2, 3, 7, 9]),
        messages.len(),
    );
    let request = commit.compacted_request(&task, 5);
    check(&commit.messages[1..]);
    assert_eq!(commit.checkpointed_messages, 4);
    assert_eq!(request.current_user_index(), 6);
    assert_eq!(request.request().history[6], messages[9].message);
}
