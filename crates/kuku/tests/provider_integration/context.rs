#[tokio::test(flavor = "current_thread")]
async fn anthropic_reopen_keeps_project_instructions_and_the_admitted_prefix() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(anthropic_reopen_keeps_project_instructions_and_the_admitted_prefix),
    ) else {
        return;
    };
    let server = MockServer::start();
    let instructions = env.workspace.join("AGENTS.md");
    std::fs::write(&instructions, "version one").unwrap();
    let mut options = anthropic_options(&env, &server);
    options
        .config
        .providers
        .get_mut("anthropic")
        .unwrap()
        .options
        .request = Some(toml::from_str("[body.metadata]\nuser_id = \"{{session_id}}\"").unwrap());
    let bootstrap = server.mock(|when, then| {
        when.method(POST)
            .path("/v1/messages")
            .body_contains("version one")
            .body_contains("bootstrap turn")
            .matches(common::capture_http_request);
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_first",
                "content": [{"type": "text", "text": "bootstrap ok"}],
                "stop_reason": "end_turn"
            })));
    });
    let session = open_main(options.clone()).await;
    let first = send_and_wait(&session, "bootstrap", "bootstrap turn", AgentStatus::Idle).await;
    assert_eq!(first.last_output.as_deref(), Some("bootstrap ok"));
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();
    bootstrap.assert();
    bootstrap.delete_async().await;

    std::fs::write(instructions, "version two").unwrap();
    let follow_up = server.mock(|when, then| {
        when.method(POST)
            .path("/v1/messages")
            .body_contains("next turn")
            .matches(common::capture_http_request);
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_second",
                "content": [{"type": "text", "text": "continued"}],
                "stop_reason": "end_turn"
            })));
    });
    let reopened = Session::open(options).await.unwrap();
    let second = send_and_wait(&reopened, "next", "next turn", AgentStatus::Idle).await;
    assert_eq!(second.last_output.as_deref(), Some("continued"));
    reopened.close().await.unwrap();

    follow_up.assert();
    let bodies = common::take_http_requests("/v1/messages");
    assert_eq!(2, bodies.len());
    let correlation = bodies[0]["metadata"]["user_id"].as_str().unwrap();
    assert!(correlation.starts_with("kuku-"));
    assert!(!correlation.contains(session.id()));
    assert_eq!(bodies[0]["metadata"], bodies[1]["metadata"]);
    assert_eq!(bodies[0]["system"], bodies[1]["system"]);
    assert_eq!(bodies[0]["tools"], bodies[1]["tools"]);
    let messages = bodies[1]["messages"].as_array().unwrap();
    assert!(messages.starts_with(bodies[0]["messages"].as_array().unwrap()));
    assert!(!bodies[1].to_string().contains("version two"));
    let events = EventStore::replay(reopened.events_path()).unwrap();
    assert_eq!(
        1,
        events
            .iter()
            .filter(|event| event.payload.kind_name() == "runtime.context_segment")
            .count()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn anthropic_request_orders_admitted_input_reply_and_new_input() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(anthropic_request_orders_admitted_input_reply_and_new_input),
    ) else {
        return;
    };
    let server = MockServer::start();
    let session = open_main(anthropic_options(&env, &server)).await;
    for (command, prompt, answer) in [
        ("first", "first input", "assistant history reply"),
        ("next", "live input", "ordered ok"),
    ] {
        let request = server.mock(|when, then| {
            when.method(POST)
                .path("/v1/messages")
                .body_contains(prompt)
                .matches(common::capture_http_request);
            then.status(200)
                .body(anthropic_sse_response(serde_json::json!({
                    "id": format!("msg_{command}"),
                    "content": [{"type":"text", "text":answer}],
                    "stop_reason": "end_turn"
                })));
        });
        let snapshot = send_and_wait(&session, command, prompt, AgentStatus::Idle).await;
        assert_eq!(snapshot.last_output.as_deref(), Some(answer));
        request.assert();
        request.delete_async().await;
    }
    session.close().await.unwrap();

    let requests = common::take_http_requests("/v1/messages");
    assert_eq!(requests.len(), 2);
    let first = requests[0]["messages"].as_array().unwrap();
    let next = requests[1]["messages"].as_array().unwrap();
    assert!(next.starts_with(first));
    assert_eq!(first.last().unwrap()["content"][0]["text"], "first input");
    assert_eq!(next[first.len()]["role"], "assistant");
    assert_eq!(
        next[first.len()]["content"][0]["text"],
        "assistant history reply"
    );
    let current = next.last().unwrap();
    assert_eq!(current["role"], "user");
    assert_eq!(current["content"][0]["text"], "live input");
}

#[tokio::test(flavor = "current_thread")]
async fn first_turn_request_includes_budgeted_skill_block_and_hints() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(first_turn_request_includes_budgeted_skill_block_and_hints),
    ) else {
        return;
    };
    let server = MockServer::start();
    let skill_root = env.workspace.join(".claude");
    let skill_dir = skill_root.join("skills").join("tdd");
    let mut options = anthropic_options(&env, &server);
    options.config.discovery.extra_project_paths = vec![skill_root];
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: tdd\ndescription: Write tests first\n---\n\nInstructions.\n",
    )
    .unwrap();

    let request = server.mock(|when, then| {
        context_conditions(when, "show skills")
            .method(POST)
            .path("/v1/messages")
            .body_contains("<kuku_skills>")
            .body_contains("<kuku_skill_catalog>")
            .body_contains("Complete Skill catalog: 2 names")
            .body_contains("kuku-docs — Explain how to use this version of kuku")
            .body_contains("tdd — Write tests first")
            .body_contains("Use list_skills to browse available skills.")
            .body_contains("Use search_skills to find skills by task or workflow.");
        then.status(200)
            .header("request-id", "req_skills")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_skills",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "skills ok"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 10, "output_tokens": 8}
            })));
    });
    let session = open_main(options).await;
    let snapshot = send_and_wait(&session, "input", "show skills", AgentStatus::Idle).await;
    session.close().await.unwrap();

    request.assert();
    assert_eq!(snapshot.last_output.as_deref(), Some("skills ok"));
}
