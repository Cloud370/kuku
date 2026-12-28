mod common;

use common::TestServer;
use common::mock_provider::{self, ControlledProvider, text_response, tool_response};
use httpmock::Method;
use serde_json::{Value, json};

// Reproduce the durable prefix after accepting a reply or a timeout but before
// starting its continuation. Keep the real SDK event IDs and input provenance.
async fn interrupt_question_wake(server: &mut TestServer, id: &str, operation: &str) {
    server.restart().await;
    let path = server.events_path(id);
    let journal = std::fs::read_to_string(&path).unwrap();
    let mut end = 0;
    for line in journal.split_inclusive('\n') {
        end += line.len();
        let event: Value = serde_json::from_str(line).unwrap();
        if event["record"]["operation"] == operation {
            std::fs::write(path, &journal[..end]).unwrap();
            return;
        }
    }
    panic!("missing {operation}");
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
        json!({"question":"Which name?","options":["Ada","Ren"],"if_unanswered":"wait"}),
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
    server.restart().await;
    let after_restart = server.snapshot(id, "reviewer").await;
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
    interrupt_question_wake(&mut server, id, "question_replied").await;
    let retried = server.submit(id, command.clone()).await;
    assert_eq!(true, retried["replayed"]);
    assert_eq!(winner["receipt"], retried["receipt"]);
    let restored = provider.next().await;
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
    let history: Value = server
        .session_request(id, "history", &[("agent", "reviewer")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = history["entries"].as_array().unwrap();
    let replies: Vec<_> = entries
        .iter()
        .filter(|entry| entry["type"] == "question_reply")
        .collect();
    assert_eq!(1, replies.len());
    assert_eq!(request, replies[0]["request_id"]);
    assert_eq!(command["command_id"], replies[0]["command_id"]);
    assert_eq!(answer, replies[0]["text"]);
    assert_eq!("Which name?", replies[0]["question_text"]);
    assert_eq!(waiting["agent"]["turn"], replies[0]["turn"]);
    let ordinary: Vec<_> = entries
        .iter()
        .filter(|entry| entry["type"] == "user" && entry["text"] == answer)
        .collect();
    assert_eq!(1, ordinary.len());
    assert_ne!(replies[0]["turn"], ordinary[0]["turn"]);
    provider.assert_idle();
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
    server.restart().await;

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
        json!({"question":"Which name?","options":["Ada"],"if_unanswered":"use_first"}),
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
        json!({"question":"Which zone?","options":["UTC"],"if_unanswered":"wait"}),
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
async fn extended_question_deadline_survives_restart_and_commits_one_assumption() {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "timed-question";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"ask","text":"choose a format","create":{}}),
        )
        .await;
    provider.next().await.reply(tool_response(
        "ask_user",
        "format",
        json!({"question":"Format?","options":["SVG","PNG"],"if_unanswered":"use_first"}),
    ));
    provider
        .next()
        .await
        .reply(text_response("Waiting for a format."));
    let waiting = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "waiting"
        })
        .await;
    let question = &waiting["agent"]["questions"][0];
    assert_eq!(question, &waiting["agents"][0]["questions"][0]);
    let request = &question["id"];
    let extend = json!({"type":"extend_question","command_id":"typing","request_id":request});
    let receipt = server.submit(id, extend.clone()).await;
    let replay = server.submit(id, extend).await;
    assert_eq!(true, replay["replayed"]);
    assert_eq!(receipt["receipt"], replay["receipt"]);
    assert_eq!(
        409,
        server
            .command(
                id,
                json!({"type":"extend_question","command_id":"twice","request_id":request})
            )
            .await
            .0
    );
    let extended = server.snapshot(id, "main").await;
    let updated = &extended["agent"]["questions"][0];
    assert_eq!(true, updated["extended"]);
    assert_eq!(
        question["deadline_ms"].as_u64().unwrap() + 30_000,
        updated["deadline_ms"]
    );
    provider.assert_idle();
    server.restart().await;

    // Rebuild this fixture as if the host had been offline for both windows.
    // Keep the extension interval and all event identities intact.
    let path = server.events_path(id);
    // A public replay omits private catalog bytes. Edit only the two
    // deadlines in the real journal so the recovered Session remains intact.
    let events = std::fs::read_to_string(&path).unwrap();
    let mut journal = Vec::new();
    for line in events.lines() {
        let mut event: Value = serde_json::from_str(line).unwrap();
        if let Some(record) = event.get_mut("record") {
            match record["operation"].as_str() {
                Some("question_requested") => record["request"]["deadline_ms"] = json!(1_000),
                Some("question_extended") => record["deadline_ms"] = json!(31_000),
                _ => {}
            }
        }
        serde_json::to_writer(&mut journal, &event).unwrap();
        journal.push(b'\n');
    }
    std::fs::write(path, journal).unwrap();
    let (_, _) = tokio::join!(server.snapshot(id, "main"), server.snapshot(id, "main"));
    let resumed = provider.next().await;
    assert!(
        resumed.request["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
            .contains("SVG")
    );
    resumed.reply(text_response("Assumed SVG."));
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "Assumed SVG."
        })
        .await;
    interrupt_question_wake(&mut server, id, "question_defaulted").await;
    let (_, _) = tokio::join!(server.snapshot(id, "main"), server.snapshot(id, "main"));
    let restored = provider.next().await;
    assert_eq!(
        1,
        restored.request["messages"]
            .to_string()
            .matches("</kuku_question_default>")
            .count()
    );
    restored.reply(text_response("Recovered the original assumption."));
    let completed = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "Recovered the original assumption."
        })
        .await;
    assert_eq!(question["turn"], completed["agent"]["turn"]);
    let stale = server
        .command(
            id,
            json!({"type":"reply_question","command_id":"late","request_id":request,"text":"PNG"}),
        )
        .await;
    assert_eq!(409, stale.0);
    let history: Value = server
        .session_request(id, "history", &[("agent", "main")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let entries = history["entries"].as_array().unwrap();
    let decisions: Vec<_> = entries
        .iter()
        .filter(|entry| entry["type"] == "question_defaulted" || entry["type"] == "question_reply")
        .collect();
    assert_eq!(1, decisions.len());
    assert_eq!("question_defaulted", decisions[0]["type"]);
    assert_eq!(request, &decisions[0]["request_id"]);
    assert_eq!("SVG", decisions[0]["text"]);
    assert_eq!(question["turn"], decisions[0]["turn"]);
    assert_eq!(
        1,
        entries
            .iter()
            .filter(|entry| entry["type"] == "user")
            .count()
    );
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
        "ask_user", "language", json!({"question":"Language next time?","options":["Chinese","English"],"if_unanswered":"skip"}),
    ));
    provider.next().await.reply(text_response("Build 132."));
    let done = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "idle"
                && snapshot["agent"]["last_output"] == "Build 132."
        })
        .await;
    let question = &done["agent"]["questions"][0];
    assert!(question["deadline_ms"].is_null());
    server.restart().await;
    assert_eq!(
        question,
        &server.snapshot(id, "main").await["agent"]["questions"][0]
    );
    provider.assert_idle();
    let answer = json!({"type":"reply_question","command_id":"language","request_id":question["id"],"text":"Spanish"});
    server.submit(id, answer.clone()).await;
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
    assert_eq!(json!([]), final_state["agent"]["questions"]);
    assert_eq!(true, server.submit(id, answer).await["replayed"]);
    provider.assert_idle();
}

