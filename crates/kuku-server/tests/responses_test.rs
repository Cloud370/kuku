mod common;

use common::TestServer;
use common::mock_provider::{self, ControlledProvider, text_response, tool_response};
use httpmock::Method;
use kuku_client::{HistoryEntry, HistoryKind, HistoryPage};
use serde_json::{Value, json};

async fn history(server: &TestServer, id: &str, agent: &str) -> Vec<HistoryEntry> {
    server
        .session_request(id, "history", &[("agent", agent)])
        .send()
        .await
        .unwrap()
        .json::<HistoryPage>()
        .await
        .unwrap()
        .entries
}

fn only_question_reply(entries: &[HistoryEntry]) -> &HistoryEntry {
    let mut replies = entries
        .iter()
        .filter(|entry| entry.kind == HistoryKind::QuestionReply);
    let reply = replies.next().expect("missing question reply");
    assert!(replies.next().is_none(), "duplicate question reply");
    reply
}

#[tokio::test]
async fn simultaneous_question_replies_commit_once_through_durable_routing() {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "question-routes";
    server.submit(id, json!({"type":"send","command_id":"ask","agent":"reviewer","text":"ask for a name","create":{}})).await;
    provider.next().await.reply(tool_response(
        "ask_user",
        "question",
        json!({"question":"Which name?","options":["Ada","Ren"],"required":true}),
    ));
    provider
        .next()
        .await
        .reply(text_response("Waiting for a name."));
    let waiting = server
        .wait_for_snapshot(id, "reviewer", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    let request = waiting["agent"]["questions"][0]["id"].as_str().unwrap();
    assert_eq!("reviewer", waiting["agent"]["questions"][0]["agent"]);
    assert_eq!(true, waiting["agent"]["questions"][0]["required"]);
    server.restart().await;
    let head = kuku::event::EventStore::read_head(server.events_path(id)).unwrap();
    let after_restart = server.snapshot(id, "reviewer").await;
    assert_eq!(head, after_restart["cursor"]);
    std::fs::File::open(server.events_path(id))
        .unwrap()
        .try_lock_shared()
        .expect("reading an unanswered question must not require a writer");
    assert_eq!(request, after_restart["agent"]["questions"][0]["id"]);
    assert_eq!("waiting", after_restart["agent"]["status"]);

    let left = json!({"type":"reply_question","request_id":request,"text":"approved-by-left","command_id":"left","agent":"reviewer"});
    let right = json!({"type":"reply_question","request_id":request,"text":"approved-by-right","command_id":"right","agent":"reviewer"});
    let wrong_agent = server.command(id, json!({"type":"reply_question","request_id":request,"text":"approved-by-wrong","command_id":"wrong","agent":"main"})).await;
    assert!(!wrong_agent.1["ok"].as_bool().unwrap());
    let (left_response, right_response) = tokio::join!(
        server.command(id, left.clone()),
        server.command(id, right.clone()),
    );
    let (winner, command, loser) = match (left_response.0, right_response.0) {
        (200, 409) => (left_response.1, left, right_response.1),
        (409, 200) => (right_response.1, right, left_response.1),
        unexpected => panic!("expected one winner of the reply race, got {unexpected:?}"),
    };
    assert_eq!("reply_not_pending", loser["code"]);
    let replay = server.submit(id, command.clone()).await;
    assert_eq!(true, replay["replayed"]);
    assert_eq!(winner["receipt"], replay["receipt"]);
    let continuation = provider.next().await;
    let answer = command["text"].as_str().unwrap();
    let messages = continuation.request["messages"].to_string();
    assert_eq!(1, messages.matches(answer).count(), "{messages}");
    assert_eq!(1, messages.matches("approved-by-").count());
    continuation.reply(text_response("question answered"));
    let mut changed = command.clone();
    changed["text"] = json!("different answer");
    let conflicted = server.command(id, changed).await;
    assert_eq!(409, conflicted.0);
    assert_eq!("command_conflict", conflicted.1["code"]);
    server
        .wait_for_snapshot(id, "reviewer", |snapshot| {
            snapshot["agent"]["last_output"] == "question answered"
        })
        .await;
    assert_eq!(
        json!([]),
        server.snapshot(id, "reviewer").await["agent"]["questions"]
    );
    server.restart_after_reply(id, &winner).await;
    // A snapshot recovers queued work. No command retry or stream drives it.
    server.snapshot(id, "reviewer").await;
    let restored = provider.next().await;
    let retried = server.submit(id, command.clone()).await;
    assert_eq!(true, retried["replayed"]);
    assert_eq!(winner["receipt"], retried["receipt"]);
    assert_eq!(
        1,
        restored.request["messages"]
            .to_string()
            .matches(answer)
            .count()
    );
    restored.reply(text_response("Recovered the original reply."));
    let completed = server
        .wait_for_snapshot(id, "reviewer", |snapshot| {
            snapshot["agent"]["last_output"] == "Recovered the original reply."
        })
        .await;
    assert_eq!(waiting["agent"]["turn"], completed["agent"]["turn"]);
    server.restart().await;
    server
        .submit(
            id,
            json!({"type":"send","command_id":"ordinary","text":answer,"agent":"reviewer"}),
        )
        .await;
    let ordinary = provider.next().await;
    assert_eq!(
        2,
        ordinary.request["messages"]
            .to_string()
            .matches(answer)
            .count()
    );
    ordinary.reply(text_response("ordinary message processed"));
    server
        .wait_for_snapshot(id, "reviewer", |snapshot| {
            snapshot["agent"]["last_output"] == "ordinary message processed"
        })
        .await;
    let entries = history(&server, id, "reviewer").await;
    let reply = only_question_reply(&entries);
    assert_eq!(request, reply.details["request_id"]);
    assert_eq!(command["command_id"], reply.details["command_id"]);
    assert_eq!(Some(answer), reply.text.as_deref());
    assert_eq!("Which name?", reply.details["question_text"]);
    assert_eq!(waiting["agent"]["turn"].as_u64(), reply.turn);
    let ordinary: Vec<_> = entries
        .iter()
        .filter(|entry| entry.kind == HistoryKind::User && entry.text.as_deref() == Some(answer))
        .collect();
    assert_eq!(1, ordinary.len());
    assert_ne!(reply.turn, ordinary[0].turn);
    provider.assert_idle();
}

async fn assert_approval_owner(server: &TestServer, id: &str, kind: &str) {
    let client =
        kuku_client::Client::remote(&server.base_url, server.state.password.as_deref().unwrap())
            .unwrap();
    let target = kuku_client::Target {
        workspace: server.workspace.path().to_owned(),
        session_id: id.into(),
        agent: "reviewer".into(),
    };
    let event_id = kuku::event::EventStore::replay(server.events_path(id))
        .unwrap()
        .iter()
        .find(|event| event.payload.kind_name() == kind)
        .unwrap()
        .id;
    // A one-record page cannot infer the owner from an adjacent ToolCall.
    let after = event_id - 1;
    for agent in ["main", "reviewer"] {
        let newer = client
            .events(&target.workspace, id, Some(agent), after, 1)
            .await
            .unwrap();
        let older = client
            .events_before(&target.workspace, id, Some(agent), Some(event_id + 1), 1)
            .await
            .unwrap();
        assert_eq!(newer.next_after, event_id);
        assert_eq!(older.next_before, Some(event_id));
        for page in [newer, older] {
            assert_eq!(page.events.len(), usize::from(agent == "reviewer"));
        }
    }
    let mut stream = client.subscribe(&target, after);
    tokio::time::timeout_at(server.deadline, async {
        loop {
            if let kuku_client::Observation::Committed { id, agent, .. } =
                stream.next().await.unwrap()
            {
                assert_eq!(id, event_id);
                assert_eq!(agent.as_deref(), Some("reviewer"));
                break;
            }
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reopened_permission_applies_to_the_original_action_once() {
    let mock = mock_provider::start_mock_provider().await;
    let requested =
        mock.mock(|when, then| {
            when.method(Method::POST)
                .path("/v1/messages")
                .matches(|request| {
                    !String::from_utf8_lossy(request.body.as_deref().unwrap_or_default())
                        .contains("\"tool_result\"")
                });
            then.status(200).body(tool_response("write_file", "original-write", json!({
            "path":"authorized.txt","content":"authorized once\n","brief":"write after approval"
        })));
        });
    let completed = mock.mock(|when, then| {
        when.method(Method::POST)
            .path("/v1/messages")
            .body_contains("\"tool_result\"")
            .body_contains("original-write");
        then.status(200)
            .body(text_response("authorization applied"));
    });
    let mut server = TestServer::start_deferred(mock_provider::make_test_config(mock.port())).await;
    let id = "approve-routes";
    server.submit(id, json!({"type":"send","command_id":"write","agent":"reviewer","text":"write after approval","create":{}})).await;
    let waiting = server
        .wait_for_snapshot(id, "reviewer", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    let request_id = waiting["agent"]["permission"]["id"].as_str().unwrap();
    assert_eq!("reviewer", waiting["agent"]["permission"]["conversation"]);
    let proof = server.workspace.path().join("authorized.txt");
    assert!(!proof.exists());
    assert_approval_owner(&server, id, "permission.requested").await;
    server.restart().await;
    assert_approval_owner(&server, id, "permission.requested").await;

    let decision = json!({"type":"reply_permission","request_id":request_id,"allow":true,"command_id":"allow","agent":"reviewer"});
    let receipt = server.submit(id, decision.clone()).await;
    let replay = server.submit(id, decision).await;
    assert_eq!(receipt["receipt"], replay["receipt"]);
    assert_eq!(true, replay["replayed"]);
    let stale = server.command(id, json!({"type":"reply_permission","request_id":request_id,"allow":false,"command_id":"stale","agent":"reviewer"})).await;
    assert_eq!(409, stale.0);
    assert_eq!("reply_not_pending", stale.1["code"]);
    server
        .wait_for_snapshot(id, "reviewer", |snapshot| {
            snapshot["agent"]["last_output"] == "authorization applied"
        })
        .await;
    assert_eq!("authorized once\n", std::fs::read_to_string(proof).unwrap());
    assert_approval_owner(&server, id, "permission.allow").await;
    requested.assert_hits(1);
    completed.assert_hits(1);
}

#[tokio::test]
async fn waiting_for_reply_releases_host_execution_capacity_and_routes_questions_in_reverse() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "wait-permit";
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    server
        .submit(
            id,
            json!({"type":"send","command_id":"ask","text":"ask-for-name","create":{}}),
        )
        .await;
    provider.next().await.reply(tool_response(
        "ask_user",
        "question",
        json!({"question":"Which name?","options":["Ada"],"required":true}),
    ));
    provider
        .next()
        .await
        .reply(text_response("Waiting for a name."));
    let waiting = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    assert!(waiting["agent"]["questions"][0]["id"].is_string());
    server
        .submit(
            id,
            json!({"type":"create_agent","command_id":"new","agent":"probe","config":{}}),
        )
        .await;
    server
        .submit(
            id,
            json!({"type":"send","command_id":"probe","agent":"probe","text":"probe-work"}),
        )
        .await;
    provider.next().await.reply(tool_response(
        "ask_user",
        "question",
        json!({"question":"Which zone?","options":["UTC"],"required":true}),
    ));
    provider
        .next()
        .await
        .reply(text_response("Waiting for a zone."));
    let both = server
        .wait_for_snapshot(id, "probe", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    assert!(
        both["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|agent| agent["questions"][0]["id"].is_string())
    );
    for (agent, question, text) in [
        ("probe", &both["agent"]["questions"][0], "zone=UTC"),
        ("main", &waiting["agent"]["questions"][0], "name=Ada"),
    ] {
        server.submit(id, json!({"type":"reply_question","agent":agent,"request_id":question["id"],"text":text,"command_id":text})).await;
        let call = provider.next().await;
        let messages = call.request["messages"].to_string();
        assert_eq!(1, messages.matches(text).count());
        assert!(messages.contains(question["text"].as_str().unwrap()));
        call.reply(text_response("completed"));
        let completed = server
            .wait_for_snapshot(id, agent, |snapshot| {
                snapshot["agent"]["last_output"] == "completed"
            })
            .await;
        assert_eq!(question["turn"], completed["agent"]["turn"]);
        if agent == "probe" {
            assert_eq!(
                "waiting",
                server.snapshot(id, "main").await["agent"]["status"]
            );
        }
    }
    provider.assert_idle();
}

#[tokio::test]
async fn answering_a_question_at_capacity_cannot_bypass_a_separate_approval() {
    let mut provider = ControlledProvider::start().await;
    let mut server =
        TestServer::start_deferred(mock_provider::make_test_config(provider.port())).await;
    let id = "question-and-approval";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"start","text":"ask and write a note","create":{}}),
        )
        .await;
    provider.next().await.reply(tool_response(
        "ask_user",
        "format",
        json!({"question":"Format?","options":["SVG","PNG"],"required":true}),
    ));
    let ask = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["permission"].is_object())
        .await;
    assert_eq!("ask_user", ask["agent"]["permission"]["tool"]);
    server
        .submit(
            id,
            json!({"type":"reply_permission","command_id":"allow-ask","allow":true,
                "request_id":ask["agent"]["permission"]["id"]}),
        )
        .await;
    provider.next().await.reply(tool_response(
        "write_file",
        "write",
        json!({"path":"note.txt","content":"independent note","brief":"write a note"}),
    ));
    let waiting = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["permission"].is_object())
        .await;
    let question = &waiting["agent"]["questions"][0];
    let approval = &waiting["agent"]["permission"];
    assert_eq!("write_file", approval["tool"]);
    assert_eq!(question, &waiting["agents"][0]["questions"][0]);
    assert_eq!(true, question["required"]);
    server.restart().await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(0);

    let answer = json!({"type":"reply_question","command_id":"answer",
        "request_id":question["id"],"text":"user-picked-png"});
    let receipt = server.submit(id, answer).await;
    assert_eq!("queued", receipt["status"]);
    let allow = json!({"type":"reply_permission","command_id":"allow-write",
        "request_id":approval["id"],"allow":true});
    let (status, error) = server.command(id, allow.clone()).await;
    assert_eq!(429, status, "{error}");
    assert_eq!("execution_limit", error["code"]);
    server.restart().await;
    let reopened = server.snapshot(id, "main").await;
    assert_eq!("waiting", reopened["agent"]["status"]);
    assert_eq!(approval, &reopened["agent"]["permission"]);
    assert_eq!(json!([]), reopened["agent"]["questions"]);
    assert_eq!(receipt["receipt"], reopened["pending"][0]["receipt"]);
    let note = server.workspace.path().join("note.txt");
    assert!(!note.exists());
    provider.assert_idle();

    server.submit(id, allow).await;
    let resumed = provider.next().await;
    let messages = resumed.request["messages"].to_string();
    assert_eq!(1, messages.matches("user-picked-png").count());
    assert_eq!("independent note", std::fs::read_to_string(note).unwrap());
    resumed.reply(text_response("PNG selected."));
    let done = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["status"] == "idle")
        .await;
    assert_eq!(question["turn"], done["agent"]["turn"]);
    assert_eq!(0, done["agent"]["pending_inputs"]);
    provider.assert_idle();
}

#[tokio::test]
async fn optional_question_remains_answerable_after_delivery_and_reopening() {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "optional-question";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"build","text":"report the build","create":{}}),
        )
        .await;
    provider.next().await.reply(tool_response(
        "ask_user",
        "language",
        json!({"question":"Language next time?","options":["Chinese","English"],"required":false}),
    ));
    provider.next().await.reply(text_response("Build 132."));
    let done = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "idle"
                && snapshot["agent"]["last_output"] == "Build 132."
        })
        .await;
    let question = &done["agent"]["questions"][0];
    assert_eq!(false, question["required"]);
    server.restart().await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    server
        .submit(
            "occupied",
            json!({"type":"send","command_id":"other","text":"other work","create":{}}),
        )
        .await;
    let occupied = provider.next().await;
    let answer = json!({"type":"reply_question","command_id":"language",
        "request_id":question["id"],"text":"Spanish"});
    let (status, error) = server.command(id, answer.clone()).await;
    assert_eq!(429, status, "{error}");
    assert_eq!("execution_limit", error["code"]);
    assert_eq!(
        question,
        &server.snapshot(id, "main").await["agent"]["questions"][0]
    );
    provider.assert_idle();
    occupied.reply(text_response("Other work done."));
    server
        .wait_for_snapshot("occupied", "main", |view| view["agent"]["status"] == "idle")
        .await;
    let receipt = server.submit(id, answer.clone()).await;
    assert_eq!(false, receipt["replayed"]);
    let resumed = provider.next().await;
    let text = resumed.request["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .to_string();
    assert!(
        text.contains("Spanish") && text.contains("Language next time?"),
        "{text}"
    );
    resumed.reply(text_response("Future reports in Spanish."));
    let final_state = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "Future reports in Spanish."
        })
        .await;
    assert_ne!(question["turn"], final_state["agent"]["turn"]);
    assert_eq!(json!([]), final_state["agent"]["questions"]);
    server.restart().await;
    let replay = server.submit(id, answer).await;
    assert_eq!(true, replay["replayed"]);
    assert_eq!(receipt["receipt"], replay["receipt"]);
    let entries = history(&server, id, "main").await;
    let reply = only_question_reply(&entries);
    assert_eq!(question["id"], reply.details["request_id"]);
    assert_eq!(question["turn"].as_u64(), reply.turn);
    assert_eq!(question["text"], reply.details["question_text"]);
    assert_eq!(Some("Spanish"), reply.text.as_deref());
    provider.assert_idle();
}

