use super::*;
use serde_json::json;

async fn ask(
    request: Call,
    calls: &mut mpsc::UnboundedReceiver<Call>,
    question: &str,
    required: bool,
) -> Call {
    request
        .response
        .send(Reply::Tool(
            "ask_user",
            json!({
                "question":question, "options":["local", "UTC"], "required":required,
            }),
        ))
        .unwrap();
    let next = next_call(calls).await;
    assert_eq!(request.request.turn, next.request.turn);
    let body = next.request.body.to_string();
    assert!(body.contains("pending") && body.contains("question:"));
    assert!(body.contains(if required {
        "Continue independent work now"
    } else {
        "Finish the current task without waiting"
    }));
    next
}

async fn pause_for_required_question(
    session: &Session,
    calls: &mut mpsc::UnboundedReceiver<Call>,
    agent: &str,
) -> kuku::QuestionRequest {
    session
        .send(Input::new(format!("task-{agent}"), agent, "prepare report"))
        .unwrap();
    let initial = next_call(calls).await;
    let progress = ask(initial, calls, "Which zone?", true).await;
    progress
        .response
        .send(Reply::Text("waiting for a choice"))
        .unwrap();
    let waiting = session.wait_for_agent(agent).await.unwrap();
    assert_eq!(
        waiting.status,
        AgentStatus::Waiting,
        "{:?}",
        waiting.last_error
    );
    assert!(waiting.turn_elapsed_ms.is_none());
    assert_eq!(waiting.questions.len(), 1);
    let question = waiting.questions.into_iter().next().unwrap();
    assert!(question.required);
    question
}

async fn reopen(
    root: &tempfile::TempDir,
    session: Session,
) -> (Session, mpsc::UnboundedReceiver<Call>) {
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some(session.id().into());
    let (model, calls) = mpsc::unbounded_channel();
    options.model_adapter = Some(Arc::new(Model(model)));
    options.authorizer = Arc::new(TrustedLocal);
    session.close().await.unwrap();
    (Session::open(options).await.unwrap(), calls)
}

