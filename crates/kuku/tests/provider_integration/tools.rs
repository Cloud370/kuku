#[tokio::test(flavor = "current_thread")]
async fn executes_find_files_and_continues_to_final_response() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(executes_find_files_and_continues_to_final_response),
    ) else {
        return;
    };
    let server = MockServer::start();
    std::fs::write(env.workspace.as_path().join("README.md"), "# Project").unwrap();
    std::fs::create_dir_all(env.workspace.as_path().join("src")).unwrap();
    std::fs::write(env.workspace.as_path().join("src/main.rs"), "fn main() {}").unwrap();

    let tool_mock = server.mock(|when, then| {
        context_conditions(when, "find files")
            .method(POST)
            .path("/v1/messages");
        then.status(200)
            .header("request-id", "req_tool")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_tool",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "I will inspect files."},
                    {"type": "tool_use", "id": "toolu_01", "name": "find_files", "input": {"path": "."}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 5, "output_tokens": 6}
            })));
    });
    let catch_all = server.mock(|when, then| {
        when.method(POST).path("/v1/messages");
        then.status(200)
            .header("request-id", "req_final")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_final",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "I found README.md and the src directory."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 10, "output_tokens": 8}
            })));
    });

    let session = open_main(anthropic_options(&env, &server)).await;
    let snapshot = send_and_wait(&session, "input", "find files", AgentStatus::Idle).await;
    session.close().await.unwrap();

    tool_mock.assert();
    catch_all.assert();
    assert_eq!(
        snapshot.last_output.as_deref(),
        Some("I found README.md and the src directory.")
    );

    let events = EventStore::replay(session.events_path()).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.payload.kind_name() == "runtime.step_prepared")
            .count(),
        2
    );
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ModelResponse {
            input_tokens_total: Some(_),
            ..
        }
    )));
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolCall { ref tool, ref tool_call_id, .. }
            if tool == "find_files" && tool_call_id == "toolu_01"
    )));
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolResult { ref status, ref model_content, .. }
            if status == "ok" && model_content.lines().eq(["src/", "README.md"])
    )));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e.payload,
                EventPayload::PermissionAllow { .. } | EventPayload::PermissionDeny { .. }
            ))
            .count(),
        1
    );
}

#[tokio::test(flavor = "current_thread")]
async fn executes_list_skills_and_continues_to_final_response() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(executes_list_skills_and_continues_to_final_response),
    ) else {
        return;
    };
    let server = MockServer::start();
    let mut options = anthropic_options(&env, &server);
    options.config.discovery.extra_project_paths = vec![env.workspace.join(".claude")];
    let skill_dir = env
        .workspace
        .as_path()
        .join(".claude")
        .join("skills")
        .join("review");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: review\ndescription: Review code carefully\n---\n\nReview instructions.\n",
    )
    .unwrap();

    let tool_mock = server.mock(|when, then| {
        context_conditions(when, "browse skills")
            .method(POST)
            .path("/v1/messages");
        then.status(200)
            .header("request-id", "req_list_skills")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_tool",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "I will list skills."},
                    {"type": "tool_use", "id": "toolu_list_skills", "name": "list_skills", "input": {"limit": 5}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 5, "output_tokens": 6}
            })));
    });
    let final_mock = server.mock(|when, then| {
        when.method(POST).path("/v1/messages");
        then.status(200)
            .header("request-id", "req_final")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_final",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Listed skills."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 10, "output_tokens": 8}
            })));
    });

    let session = open_main(options).await;
    let snapshot = send_and_wait(&session, "input", "browse skills", AgentStatus::Idle).await;
    session.close().await.unwrap();

    tool_mock.assert();
    final_mock.assert();
    assert_eq!(snapshot.last_output.as_deref(), Some("Listed skills."));

    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolCall { ref tool, ref tool_call_id, .. }
            if tool == "list_skills" && tool_call_id == "toolu_list_skills"
    )));
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolResult {
            ref status,
            ref model_content,
            ref structured,
            ..
        } if status == "ok"
            && model_content.contains("review")
            && structured.as_ref().is_some_and(|value| {
                value["skills"]
                    .as_array()
                    .is_some_and(|skills| skills.iter().any(|skill| skill["name"] == "review"))
            })
    )));
}