#[tokio::test]
async fn delegated_question_shares_its_senders_single_execution_permit() {
    let mut case = delegated_question_with_one_permit().await;
    // Both Agents are waiting. An independent submission can use the only permit.
    case.start_unrelated()
        .await
        .reply(text_response("Other work done."));
    case.server
        .wait_for_snapshot("unrelated", "main", |snapshot| {
            snapshot["agent"]["last_output"] == "Other work done."
        })
        .await;

    // Force the same reopen even if the idle monitor hasn't closed the writer yet.
    let manager = case.server.state.run_manager.lock().await.clone();
    manager.close_all().await.unwrap();
    case.server
        .submit(
            DELEGATED_SESSION,
            json!({"type":"reply_question","agent":"worker","command_id":"reply",
                "request_id":case.worker["questions"][0]["id"],"text":"run the full suite"}),
        )
        .await;
    let resumed = case.provider.next().await;
    let messages = resumed.request["messages"].to_string();
    assert_eq!(1, messages.matches("</kuku_question_reply>").count());
    assert_eq!(1, messages.matches("run the full suite").count());
    assert_independent_work_blocked(&case.server).await;
    resumed.reply(text_response("Worker proof."));
    case.finish_parent("Worker proof.").await;
    case.provider.assert_idle();
}