#[tokio::test]
async fn closing_during_independent_work_retires_the_stopped_tasks_question_and_reply() {
    for answered in [false, true] {
        let (root, session, mut calls, _) = open_model().await;
        let task = session.send(Input::new("old", "main", "old task")).unwrap();
        let _busy = ask(next_call(&mut calls).await, &mut calls, "Which zone?", true).await;
        let question = session.agent("main").unwrap().questions.remove(0);
        let reply = answered.then(|| {
            session
                .reply_question("old-reply", "main", &question.id, "old-zone")
                .unwrap()
        });
        let (session, mut calls) = reopen(&root, session).await;
        assert_eq!(
            session.input_outcome(&task).unwrap(),
            kuku::InputOutcome::Stopped {
                turn: question.turn
            }
        );
        assert!(session.agent("main").unwrap().questions.is_empty());
        if let Some(reply) = reply {
            assert_eq!(
                session.input_outcome(&reply).unwrap(),
                kuku::InputOutcome::Withdrawn
            );
        }
        let fresh = session.send(Input::new("new", "main", "new task")).unwrap();
        let call = next_call(&mut calls).await;
        assert_ne!(call.request.turn, question.turn);
        assert!(!call.request.body.to_string().contains("old-zone"));
        call.response
            .send(Reply::Text("independent answer"))
            .unwrap();
        let done = session.wait_for_agent("main").await.unwrap();
        assert_eq!(done.status, AgentStatus::Idle);
        assert_eq!(
            session.input_outcome(&fresh).unwrap(),
            kuku::InputOutcome::Completed {
                turn: call.request.turn,
                output: Some("independent answer".into()),
            }
        );
        assert!(matches!(
            session.reply_question("late", "main", &question.id, "UTC"),
            Err(Error::QuestionRequestNotPending(_))
        ));
        assert!(calls.try_recv().is_err());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn cancelling_a_retry_retires_the_original_question_only_when_stopped() {
    let (root, session, mut calls, _) = open_model().await;
    session.send(Input::new("task", "main", "report")).unwrap();
    let busy = ask(next_call(&mut calls).await, &mut calls, "Which zone?", true).await;
    let question = session.agent("main").unwrap().questions.remove(0);
    busy.response
        .send(Reply::TemporaryFailure(ProviderFailureKind::InvalidRequest))
        .unwrap();
    ready(&session, AgentStatus::Interrupted).await;
    let (session, mut calls) = reopen(&root, session).await;
    session.advance("main").unwrap();
    let retry = next_call(&mut calls).await;
    assert_ne!(question.turn, retry.request.turn);
    retry.response.send(Reply::Text("waiting")).unwrap();
    let waiting = session.wait_for_agent("main").await.unwrap();
    assert!(matches!(
        session.foreground_wait("main").unwrap(),
        Some(kuku::ForegroundWait::Question { request, .. }) if request == question
    ));
    session
        .cancel_execution(
            "stop-retry",
            "main",
            waiting.execution_id.unwrap(),
            kuku::StopRequester::User,
        )
        .await
        .unwrap();
    let (session, _) = reopen(&root, session).await;
    assert!(session.agent("main").unwrap().questions.is_empty());
    assert!(matches!(
        session.reply_question("late", "main", &question.id, "UTC"),
        Err(Error::QuestionRequestNotPending(_))
    ));
    session.close().await.unwrap();
}

async fn ask_in_successive_tasks(
    session: &Session,
    calls: &mut mpsc::UnboundedReceiver<Call>,
) -> (kuku::AgentSnapshot, Call) {
    session
        .send(Input::new("one", "main", "first task"))
        .unwrap();
    let first = ask(next_call(calls).await, calls, "Later zone?", false).await;
    first.response.send(Reply::Text("delivered")).unwrap();
    session.wait_for_agent("main").await.unwrap();
    session
        .send(Input::new("two", "main", "second task"))
        .unwrap();
    let busy = ask(next_call(calls).await, calls, "Current zone?", true).await;
    (session.agent("main").unwrap(), busy)
}

#[tokio::test]
async fn history_jump_withdraws_only_answers_to_questions_after_the_selected_turn() {
    let (root, session, mut calls, _) = open_model().await;
    let (active, _busy) = ask_in_successive_tasks(&session, &mut calls).await;
    let old = &active.questions[0];
    let current = &active.questions[1];
    let point = session
        .history_points("main", current.turn, 1)
        .pop()
        .unwrap();
    assert_eq!(point.turn, old.turn);
    let keep = session
        .reply_question("keep", "main", &old.id, "earlier")
        .unwrap();
    let discard = session
        .reply_question("discard", "main", &current.id, "later")
        .unwrap();
    let (session, _) = reopen_in_flight(&root, session).await;
    assert_eq!(
        session.input_outcome(&discard).unwrap(),
        kuku::InputOutcome::Queued
    );
    session
        .jump_history("jump", "main", point.event_id)
        .unwrap();
    let (session, _) = reopen(&root, session).await;
    assert_eq!(
        session.input_outcome(&keep).unwrap(),
        kuku::InputOutcome::Queued
    );
    assert_eq!(
        session.input_outcome(&discard).unwrap(),
        kuku::InputOutcome::Withdrawn
    );
    assert_eq!(session.agent("main").unwrap().pending_inputs, 1);
    session.close().await.unwrap();
}

#[tokio::test]
async fn cancellation_preserves_earlier_optional_questions_and_admits_their_replies_once() {
    for answer_before_stop in [false, true] {
        let (root, session, mut calls, _) = open_model().await;
        let (active, _busy) = ask_in_successive_tasks(&session, &mut calls).await;
        let old = &active.questions[0];
        let current = &active.questions[1];
        let answer = |session: &Session| {
            session
                .reply_question("old-answer", "main", &old.id, "later-zone")
                .unwrap()
        };
        let queued = answer_before_stop.then(|| answer(&session));
        let cancelled = session
            .reply_question("current-answer", "main", &current.id, "current-zone")
            .unwrap();
        session
            .cancel_execution(
                "stop-second",
                "main",
                active.execution_id.unwrap(),
                kuku::StopRequester::User,
            )
            .await
            .unwrap();
        let check = |session: &Session| {
            let stopped = session.agent("main").unwrap();
            assert_eq!(stopped.status, AgentStatus::Stopped);
            assert_eq!(
                session.input_outcome(&cancelled).unwrap(),
                kuku::InputOutcome::Withdrawn
            );
            if let Some(receipt) = &queued {
                assert_eq!(
                    session.input_outcome(receipt).unwrap(),
                    kuku::InputOutcome::Queued
                );
                assert!(stopped.questions.is_empty());
            } else {
                assert_eq!(stopped.questions, std::slice::from_ref(old));
            }
        };
        check(&session);
        let (session, mut calls) = reopen(&root, session).await;
        check(&session);
        let receipt = answer(&session);
        if let Some(queued) = queued {
            assert_eq!(receipt, queued);
        }
        assert!(calls.try_recv().is_err());
        session.advance("main").unwrap();
        let feedback = next_call(&mut calls).await;
        let body = feedback.request.body.to_string();
        assert_eq!(body.matches("later-zone").count(), 1);
        assert!(!body.contains("current-zone"));
        feedback.response.send(Reply::Text("noted")).unwrap();
        assert_eq!(
            session.wait_for_agent("main").await.unwrap().status,
            AgentStatus::Idle
        );
        assert_eq!(answer(&session), receipt);
        assert_eq!(
            session.input_status("main", "old-answer").unwrap(),
            InputStatus::Accepted
        );
        assert_eq!(
            session
                .events(0, 256)
                .unwrap()
                .iter()
                .filter(|event| {
                    matches!(&event.payload, EventPayload::MessageUser {
                    source: InputSource::QuestionReply { request, turn, .. }, ..
                } if request == &old.id && *turn == old.turn)
                })
                .count(),
            1
        );
        assert!(calls.try_recv().is_err());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn interrupted_foreground_question_recovers_the_pending_result() {
    let (root, session, mut calls, _) = open_model().await;
    let question = pause_for_required_question(&session, &mut calls, "main").await;
    let events = session.events(0, 128).unwrap();
    let boundary = events
        .iter()
        .position(|e| {
            matches!(
                &e.payload, EventPayload::Unknown(value)
                    if value["record"]["operation"] == "question_requested"
            )
        })
        .unwrap();
    let results = |session: &Session| {
        session
            .events(0, 128)
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    model_content,
                    structured,
                    ..
                } if tool_call_id == question.tool_call_id => {
                    Some((status, model_content, structured))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let expected = results(&session);
    let [(status, content, Some(structured))] = expected.as_slice() else {
        panic!("expected a single question receipt");
    };
    assert_eq!(status, "ok");
    let receipt: serde_json::Value = serde_json::from_str(content).unwrap();
    assert_eq!(receipt["id"], question.id);
    assert_eq!(receipt["status"], "pending");
    assert_eq!(receipt["required"], true);
    assert_eq!(structured["required"], true);
    let (session, _) = reopen_through(&root, session, boundary + 1).await;
    assert_eq!(results(&session), expected);
    let (session, mut calls) = reopen(&root, session).await;
    assert_eq!(results(&session), expected);
    let agent = session.agent("main").unwrap();
    assert_eq!(agent.questions, std::slice::from_ref(&question));
    assert!(!agent.resume_blocked);
    session.advance("main").unwrap();
    let next = next_call(&mut calls).await;
    let resumed_turn = next.request.turn;
    assert!(
        next.request
            .body
            .to_string()
            .contains("Continue independent work now")
    );
    next.response.send(Reply::Text("waiting")).unwrap();
    let waiting = session.wait_for_agent("main").await.unwrap();
    assert_eq!(waiting.status, AgentStatus::Waiting);
    let Some(kuku::ForegroundWait::Question {
        request,
        execution_id,
    }) = session.foreground_wait("main").unwrap()
    else {
        panic!("the recovered question must be actionable");
    };
    assert_eq!(request, question);
    assert_eq!(Some(execution_id), waiting.execution_id);
    session
        .reply_question("answer", "main", &request.id, "UTC")
        .unwrap();
    let next = next_call(&mut calls).await;
    assert_eq!(next.request.turn, resumed_turn);
    assert!(next.request.body.to_string().contains(&question.id));
    next.response.send(Reply::Text("done")).unwrap();
    assert_eq!(
        session.wait_for_agent("main").await.unwrap().status,
        AgentStatus::Idle
    );
    assert_eq!(results(&session), expected);
    let events = session.events(0, 128).unwrap();
    let mut messages = events.iter().filter_map(|event| match &event.payload {
        EventPayload::MessageUser {
            turn, source, text, ..
        } => Some((*turn, source, text.as_str())),
        _ => None,
    });
    assert!(
        matches!(messages.next(), Some((turn, InputSource::User, "prepare report"))
        if turn == question.turn)
    );
    assert!(matches!(messages.next(), Some((
        turn, InputSource::QuestionReply { request, turn: asked, required: true, .. }, "UTC"
    )) if turn == resumed_turn && *asked == question.turn && request == &question.id));
    assert!(messages.next().is_none());
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[cfg(feature = "test_support")]
#[tokio::test]
async fn immediate_reply_before_paused_worker_exit_settles_once_without_a_live_observer() {
    use kuku::InputOutcome;

    for disconnect in [false, true] {
        let (_root, session, mut calls, _) = open_model().await;
        let task = session
            .send(Input::new("task", "main", "prepare report"))
            .unwrap();
        let observer = disconnect.then(|| session.observe(task.event_id));
        let initial = next_call(&mut calls).await;
        let turn = initial.request.turn;
        let progress = ask(initial, &mut calls, "Which zone?", true).await;
        let original = session.agent("main").unwrap().execution_id.unwrap();

        // Bind this waiter to the old worker before the reply can replace it.
        let mut old_worker = tokio_test::task::spawn(session.wait_for_agent("main"));
        assert!(old_worker.poll().is_pending());
        let paused = kuku::test_support::pause_next_question_exit(session.events_path());
        progress.response.send(Reply::Text("waiting")).unwrap();
        let release = tokio::time::timeout(WAIT, paused)
            .await
            .expect("worker did not reach the committed question wait")
            .unwrap();
        let (waiting, cursor) = session.agent_with_cursor("main").unwrap();
        assert!(session.active_executions().is_empty());
        assert_eq!(
            session.input_outcome(&task).unwrap(),
            InputOutcome::Waiting { turn }
        );
        if let Some(mut observer) = observer {
            // Disconnect after catching up through the wait, before answering.
            while observer.cursor() < cursor {
                assert!(matches!(
                    observer.try_next().unwrap(),
                    Some(Observation::Committed(_))
                ));
            }
        }

        let reply = session
            .reply_question("answer", "main", &waiting.questions[0].id, "custom-zone")
            .unwrap();
        let resumed = next_call(&mut calls).await;
        let execution = session.agent("main").unwrap().execution_id.unwrap();
        assert_ne!(execution, original);
        assert_eq!(resumed.request.turn, turn);
        let body = resumed.request.body.to_string();
        assert_eq!(body.matches("custom-zone").count(), 1);

        // Keep the resumed model call in flight until the stale worker has exited.
        release.send(()).unwrap();
        old_worker.await.unwrap();
        assert_eq!(
            session.active_executions(),
            [("main".to_owned(), execution)]
        );
        assert_eq!(
            session.input_outcome(&reply).unwrap(),
            InputOutcome::Accepted { turn }
        );
        resumed.response.send(Reply::Text("finished")).unwrap();
        let done = session.wait_for_agent("main").await.unwrap();
        assert_eq!(done.status, AgentStatus::Idle);
        assert!(done.questions.is_empty());
        for receipt in [&task, &reply] {
            assert_eq!(
                session.input_outcome(receipt).unwrap(),
                InputOutcome::Completed {
                    turn,
                    output: Some("finished".into()),
                }
            );
        }
        session.close().await.unwrap();
        assert!(calls.try_recv().is_err());

        let mut admissions = Vec::new();
        let mut settlements = Vec::new();
        for event in session.events(0, 128).unwrap() {
            if let EventPayload::Unknown(value) = &event.payload {
                let record = &value["record"];
                match record["operation"].as_str() {
                    Some("inputs_accepted") => admissions.push(record["receipt_ids"].clone()),
                    Some("turn_settled") => {
                        assert_eq!(event.payload.completed_turn(), Some(("main", turn)));
                        assert_eq!(record["output"], "finished");
                        assert_eq!(session.turn_summary_at(event.id).unwrap().0, turn);
                        settlements.push(event.id);
                    }
                    _ => {}
                }
            }
        }
        assert_eq!(
            admissions,
            [json!([task.event_id]), json!([reply.event_id])]
        );
        assert_eq!(
            settlements,
            [session.history_points("main", u64::MAX, 1)[0].event_id]
        );
    }
}

#[tokio::test]
async fn wait_releases_capacity_and_resumes_only_the_matching_turn_once() {
    let (root, session, mut calls, _) = open_authorized(
        Arc::new(TrustedLocal),
        kuku::RuntimeLimits {
            max_model_requests: 1,
            ..Default::default()
        },
    )
    .await;
    session
        .create_agent("create-other", "other", AgentConfig::default())
        .unwrap();
    let main = pause_for_required_question(&session, &mut calls, "main").await;
    let other = pause_for_required_question(&session, &mut calls, "other").await;
    assert!(calls.try_recv().is_err());
    let (session, mut calls) = reopen(&root, session).await;
    // Explicit advancement after reopen cannot select the recommended option.
    session.advance("main").unwrap();
    let waiting = session.agent("main").unwrap();
    assert_eq!(waiting.status, AgentStatus::Waiting);
    assert_eq!(waiting.questions, std::slice::from_ref(&main));
    assert_eq!(waiting.pending_inputs, 0);
    assert!(session.pending_wakes().is_empty());
    assert!(session.active_executions().is_empty());
    assert!(calls.try_recv().is_err());
    assert!(matches!(
        session.reply_question("blank", "main", &main.id, "  "),
        Err(Error::InvalidArgument(_))
    ));
    assert!(
        session
            .reply_question("wrong-agent", "main", &other.id, "oops")
            .is_err()
    );
    for question in [other, main] {
        let agent = &question.agent;
        let command = format!("answer-{agent}");
        let mut observer = session.observe(0);
        let receipt = session
            .reply_question(&command, agent, &question.id, "custom-zone")
            .unwrap();
        assert_eq!(
            receipt,
            session
                .reply_question(&command, agent, &question.id, "custom-zone")
                .unwrap()
        );
        assert!(
            session
                .reply_question("second-client", agent, &question.id, "stale")
                .is_err()
        );
        let answer = next_call(&mut calls).await;
        assert_eq!(answer.request.agent, *agent);
        assert_eq!(answer.request.turn, question.turn);
        assert_eq!(
            answer
                .request
                .body
                .to_string()
                .matches("custom-zone")
                .count(),
            1
        );
        answer.response.send(Reply::Text("finished")).unwrap();
        let done = session.wait_for_agent(agent).await.unwrap();
        assert_eq!(done.status, AgentStatus::Idle);
        assert_eq!(done.turn, Some(question.turn));
        assert!(done.questions.is_empty());
        assert_eq!(session.turn_number(agent, question.turn), Some(1));
        let mut completions = 0;
        while let Some(observation) = observer.try_next().unwrap() {
            if let Observation::Live { event, .. } = observation
                && let kuku::UiEvent::Done { output } = *event
            {
                completions += 1;
                assert_eq!(output.turn, question.turn);
                assert_eq!(output.model_request_count, 3);
                assert_eq!(
                    output.tool_summary,
                    kuku::ToolSummary {
                        total_calls: 1,
                        names: vec!["ask_user".into()],
                        rounds: 1,
                        ..Default::default()
                    }
                );
                assert_eq!(
                    output.usage,
                    Some(kuku::ProviderUsage {
                        input_tokens: Some(300),
                        output_tokens: Some(60),
                        cache_read_input_tokens: Some(90),
                        cache_creation_input_tokens: Some(15),
                    })
                );
            }
        }
        assert_eq!(completions, 1);
        assert_eq!(
            receipt,
            session
                .reply_question(&command, agent, &question.id, "custom-zone")
                .unwrap()
        );
    }
    let events = session.events(0, 512).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::TurnStarted { .. }))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.payload.completed_turn().is_some())
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                &e.payload,
                EventPayload::MessageUser {
                    source: InputSource::QuestionReply { .. },
                    ..
                }
            ))
            .count(),
        2
    );
    session
        .send(Input::new("identical", "main", "custom-zone"))
        .unwrap();
    let ordinary = next_call(&mut calls).await;
    assert_eq!(
        ordinary
            .request
            .body
            .to_string()
            .matches("custom-zone")
            .count(),
        2
    );
    ordinary
        .response
        .send(Reply::Text("ordinary message"))
        .unwrap();
    assert_eq!(
        session.wait_for_agent("main").await.unwrap().status,
        AgentStatus::Idle
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn required_answer_after_independent_work_precedes_final_delivery() {
    let (_root, session, mut calls, tool) = open_model().await;
    session
        .send(Input::new("start", "main", "prepare report"))
        .unwrap();
    let initial = next_call(&mut calls).await;
    let progress = ask(initial, &mut calls, "Which zone?", true).await;
    progress
        .response
        .send(Reply::Tools(vec!["independent".into()]))
        .unwrap();
    tokio::time::timeout(WAIT, tool.started.notified())
        .await
        .unwrap();
    let active = session.agent("main").unwrap();
    assert_eq!(active.status, AgentStatus::Running);
    let q = &active.questions[0];
    tool.finished.notify_one();
    let before = next_call(&mut calls).await;
    assert!(
        before
            .request
            .body
            .to_string()
            .contains("held tool finished")
    );
    session
        .reply_question("answer", "main", &q.id, "Tokyo")
        .unwrap();
    before
        .response
        .send(Reply::Text("awaiting decision"))
        .unwrap();
    let after = next_call(&mut calls).await;
    assert_eq!(after.request.turn, q.turn);
    assert_eq!(after.request.body.to_string().matches("Tokyo").count(), 1);
    after.response.send(Reply::Text("done")).unwrap();
    assert_eq!(
        session.wait_for_agent("main").await.unwrap().turn,
        Some(q.turn)
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn withdrawing_steering_before_admission_preserves_the_question_wait() {
    let (_root, session, mut calls, _) = open_model().await;
    let question = pause_for_required_question(&session, &mut calls, "main").await;

    // No await between scheduling the worker and withdrawing its only input.
    let steering = session
        .send(Input::new("steer", "main", "also check the build number"))
        .unwrap();
    assert_eq!(session.agent("main").unwrap().status, AgentStatus::Running);
    let withdrawn = session
        .withdraw_input("undo", "main", &steering.command_id)
        .unwrap();
    assert_eq!(withdrawn.status, InputStatus::Withdrawn);
    let waiting = tokio::select! {
        result = session.wait_for_agent("main") => result.unwrap(),
        _ = calls.recv() => panic!("withdrawn steering caused an empty model request"),
    };
    assert_eq!(waiting.status, AgentStatus::Waiting);
    assert_eq!(waiting.turn, Some(question.turn));
    assert_eq!(waiting.questions, std::slice::from_ref(&question));
    assert!(session.active_executions().is_empty());

    session
        .reply_question("answer", "main", &question.id, "Tokyo")
        .unwrap();
    let resumed = next_call(&mut calls).await;
    assert_eq!(resumed.request.turn, question.turn);
    let body = resumed.request.body.to_string();
    assert_eq!(body.matches("Tokyo").count(), 1);
    assert!(!body.contains("also check the build number"));
    resumed.response.send(Reply::Text("finished")).unwrap();
    let done = session.wait_for_agent("main").await.unwrap();
    assert_eq!(done.status, AgentStatus::Idle);
    assert_eq!(done.turn, Some(question.turn));
    assert!(done.questions.is_empty());
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn unrelated_steering_keeps_the_question_open_until_stop() {
    let (_root, session, mut calls, _) = open_model().await;
    let q = pause_for_required_question(&session, &mut calls, "main").await;
    let Some(kuku::ForegroundWait::Question { execution_id, .. }) =
        session.foreground_wait("main").unwrap()
    else {
        panic!("missing initial form");
    };
    session
        .send(Input::new("note", "main", "also read the build number"))
        .unwrap();
    let independent = next_call(&mut calls).await;
    assert_eq!(independent.request.turn, q.turn);
    assert!(
        independent
            .request
            .body
            .to_string()
            .contains("also read the build number")
    );
    independent.response.send(Reply::Text("build 10")).unwrap();
    let waiting = session.wait_for_agent("main").await.unwrap();
    assert_eq!(waiting.status, AgentStatus::Waiting);
    // The same question is still open, but a late decline belongs to its old execution.
    assert!(matches!(
        session
            .cancel_execution("stale", "main", execution_id, kuku::StopRequester::User)
            .await,
        Err(Error::ExecutionNotActive(_))
    ));
    assert!(matches!(
        session.foreground_wait("main").unwrap(),
        Some(kuku::ForegroundWait::Question { request, execution_id })
            if request == q && Some(execution_id) == waiting.execution_id
    ));
    session
        .cancel_execution(
            "stop",
            "main",
            waiting.execution_id.unwrap(),
            kuku::StopRequester::User,
        )
        .await
        .unwrap();
    assert!(
        session
            .reply_question("answer", "main", &q.id, "Tokyo")
            .is_err()
    );
    assert_eq!(session.agent("main").unwrap().status, AgentStatus::Stopped);
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn late_optional_answer_never_reopens_delivery_or_resolves_a_new_assignment() {
    let (root, session, mut calls, _) = open_model().await;
    let (parent, worker) = start_delegation(&session, &mut calls).await;
    parent
        .response
        .send(Reply::Text("waiting for the build"))
        .unwrap();
    let first = ask(worker, &mut calls, "Language for later reports?", false).await;
    first.response.send(Reply::Text("build 42")).unwrap();
    let result = next_call(&mut calls).await;
    assert_eq!(result.request.agent, "main");
    assert!(result.request.body.to_string().contains("build 42"));
    result.response.send(Reply::Text("delivered")).unwrap();
    session.wait_for_agent("main").await.unwrap();
    let done = session.wait_for_agent("worker").await.unwrap();
    assert_eq!(done.status, AgentStatus::Idle);
    assert!(done.assignment.is_none());
    let old = &done.questions[0];
    assert!(!old.required);
    let (session, mut calls) = reopen(&root, session).await;
    assert_eq!(
        session.agent("worker").unwrap().questions,
        std::slice::from_ref(old)
    );
    session
        .send(Input::new("more", "main", "second assignment"))
        .unwrap();
    let (parent, worker) = delegate_pair(
        next_call(&mut calls).await,
        &mut calls,
        json!({"to":"worker","task":"prepare the new report"}),
    )
    .await;
    parent.response.send(Reply::Text("waiting again")).unwrap();
    let second = ask(worker, &mut calls, "Zone for this report?", true).await;
    second
        .response
        .send(Reply::Text("waiting for zone"))
        .unwrap();
    let waiting = session.wait_for_agent("worker").await.unwrap();
    assert_eq!(waiting.status, AgentStatus::Waiting);
    let current = &waiting.questions[1];
    assert!(matches!(
        session.foreground_wait("worker").unwrap(),
        Some(kuku::ForegroundWait::Question { request, .. }) if &request == current
    ));
    session
        .reply_question("old", "worker", &old.id, "English")
        .unwrap();
    let late = next_call(&mut calls).await;
    assert_eq!(late.request.agent, "worker");
    assert_eq!(late.request.turn, current.turn);
    let body = late.request.body.to_string();
    assert!(
        body.contains("English")
            && body.contains(&old.id)
            && body.contains("Language for later reports?")
    );
    late.response
        .send(Reply::Text("still waiting for zone"))
        .unwrap();
    let pending = session.wait_for_agent("worker").await.unwrap();
    assert_eq!(pending.status, AgentStatus::Waiting);
    assert_eq!(pending.assignment, waiting.assignment);
    assert_eq!(pending.questions, std::slice::from_ref(current));
    assert!(calls.try_recv().is_err());
    session
        .reply_question("new", "worker", &current.id, "Tokyo")
        .unwrap();
    let full = next_call(&mut calls).await;
    assert_eq!(full.request.turn, current.turn);
    full.response.send(Reply::Text("Tokyo report")).unwrap();
    let delivered = next_call(&mut calls).await;
    assert!(delivered.request.body.to_string().contains("Tokyo report"));
    delivered.response.send(Reply::Text("finished")).unwrap();
    session.wait_for_agent("main").await.unwrap();
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn optional_reply_wakes_the_original_idle_worker_only_once() {
    let (root, session, mut calls, _) = open_model().await;
    let (parent, worker) = start_delegation(&session, &mut calls).await;
    parent.response.send(Reply::Text("checking")).unwrap();
    let first = ask(worker, &mut calls, "Next report language?", false).await;
    first.response.send(Reply::Text("build 42")).unwrap();
    let delivery = next_call(&mut calls).await;
    delivery.response.send(Reply::Text("delivered")).unwrap();
    session.wait_for_agent("main").await.unwrap();
    let worker = session.wait_for_agent("worker").await.unwrap();
    let old = &worker.questions[0];
    assert_eq!(worker.last_output.as_deref(), Some("build 42"));
    let (session, mut calls) = reopen(&root, session).await;
    assert_eq!(session.agent("worker").unwrap().status, AgentStatus::Idle);
    assert!(calls.try_recv().is_err());
    let receipt = session
        .reply_question("late", "worker", &old.id, "in English")
        .unwrap();
    let late = next_call(&mut calls).await;
    assert_eq!(late.request.agent, "worker");
    assert_ne!(late.request.turn, old.turn);
    assert_eq!(
        late.request.body.to_string().matches("in English").count(),
        1
    );
    late.response.send(Reply::Text("noted")).unwrap();
    let worker = session.wait_for_agent("worker").await.unwrap();
    assert!(worker.questions.is_empty() && worker.assignment.is_none());
    assert_eq!(
        receipt,
        session
            .reply_question("late", "worker", &old.id, "in English")
            .unwrap()
    );
    let parent = session.agent("main").unwrap();
    assert_eq!(parent.last_output.as_deref(), Some("delivered"));
    assert_eq!(parent.pending_inputs, 0);
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_clients_racing_to_answer_commit_exactly_one_reply() {
    let (_root, session, mut calls, _) = open_model().await;
    let q = pause_for_required_question(&session, &mut calls, "main").await;
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let mut competitors = tokio::task::JoinSet::new();
    for command in ["client-one", "client-two"] {
        let session = session.clone();
        let barrier = barrier.clone();
        let request = q.id.clone();
        competitors.spawn(async move {
            barrier.wait().await;
            match session.reply_question(command, "main", &request, command) {
                Ok(_) => Some(command),
                Err(Error::QuestionRequestNotPending(_)) => None,
                other => panic!("unexpected response: {other:?}"),
            }
        });
    }
    let mut winners = Vec::new();
    while let Some(result) = competitors.join_next().await {
        winners.extend(result.unwrap());
    }
    assert_eq!(winners.len(), 1);
    let resume = next_call(&mut calls).await;
    assert_eq!(resume.request.turn, q.turn);
    assert_eq!(
        resume.request.body.to_string().matches(winners[0]).count(),
        1
    );
    resume.response.send(Reply::Text("done")).unwrap();
    session.wait_for_agent("main").await.unwrap();
    assert!(calls.try_recv().is_err());
    let events = session.events(0, 512).unwrap();
    let replies = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::MessageUser {
                source:
                    InputSource::QuestionReply {
                        request,
                        required: true,
                        ..
                    },
                text,
                ..
            } if request == &q.id => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(replies, winners);
    session.close().await.unwrap();
}

#[tokio::test]
async fn malformed_questions_never_create_a_wait() {
    for args in [
        json!({"question":"missing required","options":["yes"]}),
        json!({"question":"missing options","required":true}),
        json!({"options":["yes"],"required":false}),
        json!({"question":"wrong type","options":["yes"],"required":"false"}),
        json!({"question":"null","options":["yes"],"required":null}),
        json!({"question":"unknown field","options":["yes"],"required":true,"extra":1}),
        json!({"question":"  ","options":["yes"],"required":true}),
        json!({"question":"empty","options":[],"required":true}),
        json!({"question":"too many","options":["1","2","3","4","5"],"required":false}),
        json!({"question":"blank","options":["  "],"required":false}),
    ] {
        let (_root, session, mut calls, _) = open_model().await;
        session.send(Input::new("start", "main", "report")).unwrap();
        next_call(&mut calls)
            .await
            .response
            .send(Reply::Tool("ask_user", args))
            .unwrap();
        let retry = next_call(&mut calls).await;
        assert!(session.events(0, 128).unwrap().iter().any(|e| matches!(
            &e.payload,
            EventPayload::ToolResult { tool_call_id, status, .. }
                if tool_call_id == "assignment" && status == "error"
        )));
        assert!(session.agent("main").unwrap().questions.is_empty());
        retry.response.send(Reply::Text("done")).unwrap();
        let done = session.wait_for_agent("main").await.unwrap();
        assert_eq!(done.status, AgentStatus::Idle);
        assert!(done.questions.is_empty());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn optional_reply_during_final_request_keeps_the_delegated_result_and_stats() {
    for second_assignment in [false, true] {
        let (root, session, mut calls, _) = open_model().await;
        let (parent, worker) = start_delegation(&session, &mut calls).await;
        parent.response.send(Reply::Text("checking")).unwrap();
        let build = ask(worker, &mut calls, "Future report language?", false).await;
        let question = session.agent("worker").unwrap().questions.remove(0);
        let worker = if second_assignment {
            build.response.send(Reply::Text("build 42")).unwrap();
            let delivery = next_call(&mut calls).await;
            delivery.response.send(Reply::Text("delivered")).unwrap();
            session.wait_for_agent("main").await.unwrap();
            session
                .send(Input::new("more", "main", "find timezone"))
                .unwrap();
            let (parent, worker) = delegate_pair(
                next_call(&mut calls).await,
                &mut calls,
                json!({"to":"worker","task":"return timezone"}),
            )
            .await;
            parent.response.send(Reply::Text("checking zone")).unwrap();
            worker
        } else {
            build
        };

        let assignment_turn = worker.request.turn;
        let receipt = session
            .reply_question("feedback", "worker", &question.id, "use Chinese")
            .unwrap();
        worker
            .response
            .send(Reply::Text("Time zone is Tokyo"))
            .unwrap();
        // The parent can receive its result before or after the worker wakes
        // for the optional answer, but those requests cannot share a Turn.
        let a = next_call(&mut calls).await;
        let b = next_call(&mut calls).await;
        let (delivery, feedback) = if a.request.agent == "main" {
            (a, b)
        } else {
            (b, a)
        };
        assert_eq!(delivery.request.agent, "main");
        assert_eq!(feedback.request.agent, "worker");
        assert_ne!(feedback.request.turn, assignment_turn);
        let result = delivery.request.body.to_string();
        assert!(result.contains("Time zone is Tokyo"));
        assert!(!result.contains("use Chinese"));
        assert_eq!(
            feedback
                .request
                .body
                .to_string()
                .matches("use Chinese")
                .count(),
            1
        );
        assert!(session.agent("worker").unwrap().assignment.is_none());
        delivery
            .response
            .send(Reply::Text("Tokyo delivered"))
            .unwrap();
        feedback
            .response
            .send(Reply::Text("Language preference noted"))
            .unwrap();
        session.wait_for_agent("main").await.unwrap();
        session.wait_for_agent("worker").await.unwrap();

        let (session, mut calls) = reopen(&root, session).await;
        assert_eq!(
            receipt,
            session
                .reply_question("feedback", "worker", &question.id, "use Chinese")
                .unwrap()
        );
        let points = session.history_points("worker", u64::MAX, 10);
        assert_eq!(points.len(), if second_assignment { 3 } else { 2 });
        assert_eq!(points[0].turn, feedback.request.turn);
        assert_eq!(points[1].turn, assignment_turn);
        for point in &points {
            let (turn, summary) = session.turn_summary_at(point.event_id).unwrap();
            assert_eq!(turn, point.turn);
            assert_eq!(summary.tool_calls, u64::from(turn == question.turn));
        }
        let events = session.events(0, 512).unwrap();
        let answers = events.iter().filter(|event| {
            matches!(&event.payload,
            EventPayload::MessageUser {source: InputSource::QuestionReply {
                request, turn, required: false, ..
            }, ..} if *request == question.id && *turn == question.turn)
        });
        assert_eq!(answers.count(), 1);
        assert!(
            session
                .agent("main")
                .unwrap()
                .pending_delegations
                .is_empty()
        );
        assert_eq!(session.agent("main").unwrap().pending_inputs, 0);
        assert!(calls.try_recv().is_err());
        session.close().await.unwrap();
    }
}