#[tokio::test(flavor = "current_thread")]
async fn executes_read_file_and_search_text() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(executes_read_file_and_search_text),
    ) else {
        return;
    };
    let server = MockServer::start();
    std::fs::write(
        env.workspace.as_path().join("README.md"),
        "# Project\nTODO root\nDone\n",
    )
    .unwrap();
    std::fs::create_dir_all(env.workspace.as_path().join("docs")).unwrap();
    std::fs::write(env.workspace.as_path().join("docs/tools.md"), "TODO docs\n").unwrap();

    let tool_mock = server.mock(|when, then| {
        context_conditions(when, "read and search")
            .method(POST)
            .path("/v1/messages");
        then.status(200)
            .header("request-id", "req_tool")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_tool",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "I will read and search."},
                    {"type": "tool_use", "id": "toolu_read", "name": "read_file", "input": {"path": "README.md", "limit": 2}},
                    {"type": "tool_use", "id": "toolu_search", "name": "search_text", "input": {"pattern": "TODO", "view": "lines"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 5, "output_tokens": 6}
            })));
    });
    let catch_all = server.mock(|when, then| {
        when.method(POST).path("/v1/messages");
        then.status(200)
            .header("request-id", "req_final")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_final",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Read and search complete."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 10, "output_tokens": 8}
            })));
    });

    let session = open_main(anthropic_options(&env, &server)).await;
    let snapshot = send_and_wait(&session, "input", "read and search", AgentStatus::Idle).await;
    session.close().await.unwrap();

    tool_mock.assert();
    catch_all.assert();
    assert_eq!(
        snapshot.last_output.as_deref(),
        Some("Read and search complete.")
    );

    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolCall { ref tool, ref tool_call_id, .. }
            if tool == "read_file" && tool_call_id == "toolu_read"
    )));
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolCall { ref tool, ref tool_call_id, .. }
            if tool == "search_text" && tool_call_id == "toolu_search"
    )));
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolResult { ref status, ref model_content, ref structured, .. }
            if status == "ok"
                && model_content.contains("1\t# Project")
                && structured.as_ref().is_some_and(|value| value["kind"] == "file_content" && value["read_event_id"].as_u64().is_some())
    )));
    assert!(events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolResult { ref status, ref model_content, ref structured, .. }
            if status == "ok"
                && model_content.contains("README.md:2: TODO root")
                && structured.as_ref().is_some_and(|value| value["kind"] == "search_results")
    )));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(
                e.payload,
                EventPayload::PermissionAllow { .. } | EventPayload::PermissionDeny { .. }
            ))
            .count(),
        2
    );
}

#[tokio::test(flavor = "current_thread")]
async fn each_slot_read_file_persists_its_own_read_event_id() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(each_slot_read_file_persists_its_own_read_event_id),
    ) else {
        return;
    };
    let server = MockServer::start();
    std::fs::write(env.workspace.as_path().join("README.md"), "# Project\n").unwrap();
    std::fs::create_dir_all(env.workspace.as_path().join("docs")).unwrap();
    std::fs::write(env.workspace.as_path().join("docs/tools.md"), "# Tools\n").unwrap();

    let tool_mock = server.mock(|when, then| {
        context_conditions(when, "read two files")
            .method(POST)
            .path("/v1/messages");
        then.status(200)
            .header("request-id", "req_tool")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_tool",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "I will read both files."},
                    {"type": "tool_use", "id": "toolu_read_1", "name": "read_file", "input": {"path": "README.md"}},
                    {"type": "tool_use", "id": "toolu_read_2", "name": "read_file", "input": {"path": "docs/tools.md"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 5, "output_tokens": 6}
            })));
    });
    let final_mock = server.mock(|when, then| {
        when.method(POST).path("/v1/messages");
        then.status(200)
            .header("request-id", "req_final")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_final",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Reads complete."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 10, "output_tokens": 8}
            })));
    });

    let session = open_main(anthropic_options(&env, &server)).await;
    let snapshot = send_and_wait(&session, "input", "read two files", AgentStatus::Idle).await;
    session.close().await.unwrap();

    tool_mock.assert();
    final_mock.assert();
    assert_eq!(snapshot.last_output.as_deref(), Some("Reads complete."));

    let events = EventStore::replay(session.events_path()).unwrap();
    let read_events = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                status,
                structured: Some(structured),
                ..
            } if status == "ok" && structured["kind"] == "file_content" => {
                Some((event.id, structured))
            }
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(read_events.len(), 2);
    for (event_id, structured) in read_events {
        assert_eq!(structured["read_event_id"], event_id);
    }
}

