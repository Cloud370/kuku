use std::collections::BTreeMap;
use std::time::Duration;

use super::super::{assert_prepared_body, assert_wire_prefix, fixed_date_prompts};
use super::{
    CHECKPOINT, EARLIER_REPLY, MockServer, POST, WIRE_LIMIT, agent, common, facts, idle, last_user,
    options, request_body, response,
};
use kuku::context::{CanonicalMessage, MessageBlock};
use kuku::event::{EventPayload, EventStore};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{
    Activation, AgentConfig, AgentStatus, Input, InputStatus, NamedValueSource, OutputRead, Session,
};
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
    // Keep this generation-ceiling fixture independent of the catalog size.
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec![]),
                ..agent()
            },
        )
        .unwrap();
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
async fn an_oversized_new_input_reuses_the_last_reply_only_when_that_prefix_still_fits() {
    for last_input in [88_318, 134_000] {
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
            .context_window = Some(256_000);
        let rules = workspace.path().join("AGENTS.md");
        std::fs::write(&rules, "POLICY_BEFORE").unwrap();
        let model = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path(&path)
                    .matches(common::capture_http_request);
                then.status(200).body(common::openai_sse_response(json!({
                    "id":"fixture", "model":"context-fixture",
                    "choices":[{"message":{"content":EARLIER_REPLY},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":last_input,"completion_tokens":10}
                })));
            })
            .await;
        let session = Session::open(config.clone()).await.unwrap();
        session.create_agent("create", "main", agent()).unwrap();
        session
            .send(Input::new("first", "main", EARLIER.repeat(500)))
            .unwrap();
        idle(&session, "main").await;
        config.session_id = Some(session.id().into());
        session.close().await.unwrap();

        let session = Session::open(config).await.unwrap();
        session
            .set_context_limit("cap", "main", false, std::num::NonZeroU32::new(96_000))
            .unwrap();
        std::fs::write(&rules, "POLICY_AFTER").unwrap();
        let new_input = "pending material ".repeat(1950);
        session
            .send(Input::new("second", "main", new_input.clone()))
            .unwrap();
        idle(&session, "main").await;
        session.close().await.unwrap();
        model.assert_hits_async(3).await;
        let bodies = common::take_http_requests(&path);
        let [original, summary, next] = bodies.as_slice() else {
            panic!("expected three requests")
        };
        assert!(summary.to_string().contains("Write a checkpoint"));
        if last_input < 96_000 {
            let added = assert_wire_prefix(original, summary);
            assert!(added.iter().any(|msg| msg["content"] == EARLIER_REPLY));
            assert!(!summary.to_string().contains("pending material"));
            assert!(!summary.to_string().contains("POLICY_AFTER"));
        } else {
            // The last confirmed measurement beats the deliberately tiny local fixture.
            assert!(!checkpoint_evidence(summary).is_empty());
            assert!(summary.get("tools").is_none());
        }
        let resumed = next.to_string();
        assert!(resumed.contains("<kuku_checkpoint>"));
        assert_eq!(resumed.matches(&new_input).count(), 1);
        assert_eq!(resumed.matches("POLICY_AFTER").count(), 1);
        assert!(!resumed.contains("POLICY_BEFORE"));
    }
}

