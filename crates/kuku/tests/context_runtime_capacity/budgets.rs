use std::collections::BTreeMap;

use super::{
    CHECKPOINT, EARLIER_REPLY, MockServer, POST, WIRE_LIMIT, agent, common, facts, idle, last_user,
    options, request_body, response,
};
use kuku::event::{EventPayload, EventStore};
use kuku::{AgentStatus, Input, NamedValueSource, OutputRead, Session};
use serde_json::{Value, json};

const PAGE_BYTES: usize = 8192;
const PAGE_COUNT: usize = 15;
const QUERY: &str = "Scan the saved output pages.";
const EARLIER: &str = "Previously answered request.";
const AFTER_REWIND: &str = "What remained before the scan?";
const FOLLOW_UP: &str = "Continue using the recorded references.";

#[tokio::test]
async fn a_large_request_with_token_headroom_only_obeys_an_explicit_byte_limit() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap()
        .context_window = Some(1_048_576);
    config.limits.max_input_bytes = 256 * 1024;
    let text = "\\".repeat(config.limits.max_input_bytes);
    let provider = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                request.body.as_ref().unwrap().len() > 512 * 1024
                    && last_user(&request_body(request))
                        .is_some_and(|text| !text.contains("Write a checkpoint"))
            });
            then.status(200)
                .body(response(json!({"content":"received"}), "stop"));
        })
        .await;

    let session = Session::open(config.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session.send(Input::new("large", "main", &text)).unwrap();
    idle(&session, "main").await;
    assert_eq!(
        session.agent("main").unwrap().last_output.as_deref(),
        Some("received")
    );
    session.close().await.unwrap();

    config.limits.max_request_bytes = Some(512 * 1024);
    let limited = Session::open(config).await.unwrap();
    limited.create_agent("create", "main", agent()).unwrap();
    limited.send(Input::new("large", "main", text)).unwrap();
    let interrupted = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let state = limited.agent("main").unwrap();
            if state.status != AgentStatus::Running {
                break state;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(interrupted.status, AgentStatus::Interrupted);
    assert!(
        interrupted
            .last_error
            .unwrap()
            .contains("configured byte limit")
    );
    limited.close().await.unwrap();
    provider.assert_hits_async(1).await;
}

#[tokio::test]
async fn checkpoint_can_use_model_output_limit_and_store_over_sixteen_kib() {
    checkpoint_with_output_ceiling(200_000).await;
}

#[tokio::test]
async fn a_generation_ceiling_equal_to_the_window_still_allows_compaction() {
    checkpoint_with_output_ceiling(32_768).await;
}

async fn checkpoint_with_output_ceiling(context_window: u32) {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    let settings = config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap();
    settings.context_window = Some(context_window);
    settings.max_output_tokens = Some(32_768);

    let checkpoint = "# Completed work\nVerified facts and retained pointers.\n".repeat(330);
    assert!(checkpoint.len() > 16 * 1024);
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body).is_some_and(|text| text.starts_with("Write a checkpoint"))
                    && body
                        .get("max_tokens")
                        .or_else(|| body.get("max_completion_tokens"))
                        .and_then(serde_json::Value::as_u64)
                        .is_some_and(|limit| (4097..=32_768).contains(&limit))
            });
            then.status(200)
                .body(response(json!({"content":checkpoint}), "stop"));
        })
        .await;
    let main = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request))
                    .is_some_and(|text| !text.starts_with("Write a checkpoint"))
            });
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(config).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new("old", "main", "Retain this fact. ".repeat(3200)))
        .unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("recent", "main", "Recent work"))
        .unwrap();
    idle(&session, "main").await;
    session.compact_command("checkpoint", "main").unwrap();
    idle(&session, "main").await;

    let events = kuku::event::EventStore::replay(session.events_path()).unwrap();
    let compaction = facts(&events, "runtime.compaction_finished", "main");
    assert_eq!(compaction.len(), 1);
    assert_eq!("completed", compaction[0]["status"]);
    assert_eq!("end_turn", compaction[0]["stop_reason"]);
    assert_eq!(10, compaction[0]["summary_output_tokens"]);
    assert!(
        compaction[0]["estimated_input_tokens_before"]
            .as_u64()
            .unwrap()
            > compaction[0]["estimated_input_tokens_after"]
                .as_u64()
                .unwrap()
    );
    assert_eq!(Some(checkpoint.trim()), compaction[0]["summary"].as_str());
    session.close().await.unwrap();
    main.assert_hits_async(2).await;
    summary.assert_hits_async(1).await;
}