#[tokio::test(flavor = "current_thread")]
async fn read_file_range_disambiguates_a_following_edit() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(read_file_range_disambiguates_a_following_edit),
    ) else {
        return;
    };
    let server = MockServer::start();
    std::fs::write(
        env.workspace.as_path().join("README.md"),
        "alpha\nbeta\nbeta\n",
    )
    .unwrap();

    let read_mock = server.mock(|when, then| {
        context_conditions(when, "read then edit")
            .method(POST)
            .path("/v1/messages");
        then.status(200)
            .header("request-id", "req_read")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_read",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "I will read the file first."},
                    {"type": "tool_use", "id": "toolu_read", "name": "read_file", "input": {"path": "README.md", "start_line": 2, "limit": 1}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 5, "output_tokens": 6}
            })));
    });
    let edit_mock = server.mock(|when, then| {
        when.method(POST)
            .path("/v1/messages")
            .matches(has_read_tool_result_only);
        then.status(200)
            .header("request-id", "req_edit")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_edit",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "Now I can edit it."},
                    {"type": "tool_use", "id": "toolu_edit", "name": "edit_file", "input": {"path": "README.md", "old_text": "beta", "new_text": "gamma", "brief": "rename beta"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 7, "output_tokens": 8}
            })));
    });
    let final_mock = server.mock(|when, then| {
        when.method(POST)
            .path("/v1/messages")
            .matches(has_edit_tool_result);
        then.status(200)
            .header("request-id", "req_final")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_final",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Edit complete."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 10, "output_tokens": 8}
            })));
    });

    let session = open_main(anthropic_options(&env, &server)).await;
    let snapshot = send_and_wait(&session, "input", "read then edit", AgentStatus::Idle).await;
    session.close().await.unwrap();

    read_mock.assert();
    edit_mock.assert();
    final_mock.assert();
    assert_eq!(snapshot.last_output.as_deref(), Some("Edit complete."));

    let events = EventStore::replay(session.events_path()).unwrap();
    let read_event = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolResult {
                status,
                structured: Some(structured),
                ..
            } if status == "ok" && structured["kind"] == "file_content" => {
                Some((event.id, structured))
            }
            _ => None,
        })
        .expect("missing read_file tool result");
    assert_eq!(read_event.1["path"], "README.md");
    assert_eq!(read_event.1["read_event_id"], read_event.0);
    assert!(read_event.1["read_event_id"].as_u64().unwrap() > 0);
    assert_eq!(false, read_event.1["is_full_file_snapshot"]);
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { status, structured: Some(structured), .. }
            if status == "ok" && structured["kind"] == "file_edit"
    )));
    assert_eq!(
        "alpha\ngamma\nbeta\n",
        std::fs::read_to_string(env.workspace.as_path().join("README.md")).unwrap()
    );
}

#[tokio::test(flavor = "current_thread")]
async fn same_batch_read_file_range_disambiguates_edit() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(same_batch_read_file_range_disambiguates_edit),
    ) else {
        return;
    };
    let server = MockServer::start();
    std::fs::write(
        env.workspace.as_path().join("README.md"),
        "alpha\nbeta\nbeta\n",
    )
    .unwrap();

    let tool_mock = server.mock(|when, then| {
        context_conditions(when, "read then edit same batch")
            .method(POST)
            .path("/v1/messages");
        then.status(200)
            .header("request-id", "req_tool")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_tool",
                "type": "message",
                "role": "assistant",
                "content": [
                    {"type": "text", "text": "I will read and then edit the file."},
                    {"type": "tool_use", "id": "toolu_read", "name": "read_file", "input": {"path": "README.md", "start_line": 3, "limit": 1}},
                    {"type": "tool_use", "id": "toolu_edit", "name": "edit_file", "input": {"path": "README.md", "old_text": "beta", "new_text": "gamma", "brief": "rename beta"}}
                ],
                "stop_reason": "tool_use",
                "usage": {"input_tokens": 5, "output_tokens": 6}
            })));
    });
    let final_mock = server.mock(|when, then| {
        when.method(POST)
            .path("/v1/messages")
            .matches(has_read_and_edit_tool_results);
        then.status(200)
            .header("request-id", "req_final")
            .body(anthropic_sse_response(serde_json::json!({
                "id": "msg_final",
                "type": "message",
                "role": "assistant",
                "content": [{"type": "text", "text": "Same-batch edit complete."}],
                "stop_reason": "end_turn",
                "usage": {"input_tokens": 10, "output_tokens": 8}
            })));
    });

    let session = open_main(anthropic_options(&env, &server)).await;
    let snapshot = send_and_wait(
        &session,
        "input",
        "read then edit same batch",
        AgentStatus::Idle,
    )
    .await;
    session.close().await.unwrap();

    tool_mock.assert();
    final_mock.assert();
    assert_eq!(
        snapshot.last_output.as_deref(),
        Some("Same-batch edit complete.")
    );
    assert_eq!(
        "alpha\nbeta\ngamma\n",
        std::fs::read_to_string(env.workspace.as_path().join("README.md")).unwrap()
    );

    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { status, structured: Some(structured), .. }
            if status == "ok" && structured["kind"] == "file_edit"
    )));
}

