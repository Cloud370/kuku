use super::*;
use kuku::InputTiming;

// Lose the worker's settlement at a chosen point in the real journal.
pub(super) async fn cut_before_settlement(
    session: Session,
    turn: u64,
    at: impl Fn(&kuku::event::StoredEvent) -> bool,
) {
    let path = session.events_path().to_owned();
    session.close().await.unwrap();
    drop(session);
    let events = EventStore::replay(&path).unwrap();
    let end = events.iter().position(at).unwrap();
    assert!(
        events[end + 1..]
            .iter()
            .any(|event| matches!(&event.payload,
        EventPayload::Unknown(data) if data["record"]["operation"] == "turn_settled"
            && data["record"]["turn"] == turn))
    );
    let bytes = fs::read(&path).unwrap();
    let length: usize = bytes
        .split_inclusive(|&byte| byte == b'\n')
        .take(end + 1)
        .map(<[u8]>::len)
        .sum();
    fs::write(&path, &bytes[..length]).unwrap();
    assert_eq!(EventStore::read_head(&path).unwrap(), events[end].id);
}

fn assert_one_settlement(session: &Session, turn: u64, status: &str) {
    let events = session.events(0, 256).unwrap();
    let settlements = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(data)
                if data["record"]["operation"] == "turn_settled"
                    && data["record"]["turn"] == turn =>
            {
                Some(&data["record"]["status"])
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(settlements, [status]);
}

#[tokio::test]
async fn a_second_delegation_cannot_resume_with_the_first_submission() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let options = options.with_harness("main", Arc::new(TwoReviews("reviewer")));
    let session = Session::open(options.clone()).await.unwrap();
    create_agents(&session);
    let receipt = session.send(Input::new("review", "main", TASK)).unwrap();
    let InputOutcome::Waiting { turn } = wait(&session, &receipt).await else {
        panic!("expected two outstanding reviews");
    };
    let path = session.events_path().to_owned();
    let second = session.events(0, 192).unwrap().into_iter().filter(|event| {
        matches!(&event.payload, EventPayload::ToolCall { turn: owner, .. } if *owner == turn)
    }).nth(1).unwrap().id;
    next(&mut calls, "reviewer")
        .await
        .1
        .send(Reply::Text(&LONG_REPLY))
        .unwrap();
    next(&mut calls, "reviewer")
        .await
        .1
        .send(Reply::Text(FINDING))
        .unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        completed(turn, "Both reviewed.")
    );
    cut_before_settlement(session, turn, |event| event.id == second).await;

    let preview = Session::read_view(&path, "main").unwrap().snapshot;
    assert!(preview.resume_blocked);
    assert_eq!(preview.pending_delegations.len(), 1);
    let reopened = Session::open(options).await.unwrap();
    assert!(reopened.agent("main").unwrap().resume_blocked);
    assert!(matches!(
        reopened.advance_command("retry", "main"),
        Err(kuku::Error::InterruptedOpenTool(_))
    ));
    assert!(reopened.receipt("retry").unwrap().is_none());
    assert_eq!(EventStore::read_head(&path).unwrap(), second);
    assert!(calls.try_recv().is_err());
    reopened.close().await.unwrap();
}

#[derive(Debug)]
struct FixedStream(Vec<ModelEvent>);

impl ModelAdapter for FixedStream {
    fn stream(&self, _: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            Ok(Box::pin(tokio_stream::iter(self.0.clone().into_iter().map(Ok))) as ModelStream)
        })
    }
}