#[tokio::test]
async fn delegated_question_shares_its_senders_single_execution_permit() {
    let mut case = delegated_question_with_one_permit("wait").await;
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
    let mut case = delegated_question_with_one_permit("wait").await;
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
#[ignore = "uses the real 30-second response window"]
async fn delegated_question_timeout_shares_its_senders_single_execution_permit() {
    let mut case = delegated_question_with_one_permit("use_first").await;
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

    // Hold the parent's request across both deadlines. The earlier, independent
    // timer needs a fresh permit, but the worker can share the parent's permit.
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
    let after = waiting["cursor"].to_string();
    tokio::time::timeout(std::time::Duration::from_secs(35), async {
        let mut stream = case
            .server
            .session_request(id, "observe", &[("agent", "worker"), ("after", &after)])
            .send()
            .await
            .unwrap()
            .bytes_stream();
        let mut buffer = Vec::new();
        loop {
            let frame =
                common::stream::next_json_line(&mut stream, &mut buffer, "worker deadline").await;
            if frame["operation"] == "question_defaulted" && frame["request_id"] == question["id"] {
                assert_eq!("quick", frame["entry"]["text"]);
                break;
            }
        }
    })
    .await
    .expect("the earlier timer must not block the delegated question");
    case.server.deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    let resumed = case.provider.next().await;
    let messages = resumed.request["messages"].to_string();
    assert_eq!(1, messages.matches("</kuku_question_default>").count());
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

    let earlier = case.provider.next().await;
    let messages = earlier.request["messages"].to_string();
    assert!(messages.contains("Language?"));
    assert_eq!(1, messages.matches("</kuku_question_default>").count());
    earlier.reply(text_response("English."));
    case.server
        .wait_for_snapshot(id, "earlier", |snapshot| {
            snapshot["agent"]["last_output"] == "English."
        })
        .await;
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

async fn delegated_question_with_one_permit(policy: &str) -> DelegatedQuestion {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = DELEGATED_SESSION;
    let mut start = json!({"type":"send","command_id":"start","text":"parent-only instruction"});
    if policy == "use_first" {
        server.submit(id, json!({"type":"send","agent":"earlier","command_id":"earlier","text":"independent task","create":{}})).await;
        provider.next().await.reply(tool_response(
            "ask_user",
            "independent",
            json!({"question":"Language?","options":["English"],"if_unanswered":"use_first"}),
        ));
        provider
            .next()
            .await
            .reply(text_response("Waiting for a language."));
        server
            .wait_for_snapshot(id, "earlier", |snapshot| {
                snapshot["agent"]["status"] == "waiting"
            })
            .await;
        start["create_agent_if_missing"] = json!(true);
    } else {
        start["create"] = json!({});
    }
    server.submit(id, start).await;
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
        json!({"question":"Which check?","options":["quick","full"],"if_unanswered":policy}),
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
    assert_eq!(policy, worker["questions"][0]["if_unanswered"]);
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