#[tokio::test]
async fn oversized_active_step_uses_the_completed_turn_and_keeps_the_pending_read() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let file = workspace.path().join("guide.txt");
    std::fs::write(&file, "original guide").unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.config.handoff.enabled = true;
    config.config.handoff.threshold = 0.9;
    let prior = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request)).is_some_and(|text| text.starts_with(EARLIER))
            });
            then.status(200)
                .body(response(json!({"content":EARLIER_REPLY}), "stop"));
        })
        .await;
    // The local text estimate fits easily. The reported input plus the
    // read result fits too, but appending the checkpoint instruction does not.
    let read = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body) == Some("Update the guide.")
                    && !body.to_string().contains("original guide")
            });
            then.status(200).body(common::openai_sse_response(json!({
                "id":"guide", "model":"context-fixture",
                "choices":[{"message":{"tool_calls":[{"id":"read","type":"function",
                    "function":{"name":"read_file","arguments":"{\"path\":\"guide.txt\"}"}
                }]},"finish_reason":"tool_calls"}],
                "usage":{"prompt_tokens":11700,"completion_tokens":10}
            })));
        })
        .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request))
                    .is_some_and(|text| text.starts_with("Write a checkpoint"))
                    && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    let write = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body) == Some("Update the guide.")
                    && super::contains_tool_pair(&body, "read")
                    && !super::contains_tool_pair(&body, "write")
                    && body.to_string().contains("original guide")
            });
            let args = json!({"path":"guide.txt","content":"updated guide"});
            then.status(200).body(response(
                json!({"tool_calls":[{"id":"write","type":"function",
                "function":{"name":"write_file","arguments":args.to_string()}}]}),
                "tool_calls",
            ));
        })
        .await;
    let finish = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(|request| super::contains_tool_pair(&request_body(request), "write"));
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(config).await.unwrap();
    let mut agent = agent();
    agent.tools = Some(vec!["read_file".into(), "write_file".into()]);
    session.create_agent("create", "main", agent).unwrap();
    session
        .set_context_limit("limit", "main", false, std::num::NonZeroU32::new(12_000))
        .unwrap();
    session
        .send(Input::new("old", "main", EARLIER.repeat(600)))
        .unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("new", "main", "Update the guide."))
        .unwrap();
    idle(&session, "main").await;
    let events = EventStore::replay(session.events_path()).unwrap();
    session.close().await.unwrap();
    for request in [prior, read, summary, write, finish] {
        request.assert_hits_async(1).await;
    }
    let summaries = common::take_http_requests(&path);
    assert_eq!(1, summaries.len());
    // The last completed reply fits. Neither the in-progress request nor
    // its read is summarized, and the write above required the original pair.
    let summary = &summaries[0];
    assert!(summary["tools"].is_array());
    assert!(summary.to_string().contains(EARLIER_REPLY));
    assert!(!summary.to_string().contains("Update the guide."));
    assert!(!summary.to_string().contains("original guide"));
    let starts = facts(&events, "runtime.compaction_started", "main");
    let measured = starts[0]["estimated_input_tokens"].as_u64().unwrap();
    assert!((11_700..12_000).contains(&measured));
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(steps[2]["context_head"], steps[2]["prefix_context_head"]);
    assert_eq!("updated guide", std::fs::read_to_string(file).unwrap());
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
    let middle = format!("middle-page-{index:02}");
    let mut page = format!("{header}{}", "x".repeat(PAGE_BYTES - header.len()));
    page.replace_range(PAGE_BYTES / 2..PAGE_BYTES / 2 + middle.len(), &middle);
    page
}