#[tokio::test]
async fn stream_metadata_before_start_keeps_the_same_order_rules_across_preflight() {
    let start = ModelEvent::StreamStart {
        request_id: "fixture".into(),
    };
    let usage = ModelEvent::StreamUsage {
        input_tokens: Some(3),
        output_tokens: Some(0),
        cache_read_input_tokens: None,
        cache_creation_input_tokens: None,
    };
    for (count, duplicate) in [(1, false), (6, false), (1, true), (5, true)] {
        let mut chunks = vec![usage.clone(); count];
        if count > 1 {
            chunks[0] = ModelEvent::Report {
                report: Default::default(),
            };
        }
        if duplicate {
            chunks.push(start.clone());
        }
        chunks.extend([
            start.clone(),
            ModelEvent::TextDelta {
                text: "done".into(),
            },
            ModelEvent::StopReason {
                reason: ModelStopReason::EndTurn,
            },
            ModelEvent::StreamEnd,
        ]);
        let root = tempfile::tempdir().unwrap();
        let (mut options, _) = options(&root);
        options.model_adapter = Some(Arc::new(FixedStream(chunks)));
        let session = Session::open(options).await.unwrap();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        let receipt = session.send(Input::new("input", "main", TASK)).unwrap();
        let outcome = wait(&session, &receipt).await;
        let snapshot = session.agent("main").unwrap();
        assert_eq!(snapshot.usage.model_requests, 1);
        assert_eq!(snapshot.usage.input_tokens, Some(3));
        if duplicate {
            assert!(matches!(outcome, InputOutcome::Interrupted { .. }));
            assert!(session.events(0, 128).unwrap().iter().any(|event| matches!(
                &event.payload, EventPayload::TurnInterrupted { reason, .. } if reason == "invalid_response"
            )));
        } else {
            assert_eq!(outcome, completed(snapshot.turn.unwrap(), "done"));
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn successful_turns_keep_independent_counters_when_usage_or_cost_overflows() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, _) = options(&root);
    let large = 1_u64 << 63;
    options.model_adapter = Some(Arc::new(FixedStream(vec![
        ModelEvent::Report {
            report: kuku::ProviderReport {
                cost_usd: Some(10_000_000_000.0),
                ..Default::default()
            },
        },
        ModelEvent::StreamUsage {
            input_tokens: Some(37),
            output_tokens: Some(large),
            cache_read_input_tokens: Some(large),
            cache_creation_input_tokens: Some(large),
        },
        ModelEvent::TextDelta {
            text: "done".into(),
        },
        ModelEvent::StopReason {
            reason: ModelStopReason::EndTurn,
        },
        ModelEvent::StreamEnd,
    ])));
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    for command in ["first", "second"] {
        let receipt = session.send(Input::new(command, "main", TASK)).unwrap();
        let outcome = wait(&session, &receipt).await;
        assert!(
            matches!(outcome, InputOutcome::Completed { .. }),
            "{outcome:?}"
        );
    }
    let usage = session.agent("main").unwrap().usage;
    assert_eq!(usage.model_requests, 2);
    assert_eq!(usage.unreported_requests, 1);
    assert_eq!(usage.input_tokens, Some(74));
    assert!(usage.input_tokens_complete());
    assert!(!usage.output_tokens_complete());
    assert_eq!(usage.output_tokens, Some(large));
    assert_eq!(usage.cache_read_input_tokens, Some(large));
    assert_eq!(usage.cache_creation_input_tokens, Some(large));
    assert_eq!(usage.measured_output_tokens, large);
    assert_eq!(usage.costs.reported_nanodollars, 10_000_000_000_000_000_000);
    assert_eq!(usage.unknown_cost_requests(), 1);
    let events = session.events(0, 128).unwrap();
    let last = events
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            EventPayload::Unknown(data) if data["kind"] == "runtime.model_usage" => Some(data),
            _ => None,
        })
        .unwrap();
    assert_eq!(last["usage_error"], "counter_overflow");
    assert_eq!(last["usage"]["input_tokens"], 37);
    assert_eq!(last["usage"]["output_tokens"], large);
    assert_eq!(last["cost"]["source"], "reported");
    assert_eq!(
        usage.latest_request.as_ref().unwrap().output_tokens,
        Some(large)
    );
    let path = session.events_path().to_owned();
    session.close().await.unwrap();
    let (index, _) = kuku::session::TurnIndex::read(&path).unwrap();
    let turns = index.history_points("main", u64::MAX, 2);
    assert_eq!(turns.len(), 2);
    for turn in turns {
        let (_, summary) = index.summary_at(turn.event_id).unwrap();
        assert_eq!(summary.output_tokens, Some(large));
    }
    assert_eq!(
        Session::read_view(&path, "main").unwrap().snapshot.usage,
        usage
    );
    let reopened = Session::open(options).await.unwrap();
    assert_eq!(reopened.agent("main").unwrap().usage, usage);
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn eof_without_stream_end_interrupts_text_and_never_proposes_a_complete_write() {
    let text = ModelEvent::TextDelta {
        text: "partial".into(),
    };
    for chunks in [
        vec![text.clone()],
        vec![
            text.clone(),
            ModelEvent::StopReason {
                reason: ModelStopReason::EndTurn,
            },
        ],
        vec![
            text,
            ModelEvent::ToolCallStart {
                index: 0,
                id: "write".into(),
                name: "write_file".into(),
            },
            ModelEvent::ToolCallArgDelta {
                index: 0,
                fragment: json!({"path":"unexpected.txt","content":"x"}).to_string(),
            },
            ModelEvent::ToolCallStop { index: 0 },
        ],
    ] {
        let root = tempfile::tempdir().unwrap();
        let (mut options, _) = options(&root);
        options.permission_mode = kuku::permission::PermissionMode::Full;
        options.model_adapter = Some(Arc::new(FixedStream(chunks)));
        let session = Session::open(options).await.unwrap();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        let receipt = session.send(Input::new("input", "main", TASK)).unwrap();
        let InputOutcome::Interrupted { turn, .. } = wait(&session, &receipt).await else {
            panic!("premature EOF must interrupt the turn");
        };
        assert_one_settlement(&session, turn, "interrupted");
        let events = session.events(0, 128).unwrap();
        assert!(events.iter().any(|event| matches!(
            &event.payload, EventPayload::ModelError { kind, .. } if kind == "invalid_response"
        )));
        assert!(events.iter().any(|event| matches!(
            &event.payload, EventPayload::TurnInterrupted { partial_reply: Some(reply), .. }
                if reply.text == "partial"
        )));
        assert!(!events.iter().any(|event| matches!(
            event.payload,
            EventPayload::ModelResponse { .. } | EventPayload::ToolCall { .. }
        )));
        assert!(!root.path().join("unexpected.txt").try_exists().unwrap());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_single_cancel_before_cleanup_never_readmits_the_stopped_input() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let task = session
        .send(Input::new("task", "main", "Stop this task."))
        .unwrap();
    let (request, held) = next(&mut calls, "main").await;
    let turn = request.turn;
    let execution = session.agent("main").unwrap().execution_id.unwrap();
    let later = session
        .send(Input {
            timing: InputTiming::NextTurn,
            ..Input::new("later", "main", "Separate task.")
        })
        .unwrap();
    let stop = session
        .cancel_execution("cancel", "main", execution, kuku::StopRequester::User)
        .await
        .unwrap();
    assert!(held.is_closed());
    cut_before_settlement(session, turn, |event| {
        event.id == stop.event_id
            && matches!(&event.payload, EventPayload::Unknown(data)
            if data["record"]["operation"] == "agent_stopped"
                && data["record"]["mode"] == "cancel"
                && data["record"]["cleanup_pending"] == true)
    })
    .await;

    let recovered = Session::open(options.clone()).await.unwrap();
    assert!(recovered.active_executions().is_empty());
    assert_eq!(
        recovered.input_outcome(&task).unwrap(),
        InputOutcome::Stopped { turn }
    );
    assert_eq!(
        recovered.input_outcome(&later).unwrap(),
        InputOutcome::Queued
    );
    recovered.advance("main").unwrap();
    let (fresh, finish) = next(&mut calls, "main").await;
    assert!(fresh.turn > turn);
    finish.send(Reply::Text("Done.")).unwrap();
    assert_eq!(
        wait(&recovered, &later).await,
        completed(fresh.turn, "Done.")
    );
    recovered.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    assert_eq!(reopened.receipt("cancel").unwrap().as_ref(), Some(&stop));
    assert_eq!(
        reopened.input_outcome(&task).unwrap(),
        InputOutcome::Stopped { turn }
    );
    assert_one_settlement(&reopened, turn, "stopped");
    let events = reopened.events(0, 256).unwrap();
    let admissions = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(data) if data["record"]["operation"] == "inputs_accepted" => {
                Some(&data["record"]["receipt_ids"])
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        admissions,
        [&json!([task.event_id]), &json!([later.event_id])]
    );
    let cancellations = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::TurnCancelled {
                turn: id,
                stop_event_id,
                stop_source,
                ..
            } if *id == turn => Some((*stop_event_id, *stop_source)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        cancellations,
        [(Some(stop.event_id), kuku::StopSource::User)]
    );
    assert!(calls.try_recv().is_err());
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn a_cancelled_turn_with_an_admitted_reply_never_consumes_the_next_turn() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let task = session
        .send(Input::new("task", "main", "Choose a format."))
        .unwrap();
    let (request, ask) = next(&mut calls, "main").await;
    let turn = request.turn;
    ask.send(Reply::Batch(vec![(
        "format",
        "ask_user",
        json!({
            "question": "Which format?", "options": ["csv", "txt"], "required": true
        }),
    )]))
    .unwrap();
    let (_, draft) = next(&mut calls, "main").await;
    draft.send(Reply::Text("Draft.")).unwrap();
    assert_eq!(wait(&session, &task).await, InputOutcome::Waiting { turn });
    let question = session.agent("main").unwrap().questions.pop().unwrap();
    let answer = session
        .reply_question("answer", "main", &question.id, "txt")
        .unwrap();
    let (resumed, held) = next(&mut calls, "main").await;
    assert_eq!(resumed.turn, turn);
    let later = session
        .send(Input {
            timing: InputTiming::NextTurn,
            ..Input::new("later", "main", "Separate task.")
        })
        .unwrap();
    cut_before_settlement(session, turn, |event| {
        matches!(&event.payload,
            EventPayload::TurnCancelled { turn: id, .. } if *id == turn
        )
    })
    .await;
    assert!(held.is_closed());

    let recovered = Session::open(options.clone()).await.unwrap();
    assert!(recovered.active_executions().is_empty());
    assert_eq!(
        recovered.agent("main").unwrap().status,
        AgentStatus::Stopped
    );
    for receipt in [&task, &answer] {
        assert_eq!(
            recovered.input_outcome(receipt).unwrap(),
            InputOutcome::Stopped { turn }
        );
    }
    assert_eq!(
        recovered.input_outcome(&later).unwrap(),
        InputOutcome::Queued
    );
    assert_one_settlement(&recovered, turn, "stopped");
    recovered.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    reopened.advance("main").unwrap();
    let (fresh, finish) = next(&mut calls, "main").await;
    assert!(fresh.turn > turn);
    assert!(fresh.body.to_string().contains("Separate task."));
    finish.send(Reply::Text("Done.")).unwrap();
    assert_eq!(
        wait(&reopened, &later).await,
        completed(fresh.turn, "Done.")
    );
    assert_eq!(
        reopened.input_outcome(&answer).unwrap(),
        InputOutcome::Stopped { turn }
    );
    assert_one_settlement(&reopened, turn, "stopped");
    reopened.close().await.unwrap();
    assert!(calls.try_recv().is_err());
}

#[derive(Debug, Default)]
struct ReportFailure(Coordinator);

impl Harness for ReportFailure {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        if let Some(reply) = turn.inputs()?.get(1) {
            assert!(matches!(
                reply.input.source,
                InputSource::Result {
                    status: DelegationStatus::Failed,
                    ..
                }
            ));
            return Ok(Action::Deliver("Review failed.".into()));
        }
        self.0.next(turn)
    }
}

