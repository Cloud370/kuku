use super::{admission::input_admissions, resumed_current_input};
use crate::InputSource;
use crate::context::CanonicalMessage;
use crate::context::runtime::{AdmittedMessage, MessageOrigin};
use crate::event::{EventPayload, EventStore};

#[test]
fn compacted_resume_recreates_the_source_input_and_reuses_it_on_retry() {
    let mut messages = vec![
        AdmittedMessage {
            turn: 7,
            origin: MessageOrigin::Input,
            message: CanonicalMessage::user_text("older unrelated input"),
            admitted_at: 7,
        },
        AdmittedMessage {
            turn: 8,
            origin: MessageOrigin::Runtime,
            message: CanonicalMessage::user_text("compacted context summary"),
            admitted_at: 8,
        },
    ];

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    for (agent, source) in [
        ("main", InputSource::User),
        ("main", InputSource::Agent("helper".into())),
        ("other", InputSource::User),
    ] {
        writer
            .append(EventPayload::MessageUser {
                ts: String::new(),
                conversation: agent.into(),
                turn: 1,
                source,
                text: "accepted work".into(),
                delivery: None,
                images: Vec::new(),
            })
            .unwrap();
    }
    drop(writer);
    assert!(input_admissions(&messages, 20, Some(1)).next().is_none());
    let first = resumed_current_input(&mut messages, 20, Some(1), &path, "main")
        .unwrap()
        .unwrap();
    assert_eq!(1, messages[first].turn);
    assert_eq!(
        CanonicalMessage::user_text(
            "<kuku_agent_message from=\"helper\">\naccepted work\n</kuku_agent_message>"
        ),
        messages[first].message
    );
    assert_eq!(2, messages[first].admitted_at);
    let message_count = messages.len();

    let retry = resumed_current_input(&mut messages, 21, Some(1), &path, "main")
        .unwrap()
        .unwrap();
    assert_eq!(first, retry);
    assert_eq!(message_count, messages.len());
    assert_eq!(
        Some(2),
        input_admissions(&messages, 21, Some(1))
            .next()
            .map(|entry| entry.admitted_at)
    );
    assert_eq!(
        Some(2),
        input_admissions(&messages, 21, Some(1))
            .next_back()
            .map(|entry| entry.admitted_at)
    );
}
