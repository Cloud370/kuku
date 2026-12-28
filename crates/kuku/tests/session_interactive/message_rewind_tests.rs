use super::{Model, Reply, next_call, ready};
use kuku::event::{EventPayload, EventStore};
use kuku::{
    AgentConfig, AgentStatus, Input, InputStatus, ProviderFailureKind, Session, SessionOptions,
};
use std::sync::Arc;
use tokio::sync::mpsc;

#[tokio::test]
async fn rewind_after_resume_removes_the_retry_and_its_selected_skill() {
    use kuku::{Action, Activation, DefaultHarness, Harness, Turn};

    #[derive(Debug, Default)]
    struct CaptureInputs(std::sync::Mutex<Vec<Input>>);

    impl Harness for CaptureInputs {
        fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
            if turn.candidate.is_none() {
                *self.0.lock().unwrap() = turn
                    .inputs()?
                    .into_iter()
                    .map(|entry| entry.input)
                    .collect();
            }
            DefaultHarness.next(turn)
        }
    }

    let root = tempfile::tempdir().unwrap();
    let project = root.path().join(".fixture");
    let skill = project.join("skills/rewind-probe");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: rewind-probe\ndescription: A selected skill.\n---\nREWOUND_SKILL_BODY\n",
    )
    .unwrap();
    let (model, mut calls) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(
        root.path(),
        root.path().join("data"),
        super::common::test_config(),
    );
    options.config.discovery.auto_discover = false;
    options.config.discovery.extra_project_paths = vec![project];
    options.model_adapter = Some(Arc::new(Model(model)));
    let session = Session::open(options.clone()).await.unwrap();
    options.session_id = Some(session.id().into());
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let first = Input {
        activation: Activation::Enqueue,
        ..Input::new("u1", "main", "keep this request")
    };
    let second = Input {
        activation: Activation::Enqueue,
        bootstrap_skill: Some("rewind-probe".into()),
        ..Input::new("u2", "main", "remove this request")
    };
    session.send(first.clone()).unwrap();
    let receipt = session.send(second.clone()).unwrap();
    session.advance("main").unwrap();
    let attempt = next_call(&mut calls).await;
    let body = attempt.request.body.to_string();
    assert!(
        body.contains(&first.text) && body.contains(&second.text),
        "{body}"
    );
    assert!(body.contains("REWOUND_SKILL_BODY"), "{body}");
    attempt
        .response
        .send(Reply::TemporaryFailure(ProviderFailureKind::InvalidRequest))
        .unwrap();
    ready(&session, AgentStatus::Interrupted).await;
    let failure = session.input_outcome(&receipt).unwrap();

    // Keep the durable resume, losing the worker's subsequent re-admission.
    let resume = session.advance_command("retry", "main").unwrap();
    let retry = next_call(&mut calls).await;
    let path = session.events_path().to_owned();
    let events = EventStore::replay(&path).unwrap();
    let target = events.iter().find(|event| matches!(&event.payload,
        EventPayload::MessageUser { delivery, .. } if delivery.command_id == second.command_id
    )).unwrap();
    let cut = events
        .iter()
        .position(|event| event.id == resume.event_id)
        .unwrap();
    assert!(matches!(&events[cut].payload, EventPayload::Unknown(value)
        if value["record"]["operation"] == "agent_resumed" && value["record"]["restore"] == true));
    assert!(
        events[cut + 1..]
            .iter()
            .any(|event| matches!(&event.payload,
        EventPayload::Unknown(value) if value["record"]["operation"] == "inputs_accepted"))
    );
    let bytes = std::fs::read(&path).unwrap();
    let end: usize = bytes
        .split_inclusive(|&byte| byte == b'\n')
        .take(cut + 1)
        .map(<[u8]>::len)
        .sum();
    session.close().await.unwrap();
    assert!(retry.response.is_closed());
    std::fs::write(&path, &bytes[..end]).unwrap();
    assert_eq!(EventStore::read_head(&path).unwrap(), resume.event_id);

    let session = Session::open(options.clone()).await.unwrap();
    assert_eq!(session.agent("main").unwrap().pending_inputs, 2);
    session
        .rewind_message("rewind", "main", target.id, &second.text, false)
        .unwrap();
    assert_eq!(session.agent("main").unwrap().pending_inputs, 1);
    session.close().await.unwrap();

    let capture = Arc::new(CaptureInputs::default());
    let session = Session::open(options.with_harness("main", capture.clone()))
        .await
        .unwrap();
    assert_eq!(
        session.input_status("main", "u2").unwrap(),
        InputStatus::Withdrawn
    );
    assert_eq!(session.input_outcome(&receipt).unwrap(), failure);
    session.advance("main").unwrap();
    let next = next_call(&mut calls).await;
    assert_eq!(
        capture.0.lock().unwrap().as_slice(),
        std::slice::from_ref(&first)
    );
    let body = next.request.body.to_string();
    assert_eq!(body.matches(first.text.as_str()).count(), 1, "{body}");
    assert!(!body.contains(&second.text), "{body}");
    assert!(!body.contains("REWOUND_SKILL_BODY"), "{body}");
    next.response.send(Reply::Text("recovered")).unwrap();
    ready(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();
}