#[tokio::test(flavor = "current_thread")]
async fn session_approval_controls_command_dispatch_and_returns_the_result_to_anthropic() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(session_approval_controls_command_dispatch_and_returns_the_result_to_anthropic),
    ) else {
        return;
    };
    for (allow, answer) in [
        (true, "Command completed."),
        (false, "Command was blocked."),
    ] {
        let server = MockServer::start();
        let tool_mock = server.mock(|when, then| {
            context_conditions(when, "run tests")
                .method(POST)
                .path("/v1/messages");
            then.status(200)
                .header("request-id", "req_tool")
                .body(anthropic_sse_response(serde_json::json!({
                    "id": "msg_tool",
                    "content": [
                        {"type":"text", "text":"I will run a command."},
                        {"type":"tool_use", "id":"toolu_cmd", "name":"run_command",
                         "input":common::shell_args("echo approved")}
                    ],
                    "stop_reason": "tool_use",
                    "usage": {"input_tokens": 5, "output_tokens": 6}
                })));
        });
        let final_mock = server.mock(|when, then| {
            when.method(POST)
                .path("/v1/messages")
                .body_contains(r#""tool_use_id":"toolu_cmd""#)
                .body_contains(if allow {
                    r#""is_error":false"#
                } else {
                    r#""is_error":true"#
                });
            then.status(200)
                .header("request-id", "req_final")
                .body(anthropic_sse_response(serde_json::json!({
                    "id": "msg_final",
                    "content": [{"type":"text", "text":answer}],
                    "stop_reason": "end_turn",
                    "usage": {"input_tokens": 10, "output_tokens": 8}
                })));
        });

        let mut options = anthropic_options(&env, &server);
        options.permission_mode = kuku::permission::PermissionMode::Ask;
        let session = open_main(options).await;
        let receipt = session
            .send(Input::new("input", "main", "run tests"))
            .unwrap();
        let waiting = session.wait_for_agent("main").await.unwrap();
        assert_eq!(
            waiting.status,
            AgentStatus::Waiting,
            "{:?}",
            waiting.last_error
        );
        let turn = waiting.turn.unwrap();
        assert_eq!(
            session.input_outcome(&receipt).unwrap(),
            kuku::InputOutcome::Waiting { turn }
        );
        let request = waiting.permission.unwrap();
        assert_eq!(request.tool_call_id, "toolu_cmd");
        final_mock.assert_hits(0);
        session
            .reply_permission("reply", "main", &request.id, allow)
            .unwrap();
        let outcome = tokio::time::timeout(
            common::SESSION_EVENT_TIMEOUT,
            session.wait_for_input(&receipt),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            outcome,
            kuku::InputOutcome::Completed {
                turn,
                output: Some(answer.into())
            }
        );
        session.close().await.unwrap();
        tool_mock.assert();
        final_mock.assert();

        let events = EventStore::replay(session.events_path()).unwrap();
        assert!(events.iter().any(|event| matches!(
            &event.payload,
            EventPayload::ToolCall { tool, tool_call_id, .. }
                if tool == "run_command" && tool_call_id == "toolu_cmd"
        )));
        let decisions = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::PermissionAllow {
                    tool_call_id, tool, ..
                } if tool_call_id == "toolu_cmd" && tool == "run_command" => Some(true),
                EventPayload::PermissionDeny {
                    tool_call_id, tool, ..
                } if tool_call_id == "toolu_cmd" && tool == "run_command" => Some(false),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(decisions, [allow]);
        assert_eq!(usize::from(allow), events.iter().filter(|event| matches!(
            &event.payload,
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.tool_dispatched" && value["tool_call_id"] == "toolu_cmd"
        )).count());
        let results = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    model_content,
                    structured,
                    ..
                } if tool_call_id == "toolu_cmd" => Some((status, model_content, structured)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(1, results.len());
        let (status, content, structured) = results[0];
        if allow {
            assert_eq!(status, "ok");
            let facts = structured.as_ref().unwrap();
            assert_eq!(facts["exit_code"], 0);
            assert_eq!(facts["output_preview"].as_str().unwrap().trim(), "approved");
        } else {
            assert_eq!(status, "blocked");
            assert!(content.contains("host denied tool action"));
        }
    }
}