#[tokio::test]
async fn delegated_question_cancellation_queues_the_result_until_capacity_returns() {
    let mut case = delegated_question_with_one_permit().await;
    let unrelated = case.start_unrelated().await;
    // There is no matching result yet, so advance has no work to start.
    case.server
        .submit(
            DELEGATED_SESSION,
            json!({"type":"advance","command_id":"before-result"}),
        )
        .await;
    case.server
        .submit(
            DELEGATED_SESSION,
            json!({"type":"cancel","agent":"worker","command_id":"stop",
                "execution_id":case.worker["execution_id"]}),
        )
        .await;
    let (status, error) = case
        .server
        .command(
            DELEGATED_SESSION,
            json!({"type":"reply_question","agent":"worker","command_id":"late",
                "request_id":case.worker["questions"][0]["id"],"text":"too late"}),
        )
        .await;
    assert_eq!(409, status, "{error}");
    assert_eq!("reply_not_pending", error["code"]);
    let queued = case.server.snapshot(DELEGATED_SESSION, "main").await;
    assert_eq!("waiting", queued["agent"]["status"]);
    assert_eq!(case.main_turn, queued["agent"]["turn"]);
    assert_eq!(1, queued["pending"].as_array().unwrap().len());
    assert_eq!(
        json!({"kind":"result","identity":{"agent":"worker","status":"cancelled",
            "request":case.worker["assignment"]["request"]}}),
        queued["pending"][0]["input"]["source"]
    );
    // Explicit advancement of the ready result needs capacity too.
    let (status, error) = case
        .server
        .command(
            DELEGATED_SESSION,
            json!({"type":"advance","command_id":"advance"}),
        )
        .await;
    assert_eq!(429, status, "{error}");
    assert_eq!("execution_limit", error["code"]);
    case.provider.assert_idle();
    unrelated.reply(text_response("Other work done."));
    case.finish_parent("Execution cancelled.").await;
    case.provider.assert_idle();
}