#[tokio::test]
async fn history_jump_after_resume_retires_only_the_staged_retry() {
    let (root, session, mut calls, _) = super::open_model().await;
    session
        .send(Input::new("base", "main", "keep this request"))
        .unwrap();
    next_call(&mut calls)
        .await
        .response
        .send(Reply::Text("shared answer"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    let base = session.history_points("main", u64::MAX, 1)[0].event_id;
    let failed = session
        .send(Input::new("failed", "main", "abandoned request"))
        .unwrap();
    let attempt = next_call(&mut calls).await;
    let queued = session
        .send(super::next_turn("queued", "genuinely queued"))
        .unwrap();
    attempt
        .response
        .send(Reply::TemporaryFailure(ProviderFailureKind::InvalidRequest))
        .unwrap();
    ready(&session, AgentStatus::Interrupted).await;
    let failure = session.input_outcome(&failed).unwrap();
    assert!(matches!(failure, kuku::InputOutcome::Interrupted { .. }));

    // Simulate a crash after AgentResumed put the failed input back in
    // the inbox but before the retry could accept it into another Turn.
    let resume = session.advance_command("retry", "main").unwrap();
    let retry = next_call(&mut calls).await;
    let events = session.events(0, 128).unwrap();
    let cut = events.iter().position(|e| e.id == resume.event_id).unwrap();
    let (session, mut calls) = super::reopen_through(&root, session, cut + 1).await;
    assert!(retry.response.is_closed());
    assert_eq!(session.agent("main").unwrap().pending_inputs, 2);
    session
        .jump_history_command("jump", "main", base, None)
        .await
        .unwrap();
    let view = session.agent_view("main").unwrap();
    assert_eq!(view.snapshot.pending_inputs, 1);
    assert_eq!(
        view.snapshot.queued_task.as_deref(),
        Some("genuinely queued")
    );
    assert_eq!(view.pending_inputs.len(), 1);
    assert_eq!(view.pending_inputs[0].receipt, queued);
    assert_eq!(
        Session::read_agents(session.events_path()).unwrap()[0].pending_inputs,
        1
    );

    let fresh = session
        .send(super::next_turn("fresh", "fresh request"))
        .unwrap();
    let next = next_call(&mut calls).await;
    let body = next.request.body.to_string();
    assert!(body.contains("shared answer"), "{body}");
    assert_eq!(body.matches("genuinely queued").count(), 1, "{body}");
    assert_eq!(body.matches("fresh request").count(), 1, "{body}");
    assert!(!body.contains("abandoned request"), "{body}");
    next.response.send(Reply::Text("continued")).unwrap();
    ready(&session, AgentStatus::Idle).await;
    assert_eq!(session.input_outcome(&failed).unwrap(), failure);
    for receipt in [queued, fresh] {
        assert!(matches!(
            session.input_outcome(&receipt).unwrap(),
            kuku::InputOutcome::Completed { .. }
        ));
    }
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn rewinding_an_interrupted_turn_allows_sending_without_advance() {
    let root = tempfile::tempdir().unwrap();
    let (model, mut calls) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(
        root.path(),
        root.path().join("data"),
        super::common::test_config(),
    );
    options.session_id = Some("interrupted-message-rewind".into());
    options.model_adapter = Some(Arc::new(Model(model)));
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new(
            "rewound-input",
            "main",
            "do not resend this prompt",
        ))
        .unwrap();
    let first_attempt = next_call(&mut calls).await;
    assert!(
        first_attempt
            .request
            .body
            .to_string()
            .contains("do not resend this prompt")
    );
    first_attempt
        .response
        .send(Reply::TemporaryFailure(
            ProviderFailureKind::ProviderUnavailable,
        ))
        .unwrap();
    let retry = next_call(&mut calls).await;
    retry
        .response
        .send(Reply::TemporaryFailure(ProviderFailureKind::InvalidRequest))
        .unwrap();
    ready(&session, AgentStatus::Interrupted).await;
    session.close().await.unwrap();

    let reopened = Session::open(options.clone()).await.unwrap();
    assert_eq!(
        AgentStatus::Interrupted,
        reopened.agent("main").unwrap().status
    );
    let events = EventStore::replay(reopened.events_path()).unwrap();
    let target = events
        .iter()
        .find(|event| {
            matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "do not resend this prompt")
        })
        .unwrap();
    reopened
        .rewind_message(
            "rewind-interrupted-input",
            "main",
            target.id,
            "do not resend this prompt",
            false,
        )
        .unwrap();
    let rewound = reopened.agent("main").unwrap();
    assert_eq!(AgentStatus::Idle, rewound.status);
    assert_eq!(None, rewound.last_error);
    assert_eq!(0, rewound.pending_inputs);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), calls.recv())
            .await
            .is_err()
    );
    reopened.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    assert_eq!(AgentStatus::Idle, reopened.agent("main").unwrap().status);
    reopened
        .send(Input::new("new-input", "main", "new prompt after rewind"))
        .unwrap();
    let next = next_call(&mut calls).await;
    let body = next.request.body.to_string();
    assert!(body.contains("new prompt after rewind"), "{body}");
    assert!(!body.contains("do not resend this prompt"), "{body}");
    next.response
        .send(Reply::Text("new input accepted"))
        .unwrap();
    ready(&reopened, AgentStatus::Idle).await;
    reopened.close().await.unwrap();
}

