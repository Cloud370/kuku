use super::effective_snapshot_events;
use crate::conversation::address::ConversationAddress;
use crate::event::{EventPayload, StoredEvent};

fn read_event(id: u64, turn: u64, conversation: &str) -> StoredEvent {
    snapshot_event(
        id,
        turn,
        conversation,
        serde_json::json!({"kind": "file_content"}),
    )
}

fn snapshot_event(id: u64, turn: u64, conversation: &str, facts: serde_json::Value) -> StoredEvent {
    StoredEvent {
        id,
        payload: EventPayload::ToolResult {
            turn,
            ts: "ts".to_string(),
            conversation: conversation.to_owned(),
            tool_call_id: format!("read_{id}"),
            status: "ok".to_string(),
            summary: "read".to_string(),
            model_content: "1\tvisible".to_string(),
            truncated: false,
            structured: Some(facts),
        },
    }
}

fn ids(events: Vec<&StoredEvent>) -> Vec<u64> {
    events.into_iter().map(|event| event.id).collect()
}

#[test]
fn effective_snapshot_events_are_scoped_to_active_conversation() {
    let events = vec![
        read_event(1, 1, "review"),
        read_event(2, 1, "main"),
        read_event(3, 1, "main"),
    ];

    assert_eq!(
        ids(effective_snapshot_events(
            &events,
            &ConversationAddress::MAIN
        )),
        vec![2, 3]
    );
    assert_eq!(
        ids(effective_snapshot_events(
            &events,
            &ConversationAddress::parse("review").unwrap()
        )),
        vec![1]
    );
}

#[test]
fn snapshot_selection_respects_rewind_and_accepts_later_reads() {
    let events = vec![
        read_event(1, 1, "main"),
        read_event(2, 2, "main"),
        read_event(3, 3, "review"),
        StoredEvent {
            id: 4,
            payload: EventPayload::Unknown(serde_json::json!({
                "kind":"runtime.operation",
                "record":{"operation":"message_rewind", "address":"main", "target_event_id":2}
            })),
        },
        read_event(5, 4, "main"),
    ];

    assert_eq!(
        ids(effective_snapshot_events(
            &events,
            &ConversationAddress::MAIN
        )),
        vec![1, 5]
    );
    assert_eq!(
        ids(effective_snapshot_events(
            &events,
            &ConversationAddress::parse("review").unwrap()
        )),
        vec![3]
    );
}

#[test]
fn snapshot_selection_uses_only_uncached_reads_and_confirmed_full_writes() {
    let snapshot = |id, facts| snapshot_event(id, 1, "main", facts);
    let mut write = serde_json::json!({
        "kind":"file_write", "canonical_path":"/file", "content_hash_after":"v2",
        "commit_state":"committed", "supplied_full_write":true
    });
    let confirmed = snapshot(1, write.clone());
    write["commit_state"] = "unknown".into();
    let events = vec![
        confirmed,
        snapshot(2, write),
        snapshot(3, serde_json::json!({"kind":"file_content","cached":true})),
        read_event(4, 1, "main"),
    ];

    assert_eq!(
        ids(effective_snapshot_events(
            &events,
            &ConversationAddress::MAIN
        )),
        vec![1, 4]
    );
}