#[tokio::test]
async fn a_required_reply_shares_capacity_with_a_running_delegator() {
    let mut case = delegated_question_with_one_permit().await;
    let id = DELEGATED_SESSION;
    case.server
        .submit(
            id,
            json!({"type":"send","agent":"worker","command_id":"steer","text":"report build too"}),
        )
        .await;
    let other_work = case.provider.next().await;
    assert!(
        other_work.request["messages"]
            .to_string()
            .contains("report build too")
    );
    other_work.reply(text_response("Build 23. Waiting for a choice."));
    let waiting = case
        .server
        .wait_for_snapshot(id, "worker", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    let question = &case.worker["questions"][0];
    assert_eq!(question, &waiting["agent"]["questions"][0]);

    // The worker can resume while its delegator holds the only permit.
    case.server
        .submit(
            id,
            json!({"type":"send","command_id":"parent-steer","text":"check the plan too"}),
        )
        .await;
    let parent = case.provider.next().await;
    assert!(
        parent.request["messages"]
            .to_string()
            .contains("check the plan too")
    );
    assert_independent_work_blocked(&case.server).await;
    case.server
        .submit(
            id,
            json!({"type":"reply_question","agent":"worker","command_id":"reply",
                "request_id":question["id"],"text":"run the full suite"}),
        )
        .await;
    let resumed = case.provider.next().await;
    let messages = resumed.request["messages"].to_string();
    assert_eq!(1, messages.matches("</kuku_question_reply>").count());
    assert_eq!(1, messages.matches("run the full suite").count());
    assert!(messages.contains("Which check?"));
    resumed.reply(text_response("Worker proof."));
    case.server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["pending"][0]["input"]["source"]["identity"]["request"]
                == case.worker["assignment"]["request"]
        })
        .await;
    case.provider.assert_idle();
    parent.reply(text_response("Plan checked."));
    case.finish_parent("Worker proof.").await;
    case.provider.assert_idle();
}

