use super::*;

const CHECKPOINT: &str = "## Delivered and verified\nEarlier files were inspected.";
const READS: [&str; 6] = ["a", "b", "c", "d", "e", "f"];

#[derive(Debug)]
struct ReviewWrites;

impl ToolAuthorizer for ReviewWrites {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(if action.tool.name == WRITE {
            AuthorizationDecision::Defer
        } else {
            AuthorizationDecision::Allow
        })
    }
}

async fn next_step(calls: &mut mpsc::UnboundedReceiver<Call>) -> Call {
    let (request, reply) = next(calls, "main").await;
    if !request.request_id.starts_with("compact_") {
        return (request, reply);
    }
    reply.send(Reply::Text(CHECKPOINT)).unwrap();
    let (step, reply) = next(calls, "main").await;
    assert_eq!(step.turn, request.turn);
    assert!(
        step.body["messages"]
            .to_string()
            .contains("Earlier files were inspected.")
    );
    (step, reply)
}

#[tokio::test]
async fn compacted_tool_history_allows_approval_in_place_and_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    let host = Arc::new(Host::default());
    options.config.handoff.enabled = true;
    options.limits.max_request_bytes = Some(48 * 1024);
    options.authorizer = Arc::new(ReviewWrites);
    options.tools = vec![
        Arc::new(FileTool(READ, ToolAccess::Read, host.clone())),
        Arc::new(FileTool(WRITE, ToolAccess::Write, host.clone())),
    ];
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec![READ.into(), WRITE.into()]),
                no_skills: true,
                ..Default::default()
            },
        )
        .unwrap();
    let receipt = session
        .send(Input::new(
            "inspect",
            "main",
            "Inspect and update the files.",
        ))
        .unwrap();
    // Proposals and prepared copies together exceed four request budgets in this Turn.
    let large = json!({"path": "x".repeat(20 * 1024)});
    for id in READS {
        let (_, propose) = next_step(&mut calls).await;
        propose
            .send(Reply::Batch(vec![(id, READ, large.clone())]))
            .unwrap();
    }
    let (request, propose) = next_step(&mut calls).await;
    let turn = request.turn;
    let first = json!({"path": "first".repeat(1024)});
    let second = json!({"path": "second".repeat(1024)});
    propose
        .send(Reply::Batch(vec![
            ("warm", WRITE, first.clone()),
            ("cold", WRITE, second.clone()),
        ]))
        .unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    let approval = session.agent("main").unwrap().permission.unwrap();
    assert_eq!(approval.tool_call_id, "warm");
    assert_eq!(approval.arguments, Some(first));
    session
        .reply_permission("approve-first", "main", &approval.id, true)
        .unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    let approval = session.agent("main").unwrap().permission.unwrap();
    assert_eq!(approval.tool_call_id, "cold");
    assert_eq!(approval.arguments, Some(second));
    session.close().await.unwrap();
    drop(session);

    let reopened = Session::open(options).await.unwrap();
    assert_eq!(
        reopened.pending_approvals(),
        [kuku::PendingApproval {
            kind: kuku::ApprovalKind::Tool,
            request: approval.clone(),
            job_id: None,
            blocks_turn: true
        }]
    );
    reopened
        .reply_permission("approve-second", "main", &approval.id, true)
        .unwrap();
    let (resumed, finish) = next_step(&mut calls).await;
    assert_eq!(resumed.turn, turn);
    let results: Vec<_> = resumed.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["tool_call_id"].as_str())
        .collect();
    assert!(results.ends_with(&["warm", "cold"]));
    finish.send(Reply::Text("Updated.")).unwrap();
    assert_eq!(wait(&reopened, &receipt).await, completed(turn, "Updated."));

    let followup = reopened
        .send(Input::new("next", "main", "Confirm the update."))
        .unwrap();
    let (later, reply) = next_step(&mut calls).await;
    assert_ne!(later.turn, turn);
    reply.send(Reply::Text("Confirmed.")).unwrap();
    assert_eq!(
        wait(&reopened, &followup).await,
        completed(later.turn, "Confirmed.")
    );
    let expected: Vec<_> = READS.into_iter().chain(["warm", "cold"]).collect();
    assert_eq!(*host.executed.lock().unwrap(), expected);
    let events = EventStore::replay(reopened.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(&event.payload,
        EventPayload::Unknown(value) if value["kind"] == "runtime.compaction_finished"
            && value["status"] == "completed" && value["turn"] == turn
    )));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(&event.payload,
                EventPayload::ToolCall { tool, args, .. } if tool == READ && args == &large
            ))
            .count(),
        READS.len()
    );
    reopened.close().await.unwrap();
}
