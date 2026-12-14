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
    let events = kuku::event::EventStore::replay(&path).unwrap();
    let mut journal = Vec::new();
    for mut event in events {
        if let kuku::event::EventPayload::Unknown(payload) = &mut event.payload
            && let Some(record) = payload.get_mut("record")
        {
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
    delegated_question_with_one_permit("wait").await;
}

#[tokio::test]
#[ignore = "uses the real 30-second response window"]
async fn delegated_question_timeout_shares_its_senders_single_execution_permit() {
    delegated_question_with_one_permit("use_first").await;
}

async fn delegated_question_with_one_permit(policy: &str) {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = "delegated-question";
    let mut start = json!({"type":"send","command_id":"start","text":"parent-only instruction"});
    if policy == "use_first" {
        // An earlier timer needs fresh capacity. It must not block the worker
        // whose result will release the only permit.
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
    provider.next().await.reply(tool_response(
        "delegate",
        "delegate-worker",
        json!({"name":"worker","task":"verify the change"}),
    ));
    let first = provider.next().await;
    let second = provider.next().await;
    let (parent, worker) = if first.request["messages"]
        .to_string()
        .contains("parent-only instruction")
    {
        (first, second)
    } else {
        (second, first)
    };
    parent.reply(text_response("Waiting for the worker."));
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
    let question = &waiting["agent"]["questions"][0];
    let request = &question["id"];
    assert_eq!(policy, question["if_unanswered"]);
    let main = server.snapshot(id, "main").await;
    assert_eq!("running", main["agent"]["status"]);
    assert_eq!(
        "worker",
        main["agent"]["pending_delegations"]
            [waiting["agent"]["assignment"]["request"].as_str().unwrap()]
    );
    let other = server
        .command(
            "unrelated",
            json!({"type":"send","command_id":"other","text":"other","create":{}}),
        )
        .await;
    assert_eq!(429, other.0);
    assert_eq!("execution_limit", other.1["code"]);
    server
        .submit(
            id,
            json!({"type":"create_agent","command_id":"new","agent":"independent","config":{}}),
        )
        .await;
    let independent = server.command(id, json!({"type":"send","command_id":"independent","agent":"independent","text":"unrelated work"})).await;
    assert_eq!(429, independent.0);

    let expected = if policy == "wait" {
        server.submit(id, json!({"type":"reply_question","agent":"worker","command_id":"reply","request_id":request,"text":"full"})).await;
        "kuku_question_reply"
    } else {
        server.submit(id, json!({"type":"send","agent":"worker","command_id":"steer","text":"report build too"})).await;
        let other_work = provider.next().await;
        assert!(
            other_work.request["messages"]
                .to_string()
                .contains("report build too")
        );
        other_work.reply(text_response("Build 23. Waiting for a choice."));
        server
            .wait_for_snapshot(id, "worker", |snapshot| {
                snapshot["agent"]["status"] == "waiting"
            })
            .await;
        let deadline = std::time::UNIX_EPOCH
            + std::time::Duration::from_millis(question["deadline_ms"].as_u64().unwrap());
        tokio::time::sleep(
            deadline
                .duration_since(std::time::SystemTime::now())
                .unwrap_or_default(),
        )
        .await;
        server.deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
        "kuku_question_default"
    };
    let resumed = tokio::time::timeout(std::time::Duration::from_secs(5), provider.next())
        .await
        .expect("worker must resume using the delegator's permit");
    assert!(resumed.request["messages"].to_string().contains(expected));
    resumed.reply(text_response("Worker proof."));
    let continuation = provider.next().await;
    assert!(
        continuation.request["messages"]
            .to_string()
            .contains("Worker proof.")
    );
    continuation.reply(text_response("Verified."));
    let done = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "Verified."
        })
        .await;
    assert_eq!(main["agent"]["turn"], done["agent"]["turn"]);
    assert!(done["agent"]["pending_delegations"].is_null());
    if policy == "use_first" {
        let earlier = tokio::time::timeout(std::time::Duration::from_secs(5), provider.next())
            .await
            .expect("independent deadline resumes when the permit is released");
        assert!(
            earlier.request["messages"]
                .to_string()
                .contains("Language?")
        );
        earlier.reply(text_response("English."));
        server
            .wait_for_snapshot(id, "earlier", |snapshot| {
                snapshot["agent"]["last_output"] == "English."
            })
            .await;
    }
    provider.assert_idle();
}