#[tokio::test]
async fn byte_limit_shortens_only_pending_result_views_and_keeps_their_receipts() {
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
        .context_window = Some(100_000);
    config.limits.max_request_bytes = Some(WIRE_LIMIT);
    // Exercise the transport bound with two intact 32 KiB pages and their metadata.
    config.limits.max_batch_evidence_bytes = 128 * 1024;
    let session = Session::open(config).await.unwrap();
    let mut agent = agent();
    agent.tools = Some(vec!["read_output".into()]);
    session.create_agent("create", "main", agent).unwrap();
    let original = (0..8).map(page_data).collect::<String>();
    let saved = session
        .save_named_value("main", "capture", NamedValueSource::Text(original), false)
        .await
        .unwrap();
    let calls = [0, 1].map(|index| {
        let args = json!({"name":"capture","offset":index * 4 * PAGE_BYTES,"limit":4 * PAGE_BYTES});
        json!({"id": format!("page-{index}"),"type":"function",
            "function":{"name":"read_output","arguments":args.to_string()}})
    });
    let scan = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body) == Some(QUERY) && page_results(&body).is_empty()
            });
            then.status(200)
                .body(response(json!({"tool_calls":calls}), "tool_calls"));
        })
        .await;
    let summary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request))
                    .is_some_and(|text| text.starts_with("Write a checkpoint"))
                    && request.body.as_deref().unwrap().len() <= WIRE_LIMIT
                    && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":CHECKPOINT}), "stop"));
        })
        .await;
    let continuation = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body = request_body(request);
                last_user(&body) == Some(QUERY)
                    && body.to_string().contains("<kuku_checkpoint>")
                    && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":"Scan complete."}), "stop"));
        })
        .await;
    session.send(Input::new("scan", "main", QUERY)).unwrap();
    idle(&session, "main").await;
    let events = EventStore::replay(session.events_path()).unwrap();
    session.close().await.unwrap();
    scan.assert_hits_async(1).await;
    summary.assert_hits_async(1).await;
    continuation.assert_hits_async(1).await;
    let start = &facts(&events, "runtime.compaction_started", "main")[0];
    assert_eq!("request_byte_budget", start["trigger"]);
    let bodies = common::take_http_requests(&path);
    let [summary, body] = bodies.as_slice() else {
        panic!("expected a summary and one replacement")
    };
    let evidence = checkpoint_evidence(summary);
    let summary_results = &evidence.last().unwrap().blocks;
    assert_eq!(summary_results.len(), calls.len());
    assert!(serde_json::to_vec(body).unwrap().len() <= WIRE_LIMIT);
    let [.., assistant, _, _] = body["messages"].as_array().unwrap().as_slice() else {
        panic!("expected a native pair for each result");
    };
    let receipts = page_results(body);
    assert_eq!(calls.len(), receipts.len());
    for (index, (id, preview)) in receipts.into_iter().enumerate() {
        let call = &assistant["tool_calls"][index];
        assert_eq!(id, call["id"]);
        assert_eq!(calls[index]["function"]["name"], call["function"]["name"]);
        let args: Value =
            serde_json::from_str(call["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(index * 4 * PAGE_BYTES, args["offset"]);
        let marker = format!("middle-page-{:02}", index * 4 + 1);
        let (turn, original) = events
            .iter()
            .find_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    turn,
                    tool_call_id,
                    model_content,
                    ..
                } if tool_call_id == id => Some((turn, model_content)),
                _ => None,
            })
            .unwrap();
        assert!(original.contains(&marker));
        assert!(!preview.contains(&marker));
        assert!(preview.contains("read_output") && preview.contains("query_session"));
        let MessageBlock::ToolResult(summary_result) = &summary_results[index] else {
            panic!("expected the paired result in the checkpoint evidence");
        };
        assert!(summary_result.truncated);
        assert_eq!(id, summary_result.tool_call_id);
        assert_eq!(preview, summary_result.model_content);
        let receipt: Value = serde_json::from_str(preview).unwrap();
        assert_eq!(receipt["batch_truncated"], true);
        assert_eq!(receipt["status"], "ok");
        assert_eq!(
            receipt["source"],
            json!({"kind":"tool.result","turn":turn,"tool_call_id":id})
        );
        let fields = &receipt["fields"];
        assert_eq!(fields["output_id"], saved.reference.id);
        assert_eq!(fields["offset"], args["offset"]);
        assert_eq!(fields["next_offset"], (index + 1) * 4 * PAGE_BYTES);
        assert_eq!(fields["total_bytes"], 8 * PAGE_BYTES);
        assert_eq!(fields["has_more"], index == 0);
        assert_eq!(fields["complete"], true);
        assert_eq!(fields["capture_truncated"], false);
        assert_eq!(fields["cleanup_incomplete"], false);
        assert!(fields.get("filtered").is_none());
        assert_eq!(fields["lossy_utf8"], false);
    }
}

#[derive(Debug)]
struct DeferStat;

impl ToolAuthorizer for DeferStat {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(if action.tool.name == "stat_file" {
            AuthorizationDecision::Defer
        } else {
            AuthorizationDecision::Allow
        })
    }
}