#[test]
fn rewinding_after_worker_loss_stays_sendable_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let (model, mut calls) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(
        root.path(),
        root.path().join("data"),
        super::common::test_config(),
    );
    options.session_id = Some("crash-message-rewind".into());
    options.model_adapter = Some(Arc::new(Model(model)));
    let original = Input::new("crashed-input", "main", "lost provider response");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (call, events_path, receipt) = runtime.block_on(async {
        let session = Session::open(options.clone()).await.unwrap();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        session
            .send(Input::new("earlier-input", "main", "earlier prompt"))
            .unwrap();
        next_call(&mut calls)
            .await
            .response
            .send(Reply::Text("retain this earlier answer"))
            .unwrap();
        ready(&session, AgentStatus::Idle).await;
        let receipt = session.send(original.clone()).unwrap();
        let call = next_call(&mut calls).await;
        assert_eq!(AgentStatus::Running, session.agent("main").unwrap().status);
        (call, session.events_path().to_owned(), receipt)
    });
    drop(runtime);
    drop(call);

    let events = EventStore::replay(&events_path).unwrap();
    let (target, crashed_turn) = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::MessageUser { text, turn, .. } if text == &original.text => {
                Some((event.id, *turn))
            }
            _ => None,
        })
        .unwrap();
    assert!(!events.iter().any(|event| {
        matches!(&event.payload, EventPayload::Unknown(value)
            if value["record"]["operation"] == "turn_settled" && value["record"]["turn"] == crashed_turn)
    }));
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let session = Session::open(options.clone()).await.unwrap();
            assert_eq!(
                AgentStatus::Interrupted,
                session.agent("main").unwrap().status
            );
            assert_eq!(
                InputStatus::Accepted,
                session.input_status("main", &original.command_id).unwrap()
            );
            session
                .rewind_message("rewind", "main", target, &original.text, false)
                .unwrap();
            assert_eq!(AgentStatus::Idle, session.agent("main").unwrap().status);
            assert_eq!(
                AgentStatus::Idle,
                Session::read_agents(&events_path).unwrap()[0].status
            );
            session.close().await.unwrap();
            let session = Session::open(options).await.unwrap();
            let snapshot = session.agent("main").unwrap();
            assert_eq!(AgentStatus::Idle, snapshot.status);
            assert_eq!(None, snapshot.last_error);
            assert_eq!(0, snapshot.pending_inputs);
            assert_eq!(
                InputStatus::Withdrawn,
                session.input_status("main", &original.command_id).unwrap()
            );
            assert_eq!(receipt, session.send(original).unwrap());
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), calls.recv())
                    .await
                    .is_err()
            );

            let replacement = Input::new("new-input", "main", "fresh provider request");
            let receipt = session.send(replacement.clone()).unwrap();
            assert_eq!(receipt, session.send(replacement).unwrap());
            let call = next_call(&mut calls).await;
            let body = call.request.body.to_string();
            assert_eq!(1, body.matches("fresh provider request").count(), "{body}");
            assert!(body.contains("retain this earlier answer"), "{body}");
            assert!(!body.contains("lost provider response"), "{body}");
            call.response.send(Reply::Text("fresh answer")).unwrap();
            ready(&session, AgentStatus::Idle).await;
            assert!(calls.try_recv().is_err());
            session.close().await.unwrap();
        });
}