const DELEGATED_SESSION: &str = "delegated-question";

struct DelegatedQuestion {
    server: TestServer,
    provider: ControlledProvider,
    main_turn: u64,
    worker: Value,
}

async fn start_delegation(
    provider: &mut ControlledProvider,
) -> (mock_provider::ProviderCall, mock_provider::ProviderCall) {
    provider.next().await.reply(tool_response(
        "delegate",
        "delegate-worker",
        json!({"name":"worker","title":"Change review","task":"verify the change"}),
    ));
    next_parent_and_worker(provider).await
}

async fn next_parent_and_worker(
    provider: &mut ControlledProvider,
) -> (mock_provider::ProviderCall, mock_provider::ProviderCall) {
    let first = provider.next().await;
    let second = provider.next().await;
    if first.request["messages"]
        .to_string()
        .contains("parent-only instruction")
    {
        (first, second)
    } else {
        (second, first)
    }
}

#[tokio::test]
async fn next_turn_waits_for_capacity_after_delegation() {
    assert_follow_up_waits_for_capacity(false).await;
}

#[tokio::test]
async fn optional_reply_waits_for_capacity_after_delegation() {
    assert_follow_up_waits_for_capacity(true).await;
}

async fn assert_follow_up_waits_for_capacity(optional_reply: bool) {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = DELEGATED_SESSION;
    server.submit(id, json!({"type":"send","command_id":"start","text":"parent-only instruction","create":{}})).await;
    let (parent, mut worker) = start_delegation(&mut provider).await;
    server
        .submit(
            id,
            json!({"type":"create_agent","command_id":"new","agent":"independent","config":{}}),
        )
        .await;
    if optional_reply {
        worker.reply(tool_response(
            "ask_user",
            "language",
            json!({"question":"Language next time?","options":["English","Spanish"],"required":false}),
        ));
        worker = provider.next().await;
    }
    let assigned = server.snapshot(id, "worker").await;
    let request = &assigned["agent"]["assignment"]["request"];
    assert!(request.is_string());
    let follow_up = if optional_reply {
        let question = &assigned["agent"]["questions"][0];
        assert_eq!(false, question["required"]);
        json!({"type":"reply_question","agent":"worker","command_id":"later",
            "request_id":question["id"],"text":"Use French next time."})
    } else {
        json!({"type":"send","agent":"worker","command_id":"later",
            "timing":"next_turn","text":"Use French next time."})
    };
    let queued = server.submit(id, follow_up).await;
    assert_eq!("queued", queued["status"]);

    // Keep the parent in flight. Its result must arrive immediately, while
    // the worker's independent Turn no longer shares the parent's permit.
    worker.reply(text_response("Worker proof."));
    let main = server
        .wait_for_snapshot(id, "main", |view| {
            &view["pending"][0]["input"]["source"]["identity"]["request"] == request
        })
        .await;
    assert_eq!("running", main["agent"]["status"]);
    assert_eq!("Worker proof.", main["pending"][0]["input"]["text"]);
    let detached = server.snapshot(id, "worker").await;
    assert!(detached["agent"]["assignment"].is_null());
    assert_eq!("idle", detached["agent"]["status"]);
    assert!(detached["agent"]["execution_id"].is_null());
    assert_eq!(queued["receipt"], detached["pending"][0]["receipt"]);
    assert_independent_work_blocked(&server).await;
    provider.assert_idle();

    parent.reply(text_response("Waiting for the worker."));
    let continuation = provider.next().await;
    let messages = continuation.request["messages"].to_string();
    assert_eq!(1, messages.matches("Worker proof.").count());
    assert!(!messages.contains("Use French next time."));
    assert_eq!(
        queued["receipt"],
        server.snapshot(id, "worker").await["pending"][0]["receipt"]
    );
    provider.assert_idle();
    continuation.reply(text_response("Verified."));

    // No explicit advance, replay or other command should be needed to wake it.
    let independent = provider.next().await;
    let messages = independent.request["messages"].to_string();
    assert_eq!(1, messages.matches("Use French next time.").count());
    assert!(!messages.contains("parent-only instruction"));
    assert_eq!(
        "Verified.",
        server.snapshot(id, "main").await["agent"]["last_output"]
    );
    assert_independent_work_blocked(&server).await;
    independent.reply(text_response("Preference saved."));
    let done = server
        .wait_for_snapshot(id, "worker", |view| {
            view["agent"]["last_output"] == "Preference saved."
        })
        .await;
    assert_ne!(assigned["agent"]["turn"], done["agent"]["turn"]);
    assert_eq!(0, done["agent"]["pending_inputs"]);
    assert!(done["agent"]["assignment"].is_null());
    let parent = server.snapshot(id, "main").await;
    assert_eq!(0, parent["agent"]["pending_inputs"]);
    assert!(parent["agent"]["pending_delegations"].is_null());
    assert_eq!("Verified.", parent["agent"]["last_output"]);

    // A rejected, unrelated submission must neither start on its own nor
    // retain a reservation once the independent Turn has finished.
    provider.assert_idle();
    let other = server
        .submit(
            id,
            json!({"type":"send","command_id":"independent",
        "agent":"independent","text":"unrelated work"}),
        )
        .await;
    assert_eq!(false, other["replayed"]);
    let call = provider.next().await;
    assert!(
        call.request["messages"]
            .to_string()
            .contains("unrelated work")
    );
    call.reply(text_response("Unrelated work done."));
    server
        .wait_for_snapshot(id, "independent", |view| {
            view["agent"]["last_output"] == "Unrelated work done."
        })
        .await;
    provider.assert_idle();
}