#[tokio::test]
async fn overflow_summary_bounds_large_assistant_evidence_and_keeps_the_latest_batch() {
    const PRIOR: &str = "Older evidence from the completed turn.";
    const LATEST: &str = "Latest evidence before checking the file.";
    const CURRENT: &str = "Check the fixture and report.";
    const TIMING: &str = "running_jobs";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("seed.txt"), "workspace fact").unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    let prompts = fixed_date_prompts();
    config.prompts_dir = Some(prompts.path().into());
    config.config.handoff.enabled = true;
    // Keep the background Job alive across the overflow so the next Step appends
    // a real timing notice after the tool result.
    config.authorizer = std::sync::Arc::new(DeferStat);
    let model = config
        .config
        .models
        .get_mut(&config.config.default_model)
        .unwrap();
    model.context_window = Some(38_000);
    model.max_output_tokens = Some(8_000);
    let earlier = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request)) == Some(EARLIER)
                    && common::capture_http_request(request)
            });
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
                    && common::capture_http_request(request)
            });
            then.status(200).body(response(
                json!({
                    "content":format!("{LATEST}{}", "z".repeat(68_000)),
                    "tool_calls":[{"id":"stat-seed","type":"function","function":{
                        "name":"run_js","arguments":json!({
                            "background":true,
                            "code":"return await tools.stat_file({path:'seed.txt'});"
                        }).to_string()}}],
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
                    last_user(&body).is_some_and(|text| text.contains(TIMING))
                        && body.to_string().contains("stat-seed")
                        && !body.to_string().contains("<kuku_checkpoint>")
                        && common::capture_http_request(request)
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
                        && common::capture_http_request(request)
                });
            then.status(200)
                .delay(Duration::from_millis(500))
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
                    last_user(&body).is_some_and(|text| text.contains(TIMING))
                        && body.to_string().contains(CURRENT)
                        && body.to_string().contains("stat-seed")
                        && common::capture_http_request(request)
                });
            then.status(200)
                .body(response(json!({"content":"Resumed."}), "stop"));
        })
        .await;
    let follow_up = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                last_user(&request_body(request)) == Some(FOLLOW_UP)
                    && common::capture_http_request(request)
            });
            then.status(200)
                .body(response(json!({"content":"Still running."}), "stop"));
        })
        .await;

    let session = Session::open(config).await.unwrap();
    let mut agent = agent();
    agent.tools = Some(vec!["run_js".into(), "stat_file".into()]);
    session.create_agent("create", "main", agent).unwrap();
    session.send(Input::new("prior", "main", EARLIER)).unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("current", "main", CURRENT))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while summary.hits_async().await == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    for (id, text) in [("obsolete", "Withdraw this input."), ("follow", FOLLOW_UP)] {
        let mut input = Input::new(id, "main", text);
        input.activation = Activation::Enqueue;
        session.send(input).unwrap();
    }
    let withdrawn = session.withdraw_input("undo", "main", "obsolete").unwrap();
    assert_eq!(InputStatus::Withdrawn, withdrawn.status);
    idle(&session, "main").await;
    assert_eq!(
        Some("Resumed."),
        session.agent("main").unwrap().last_output.as_deref()
    );
    assert_eq!(
        InputStatus::Queued,
        session.input_status("main", "follow").unwrap()
    );
    session.advance("main").unwrap();
    idle(&session, "main").await;
    for request in [earlier, check, overflow, summary, replacement, follow_up] {
        request.assert_hits_async(1).await;
    }
    assert_eq!(1, session.agent("main").unwrap().running_jobs);
    let events = EventStore::replay(session.events_path()).unwrap();
    session.close().await.unwrap();
    let bodies = common::take_http_requests(&path);
    let [prior, current, rejected, summary, resumed, follow] = bodies.as_slice() else {
        panic!("expected five task requests and one checkpoint request");
    };
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(5, steps.len());
    for (step, body) in steps
        .iter()
        .zip([prior, current, rejected, resumed, follow])
    {
        assert_prepared_body(step, body);
    }
    assert_wire_prefix(prior, current);
    let [call, result, timing] = assert_wire_prefix(current, rejected) else {
        panic!("the Job receipt and timing notice must follow the call");
    };
    assert_eq!("stat-seed", call["tool_calls"][0]["id"]);
    assert_eq!("tool", result["role"]);
    assert_eq!("stat-seed", result["tool_call_id"]);
    let receipt: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    assert_eq!("job-1", receipt["job_id"]);
    assert_eq!("running", receipt["status"]);
    let notice = last_user(rejected).unwrap();
    assert!(notice.contains(TIMING) && notice.contains("job-1"));
    assert_eq!(json!({"role":"user","content":notice}), *timing);

    let starts = facts(&events, "runtime.compaction_started", "main");
    let finishes = facts(&events, "runtime.compaction_finished", "main");
    assert_eq!((1, 1), (starts.len(), finishes.len()));
    let start = &starts[0];
    let finish = &finishes[0];
    assert_eq!("provider_overflow", start["trigger"]);
    assert_eq!(steps[2]["request_id"], start["rejected_request_id"]);
    assert_eq!(steps[2]["source_head"], start["source_head"]);
    assert_ne!(steps[2]["segment"], steps[3]["segment"]);
    assert_eq!(steps[2]["prefix_hash"], steps[3]["prefix_hash"]);
    assert_eq!(steps[3]["context_head"], steps[4]["prefix_context_head"]);
    assert_eq!(start["request_id"], finish["request_id"]);
    assert_eq!("completed", finish["status"]);
    let limit = start["input_limit_tokens"].as_u64().unwrap();
    assert!(finish["estimated_input_tokens_before"].as_u64().unwrap() > limit);
    assert!(finish["estimated_input_tokens_after"].as_u64().unwrap() <= limit);
    assert_eq!(
        serde_json::to_vec(summary).unwrap().len(),
        start["request_bytes"]
    );
    assert!(start["request_bytes"].as_u64().unwrap() < start["before_bytes"].as_u64().unwrap());
    assert_checkpoint_batch(summary, result);

    // Compaction carries the frozen snapshot once, after the active input.
    // The next Turn adds a fresh timing notice before its own input.
    let [.., input, retained_call, retained_result, retained] =
        resumed["messages"].as_array().unwrap().as_slice()
    else {
        panic!("checkpoint lost the active input, pending tool batch or timing notice");
    };
    assert_eq!(json!({"role":"user","content":CURRENT}), *input);
    assert_eq!(call, retained_call);
    assert_eq!(result, retained_result);
    assert_eq!(timing, retained);
    assert!(!resumed.to_string().contains(FOLLOW_UP));
    assert!(!follow.to_string().contains("Withdraw this input."));
    assert_eq!(1, resumed.to_string().matches(TIMING).count());
    let [answer, fresh, input] = assert_wire_prefix(resumed, follow) else {
        panic!("the next Turn needs a timing notice and fresh input");
    };
    assert_eq!(json!({"role":"assistant","content":"Resumed."}), *answer);
    assert_eq!(json!({"role":"user","content":FOLLOW_UP}), *input);
    assert_eq!("user", fresh["role"]);
    let fresh = fresh["content"].as_str().unwrap();
    assert!(fresh.contains(TIMING) && fresh.contains("job-1"));
    assert_eq!(2, follow.to_string().matches(TIMING).count());
}

