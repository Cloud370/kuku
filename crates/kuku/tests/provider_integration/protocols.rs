#[tokio::test(flavor = "current_thread")]
async fn anthropic_success_returns_text_and_writes_events() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(anthropic_success_returns_text_and_writes_events),
    ) else {
        return;
    };
    let server = MockServer::start();

    let mock = server.mock(|when, then| {
        when.method(POST)
            .path("/v1/messages")
            .header("x-api-key", "test-key")
            .header("anthropic-version", "2023-06-01");
        then.status(200)
            .header("request-id", "req_abc")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_1",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Hello from Claude!"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 5, "output_tokens": 10}
            })));
    });

    let session = open_main(anthropic_options(&env, &server)).await;
    let snapshot = send_and_wait(&session, "input", "say hello", AgentStatus::Idle).await;
    session.close().await.unwrap();

    mock.assert();
    assert_eq!(snapshot.last_output.as_deref(), Some("Hello from Claude!"));
    assert_eq!(snapshot.usage.input_tokens, Some(5));
    assert_eq!(snapshot.usage.output_tokens, Some(10));

    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::Unknown(value)
            if value["kind"] == "runtime.context_admitted"
                && value["message"].to_string().contains("say hello")
    )));
    assert!(
        events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ContextSkills { .. }))
    );
    let steps = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(value) if value["kind"] == "runtime.step_prepared" => Some(value),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(1, steps.len());
    let turn = snapshot.turn.unwrap();
    assert_eq!(steps[0]["turn"], turn);
    let response = events
        .iter()
        .find(|event| {
            matches!(
                &event.payload, EventPayload::ModelResponse { request_id, text, .. }
                    if steps[0]["request_id"] == request_id.as_str() && text == "Hello from Claude!"
            )
        })
        .unwrap();
    let completed = events
        .iter()
        .filter(|event| event.payload.completed_turn() == Some(("main", turn)))
        .collect::<Vec<_>>();
    assert_eq!(1, completed.len());
    assert!(response.id < completed[0].id);
}