#[tokio::test]
async fn history_switch_restores_each_branches_model_context_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let (model, mut calls) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(
        root.path(),
        root.path().join("data"),
        super::common::test_config(),
    );
    options.session_id = Some("history-jump".into());
    options.model_adapter = Some(Arc::new(Model(model)));
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let sentinel = root.path().join("workspace.txt");
    std::fs::write(&sentinel, "current file").unwrap();
    let mut original_request = serde_json::Value::Null;
    for (id, prompt, answer) in [
        ("base", "shared past", "shared answer"),
        (
            "original",
            "original branch prompt",
            "original branch answer",
        ),
    ] {
        session.send(Input::new(id, "main", prompt)).unwrap();
        let call = next_call(&mut calls).await;
        original_request = call.request.body;
        call.response.send(Reply::Text(answer)).unwrap();
        ready(&session, AgentStatus::Idle).await;
    }
    let point = session.history_points("main", u64::MAX, 1).pop().unwrap();
    assert_eq!(2, point.number);
    assert_eq!(point.preview.as_deref(), Some("original branch prompt"));
    let original = session.events(0, 128).unwrap().into_iter().find(|event| {
        matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "original branch prompt")
    }).unwrap();
    session
        .rewind_message(
            "rewind",
            "main",
            original.id,
            "original branch prompt",
            false,
        )
        .unwrap();
    session
        .send(Input::new("alternate", "main", "alternate branch prompt"))
        .unwrap();
    let alternate = next_call(&mut calls).await;
    let alternate_request = alternate.request.body.clone();
    assert!(
        !alternate
            .request
            .body
            .to_string()
            .contains("original branch")
    );
    assert!(
        session
            .jump_history("busy", "main", point.event_id)
            .is_err()
    );
    alternate
        .response
        .send(Reply::Text("alternate branch answer"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    let alternate_point = session.history_points("main", u64::MAX, 1).pop().unwrap();
    let receipt = session
        .jump_history("original-head", "main", point.event_id)
        .unwrap();
    assert_eq!(
        receipt,
        session
            .jump_history("original-head", "main", point.event_id)
            .unwrap()
    );
    assert!(
        session
            .jump_history("original-head", "main", alternate_point.event_id)
            .is_err()
    );
    assert_eq!("current file", std::fs::read_to_string(&sentinel).unwrap());
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    let history = kuku::session::SessionHistory::read(reopened.events_path()).unwrap();
    assert!(history.includes_cursor("main", point.event_id));
    assert!(!history.includes_cursor("main", alternate_point.event_id));
    reopened
        .send(Input::new("check-original", "main", "continue original"))
        .unwrap();
    let original_call = next_call(&mut calls).await;
    assert_wire_prefix(&original_request, &original_call.request.body);
    let body = original_call.request.body.to_string();
    assert!(body.contains("shared answer"), "{body}");
    assert!(body.contains("original branch answer"), "{body}");
    assert!(!body.contains("alternate branch"), "{body}");
    original_call
        .response
        .send(Reply::Text("original continued"))
        .unwrap();
    ready(&reopened, AgentStatus::Idle).await;

    reopened
        .jump_history("alternate-head", "main", alternate_point.event_id)
        .unwrap();
    reopened
        .send(Input::new("check-alternate", "main", "continue alternate"))
        .unwrap();
    let alternate_call = tokio::time::timeout(super::WAIT, calls.recv())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "could not continue the saved branch: {:?}",
                reopened.agent("main").unwrap().last_error
            )
        })
        .unwrap();
    assert_wire_prefix(&alternate_request, &alternate_call.request.body);
    let body = alternate_call.request.body.to_string();
    assert!(body.contains("shared answer"), "{body}");
    assert!(body.contains("alternate branch answer"), "{body}");
    assert!(!body.contains("original branch"), "{body}");
    assert!(!body.contains("original continued"), "{body}");
    alternate_call
        .response
        .send(Reply::Text("alternate continued"))
        .unwrap();
    ready(&reopened, AgentStatus::Idle).await;
    reopened.close().await.unwrap();
}

