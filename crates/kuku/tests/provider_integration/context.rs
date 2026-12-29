fn assert_project_prefix(bodies: &[serde_json::Value], history: &str) {
    assert_eq!(bodies[0]["tools"], bodies[1]["tools"]);
    let before = bodies[0][history].as_array().unwrap();
    let after = bodies[1][history].as_array().unwrap();
    assert!(after.starts_with(before));
    assert!(!bodies[0].to_string().contains("version two"));
    for (messages, version) in [
        (before.as_slice(), "version one"),
        (&after[before.len()..], "version two"),
    ] {
        let mut rules = messages
            .iter()
            .filter_map(|message| message["content"][0]["text"].as_str())
            .filter(|text| text.starts_with("<kuku_project_instructions "));
        assert!(rules.next().unwrap().contains(version));
        assert!(rules.next().is_none());
        assert_eq!(bodies[1][history].to_string().matches(version).count(), 1);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn anthropic_and_responses_append_changed_project_instructions_on_reopen() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(anthropic_and_responses_append_changed_project_instructions_on_reopen),
    ) else {
        return;
    };
    let server = MockServer::start();
    let instructions = env.workspace.join("AGENTS.md");
    let mut anthropic = anthropic_options(&env, &server);
    anthropic
        .config
        .providers
        .get_mut("anthropic")
        .unwrap()
        .options
        .request = Some(toml::from_str("[body.metadata]\nuser_id = \"{{session_id}}\"").unwrap());
    let responses = SessionOptions::new(
        &env.workspace,
        &env.home,
        provider_config(
            ProviderFormat::OpenAiResponses,
            "test-responses",
            server.base_url(),
            ApiKey::Plaintext("responses-key".into()),
        ),
    );
    for (mut options, path, history) in [
        (anthropic, "/v1/messages", "messages"),
        (responses, "/responses", "input"),
    ] {
        for (command, version, prompt, answer) in [
            ("bootstrap", "version one", "bootstrap turn", "bootstrap ok"),
            ("next", "version two", "next turn", "continued"),
        ] {
            std::fs::write(&instructions, version).unwrap();
            let response = if history == "messages" {
                anthropic_sse_response(serde_json::json!({
                    "id": format!("msg_{command}"),
                    "content": [{"type": "text", "text": answer}],
                    "stop_reason": "end_turn"
                }))
            } else {
                let id = format!("resp_{command}");
                responses_sse(
                    &id,
                    answer,
                    &format!(
                        "event: response.completed\ndata: {}\n\n",
                        serde_json::json!({"type":"response.completed","response":{
                            "id":id,"status":"completed","output":[]
                        }})
                    ),
                )
            };
            let request = server.mock(|when, then| {
                when.method(POST)
                    .path(path)
                    .body_contains(version)
                    .body_contains(prompt)
                    .matches(common::capture_http_request);
                then.status(200).body(response);
            });
            let session = if options.session_id.is_none() {
                open_main(options.clone()).await
            } else {
                Session::open(options.clone()).await.unwrap()
            };
            let snapshot = send_and_wait(&session, command, prompt, AgentStatus::Idle).await;
            assert_eq!(snapshot.last_output.as_deref(), Some(answer));
            options.session_id = Some(session.id().into());
            session.close().await.unwrap();
            request.assert();
            request.delete_async().await;
            if command == "next" {
                let events = EventStore::replay(session.events_path()).unwrap();
                assert_eq!(
                    1,
                    events
                        .iter()
                        .filter(|event| event.payload.kind_name() == "runtime.context_segment")
                        .count()
                );
            }
        }

        let bodies = common::take_http_requests(path);
        assert_eq!(2, bodies.len());
        if history == "messages" {
            let correlation = bodies[0]["metadata"]["user_id"].as_str().unwrap();
            assert!(correlation.starts_with("kuku-"));
            assert!(!correlation.contains(options.session_id.as_deref().unwrap()));
            assert_eq!(bodies[0]["metadata"], bodies[1]["metadata"]);
            assert_eq!(bodies[0]["system"], bodies[1]["system"]);
            assert_eq!(bodies[0]["cache_control"], bodies[1]["cache_control"]);
        }
        assert_project_prefix(&bodies, history);
    }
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
