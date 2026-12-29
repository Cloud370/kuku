use super::*;
use serde_json::json;

fn resume(events: &[EventPayload]) -> Result<VecDeque<QueuedToolCall>> {
    let mut batch = RecordedBatch::default();
    for event in events {
        batch.observe(event, "main", 4)?;
    }
    batch.resume(&ConversationAddress::MAIN, 4)
}

fn propose(id: &str, index: u64) -> EventPayload {
    EventPayload::ToolCall {
        turn: 4,
        ts: "t".into(),
        conversation: "main".into(),
        tool_call_id: id.into(),
        request_id: "req_7".into(),
        index,
        tool: "write_file".into(),
        args: json!({"path": id}),
    }
}

fn submit(ids: &[&str]) -> EventPayload {
    EventPayload::Unknown(json!({
        "kind":"runtime.tool_batch_submitted", "agent":"main", "turn":4,
        "request_id":"req_7", "origin":"model", "definitions":{"write_file":"reviewed"}, "tool_call_ids":ids,
    }))
}

fn prepare(id: &str) -> EventPayload {
    EventPayload::Unknown(json!({
        "kind":"runtime.tool_prepared", "agent":"main", "turn":4, "tool_call_id":id,
        "source_fingerprint":crate::util::fingerprint(&[crate::InputSource::External("ticket".into())]).unwrap(), "workspace":"project",
        "args":{"path":format!("project/{id}")},
    }))
}

fn ask(id: &str) -> EventPayload {
    EventPayload::PermissionRequested {
        turn: 4,
        ts: "t".into(),
        tool_call_id: id.into(),
        tool: "write_file".into(),
        risk: "write".into(),
        summary: format!("write {id}"),
        candidate: format!("project/{id}"),
        source: "host".into(),
        workspace: Some("project".into()),
    }
}

fn allow(id: &str) -> EventPayload {
    EventPayload::PermissionAllow {
        turn: 4,
        ts: "t".into(),
        tool_call_id: id.into(),
        tool: "write_file".into(),
        source: "host".into(),
    }
}

fn result(id: &str) -> EventPayload {
    EventPayload::ToolResult {
        turn: 4,
        ts: "t".into(),
        conversation: "main".into(),
        tool_call_id: id.into(),
        status: "ok".into(),
        summary: "done".into(),
        model_content: "done".into(),
        truncated: false,
        structured: None,
    }
}

#[test]
fn submission_binds_the_complete_proposal_to_its_agent_turn_and_request() {
    for ids in [
        vec![],
        vec!["a"],
        vec!["b"],
        vec!["b", "a"],
        vec!["a", "a"],
        vec!["a", "c"],
    ] {
        assert!(
            matches!(
                resume(&[propose("a", 0), propose("b", 1), submit(&ids)]),
                Err(Error::InvalidEventStream(_))
            ),
            "{ids:?}"
        );
    }
    for (field, value) in [
        ("request_id", json!("req_8")),
        ("agent", json!("other")),
        ("turn", json!(3)),
    ] {
        let EventPayload::Unknown(mut receipt) = submit(&["a"]) else {
            unreachable!()
        };
        receipt[field] = value;
        assert!(
            resume(&[propose("a", 0), EventPayload::Unknown(receipt)]).is_err(),
            "{field}"
        );
    }
    // Neither a stray approval nor the result of a sibling submits a batch.
    assert!(matches!(
        resume(&[propose("a", 0), propose("b", 1), result("a"), allow("b")]),
        Err(Error::InterruptedOpenTool(_))
    ));
    assert!(resume(&[propose("a", 0), result("a")]).unwrap().is_empty());
}