#[tokio::test(flavor = "current_thread")]
async fn unsigned_thinking_is_durable_across_three_turns_and_profile_flip() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(unsigned_thinking_is_durable_across_three_turns_and_profile_flip),
    ) else {
        return;
    };
    let server = MockServer::start();
    let mut options = anthropic_options(&env, &server);
    let native = options.config.providers.get_mut("anthropic").unwrap();
    native.base_url = server.url("/unsigned-history");
    native.options.profile = ProviderProfile::Anthropic;
    let mut compatible = native.clone();
    compatible.base_url = server.url("/unsigned-history-flip");
    compatible.options.profile = ProviderProfile::Compatible;
    options
        .config
        .providers
        .insert("compatible".into(), compatible);
    let model = options.config.models[&options.config.default_model].clone();
    options
        .config
        .models
        .insert(kuku::ModelRef::new("compatible", ANTHROPIC_MODEL), model);
    options.session_id = Some("s_unsigned_prefix".into());
    let session = open_main(options.clone()).await;
    let endpoint = "/unsigned-history/v1/messages";
    let mut turns = Vec::new();
    for (turn, prompt, thought, answer) in [
        (1, "prefix turn one", "thought one", "answer one"),
        (2, "prefix turn two", "thought two", "answer two"),
        (3, "prefix turn three", "thought three", "answer three"),
    ] {
        let thinking = if turn == 2 {
            serde_json::json!({"type":"thinking","thinking":thought,"signature":""})
        } else {
            serde_json::json!({"type":"thinking","thinking":thought})
        };
        let response = anthropic_sse_response(serde_json::json!({
            "id": format!("msg_{turn}"),
            "type": "message",
            "role": "assistant",
            "content": [thinking, {"type":"text","text":answer}],
            "stop_reason": "end_turn"
        }));
        let request = server.mock(|when, then| {
            when.method(POST)
                .path(endpoint)
                .body_contains(prompt)
                .matches(common::capture_http_request);
            then.status(200).body(response);
        });
        let snapshot = send_and_wait(
            &session,
            &format!("input-{turn}"),
            prompt,
            AgentStatus::Idle,
        )
        .await;
        assert_eq!(Some(answer), snapshot.last_output.as_deref());
        turns.push((snapshot.turn.unwrap(), thought, answer));
        request.assert();
        request.delete_async().await;
    }
    session.close().await.unwrap();

    let bodies = common::take_http_requests(endpoint);
    assert_eq!(3, bodies.len());
    let stable_prefix = |body: &serde_json::Value| {
        serde_json::json!({
            "model": body["model"],
            "system": body["system"],
            "tools": body["tools"],
            "cache_control": body["cache_control"],
            "thinking": body["thinking"],
            "output_config": body["output_config"],
        })
    };
    assert_eq!(stable_prefix(&bodies[0]), stable_prefix(&bodies[1]));
    assert_eq!(stable_prefix(&bodies[1]), stable_prefix(&bodies[2]));

    for (pair, &(_, _, answer)) in bodies.windows(2).zip(&turns) {
        let previous = pair[0]["messages"].as_array().unwrap();
        let next = pair[1]["messages"].as_array().unwrap();
        assert!(next.starts_with(previous));
        assert_eq!(
            next[previous.len()],
            serde_json::json!({
                "role":"assistant", "content":[{"type":"text", "text":answer}]
            })
        );
    }

    let admitted_history_path = session.events_path();
    let admitted_history_bytes = std::fs::read(admitted_history_path).unwrap();
    let events_before_flip = EventStore::replay(admitted_history_path).unwrap();
    let replay_events = |events: &[kuku::event::StoredEvent]| {
        events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::Unknown(value)
                    if value["kind"] == "runtime.provider_replay"
                        && turns.iter().any(|(turn, _, _)| value["turn"] == *turn) =>
                {
                    Some((value["turn"].as_u64().unwrap(), event.payload.clone()))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let admitted_before_flip = replay_events(&events_before_flip);
    assert_eq!(3, admitted_before_flip.len());
    for &(turn, thought, answer) in &turns {
        assert!(events_before_flip.iter().any(|event| matches!(
            &event.payload,
            EventPayload::ModelResponse {
                turn: event_turn,
                thinking: Some(thinking),
                stop_reason: ModelStopReason::EndTurn,
                ..
            } if *event_turn == turn && thinking == thought
        )));
        let replay = admitted_before_flip
            .iter()
            .find_map(|(event_turn, payload)| (*event_turn == turn).then_some(payload))
            .unwrap();
        let EventPayload::Unknown(value) = replay else {
            panic!("provider replay event must remain durable");
        };
        assert_eq!(
            serde_json::json!([{"type":"text","text":answer}]),
            value["value"]["content"]
        );
    }

    let flipped_request = server.mock(|when, then| {
        when.method(POST)
            .path("/unsigned-history-flip/v1/messages")
            .body_contains("flip provider profile");
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_flip",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type":"thinking","thinking":"compatible thought"},
                    {"type":"text","text":"answer after flip"}
                ],
                "stop_reason": "end_turn"
            })));
    });
    let reopened = Session::open(options).await.unwrap();
    reopened
        .configure_agent(
            "select-compatible",
            "main",
            AgentConfig {
                connection: Some("compatible".into()),
                model: Some(ANTHROPIC_MODEL.into()),
                ..Default::default()
            },
        )
        .unwrap();
    let snapshot = send_and_wait(
        &reopened,
        "flip",
        "flip provider profile",
        AgentStatus::Idle,
    )
    .await;
    assert_eq!(Some("answer after flip"), snapshot.last_output.as_deref());
    let flip_turn = snapshot.turn.unwrap();
    flipped_request.assert();
    reopened.close().await.unwrap();

    let flipped_history_bytes = std::fs::read(admitted_history_path).unwrap();
    assert!(flipped_history_bytes.starts_with(&admitted_history_bytes));
    let events_after_flip = EventStore::replay(admitted_history_path).unwrap();
    assert_eq!(admitted_before_flip, replay_events(&events_after_flip));
    let flip_replay = events_after_flip
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.provider_replay" && value["turn"] == flip_turn =>
            {
                Some(&value["value"]["content"])
            }
            _ => None,
        });
    assert_eq!(
        Some(&serde_json::json!([
            {"type":"thinking","thinking":"compatible thought"},
            {"type":"text","text":"answer after flip"}
        ])),
        flip_replay
    );
}