fn assert_wire_prefix(original: &serde_json::Value, body: &serde_json::Value) {
    for field in ["model", "system", "tools", "cache_control"] {
        assert_eq!(original[field], body[field], "unchanged {field}");
    }
    let prefix = original["messages"].as_array().unwrap();
    let messages = body["messages"].as_array().unwrap();
    let preserved = messages
        .get(..prefix.len())
        .expect("request keeps the committed prefix length");
    assert_eq!(
        serde_json::to_vec(prefix).unwrap(),
        serde_json::to_vec(preserved).unwrap()
    );
}

#[tokio::test]
async fn edited_send_rewinds_and_accepts_replacement_once() {
    let root = tempfile::tempdir().unwrap();
    let (model, mut calls) = mpsc::unbounded_channel();
    let mut options = SessionOptions::new(
        root.path(),
        root.path().join("data"),
        super::common::test_config(),
    );
    options.session_id = Some("edit-and-send".into());
    options.model_adapter = Some(Arc::new(Model(model)));
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    for (id, prompt, answer) in [
        ("kept", "keep this prompt", "keep this answer"),
        ("old", "old prompt to edit", "old answer to replace"),
    ] {
        session.send(Input::new(id, "main", prompt)).unwrap();
        next_call(&mut calls)
            .await
            .response
            .send(Reply::Text(answer))
            .unwrap();
        ready(&session, AgentStatus::Idle).await;
    }
    let history = EventStore::replay(session.events_path()).unwrap();
    let original = history.iter().find(|event| {
        matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "old prompt to edit")
    }).unwrap().id;
    let edit = Input::new("edit", "main", "edited user prompt");
    assert!(
        session
            .send_edited(edit.clone(), &[], original + 1)
            .is_err()
    );
    assert!(session.receipt("edit").unwrap().is_none());
    assert_eq!(
        history.len(),
        EventStore::replay(session.events_path()).unwrap().len()
    );

    let receipt = session.send_edited(edit.clone(), &[], original).unwrap();
    assert_eq!(
        receipt,
        session.send_edited(edit.clone(), &[], original).unwrap()
    );
    assert!(
        session
            .send_edited(edit.clone(), &[], original + 1)
            .is_err()
    );
    let edit_call = next_call(&mut calls).await;
    let body = edit_call.request.body.to_string();
    assert!(
        body.contains("keep this prompt") && body.contains("keep this answer"),
        "{body}"
    );
    assert!(
        !body.contains("old prompt to edit") && !body.contains("old answer to replace"),
        "{body}"
    );
    assert_eq!(1, body.matches("edited user prompt").count(), "{body}");
    edit_call.response.send(Reply::Text("new result")).unwrap();
    ready(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    assert_eq!(
        Some(receipt),
        reopened.edited_input_receipt(&edit, &[], original).unwrap()
    );
    assert_eq!(
        InputStatus::Accepted,
        reopened.input_status("main", "edit").unwrap()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), calls.recv())
            .await
            .is_err()
    );
    reopened.close().await.unwrap();
}