#[tokio::test]
async fn a_cancelled_sender_cannot_reuse_its_workers_execution_permit() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = DELEGATED_SESSION;
    server.submit(id, json!({"type":"send","command_id":"start","text":"parent-only instruction","create":{}})).await;
    let (parent, worker) = start_delegation(&mut provider).await;
    parent.reply(text_response("Waiting for the worker."));
    server
        .wait_for_snapshot(id, "main", |view| view["agent"]["status"] == "waiting")
        .await;
    // The worker can still wake its waiting sender in the same group.
    worker.reply(tool_response(
        "send_message",
        "update",
        json!({"to":"main","message":"Checking the change."}),
    ));
    let (parent, worker) = next_parent_and_worker(&mut provider).await;
    assert!(
        parent.request["messages"]
            .to_string()
            .contains("Checking the change.")
    );
    let execution = server.snapshot(id, "main").await["agent"]["execution_id"].clone();
    server
        .submit(
            id,
            json!({"type":"cancel","command_id":"stop","execution_id":execution}),
        )
        .await;
    drop(parent);
    let stopped = server.snapshot(id, "main").await;
    assert_eq!("stopped", stopped["agent"]["status"]);
    assert_eq!(
        1,
        stopped["agent"]["pending_delegations"]
            .as_object()
            .unwrap()
            .len()
    );

    let fresh = json!({"type":"send","command_id":"fresh","text":"independent work"});
    let (status, error) = server.command(id, fresh.clone()).await;
    assert_eq!(429, status, "{error}");
    assert_eq!("execution_limit", error["code"]);
    provider.assert_idle();

    worker.reply(text_response("Late worker result."));
    server
        .wait_for_snapshot(id, "worker", |view| {
            view["agent"]["last_output"] == "Late worker result."
        })
        .await;
    let accepted = server.submit(id, fresh).await;
    assert_eq!(false, accepted["replayed"]);
    let call = provider.next().await;
    assert!(
        call.request["messages"]
            .to_string()
            .contains("independent work")
    );
    call.reply(text_response("New task done."));
    server
        .wait_for_snapshot(id, "main", |view| {
            view["agent"]["last_output"] == "New task done."
        })
        .await;
    provider.assert_idle();
}