#[tokio::test(flavor = "current_thread")]
async fn unsigned_thinking_does_not_block_tool_dispatch_through_sdk() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(unsigned_thinking_does_not_block_tool_dispatch_through_sdk),
    ) else {
        return;
    };
    let server = MockServer::start();
    std::fs::write(
        env.workspace.as_path().join("README.md"),
        "# Unsigned thinking",
    )
    .unwrap();
    let endpoint = "/unsigned-thinking-tool/v1/messages";
    let tool_mock = server.mock(|when, then| {
        context_conditions(when, "find files").path(endpoint);
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_unsigned_tool",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type":"thinking","thinking":"I should inspect the workspace."},
                    {"type":"text","text":"Inspecting files."},
                    {"type":"tool_use","id":"toolu_unsigned","name":"find_files","input":{"path":"."}}
                ],
                "stop_reason": "tool_use"
            })));
    });
    let final_mock = server.mock(|when, then| {
        when.method(POST).path(endpoint);
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_unsigned_final",
                "type": "message",
                "role": "assistant",
                "content": [{"type":"text","text":"README.md found."}],
                "stop_reason": "end_turn"
            })));
    });

    let mut options = anthropic_options(&env, &server);
    let provider = options.config.providers.get_mut("anthropic").unwrap();
    provider.base_url = server.url("/unsigned-thinking-tool");
    provider.options.profile = ProviderProfile::Anthropic;
    let session = open_main(options).await;
    let snapshot = send_and_wait(&session, "input", "find files", AgentStatus::Idle).await;
    session.close().await.unwrap();
    tool_mock.assert();
    final_mock.assert();
    assert_eq!(Some("README.md found."), snapshot.last_output.as_deref());

    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ModelResponse {
            thinking: Some(thinking),
            stop_reason: ModelStopReason::ToolUse,
            ..
        } if thinking == "I should inspect the workspace."
    )));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCall {
            tool,
            tool_call_id,
            ..
        } if tool == "find_files" && tool_call_id == "toolu_unsigned"
    )));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { status, model_content, .. }
            if status == "ok" && model_content.contains("README.md")
    )));
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::Unknown(value)
            if value["kind"] == "runtime.provider_replay"
                && value["turn"] == snapshot.turn.unwrap()
                && value["value"]["content"]
                    == serde_json::json!([
                        {"type":"text","text":"Inspecting files."},
                        {"type":"tool_use","id":"toolu_unsigned","name":"find_files","input":{"path":"."}}
                    ])
    )));
}