#[derive(Debug)]
struct FailAfterDraft;

impl Harness for FailAfterDraft {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        if turn.candidate.is_some() {
            return Err(kuku::Error::InvalidArgument("review failed".into()));
        }
        Ok(Action::Model)
    }
}

#[tokio::test]
async fn an_interrupted_assignment_reports_once_and_manual_retry_starts_a_new_turn() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let options = options.with_harness("main", Arc::new(ReportFailure::default()));
    let session = Session::open(
        options
            .clone()
            .with_harness("reviewer", Arc::new(FailAfterDraft)),
    )
    .await
    .unwrap();
    create_agents(&session);
    let task = session.send(Input::new("review", "main", TASK)).unwrap();
    let (review, reply) = next(&mut calls, "reviewer").await;
    let request = session
        .agent("reviewer")
        .unwrap()
        .assignment
        .unwrap()
        .request;
    let delegated = session.receipt(&request).unwrap().unwrap();
    let InputOutcome::Waiting { turn } = wait(&session, &task).await else {
        panic!("main must wait for review");
    };
    reply.send(Reply::Text("Draft.")).unwrap();
    assert_eq!(
        wait(&session, &delegated).await,
        InputOutcome::Interrupted {
            turn: review.turn,
            error: session.agent("reviewer").unwrap().last_error,
        }
    );
    cut_before_settlement(session, review.turn, |event| {
        matches!(&event.payload,
            EventPayload::TurnInterrupted { turn, .. } if *turn == review.turn
        )
    })
    .await;

    let options = options.with_harness("reviewer", Arc::new(DefaultHarness));
    let recovered = Session::open(options.clone()).await.unwrap();
    assert!(recovered.active_executions().is_empty());
    let outcome = recovered.input_outcome(&delegated).unwrap();
    assert!(
        matches!(&outcome, InputOutcome::Interrupted { turn, error: Some(message) }
        if *turn == review.turn && !message.is_empty())
    );
    let reports = recovered.pending_inputs("main").unwrap();
    assert_eq!(reports.len(), 1);
    assert!(matches!(&reports[0].input.source, InputSource::Result {
        request: id, status: DelegationStatus::Failed, ..
    } if id == &request));
    assert_one_settlement(&recovered, review.turn, "interrupted");
    recovered.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    assert_eq!(reopened.pending_inputs("main").unwrap(), reports);
    reopened.advance("main").unwrap();
    assert_eq!(
        wait(&reopened, &task).await,
        completed(turn, "Review failed.")
    );
    reopened.advance("reviewer").unwrap();
    let (retry, finish) = next(&mut calls, "reviewer").await;
    assert!(retry.turn > review.turn);
    finish.send(Reply::Text("Retry complete.")).unwrap();
    let reviewer = reopened.wait_for_agent("reviewer").await.unwrap();
    assert_eq!(
        reviewer.status,
        AgentStatus::Idle,
        "{:?}",
        reviewer.last_error
    );
    assert_eq!(reopened.input_outcome(&delegated).unwrap(), outcome);
    assert!(reopened.pending_inputs("main").unwrap().is_empty());
    assert_one_settlement(&reopened, review.turn, "interrupted");
    reopened.close().await.unwrap();
    assert!(calls.try_recv().is_err());
}