#[tokio::test]
async fn a_worker_keeps_capacity_after_its_sender_fails() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = DELEGATED_SESSION;
    server.submit(id, json!({"type":"send","command_id":"start","text":"parent-only instruction","create":{}})).await;
    let (parent, worker) = start_delegation(&mut provider).await;
    parent.reject_invalid_request();
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "interrupted"
        })
        .await;
    // The sender has retired its request. The worker still owns real work,
    // even if the host never observed the two Agents running together.
    server
        .submit(
            id,
            json!({"type":"create_agent","command_id":"new","agent":"independent","config":{}}),
        )
        .await;
    assert_independent_work_blocked(&server).await;
    worker.reply(text_response("Verified independently."));
    server
        .wait_for_snapshot(id, "worker", |snapshot| {
            snapshot["agent"]["last_output"] == "Verified independently."
        })
        .await;
    server
        .submit(
            "outside",
            json!({"type":"send","command_id":"other","text":"other","create":{}}),
        )
        .await;
    provider.next().await.reply(text_response("Finished."));
    server
        .wait_for_snapshot("outside", "main", |snapshot| {
            snapshot["agent"]["last_output"] == "Finished."
        })
        .await;
    provider.assert_idle();
}

async fn delegated_question_with_one_permit() -> DelegatedQuestion {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = DELEGATED_SESSION;
    server.submit(id, json!({"type":"send","command_id":"start","text":"parent-only instruction","create":{}})).await;
    let (parent, worker) = start_delegation(&mut provider).await;
    parent.reply(text_response("Waiting for the worker."));
    let original = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    let main_turn = original["agent"]["turn"].as_u64().unwrap();
    server
        .submit(
            id,
            json!({"type":"create_agent","command_id":"new","agent":"independent","config":{}}),
        )
        .await;
    // The worker is still in flight even though the sender has released its execution.
    assert_independent_work_blocked(&server).await;
    server
        .submit(
            id,
            json!({"type":"send","command_id":"steer-main","text":"also note any risks"}),
        )
        .await;
    let steer = provider.next().await;
    let messages = steer.request["messages"].to_string();
    assert!(messages.contains("parent-only instruction"));
    assert_eq!(1, messages.matches("also note any risks").count());
    steer.reply(text_response("I'll include risks after the check."));
    let main = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    assert_eq!(main_turn, main["agent"]["turn"]);
    worker.reply(tool_response(
        "ask_user",
        "verify",
        json!({"question":"Which check?","options":["quick","full"],"required":true}),
    ));
    provider
        .next()
        .await
        .reply(text_response("Waiting for a choice."));
    let waiting = server
        .wait_for_snapshot(id, "worker", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    let worker = &waiting["agent"];
    assert_eq!(true, worker["questions"][0]["required"]);
    assert_eq!("main", worker["assignment"]["sender"]);
    assert_eq!("verify the change", worker["assignment_task"]);
    let peer = main["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["address"] == "worker")
        .unwrap();
    assert_eq!("Change review", peer["title"]);
    assert_eq!(worker["assignment_task"], peer["assignment_task"]);
    assert_eq!(worker["config"]["model"], peer["model"]);
    assert_eq!(
        "worker",
        main["agent"]["pending_delegations"][worker["assignment"]["request"].as_str().unwrap()]
    );
    DelegatedQuestion {
        server,
        provider,
        main_turn,
        worker: worker.clone(),
    }
}

async fn assert_independent_work_blocked(server: &TestServer) {
    let other = server
        .command(
            "outside",
            json!({"type":"send","command_id":"other","text":"other","create":{}}),
        )
        .await;
    assert_eq!(429, other.0);
    assert_eq!("execution_limit", other.1["code"]);
    let independent = server
        .command(
            DELEGATED_SESSION,
            json!({"type":"send","command_id":"independent","agent":"independent","text":"unrelated work"}),
        )
        .await;
    assert_eq!(429, independent.0);
    assert_eq!("execution_limit", independent.1["code"]);
}

impl DelegatedQuestion {
    async fn start_unrelated(&mut self) -> mock_provider::ProviderCall {
        self.server
            .submit(
                "unrelated",
                json!({"type":"send","command_id":"other","text":"unrelated work","create":{}}),
            )
            .await;
        let call = self.provider.next().await;
        assert!(
            call.request["messages"]
                .to_string()
                .contains("unrelated work")
        );
        call
    }

    async fn finish_parent(&mut self, expected: &str) {
        // The host may still be queuing the wake when the worker replies.
        let continuation = self.provider.next().await;
        let messages = continuation.request["messages"].to_string();
        assert!(messages.contains("parent-only instruction"));
        assert_eq!(1, messages.matches(expected).count(), "{messages}");
        assert_independent_work_blocked(&self.server).await;
        continuation.reply(text_response("Verified."));
        let done = self
            .server
            .wait_for_snapshot(DELEGATED_SESSION, "main", |snapshot| {
                snapshot["agent"]["last_output"] == "Verified."
            })
            .await;
        assert_eq!(self.main_turn, done["agent"]["turn"]);
        assert!(done["agent"]["pending_delegations"].is_null());
        assert_eq!(0, done["agent"]["pending_inputs"]);
    }
}