async fn assert_interrupted_without_dispatch(
    options: SessionOptions,
    prompt: &str,
    expected_reason: ModelStopReason,
) {
    let marker = options.workspace.join("must-not-exist.txt");
    let session = open_main(options).await;
    let snapshot = send_and_wait(&session, "input", prompt, AgentStatus::Interrupted).await;
    session.close().await.unwrap();
    assert!(snapshot.last_error.is_some());
    assert_eq!(snapshot.usage.model_requests, 1);
    assert_eq!(snapshot.usage.output_tokens, Some(37));
    assert!(!marker.exists());

    let events = EventStore::replay(session.events_path()).unwrap();
    let turn = snapshot.turn.unwrap();
    let responses = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ModelResponse {
                turn,
                text,
                stop_reason,
                ..
            } => Some((*turn, text.as_str(), stop_reason)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(responses, [(turn, "partial", &expected_reason)]);
    let interruptions = events
        .iter()
        .filter_map(|event| match event.payload {
            EventPayload::TurnInterrupted { turn, .. } => Some(turn),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(interruptions, [turn]);
    for event in events {
        if expected_reason == ModelStopReason::InvalidResponse {
            assert_ne!(event.payload.kind_name(), "runtime.provider_replay");
        }
        assert!(!matches!(
            &event.payload,
            EventPayload::Unknown(value) if value["kind"] == "runtime.model_retry"
                && value["will_retry"] == true
        ));
        assert!(event.payload.completed_turn().is_none());
        assert!(
            !matches!(
                event.payload.kind_name(),
                "tool.call"
                    | "permission.requested"
                    | "permission.allow"
                    | "permission.deny"
                    | "runtime.tool_arguments_rejected"
                    | "runtime.tool_batch_submitted"
                    | "runtime.tool_prepared"
                    | "runtime.tool_dispatched"
                    | "tool.result"
            ),
            "unexpected event after {expected_reason:?}: {:?}",
            event.payload
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn invalid_provider_tool_batches_interrupt_without_dispatch() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(invalid_provider_tool_batches_interrupt_without_dispatch),
    ) else {
        return;
    };
    // Keep the malformed wire values intact, including a valid sibling call in Chat.
    let chat = serde_json::json!({
        "id":"chat_invalid",
        "choices":[{"delta":{"content":"partial","tool_calls":[
            {"index":0,"id":"valid","function":{"name":"find_files","arguments":"{}"}},
            {"index":1,"id":"bad","function":{"name":"find_files","arguments":{"path":"inside"}}}
        ]},"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":8,"completion_tokens":37}
    });
    let messages = r#"data: {"type":"message_start","message":{"id":"msg_invalid","usage":{"input_tokens":8}}}

data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":"partial"}}

data: {"type":"content_block_stop","index":0}

data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"bad","name":"find_files","input":[1]}}

data: {"type":"content_block_stop","index":1}

data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":37}}

data: {"type":"message_stop"}

"#;
    let responses = responses_sse(
        "resp_invalid",
        "partial",
        r#"data: {"type":"response.output_item.added","output_index":1,"item":{"type":"function_call","call_id":"call","name":"find_files","arguments":""}}

data: {"type":"response.output_item.done","output_index":1,"item":{"type":"function_call","call_id":"call","name":"find_files","arguments":"{}","status":"completed"}}

data: {"type":"response.incomplete","response":{"id":"resp_invalid","status":"incomplete","incomplete_details":{"reason":"tool_calls"},"usage":{"input_tokens":8,"output_tokens":37}}}

"#,
    );
    for (format, model, path, body) in [
        (
            ProviderFormat::OpenAiChat,
            "test-chat",
            "/chat/completions",
            format!("data: {chat}\n\ndata: [DONE]\n\n"),
        ),
        (
            ProviderFormat::Anthropic,
            ANTHROPIC_MODEL,
            "/v1/messages",
            messages.to_string(),
        ),
        (
            ProviderFormat::OpenAiResponses,
            "test-responses",
            "/responses",
            responses,
        ),
    ] {
        let server = MockServer::start();
        let request = server.mock(|when, then| {
            when.method(POST).path(path);
            then.status(200).body(body);
        });
        let config = provider_config(
            format,
            model,
            server.base_url(),
            ApiKey::Plaintext("test-key".into()),
        );
        let options = SessionOptions::new(&env.workspace, &env.home, config);
        assert_interrupted_without_dispatch(
            options,
            "inspect files",
            ModelStopReason::InvalidResponse,
        )
        .await;
        request.assert();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn anthropic_length_interrupts_even_with_a_complete_tool_call() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(anthropic_length_interrupts_even_with_a_complete_tool_call),
    ) else {
        return;
    };
    let server = MockServer::start();
    let request = server.mock(|when, then| {
        when.method(POST)
            .path("/v1/messages")
            .body_contains("finish the task")
            .body_contains(r#""max_tokens":37"#);
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_length",
                "content": [
                    {"type":"text", "text":"partial"},
                    {"type":"tool_use", "id":"toolu_write", "name":"write_file",
                     "input":{"path":"must-not-exist.txt","content":"unexpected"}}
                ],
                "stop_reason": "max_tokens",
                "usage": {"input_tokens": 7, "output_tokens": 37}
            })));
    });
    let mut options = anthropic_options(&env, &server);
    options.limits.max_output_tokens_per_request = Some(37);
    assert_interrupted_without_dispatch(options, "finish the task", ModelStopReason::Length).await;
    request.assert();
}