#[tokio::test]
async fn one_small_tool_result_does_not_retry_a_failed_pressure_checkpoint() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    config.config.handoff.threshold = 0.25;
    config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap()
        .context_window = Some(60_000);
    std::fs::write(workspace.path().join("guide.txt"), "verified contents").unwrap();
    let reply = |message, reason| {
        common::openai_sse_response(json!({
            "id":"pressure", "model":"context-fixture",
            "choices":[{"message":message,"finish_reason":reason}],
            "usage":{"prompt_tokens":18000,"completion_tokens":10}
        }))
    };
    let previous = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request))
                    .is_some_and(|text| text.starts_with("Prior context:"))
            });
            then.status(200)
                .body(reply(json!({"content":"Prior work complete."}), "stop"));
        })
        .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request))
                    .is_some_and(|text| text.starts_with("Write a checkpoint"))
            });
            then.status(200)
                .body(response(json!({"content":" "}), "stop"));
        })
        .await;
    let read = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body) == Some("Read the guide.")
                    && !body.to_string().contains("verified contents")
            });
            then.status(200).body(reply(
                json!({"tool_calls":[{"id":"small-read","type":"function",
            "function":{"name":"read_file","arguments":"{\"path\":\"guide.txt\"}"}}]}),
                "tool_calls",
            ));
        })
        .await;
    let finish = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body) == Some("Read the guide.")
                    && body.to_string().contains("verified contents")
            });
            then.status(200)
                .body(reply(json!({"content":"Guide verified."}), "stop"));
        })
        .await;
    let session = Session::open(config).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new(
            "old",
            "main",
            format!(
                "Prior context: {}",
                "retained source material ".repeat(1050)
            ),
        ))
        .unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("read", "main", "Read the guide."))
        .unwrap();
    idle(&session, "main").await;
    assert_eq!(
        Some("Guide verified."),
        session.agent("main").unwrap().last_output.as_deref()
    );
    let journal = EventStore::replay(session.events_path()).unwrap();
    let completed = facts(&journal, "runtime.compaction_finished", "main");
    assert_eq!(1, completed.len());
    assert_eq!("failed", completed[0]["status"]);
    session.close().await.unwrap();
    previous.assert_hits_async(1).await;
    summary.assert_hits_async(1).await;
    read.assert_hits_async(1).await;
    finish.assert_hits_async(1).await;
}

fn page_results(body: &Value) -> Vec<(&str, &str)> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["role"] == "tool")
        .map(|entry| {
            (
                entry["tool_call_id"].as_str().unwrap(),
                entry["content"].as_str().unwrap(),
            )
        })
        .filter(|(id, _)| id.starts_with("page-"))
        .collect()
}

fn page_data(index: usize) -> String {
    let header = format!("payload-page-{index:02}\n");
    format!("{header}{}", "x".repeat(PAGE_BYTES - header.len()))
}