#[test]
fn prepared_identity_and_pending_approval_survive_without_granting_the_sibling() {
    let batch = resume(&[
        propose("done", 0),
        propose("a", 2),
        propose("b", 4),
        propose("c", 5),
        submit(&["done", "a", "b", "c"]),
        result("done"),
        prepare("a"),
        ask("a"),
        propose("a", 99),
        allow("a"),
        prepare("b"),
        ask("b"),
    ])
    .unwrap();
    assert_eq!(
        batch
            .iter()
            .map(|q| q.tool_call.id.as_str())
            .collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
    let first = batch[0].approval.as_ref().unwrap();
    assert_eq!(first.id, "permission:main:4:a");
    assert_eq!(first.conversation, ConversationAddress::MAIN);
    assert_eq!(first.turn, 4);
    assert_eq!(first.source, "host");
    assert_eq!(first.summary, "write a");
    assert_eq!(first.candidate, "project/a");
    assert_eq!(first.risk, "write");
    assert_eq!(first.arguments, Some(json!({"path":"project/a"})));
    assert_eq!(batch.iter().filter(|q| q.approval.is_some()).count(), 2);
    assert_eq!(
        batch[1].approval.as_ref().unwrap().id,
        "permission:main:4:b"
    );
    let queued = &batch[0];
    assert_eq!(queued.tool_call.index, 2);
    let prepared = queued.preparation.as_ref().unwrap();
    assert_eq!(prepared.args, queued.tool_call.args);
    assert_eq!(queued.reviewed_definition.as_deref(), Some("reviewed"));
    assert_eq!(prepared.workspace, Path::new("project"));
    assert_eq!(
        prepared.source_fingerprint,
        crate::util::fingerprint(&[crate::InputSource::External("ticket".into())]).unwrap()
    );
    assert!(batch[2].preparation.is_none());
}

#[test]
fn dispatch_without_a_result_blocks_the_batch_even_after_a_late_decision() {
    let mut events = vec![
        propose("a", 0),
        propose("b", 1),
        submit(&["a", "b"]),
        prepare("a"),
        allow("a"),
    ];
    let batch = resume(&events).unwrap();
    assert_eq!(batch.len(), 2);
    assert!(batch.iter().all(|q| q.approval.is_none()));
    events.push(EventPayload::Unknown(json!({
        "kind":"runtime.tool_dispatched", "agent":"main", "turn":4,
        "tool_call_id":"a", "tool":"write_file",
    })));
    events.push(allow("a"));
    let mut foreign = result("a");
    if let EventPayload::ToolResult { conversation, .. } = &mut foreign {
        *conversation = "other".into();
    }
    events.push(foreign);
    assert!(matches!(
        resume(&events),
        Err(Error::InterruptedOpenTool(_))
    ));
    events.extend([result("a"), propose("a", 0)]);
    let batch = resume(&events).unwrap();
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].tool_call.id, "b");
}

#[test]
fn invalid_or_replaced_preparations_cannot_consume_approval() {
    let EventPayload::Unknown(mut receipt) = submit(&["a"]) else {
        unreachable!()
    };
    receipt.as_object_mut().unwrap().remove("definitions");
    assert!(resume(&[propose("a", 0), EventPayload::Unknown(receipt)]).is_err());
    for key in ["source_fingerprint", "workspace", "args"] {
        let EventPayload::Unknown(mut action) = prepare("a") else {
            unreachable!()
        };
        action.as_object_mut().unwrap().remove(key);
        assert!(
            matches!(
                resume(&[
                    propose("a", 0),
                    submit(&["a"]),
                    EventPayload::Unknown(action),
                    allow("a")
                ]),
                Err(Error::InvalidEventStream(_))
            ),
            "{key}"
        );
    }
    assert!(resume(&[propose("a", 0), submit(&["a"]), allow("a")]).is_err());
    assert!(
        resume(&[
            propose("a", 0),
            submit(&["a"]),
            prepare("a"),
            ask("a"),
            allow("a"),
            prepare("a")
        ])
        .is_err()
    );
    let mut request = ask("a");
    if let EventPayload::PermissionRequested { workspace, .. } = &mut request {
        *workspace = Some("other".into());
    }
    assert!(resume(&[propose("a", 0), submit(&["a"]), prepare("a"), request]).is_err());
}

#[test]
fn rewinding_an_agent_hides_the_entire_interrupted_batch() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let events = [propose("a", 0), submit(&["a"]), prepare("a"), ask("a")]
        .into_iter()
        .map(|event| writer.append(event).unwrap())
        .collect::<Vec<_>>();
    writer.append(EventPayload::Unknown(json!({
        "kind":"runtime.operation", "ts":"t",
        "record":{"operation":"message_rewind", "address":"main", "target_event_id":events[0].id},
    }))).unwrap();
    let batch = RecordedBatch::read(&events, &path, &ConversationAddress::MAIN, 4)
        .unwrap()
        .resume(&ConversationAddress::MAIN, 4)
        .unwrap();
    assert!(batch.is_empty());
}