#[tokio::test(flavor = "current_thread")]
async fn openai_success_returns_text_and_writes_events() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(openai_success_returns_text_and_writes_events),
    ) else {
        return;
    };
    let server = MockServer::start();

    let mock = server.mock(|when, then| {
        when.method(POST)
            .path("/chat/completions")
            .header("authorization", "Bearer openai-key");
        then.status(200)
            .body(openai_sse_response(serde_json::json!({
                "choices": [{"message": {"content": "Hi from GPT!"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 4}
            })));
    });

    let config = provider_config(
        ProviderFormat::OpenAiChat,
        "gpt-5.4-mini",
        server.base_url(),
        ApiKey::Plaintext("openai-key".into()),
    );
    let session = open_main(SessionOptions::new(&env.workspace, &env.home, config)).await;
    let snapshot = send_and_wait(&session, "input", "hi", AgentStatus::Idle).await;
    session.close().await.unwrap();

    mock.assert();
    assert_eq!(snapshot.last_output.as_deref(), Some("Hi from GPT!"));
    assert_eq!(snapshot.usage.input_tokens, Some(3));
    assert_eq!(snapshot.usage.output_tokens, Some(4));
    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(
        events
            .iter()
            .any(|event| event.payload.completed_turn() == Some(("main", snapshot.turn.unwrap())))
    );
    assert!(
        events
            .iter()
            .any(|event| matches!(event.payload, EventPayload::ContextSkills { .. }))
    );
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ModelResponse { ref text, .. } if text == "Hi from GPT!"
    )));
}