#[tokio::test]
async fn overflow_summary_bounds_large_assistant_evidence_and_keeps_the_latest_batch() {
    const PRIOR: &str = "Older evidence from the completed turn.";
    const LATEST: &str = "Latest evidence before checking the file.";
    const CURRENT: &str = "Check the fixture and report.";
    const HOOK: &str = "Keep the just-issued runtime instruction verbatim.";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("seed.txt"), "workspace fact").unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        config.config.plugin.enabled = true;
        let package = workspace.path().join(".kuku/packages/context-fixture");
        std::fs::create_dir_all(&package).unwrap();
        std::fs::write(
            package.join("kuku.toml"),
            format!(
                "[package]\nname = 'context-fixture'\nversion = '1.0.0'\n[[hooks]]\nevent = 'model.post_response'\ncommand = 'context.sh'\nmatcher = 'text contains \"{LATEST}\"'\n"
            ),
        )
        .unwrap();
        let script = package.join("context.sh");
        let output = json!({"additional_context": HOOK});
        std::fs::write(&script, format!("#!/bin/sh\nprintf '%s\\n' '{output}'\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let model = config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap();
    model.context_window = Some(38_000);
    model.max_output_tokens = Some(8_000);
    let earlier = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(|request| last_user(&request_body(request)) == Some(EARLIER));
            then.status(200).body(response(
                json!({"content":format!("{PRIOR}{}", "p".repeat(80_000))}),
                "stop",
            ));
        })
        .await;
    let check = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body) == Some(CURRENT)
                    && !body.to_string().contains(LATEST)
                    && !body.to_string().contains("<kuku_checkpoint>")
            });
            then.status(200).body(response(
                json!({
                    "content":format!("{LATEST}{}", "z".repeat(68_000)),
                    "tool_calls":[{"id":"stat-seed","type":"function","function":{
                        "name":"stat_file","arguments":r#"{"path":"seed.txt"}"#}}],
                }),
                "tool_calls",
            ));
        })
        .await;
    let overflow = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains(LATEST)
                .matches(|request| {
                    let body = request_body(request);
                    let expected_last = if cfg!(unix) { HOOK } else { CURRENT };
                    last_user(&body).is_some_and(|text| text.contains(expected_last))
                });
            then.status(400).json_body(
                json!({"error":{"code":"context_length_exceeded","message":"test overflow"}}),
            );
        })
        .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains(PRIOR)
                .body_contains(LATEST)
                .body_contains("stat-seed")
                .body_contains(CURRENT)
                .body_contains("Additional content remains in the Session")
                .matches(|request| {
                    last_user(&request_body(request))
                        .is_some_and(|text| text.starts_with("Write a checkpoint"))
                });
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    let replacement = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("<kuku_checkpoint>")
                .matches(|request| {
                    let body = request_body(request);
                    let expected_last = if cfg!(unix) { HOOK } else { CURRENT };
                    last_user(&body).is_some_and(|text| text.contains(expected_last))
                        && body.to_string().contains(CURRENT)
                        && !body.to_string().contains("stat-seed")
                });
            then.status(200)
                .body(response(json!({"content":"Resumed."}), "stop"));
        })
        .await;

    let session = Session::open(config).await.unwrap();
    let mut agent = agent();
    agent.tools = Some(vec!["stat_file".into()]);
    session.create_agent("create", "main", agent).unwrap();
    for (id, text) in [("prior", EARLIER), ("current", CURRENT)] {
        session.send(Input::new(id, "main", text)).unwrap();
        idle(&session, "main").await;
    }
    assert_eq!(
        Some("Resumed."),
        session.agent("main").unwrap().last_output.as_deref()
    );
    for request in [earlier, check, overflow, summary, replacement] {
        request.assert_hits_async(1).await;
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn compaction_summarizes_settled_batches_and_rewind_restores_the_predecessor() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap()
        .context_window = Some(11_000);
    config.limits.max_request_bytes = Some(WIRE_LIMIT);
    let session = Session::open(config.clone()).await.unwrap();
    let mut agent = agent();
    agent.tools = Some(vec!["read_output".into(), "stat_file".into()]);
    session.create_agent("create", "main", agent).unwrap();
    let original = (0..PAGE_COUNT).map(page_data).collect::<String>();
    let saved = session
        .save_named_value("main", "capture", NamedValueSource::Text(original), false)
        .await
        .unwrap();
    std::fs::write(workspace.path().join("seed.txt"), "workspace fact").unwrap();

    let earlier = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request)) == Some(EARLIER)
                    && common::capture_http_request(request)
            });
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response(json!({"content":EARLIER_REPLY}), "stop"));
        })
        .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request)).is_some_and(|prompt| {
                    prompt.starts_with("Write a checkpoint for the same agent")
                        && prompt.contains("## Course corrections")
                }) && common::capture_http_request(request)
            });
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    session
        .send(Input::new("earlier", "main", EARLIER))
        .unwrap();
    idle(&session, "main").await;

    let mut replies = Vec::new();
    for index in 0..PAGE_COUNT {
        let args = json!({"name":"capture","offset":index * PAGE_BYTES,"limit":PAGE_BYTES});
        let call = json!({"id":format!("page-{index}"),"type":"function",
            "function":{"name":"read_output","arguments":args.to_string()}});
        let calls = if index == 0 {
            vec![
                call,
                json!({"id":"stat-seed","type":"function","function":{
                    "name":"stat_file","arguments":r#"{"path":"seed.txt"}"#}}),
            ]
        } else {
            vec![call]
        };
        replies.push(
            server
                .mock_async(|when, then| {
                    let when = when.method(POST).path(&path).matches(|request| {
                        last_user(&request_body(request)) == Some(QUERY)
                            && common::capture_http_request(request)
                    });
                    match index {
                        0 => when.matches(|request| {
                            let body = request_body(request);
                            page_results(&body).is_empty()
                                && !body.to_string().contains("<kuku_checkpoint>")
                        }),
                        1 => when.matches(|request| {
                            request_body(request)["messages"]
                                .as_array()
                                .unwrap()
                                .last()
                                .unwrap()["tool_call_id"]
                                == "stat-seed"
                        }),
                        _ => when.body_contains(format!(r#""tool_call_id":"page-{}"}}]"#, index - 1)),
                    };
                    then.status(200)
                        .header("content-type", "text/event-stream")
                        .body(common::openai_sse_response(json!({
                            "id":"context-fixture",
                            "choices":[{"message":{"tool_calls":calls},"finish_reason":"tool_calls"}]
                        })));
                })
                .await,
        );
    }
    let continuation = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("<kuku_checkpoint>")
                .matches(|request| {
                    let body = request_body(request);
                    last_user(&body) == Some(QUERY) && common::capture_http_request(request)
                });
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response(json!({"content":"Scan complete."}), "stop"));
        })
        .await;
    let follow_up = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request)) == Some(FOLLOW_UP)
                    && common::capture_http_request(request)
            });
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response(json!({"content":"Still available."}), "stop"));
        })
        .await;
    let after_rewind = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request)) == Some(AFTER_REWIND)
                    && common::capture_http_request(request)
            });
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response(json!({"content":"History restored."}), "stop"));
        })
        .await;
    session.send(Input::new("scan", "main", QUERY)).unwrap();
    let fallback = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                let messages = body["messages"].as_array().unwrap();
                eprintln!(
                    "unmatched user {:?}; last tool ID {:?}; bytes {}",
                    last_user(&body).map(|s| s.chars().take(100).collect::<String>()),
                    messages.last().map(|m| m["tool_call_id"].clone()),
                    request.body.as_deref().unwrap().len()
                );
                true
            });
            then.status(422);
        })
        .await;
    idle(&session, "main").await;
    fallback.assert_hits_async(0).await;
    let journal = session.events_path().to_path_buf();
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let reopened = Session::open(config).await.unwrap();
    reopened
        .send(Input::new("follow-up", "main", FOLLOW_UP))
        .unwrap();
    idle(&reopened, "main").await;
    let page = reopened
        .read_agent_output(
            "main",
            &saved.reference.id,
            &OutputRead {
                offset: 0,
                limit: PAGE_BYTES,
                search: None,
            },
        )
        .unwrap();
    assert_eq!(page_data(0), page.segments[0].text);
    let target = EventStore::replay(&journal).unwrap().into_iter().find(|event| {
        matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == QUERY)
    }).unwrap();
    reopened
        .rewind_message("rewind", "main", target.id, QUERY, false)
        .unwrap();
    reopened
        .send(Input::new("after-rewind", "main", AFTER_REWIND))
        .unwrap();
    idle(&reopened, "main").await;
    reopened.close().await.unwrap();
    let mut read_steps = 0;
    for reply in replies {
        read_steps += reply.hits_async().await;
    }
    assert!(read_steps >= 2);
    continuation.assert_hits_async(1).await;
    follow_up.assert_hits_async(1).await;

    earlier.assert_hits_async(1).await;
    after_rewind.assert_hits_async(1).await;

    let bodies = common::take_http_requests(&path);
    let events = EventStore::replay(&journal).unwrap();
    let segments = facts(&events, "runtime.context_segment", "main");
    let steps = facts(&events, "runtime.step_prepared", "main");
    let starts = facts(&events, "runtime.compaction_started", "main");
    let completions = facts(&events, "runtime.compaction_finished", "main");
    let original_pages = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                model_content,
                ..
            } if tool_call_id.starts_with("page-") => {
                Some((tool_call_id.as_str(), model_content.as_str()))
            }
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(read_steps, original_pages.len());
    assert_eq!(1, starts.len());
    assert_eq!(starts.len(), completions.len());
    summary.assert_hits_async(starts.len()).await;
    assert_eq!(read_steps + 4, steps.len());
    assert_eq!(bodies.len(), steps.len() + starts.len());
    assert_eq!(segments.len(), 1 + completions.len());

    for (started, finished) in starts.iter().zip(&completions) {
        assert_eq!(started["request_id"], finished["request_id"]);
        assert_eq!(finished["status"], "completed");
        assert_eq!(finished["summary"], CHECKPOINT);
        assert!(
            finished["before_bytes"].as_u64().unwrap() > finished["after_bytes"].as_u64().unwrap()
        );
        assert!(finished["checkpointed_messages"].as_u64().unwrap() > 0);
    }

    let mut task_bodies = Vec::new();
    for body in &bodies {
        assert!(serde_json::to_vec(body).unwrap().len() <= WIRE_LIMIT);
        if last_user(body).is_some_and(|prompt| prompt.starts_with("Write a checkpoint")) {
            let last_result = format!("page-{}", read_steps - 1);
            assert!(body.to_string().contains(&last_result));
            continue;
        }
        task_bodies.push(body);
    }
    for (index, (body, step)) in task_bodies.iter().zip(&steps).enumerate() {
        assert_eq!(
            serde_json::to_vec(body).unwrap().len(),
            step["request_bytes"].as_u64().unwrap() as usize
        );
        for (id, payload) in page_results(body) {
            assert_eq!(original_pages[id], payload, "a retained page changed");
        }
        if index > 0 && index + 1 != steps.len() && step["segment"] != steps[index - 1]["segment"] {
            for message in body["messages"].as_array().unwrap() {
                assert_ne!(
                    message["role"], "tool",
                    "checkpoint replayed a settled result"
                );
                assert!(
                    message.get("tool_calls").is_none(),
                    "checkpoint replayed settled calls"
                );
            }
        }
        if index > 0 && index + 1 != steps.len() && step["segment"] == steps[index - 1]["segment"] {
            assert!(
                body["messages"]
                    .as_array()
                    .unwrap()
                    .starts_with(task_bodies[index - 1]["messages"].as_array().unwrap())
            );
        }
    }
    let resumed = task_bodies[task_bodies.len() - 2].to_string();
    assert!(resumed.contains("The earlier response was delivered."));
    assert!(!resumed.contains(EARLIER));
    let restored = task_bodies.last().unwrap().to_string();
    assert!(restored.contains(EARLIER) && restored.contains(EARLIER_REPLY));
    assert!(!restored.contains("<kuku_checkpoint>") && !restored.contains(QUERY));
    assert_eq!(steps[0]["segment"], steps.last().unwrap()["segment"]);
}
