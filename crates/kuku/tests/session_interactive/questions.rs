use super::*;
use serde_json::json;

async fn ask(
    request: Call,
    calls: &mut mpsc::UnboundedReceiver<Call>,
    question: &str,
    policy: &str,
) -> Call {
    request
        .response
        .send(Reply::Tool(
            "ask_user",
            json!({
                "question":question, "options":["local", "UTC"], "if_unanswered":policy,
            }),
        ))
        .unwrap();
    let next = next_call(calls).await;
    assert_eq!(request.request.turn, next.request.turn);
    let body = next.request.body.to_string();
    assert!(body.contains("pending") && body.contains("question:"));
    assert!(body.contains(if policy == "skip" {
        "Finish the current task without waiting"
    } else {
        "Continue independent work now"
    }));
    next
}

async fn pause(
    session: &Session,
    calls: &mut mpsc::UnboundedReceiver<Call>,
    agent: &str,
    policy: &str,
) -> kuku::QuestionRequest {
    session
        .send(Input::new(format!("task-{agent}"), agent, "prepare report"))
        .unwrap();
    let initial = next_call(calls).await;
    let progress = ask(initial, calls, "Which zone?", policy).await;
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
    waiting.questions.into_iter().next().unwrap()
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
async fn interrupted_foreground_question_recovers_the_pending_result() {
    let (root, session, mut calls, _) = open_model().await;
    let question = pause(&session, &mut calls, "main", "wait").await;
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
    assert_eq!(expected.len(), 1);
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
        turn, InputSource::QuestionReply { request, turn: asked, .. }, "UTC"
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
        let progress = ask(initial, &mut calls, "Which zone?", "wait").await;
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
        for receipt in [task, reply] {
            assert_eq!(
                session.input_outcome(&receipt).unwrap(),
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
                    Some("inputs_accepted") => admissions.push(record["input_ids"].clone()),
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
        assert_eq!(admissions, [json!(["task"]), json!(["answer"])]);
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
    let main = pause(&session, &mut calls, "main", "wait").await;
    assert_eq!(main.deadline_ms, None);
    assert!(!session.expire_question("main", &main.id, u64::MAX).unwrap());
    assert!(session.question_deadlines().is_empty());
    let other = pause(&session, &mut calls, "other", "wait").await;
    assert!(calls.try_recv().is_err());
    let (session, mut calls) = reopen(&root, session).await;
    assert_eq!(
        session.agent("main").unwrap().questions,
        std::slice::from_ref(&main)
    );
    assert!(calls.try_recv().is_err());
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
async fn use_first_extends_once_and_commits_an_assumption_across_reopen() {
    let (root, session, mut calls, _) = open_model().await;
    let question = pause(&session, &mut calls, "main", "use_first").await;
    let due = question.deadline_ms.unwrap();
    assert!(
        !session
            .expire_question("main", &question.id, due - 1)
            .unwrap()
    );
    let receipt = session
        .extend_question("typing", "main", &question.id, due - 1)
        .unwrap();
    assert_eq!(
        receipt,
        session
            .extend_question("typing", "main", &question.id, due + 1)
            .unwrap()
    );
    assert!(
        session
            .extend_question("more-typing", "main", &question.id, due)
            .is_err()
    );
    let (session, mut calls) = reopen(&root, session).await;
    assert_eq!(
        session.question_deadlines(),
        [("main".to_string(), question.id.clone(), due + 30_000)]
    );
    assert!(session.agent("main").unwrap().questions[0].extended);
    assert!(
        !session
            .expire_question("main", &question.id, due + 29_999)
            .unwrap()
    );
    assert!(
        session
            .expire_question("main", &question.id, due + 30_000)
            .unwrap()
    );
    assert!(
        !session
            .expire_question("main", &question.id, u64::MAX)
            .unwrap()
    );
    assert!(
        session
            .reply_question("too-late", "main", &question.id, "UTC")
            .is_err()
    );
    let resume = next_call(&mut calls).await;
    assert_eq!(resume.request.turn, question.turn);
    assert!(
        resume
            .request
            .body
            .to_string()
            .contains("</kuku_question_default>")
    );
    resume.response.send(Reply::Text("assumed local")).unwrap();
    let done = session.wait_for_agent("main").await.unwrap();
    assert_eq!(done.status, AgentStatus::Idle);
    let events = session.events(0, 512).unwrap();
    assert!(events.iter().any(|e|matches!(&e.payload,EventPayload::MessageUser{source:InputSource::QuestionDefault{request,..},text,..} if request==&question.id && text=="local")));
    assert!(!events.iter().any(|e| matches!(
        &e.payload,
        EventPayload::MessageUser {
            source: InputSource::QuestionReply { .. },
            ..
        }
    )));
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn answer_during_independent_work_beats_timer_and_final_text() {
    let (_root, session, mut calls, tool) = open_model().await;
    session
        .send(Input::new("start", "main", "prepare report"))
        .unwrap();
    let initial = next_call(&mut calls).await;
    let progress = ask(initial, &mut calls, "Which zone?", "use_first").await;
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
    assert!(!session.expire_question("main", &q.id, u64::MAX).unwrap());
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
    let question = pause(&session, &mut calls, "main", "wait").await;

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
async fn unrelated_steering_keeps_wait_open_and_stop_revokes_its_timer() {
    let (_root, session, mut calls, _) = open_model().await;
    let q = pause(&session, &mut calls, "main", "use_first").await;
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
    assert!(!session.expire_question("main", &q.id, u64::MAX).unwrap());
    assert!(session.extend_question("typing", "main", &q.id, 0).is_err());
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
    let first = ask(worker, &mut calls, "Language for later reports?", "skip").await;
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
    assert!(
        !session
            .expire_question("worker", &old.id, u64::MAX)
            .unwrap()
    );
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
    let second = ask(worker, &mut calls, "Zone for this report?", "wait").await;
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
    let first = ask(worker, &mut calls, "Next report language?", "skip").await;
    first.response.send(Reply::Text("build 42")).unwrap();
    let delivery = next_call(&mut calls).await;
    delivery.response.send(Reply::Text("delivered")).unwrap();
    session.wait_for_agent("main").await.unwrap();
    let worker = session.wait_for_agent("worker").await.unwrap();
    let old = &worker.questions[0];
    assert_eq!(worker.last_output.as_deref(), Some("build 42"));
    let (session, mut calls) = reopen(&root, session).await;
    assert_eq!(session.agent("worker").unwrap().status, AgentStatus::Idle);
    assert!(session.question_deadlines().is_empty());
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

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn two_clients_racing_a_timer_commit_exactly_one_resolution() {
    let (_root, session, mut calls, _) = open_model().await;
    let q = pause(&session, &mut calls, "main", "use_first").await;
    let barrier = Arc::new(tokio::sync::Barrier::new(3));
    let mut competitors = tokio::task::JoinSet::new();
    for command in ["one", "two", "timer"] {
        let session = session.clone();
        let barrier = barrier.clone();
        let request = q.id.clone();
        competitors.spawn(async move {
            barrier.wait().await;
            if command == "timer" {
                session.expire_question("main", &request, u64::MAX).unwrap()
            } else {
                match session.reply_question(command, "main", &request, command) {
                    Ok(_) => true,
                    Err(Error::QuestionRequestNotPending(_)) => false,
                    other => panic!("unexpected response: {other:?}"),
                }
            }
        });
    }
    let mut wins = 0;
    while let Some(result) = competitors.join_next().await {
        wins += usize::from(result.unwrap());
    }
    assert_eq!(wins, 1);
    let resume = next_call(&mut calls).await;
    assert_eq!(resume.request.turn, q.turn);
    resume.response.send(Reply::Text("done")).unwrap();
    session.wait_for_agent("main").await.unwrap();
    assert!(calls.try_recv().is_err());
    let events = session.events(0, 512).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                &e.payload,
                EventPayload::MessageUser {
                    source: InputSource::QuestionReply { .. } | InputSource::QuestionDefault { .. },
                    ..
                }
            ))
            .count(),
        1
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn malformed_questions_never_create_a_wait() {
    for args in [
        json!({"question":"no policy","options":["yes"]}),
        json!({"question":"empty","options":[],"if_unanswered":"wait"}),
        json!({"question":"too many","options":["1","2","3","4","5"],"if_unanswered":"skip"}),
        json!({"question":"blank","options":["  "],"if_unanswered":"use_first"}),
        json!({"question":"unknown","options":["yes"],"if_unanswered":"default"}),
    ] {
        let (_root, session, mut calls, _) = open_model().await;
        session.send(Input::new("start", "main", "report")).unwrap();
        next_call(&mut calls)
            .await
            .response
            .send(Reply::Tool("ask_user", args))
            .unwrap();
        let retry = next_call(&mut calls).await;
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
        let build = ask(worker, &mut calls, "Future report language?", "skip").await;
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
                request, turn, if_unanswered: kuku::IfUnanswered::Skip, ..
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