fn checkpoint_evidence(summary: &Value) -> Vec<CanonicalMessage> {
    let transcript = summary["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_str())
        .find_map(|text| text.split_once("<checkpoint_source>"))
        .and_then(|(_, source)| source.strip_suffix("</checkpoint_source>"))
        .unwrap();
    serde_json::from_str(transcript).unwrap()
}

fn assert_checkpoint_batch(summary: &Value, result: &Value) {
    let evidence = checkpoint_evidence(summary);
    let [.., assistant, reply] = evidence.as_slice() else {
        panic!("checkpoint source omitted the latest tool batch");
    };
    let [MessageBlock::Text(text), MessageBlock::ToolUse(call)] = assistant.blocks.as_slice()
    else {
        panic!("checkpoint source lost the assistant evidence or call");
    };
    assert!(text.contains("Additional content remains in the Session"));
    assert_eq!("stat-seed", call.id);
    assert_eq!("run_js", call.name);
    let [MessageBlock::ToolResult(receipt)] = reply.blocks.as_slice() else {
        panic!("checkpoint source lost the Job receipt");
    };
    assert_eq!(call.id, receipt.tool_call_id);
    assert_eq!(result["content"], receipt.model_content);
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
                        let body = request_body(request);
                        last_user(&body) == Some(QUERY)
                            && !body.to_string().contains("<kuku_checkpoint>")
                            && common::capture_http_request(request)
                    });
                    match index {
                        0 => when.matches(|request| page_results(&request_body(request)).is_empty()),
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
            },
        )
        .unwrap();
    assert_eq!(page_data(0), page.segments[0].text);
    let target = EventStore::replay(&journal).unwrap().into_iter().find(|event| {
        matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == QUERY)
    }).unwrap();
    reopened
        .rewind_message("rewind", "main", target.id, QUERY)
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
        let summary = finished["summary"].as_str().unwrap();
        let references = summary.strip_prefix(CHECKPOINT).unwrap();
        assert!(references.contains(&saved.reference.id));
        assert!(references.contains(&format!(r#""offset":{}"#, (read_steps - 1) * PAGE_BYTES)));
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
            // The last unsampled batch follows the checkpoint verbatim.
            // Earlier settled batches and the exact prior prompt are reused.
            assert_wire_prefix(task_bodies.last().copied().unwrap(), body);
            assert!(!body.to_string().contains(&last_result));
            assert!(
                body.to_string()
                    .contains(&format!("page-{}", read_steps - 2))
            );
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
            let last_page = read_steps - 1;
            let [.., call, result] = body["messages"].as_array().unwrap().as_slice() else {
                panic!("checkpoint lost the pending page");
            };
            assert_eq!(1, page_results(body).len());
            assert_eq!(format!("page-{last_page}"), result["tool_call_id"]);
            assert_eq!(call["tool_calls"][0]["id"], result["tool_call_id"]);
            assert!(
                result["content"]
                    .as_str()
                    .unwrap()
                    .contains(&format!("middle-page-{last_page:02}"))
            );
            assert!(!body.to_string().contains("stat-seed"));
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