#[tokio::test(flavor = "current_thread")]
async fn openai_chat_length_interrupts_without_dispatching_truncated_tool_arguments() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(openai_chat_length_interrupts_without_dispatching_truncated_tool_arguments),
    ) else {
        return;
    };
    let server = MockServer::start();
    let request = server.mock(|when, then| {
        when.method(POST)
            .path("/chat/completions")
            .body_contains("finish the chat task")
            .body_contains(r#""max_tokens":37"#);
        then.status(200)
            .body(openai_sse_response(serde_json::json!({
                "choices": [{
                    "message": {"content": "partial", "tool_calls": [
                        {"id":"call_write", "function":{"name":"write_file",
                            "arguments":r#"{"path":"must-not-exist.txt","content":"#}}
                    ]},
                    "finish_reason":"length"
                }],
                "usage": {"prompt_tokens": 3, "completion_tokens": 37}
            })));
    });
    let config = provider_config(
        ProviderFormat::OpenAiChat,
        "test-chat",
        server.base_url(),
        ApiKey::Plaintext("openai-key".into()),
    );
    let mut options = SessionOptions::new(&env.workspace, &env.home, config);
    options.limits.max_output_tokens_per_request = Some(37);
    assert_interrupted_without_dispatch(options, "finish the chat task", ModelStopReason::Length)
        .await;
    request.assert();
}

#[tokio::test(flavor = "current_thread")]
async fn openai_responses_length_interrupts_with_or_without_an_explicit_limit() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(openai_responses_length_interrupts_with_or_without_an_explicit_limit),
    ) else {
        return;
    };
    for (prefix, limit) in [("/limited", Some(37)), ("/default", None)] {
        let server = MockServer::start();
        let path = format!("{prefix}/responses");
        let request = server.mock(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("finish the responses task")
                .matches(common::capture_http_request);
            then.status(200).body(responses_sse(
                "resp_length",
                "partial",
                concat!(
                    "event: response.incomplete\n",
                    "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_length\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_tokens\"},\"usage\":{\"input_tokens\":8,\"output_tokens\":37}}}\n\n",
                ),
            ));
        });
        let config = provider_config(
            ProviderFormat::OpenAiResponses,
            "test-responses",
            server.url(prefix),
            ApiKey::Plaintext("responses-key".into()),
        );
        let mut options = SessionOptions::new(&env.workspace, &env.home, config);
        options.limits.max_output_tokens_per_request = limit;
        assert_interrupted_without_dispatch(
            options,
            "finish the responses task",
            ModelStopReason::Length,
        )
        .await;
        request.assert();
        let requests = common::take_http_requests(&path);
        assert_eq!(1, requests.len());
        let expected = limit.map(|value| serde_json::json!(value));
        assert_eq!(expected.as_ref(), requests[0].get("max_output_tokens"));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn http_error_writes_model_error_and_turn_end() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(http_error_writes_model_error_and_turn_end),
    ) else {
        return;
    };
    let server = MockServer::start();
    let request = server.mock(|when, then| {
        when.method(POST).path("/v1/messages");
        then.status(401)
            .header("request-id", "req_http_error")
            .body("unauthorized");
    });

    let session = open_main(anthropic_options(&env, &server)).await;
    let snapshot = send_and_wait(&session, "input", "test", AgentStatus::Interrupted).await;
    session.close().await.unwrap();
    request.assert();
    assert!(snapshot.last_error.is_some());
    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.payload, EventPayload::ModelError { kind, .. } if kind == "authentication"
    )));
    assert!(events.iter().any(|event| matches!(
        event.payload, EventPayload::TurnInterrupted { turn, .. } if Some(turn) == snapshot.turn
    )));
    assert!(
        !events
            .iter()
            .any(|event| event.payload.completed_turn().is_some())
    );
}

#[tokio::test(flavor = "current_thread")]
async fn missing_connection_fails_before_writing_session_events() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(missing_connection_fails_before_writing_session_events),
    ) else {
        return;
    };
    let sid = "s_no_cfg";
    let mut config = common::test_config();
    config.providers.clear();
    let mut options = SessionOptions::new(&env.workspace, &env.home, config);
    options.session_id = Some(sid.into());
    let err = Session::open_for_creation(
        options,
        &Input::new("input", "main", "test"),
        &AgentConfig::default(),
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::MissingProviderConfig(_)));
    assert!(!env.events_path(sid).exists());
}

#[tokio::test(flavor = "current_thread")]
async fn api_key_is_not_written_to_events() {
    let Some(env) = TestEnv::enter(module_path!(), stringify!(api_key_is_not_written_to_events))
    else {
        return;
    };
    let server = MockServer::start();
    let request = server.mock(|when, then| {
        when.method(POST)
            .path("/v1/messages")
            .header("x-api-key", "secret-123");
        then.status(200)
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_2",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "ok"}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 1, "output_tokens": 1}
            })));
    });

    let mut options = anthropic_options(&env, &server);
    options
        .config
        .providers
        .get_mut("anthropic")
        .unwrap()
        .api_key = ApiKey::Plaintext("secret-123".into());
    let session = open_main(options).await;
    send_and_wait(&session, "input", "test", AgentStatus::Idle).await;
    session.close().await.unwrap();
    request.assert();
    let raw = std::fs::read_to_string(session.events_path()).unwrap();
    assert!(!raw.contains("secret-123"));
}
