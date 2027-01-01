mod common;

#[path = "context_runtime_order/mod.rs"]
mod prelude_order;
#[path = "context_runtime_capacity/mod.rs"]
mod request_capacity;

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use common::assert_wire_prefix;
use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use kuku::context::{CanonicalMessage, MessageBlock, Role};
use kuku::event::types::MessageDelivery;
use kuku::event::{EventPayload, EventStore, StoredEvent};
use kuku::{AgentConfig, AgentStatus, Input, Session, SessionOptions};

fn options(server: &MockServer, workspace: &Path, data: &Path) -> (SessionOptions, String) {
    static CASE: AtomicU64 = AtomicU64::new(0);
    let endpoint = format!("/context-{}", CASE.fetch_add(1, Ordering::Relaxed));
    let mut config = common::test_config();
    config.providers.get_mut("openai").unwrap().base_url = server.url(&endpoint);
    let model_settings = common::set_test_model(&mut config, "openai", "context-fixture");
    model_settings.think = kuku::config::ThinkLevel::Off;
    model_settings.max_output_tokens = Some(128);
    model_settings.context_window = Some(16_384);
    config.handoff.enabled = false;
    config.plugin.enabled = false;
    config.discovery.auto_discover = false;
    (
        SessionOptions::new(workspace, data, config),
        format!("{endpoint}/chat/completions"),
    )
}

// Keep midnight from introducing an unrelated notice in tests of suffix order.
fn fixed_date_prompts() -> tempfile::TempDir {
    let prompts = tempfile::tempdir().unwrap();
    std::fs::create_dir(prompts.path().join("runtime")).unwrap();
    std::fs::write(
        prompts.path().join("runtime/current-date.md"),
        "FIXED_RUNTIME_DATE",
    )
    .unwrap();
    prompts
}

fn agent() -> AgentConfig {
    AgentConfig {
        no_skills: true,
        no_agents: true,
        ..Default::default()
    }
}

fn response(message: Value, reason: &str) -> String {
    common::openai_sse_response(
        json!({"id":"context-fixture","model":"context-fixture","choices":[{"message":message,"finish_reason":reason}],"usage":{"prompt_tokens":100,"completion_tokens":10}}),
    )
}

fn native_response(label: &str) -> String {
    let delta = json!({
        "content":format!("{label}_COMPLETE"),
        "reasoning":format!("{label}_THINKING"),
        "reasoning_details":[{"index":0, "type":"reasoning.encrypted", "data":format!("{label}_STATE")}],
    });
    format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"id":"native","choices":[{"delta":delta,"finish_reason":null}]}),
        json!({"id":"native","choices":[{"delta":{},"finish_reason":"stop"}]})
    )
}

async fn settled(session: &Session, address: &str) -> kuku::AgentSnapshot {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let state = session.agent(address).unwrap();
            if state.status != AgentStatus::Running {
                return state;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("agent did not settle")
}

async fn idle(session: &Session, address: &str) {
    let state = settled(session, address).await;
    assert_eq!(AgentStatus::Idle, state.status, "{:?}", state.last_error);
}

fn facts(events: &[StoredEvent], kind: &str, agent: &str) -> Vec<Value> {
    events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(value) if value["kind"] == kind && value["agent"] == agent => {
                Some(value.clone())
            }
            _ => None,
        })
        .collect()
}

fn text_message(message: &CanonicalMessage) -> Value {
    let text = message
        .blocks
        .iter()
        .map(|block| match block {
            MessageBlock::Text(text) => text.as_str(),
            _ => panic!("text fixture admitted another block kind"),
        })
        .collect::<Vec<_>>()
        .join(if message.role == Role::User {
            "\n\n"
        } else {
            ""
        });
    json!({"role":if message.role == Role::User {"user"} else {"assistant"},"content":text})
}

fn request_tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap().to_string())
        .collect()
}

fn assert_prepared_body(step: &Value, body: &Value) {
    // The mock captures JSON. Check its encoding against the actual prepared bytes
    // before comparing serialized slices of two requests.
    let bytes = serde_json::to_vec(body).unwrap();
    assert_eq!(bytes.len(), step["request_bytes"]);
    assert_eq!(format!("{:x}", Sha256::digest(bytes)), step["body_hash"]);
}

fn assert_incremental_read(previous: &Value, next: &Value) {
    let since_commit = next["source_head"].as_u64().unwrap() - previous["id"].as_u64().unwrap();
    assert!(since_commit > 0);
    assert_eq!(next["context_events_read"], since_commit);
}

#[tokio::test]
async fn step_settings_change_without_readmitting_history_across_reopen() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut options, path) = options(&server, workspace.path(), data.path());
    // Leave room for the 16k planning reserve after switching to high.
    options
        .config
        .models
        .get_mut(&options.config.default_model)
        .unwrap()
        .context_window = Some(32_768);
    options
        .config
        .providers
        .get_mut("openai")
        .unwrap()
        .options
        .service_tiers = Some(vec!["priority".into()]);
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(options.clone()).await.unwrap();
    options.session_id = Some(session.id().into());
    let mut config = agent();
    session
        .create_agent("create", "main", config.clone())
        .unwrap();
    session
        .send(Input::new("first", "main", "Remember this."))
        .unwrap();
    idle(&session, "main").await;
    config.max_output_tokens = Some(512);
    session
        .configure_agent("limit", "main", config.clone())
        .unwrap();
    session
        .send(Input::new("second", "main", "Continue."))
        .unwrap();
    idle(&session, "main").await;
    session.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    config.reasoning_effort = Some("high".into());
    config.service_tier = Some("priority".into());
    reopened
        .configure_agent("settings", "main", config)
        .unwrap();
    reopened
        .send(Input::new("third", "main", "Finish."))
        .unwrap();
    idle(&reopened, "main").await;
    let events = EventStore::replay(reopened.events_path()).unwrap();
    reopened.close().await.unwrap();
    model.assert_hits_async(3).await;
    let bodies = common::take_http_requests(&path);
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(3, steps.len());
    assert_eq!(1, facts(&events, "runtime.context_segment", "main").len());
    assert_eq!(128, steps[0]["max_output_tokens"]);
    assert_eq!(512, steps[1]["max_output_tokens"]);
    assert_eq!(512, bodies[2]["max_tokens"]);
    assert_eq!("high", bodies[2]["reasoning_effort"]);
    assert_eq!("priority", bodies[2]["service_tier"]);
    for index in 1..3 {
        assert_prepared_body(&steps[index], &bodies[index]);
        assert_wire_prefix(&bodies[index - 1], &bodies[index]);
        assert_eq!(
            steps[index - 1]["context_head"],
            steps[index]["prefix_context_head"]
        );
    }
    assert_eq!(
        facts(&events, "runtime.context_admitted", "main").len(),
        steps[2]["context_head"]
    );
}

#[tokio::test]
async fn consecutive_turns_read_only_the_suffix_and_match_indexed_replay_after_a_jump() {
    const BASE_TURNS: usize = 12;
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let prompts = fixed_date_prompts();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    original.prompts_dir = Some(prompts.path().into());
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"answer"}), "stop"));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    original.session_id = Some(session.id().into());
    session.create_agent("create", "main", agent()).unwrap();
    for index in 0..BASE_TURNS {
        session
            .send(Input::new(
                format!("input-{index}"),
                "main",
                format!("fact {index}"),
            ))
            .unwrap();
        idle(&session, "main").await;
    }
    let branch = session.history_points("main", u64::MAX, 1).pop().unwrap();
    session
        .send(Input::new("warm", "main", "same question"))
        .unwrap();
    idle(&session, "main").await;
    // The selected segment is unchanged, but the most recent Turn is now hidden.
    session
        .jump_history("jump", "main", branch.event_id)
        .unwrap();
    session
        .send(Input::new("after-jump", "main", "same question"))
        .unwrap();
    idle(&session, "main").await;
    session.close().await.unwrap();

    let reopened = Session::open(original).await.unwrap();
    reopened
        .jump_history("jump-again", "main", branch.event_id)
        .unwrap();
    reopened
        .send(Input::new("cold", "main", "same question"))
        .unwrap();
    idle(&reopened, "main").await;
    let steps = facts(
        &reopened.events(0, 256).unwrap(),
        "runtime.step_prepared",
        "main",
    );
    reopened.close().await.unwrap();
    model.assert_hits_async(BASE_TURNS + 3).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(steps.len(), BASE_TURNS + 3);
    // The HTTP fixture keeps one copy of each distinct body. The last
    // question should have the same bytes in all three executions.
    assert_eq!(bodies.len(), BASE_TURNS + 1);
    for (step, body) in steps.iter().zip(&bodies) {
        assert_prepared_body(step, body);
    }
    for index in 1..=BASE_TURNS {
        assert_incremental_read(&steps[index - 1], &steps[index]);
        assert_wire_prefix(&bodies[index - 1], &bodies[index]);
    }
    let warm = &steps[BASE_TURNS];
    for replay in &steps[BASE_TURNS + 1..] {
        assert_prepared_body(replay, &bodies[BASE_TURNS]);
        assert_eq!(replay["history_prefix_hash"], warm["history_prefix_hash"]);
        assert!(
            replay["context_events_read"].as_u64().unwrap()
                > warm["context_events_read"].as_u64().unwrap()
        );
    }
}

#[tokio::test]
async fn a_deep_message_rewind_only_charges_visible_history_after_reopen() {
    const LIMIT: usize = 48 * 1024;
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    let prompts = fixed_date_prompts();
    original.prompts_dir = Some(prompts.path().into());
    original
        .config
        .models
        .get_mut(&original.config.default_model)
        .unwrap()
        .context_window = Some(1_048_576);
    original.limits.max_input_bytes = 256 * 1024;
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"ANSWER"}), "stop"));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(Vec::new()),
                ..agent()
            },
        )
        .unwrap();
    // Both the source and its admission exceed the smaller replay budget.
    let hidden = format!("HIDDEN_START {}", "x".repeat(4 * LIMIT));
    for (id, text) in [
        ("keep", "KEEP"),
        ("cut", hidden.as_str()),
        ("later", "HIDDEN_END"),
    ] {
        session.send(Input::new(id, "main", text)).unwrap();
        idle(&session, "main").await;
    }
    let target = session.events(0, 256).unwrap().into_iter().find(|event| {
        matches!(&event.payload, EventPayload::MessageUser { delivery, .. } if delivery.command_id == "cut")
    }).unwrap();
    session
        .rewind_message("rewind", "main", target.id, &hidden)
        .unwrap();
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();

    original.limits.max_request_bytes = Some(LIMIT);
    let reopened = Session::open(original.clone()).await.unwrap();
    reopened.send(Input::new("short", "main", "SHORT")).unwrap();
    idle(&reopened, "main").await;
    reopened.close().await.unwrap();
    // The surviving answer was admitted in the batch that also contained
    // the withdrawn input. Its ordinal must survive a second cold replay.
    let reopened = Session::open(original).await.unwrap();
    reopened.send(Input::new("next", "main", "NEXT")).unwrap();
    idle(&reopened, "main").await;
    let steps = facts(
        &EventStore::replay(reopened.events_path()).unwrap(),
        "runtime.step_prepared",
        "main",
    );
    reopened.close().await.unwrap();
    model.assert_hits_async(5).await;
    let bodies = common::take_http_requests(&path);
    let suffix = assert_wire_prefix(&bodies[0], &bodies[3]);
    assert_eq!(
        suffix,
        [
            json!({"role":"assistant", "content":"ANSWER"}),
            json!({"role":"user", "content":"SHORT"}),
        ]
    );
    assert_wire_prefix(&bodies[3], &bodies[4]);
    assert_eq!(steps[0]["segment"], steps[3]["segment"]);
    assert_eq!(
        steps[0]["context_head"].as_u64().unwrap() + 1,
        steps[3]["prefix_context_head"]
    );
    assert_eq!(steps[3]["context_head"], steps[4]["prefix_context_head"]);
    assert!(!bodies[4].to_string().contains("HIDDEN_"));
}

#[tokio::test]
async fn reopen_replays_frozen_assets_and_exact_admitted_inputs_after_source_changes() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let prompts = tempfile::tempdir().unwrap();
    std::fs::create_dir(prompts.path().join("blocks")).unwrap();
    std::fs::create_dir(prompts.path().join("tools")).unwrap();
    let script_template = prompts.path().join("tools/run-js.md");
    let cli_template = prompts.path().join("tools/config-cli.md");
    std::fs::write(
        &cli_template,
        "{% if invocation is none %}ORIGINAL_CLI_GUIDANCE{% endif %}",
    )
    .unwrap();
    std::fs::write(
        &script_template,
        r#"{% if "run_command" in tools %}CUSTOM_JS_INTRO{% endif %}"#,
    )
    .unwrap();
    std::fs::write(prompts.path().join("system.md"), "ORIGINAL_SYSTEM").unwrap();
    std::fs::write(
        prompts.path().join("blocks/project-policy.md"),
        &kuku::builtin_prompt_catalog().blocks["project-policy"].text,
    )
    .unwrap();
    std::fs::write(workspace.path().join("AGENTS.md"), "ORIGINAL_POLICY").unwrap();
    std::fs::write(
        kuku::session::global_memory_path(data.path()),
        "ORIGINAL_MEMORY",
    )
    .unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    original.prompts_dir = Some(prompts.path().into());
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response(json!({"content":"answer"}), "stop"));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new("first", "main", "FIRST_INPUT"))
        .unwrap();
    idle(&session, "main").await;
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();
    std::fs::write(&script_template, "CHANGED_JS_INTRO").unwrap();
    std::fs::write(&cli_template, "CHANGED_CLI_GUIDANCE").unwrap();
    std::fs::remove_file(prompts.path().join("system.md")).unwrap();
    std::fs::write(
        prompts.path().join("blocks/project-policy.md"),
        [0xff, 0xfe],
    )
    .unwrap();
    std::fs::write(workspace.path().join("AGENTS.md"), "CHANGED_POLICY").unwrap();
    std::fs::write(
        kuku::session::global_memory_path(data.path()),
        "CHANGED_MEMORY",
    )
    .unwrap();
    let reopened = Session::open(original.clone()).await.unwrap();
    reopened
        .send(Input::new("second", "main", "SECOND_INPUT"))
        .unwrap();
    idle(&reopened, "main").await;
    reopened.close().await.unwrap();
    std::fs::remove_dir_all(prompts.path()).unwrap();
    let reopened = Session::open(original).await.unwrap();
    reopened
        .send(Input::new("third", "main", "THIRD_INPUT"))
        .unwrap();
    idle(&reopened, "main").await;
    let events = reopened.events(0, 256).unwrap();
    reopened.close().await.unwrap();
    model.assert_hits_async(3).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(3, bodies.len());
    for (index, body) in bodies.iter().enumerate() {
        let encoded = body.to_string();
        for expected in ["ORIGINAL_SYSTEM", "ORIGINAL_POLICY", "ORIGINAL_MEMORY"] {
            assert!(encoded.contains(expected));
        }
        let js = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| &tool["function"])
            .find(|tool| tool["name"] == "run_js")
            .unwrap();
        let description = js["description"].as_str().unwrap();
        assert!(description.starts_with("CUSTOM_JS_INTRO\n"));
        assert!(!body["tools"].to_string().contains("ORIGINAL_CLI_GUIDANCE"));
        assert_eq!(encoded.matches("ORIGINAL_CLI_GUIDANCE").count(), 1);
        assert!(!encoded.contains("CHANGED_CLI_GUIDANCE"));
        assert!(!description.contains("CHANGED_JS_INTRO"));
        assert!(!description.contains("Compute, join or transform"));
        for method in [
            "tools.run_command(",
            "tools.read_file(",
            "tools.create_output(",
        ] {
            assert_eq!(1, description.matches(method).count(), "{description}");
        }
        assert!(description.contains("tools.tool_search("));
        assert!(description.contains("tools.run_command({program,args?,cwd?,timeout?})"));
        assert_eq!(
            usize::from(index > 0),
            encoded.matches("CHANGED_POLICY").count()
        );
        assert!(!encoded.contains("CHANGED_MEMORY"));
        if index > 0 {
            assert_wire_prefix(&bodies[index - 1], body);
        }
    }
    let segments = facts(&events, "runtime.context_segment", "main");
    let prepared = facts(&events, "runtime.step_prepared", "main");
    let admitted = facts(&events, "runtime.context_admitted", "main");
    assert_eq!(1, segments.len());
    assert_eq!(3, prepared.len());
    assert!(!segments[0]["prelude"].to_string().contains("Current date:"));
    assert_eq!(0, prepared[0]["prefix_context_head"]);
    assert!(prepared[1]["prefix_context_head"].as_u64().unwrap() > 0);
    assert!(prepared[2]["prefix_context_head"].as_u64().unwrap() > 0);
    assert_ne!(
        prepared[0]["history_prefix_hash"],
        prepared[1]["history_prefix_hash"]
    );
    assert_ne!(
        prepared[1]["history_prefix_hash"],
        prepared[2]["history_prefix_hash"]
    );
    assert!(
        prepared
            .iter()
            .all(|step| step["prefix_hash"] == prepared[0]["prefix_hash"])
    );
    for (body, input) in bodies
        .iter()
        .zip(["FIRST_INPUT", "SECOND_INPUT", "THIRD_INPUT"])
    {
        assert_eq!(1, body.to_string().matches("<kuku_runtime_date>").count());
        let last_user_message = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .find(|message| message["role"] == "user")
            .unwrap();
        assert!(last_user_message["content"].to_string().contains(input));
    }
    let date_admissions = admitted
        .iter()
        .filter(|event| event["origin"] == "runtime")
        .filter_map(|event| {
            serde_json::from_value::<CanonicalMessage>(event["message"].clone()).ok()
        })
        .filter(|message| {
            text_message(message)["content"]
                .as_str()
                .unwrap()
                .contains("<kuku_runtime_date>")
        })
        .count();
    assert_eq!(1, date_admissions);
    for (step, body) in prepared.iter().zip(&bodies) {
        assert!(step.get("body").is_none());
        assert!(step["context_prepare_us"].is_u64());
        assert!(step["request_prepare_us"].is_u64());
        assert_prepared_body(step, body);
        let prefix = admitted
            .iter()
            .take(step["prefix_context_head"].as_u64().unwrap() as usize)
            .map(|value| {
                serde_json::from_value::<CanonicalMessage>(value["message"].clone()).unwrap()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            format!("{:x}", Sha256::digest(serde_json::to_vec(&prefix).unwrap())),
            step["history_prefix_hash"]
        );
        let mut messages = vec![json!({"role":"system","content":segments[0]["system_prompt"]})];
        let prelude: Vec<CanonicalMessage> =
            serde_json::from_value(segments[0]["prelude"].clone()).unwrap();
        messages.extend(prelude.iter().map(text_message));
        messages.extend(
            admitted
                .iter()
                .take(step["context_head"].as_u64().unwrap() as usize)
                .map(|value| {
                    text_message(&serde_json::from_value(value["message"].clone()).unwrap())
                }),
        );
        assert_eq!(json!(messages), body["messages"]);
    }
}

fn memory_notices(body: &Value) -> Vec<Value> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| {
            m["content"]
                .as_str()?
                .strip_prefix("<kuku_memory_update>\n")
        })
        .map(|text| {
            serde_json::from_str::<Value>(text.strip_suffix("\n</kuku_memory_update>").unwrap())
                .unwrap()
        })
        .collect::<Vec<_>>()
}

#[tokio::test]
async fn memory_changes_outlive_rewound_messages_and_hidden_tool_results() {
    use kuku::memory::{MemoryAction, MemoryScope};

    const GLOBAL: &str = "Use the private release alias.";
    const PROJECT: &str = "Default to the debug package.";
    const CHANGE: &str = "Please forget the project note: Default to the debug package.";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.allow_memory_writes = true;
    let session = Session::open(config.clone()).await.unwrap();
    for address in ["main", "reader"] {
        session
            .create_agent(&format!("create-{address}"), address, agent())
            .unwrap();
    }
    for (scope, text) in [
        (MemoryScope::Global, GLOBAL),
        (MemoryScope::Project, PROJECT),
    ] {
        session
            .manage_memory(
                text,
                "main",
                MemoryAction::Edit {
                    workspace: workspace.path().canonicalize().unwrap(),
                    scope,
                    before: None,
                    after: Some(text.into()),
                    version: String::new(),
                },
            )
            .await
            .unwrap();
    }
    let tool = server.mock_async(|when, then| {
        when.method(POST).path(&path).matches(common::capture_http_request)
            .matches(|request| {
                let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
                body["messages"].as_array().unwrap().last().unwrap()["content"] == CHANGE
            });
        let call = json!({"id":"remove", "type":"function", "function":{
            "name":"update_memory", "arguments":json!({"quote":CHANGE,"before":PROJECT,"text":null}).to_string()
        }});
        then.status(200).body(response(json!({"tool_calls":[call]}), "tool_calls"));
    }).await;
    let _answer = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    async fn send(session: &Session, address: &str, text: &str) {
        session
            .send(Input::new(format!("{address}-{text}"), address, text))
            .unwrap();
        idle(session, address).await;
    }
    send(&session, "main", "base").await;
    send(&session, "reader", "base").await;
    let main_point = session.history_points("main", u64::MAX, 1).pop().unwrap();
    let reader_point = session.history_points("reader", u64::MAX, 1).pop().unwrap();
    send(&session, "reader", "discard reader work").await;
    send(&session, "main", CHANGE).await;
    tool.assert_hits_async(1).await;
    let memory = session.agent("main").unwrap().memory;
    assert_eq!(
        memory.updates.last().unwrap().change.edit.before.as_deref(),
        Some(PROJECT)
    );
    session
        .manage_memory(
            "forget",
            "main",
            MemoryAction::Edit {
                workspace: workspace.path().canonicalize().unwrap(),
                scope: MemoryScope::Global,
                before: Some(GLOBAL.into()),
                after: None,
                version: memory
                    .supplied
                    .iter()
                    .find(|doc| doc.scope == MemoryScope::Global)
                    .unwrap()
                    .version
                    .clone(),
            },
        )
        .await
        .unwrap();
    let id = session
        .agent("main")
        .unwrap()
        .memory
        .updates
        .last()
        .unwrap()
        .id
        .clone();
    let target = session.events(0, 256).unwrap().into_iter().find(|event|
        matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == CHANGE)
    ).unwrap();
    session
        .rewind_message("rewind", "main", target.id, CHANGE)
        .unwrap();
    session
        .jump_history("jump-reader", "reader", reader_point.event_id)
        .unwrap();
    let bases = common::take_http_requests(&path);
    send(&session, "main", "revised").await;
    send(&session, "reader", "revised").await;
    let revised = common::take_http_requests(&path);
    let expected = [
        json!({"scope":"project","before":PROJECT,"after":null}),
        json!({"scope":"global","before":GLOBAL,"after":null}),
        json!({"scope":"global","before":null,"after":GLOBAL}),
    ];
    for (index, body) in revised.iter().enumerate() {
        assert_eq!(body["tools"], bases[index]["tools"]);
        assert!(
            body["messages"]
                .as_array()
                .unwrap()
                .starts_with(bases[index]["messages"].as_array().unwrap())
        );
        assert!(!body["messages"].to_string().contains(CHANGE));
        assert_eq!(memory_notices(body), expected[..2 - index]);
    }
    assert!(!revised[1].to_string().contains(GLOBAL));
    session
        .manage_memory("undo", "main", MemoryAction::Undo { id })
        .await
        .unwrap();
    send(&session, "main", "admit undo").await;
    session
        .jump_history("jump-main", "main", main_point.event_id)
        .unwrap();
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let session = Session::open(config).await.unwrap();
    send(&session, "main", "resume").await;
    send(&session, "main", "again").await;
    let requests = common::take_http_requests(&path);
    assert_eq!(3, requests.len());
    for body in &requests {
        assert_eq!(memory_notices(body), expected);
    }
    assert!(!requests[1]["messages"].to_string().contains("admit undo"));
    assert_eq!(
        1,
        facts(
            &session.events(0, 512).unwrap(),
            "runtime.context_segment",
            "main"
        )
        .len()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn memory_save_correction_undo_and_forget_only_extend_the_wire_prefix() {
    use kuku::memory::{MemoryAction, MemoryScope};

    const NOTE: &str = "Always show the median for this project.";
    const REPLACE: &str = "Always report p95 instead of the median.";
    const BEFORE: &str = "Default to plain reports.";
    const AFTER: &str = "Default to tabular reports.";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.allow_memory_writes = true;
    std::fs::write(
        kuku::session::global_memory_path(data.path()),
        format!("- {BEFORE}\n"),
    )
    .unwrap();
    fn ends_with(request: &HttpMockRequest, text: &str) -> bool {
        let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
        body["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .is_some_and(|content| content.ends_with(text))
    }
    let tool = |id: &str, args: Value| {
        let call = json!({"id":id, "type":"function", "function":{
            "name":"update_memory", "arguments":args.to_string()
        }});
        response(json!({"tool_calls":[call]}), "tool_calls")
    };
    let save = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request)
                .matches(|request| ends_with(request, NOTE));
            then.status(200)
                .body(tool("save", json!({"quote":NOTE, "text":NOTE})));
        })
        .await;
    let replace = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request)
                .matches(|request| ends_with(request, REPLACE));
            then.status(200).body(tool(
                "replace",
                json!({"quote":REPLACE, "before":NOTE, "text":REPLACE}),
            ));
        })
        .await;
    let answer = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(config.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    let history = "Historical test evidence. ".repeat(512);
    session
        .send(Input::new("save", "main", format!("{history}\n{NOTE}")))
        .unwrap();
    idle(&session, "main").await;
    let supplied = session.agent("main").unwrap().memory;
    assert_eq!(1, supplied.supplied.len());
    assert_eq!(MemoryScope::Global, supplied.supplied[0].scope);
    assert_eq!(Some(NOTE), supplied.updates[0].change.edit.after.as_deref());
    session
        .send(Input::new("after-save", "main", REPLACE))
        .unwrap();
    idle(&session, "main").await;

    let other = Session::open(config.clone()).await.unwrap();
    other.create_agent("create", "main", agent()).unwrap();
    other
        .manage_memory(
            "unrelated",
            "main",
            MemoryAction::Edit {
                workspace: workspace.path().canonicalize().unwrap(),
                scope: MemoryScope::Project,
                before: None,
                after: Some("EXTERNAL_ADDITION".into()),
                version: String::new(),
            },
        )
        .await
        .unwrap();
    other.close().await.unwrap();
    let manual = |after: Option<&str>| MemoryAction::Edit {
        workspace: workspace.path().canonicalize().unwrap(),
        scope: MemoryScope::Global,
        before: Some(BEFORE.into()),
        after: after.map(str::to_owned),
        version: supplied.supplied[0].version.clone(),
    };
    session
        .manage_memory("correct", "main", manual(Some(AFTER)))
        .await
        .unwrap();
    let id = session
        .agent("main")
        .unwrap()
        .memory
        .updates
        .last()
        .unwrap()
        .id
        .clone();
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let session = Session::open(config).await.unwrap();
    session
        .send(Input::new("reopen", "main", "After reopen"))
        .unwrap();
    idle(&session, "main").await;
    session
        .manage_memory("undo", "main", MemoryAction::Undo { id })
        .await
        .unwrap();
    session
        .send(Input::new("after-undo", "main", "After undo"))
        .unwrap();
    idle(&session, "main").await;
    session
        .manage_memory("forget", "main", manual(None))
        .await
        .unwrap();
    session
        .send(Input::new("after-forget", "main", "After removal"))
        .unwrap();
    idle(&session, "main").await;
    assert_eq!(
        supplied.supplied,
        session.agent("main").unwrap().memory.supplied
    );

    let events = session.events(0, 256).unwrap();
    assert_eq!(1, facts(&events, "runtime.context_segment", "main").len());
    let requests = common::take_http_requests(&path);
    save.assert_hits_async(1).await;
    replace.assert_hits_async(1).await;
    answer.assert_hits_async(5).await;
    assert_eq!(7, requests.len());
    let first = &requests[0];
    assert_eq!("system", first["messages"][0]["role"]);
    assert!(
        request_tool_names(first)
            .iter()
            .any(|name| name == "update_memory")
    );
    assert!(first["messages"].to_string().contains(BEFORE));
    assert!(first["messages"].to_string().contains(&history));
    for pair in requests.windows(2) {
        assert_eq!(pair[0]["tools"], pair[1]["tools"]);
        let prefix = pair[0]["messages"].as_array().unwrap();
        let next = pair[1]["messages"].as_array().unwrap();
        assert!(next.len() > prefix.len() && next.starts_with(prefix));
    }
    for (index, id, text) in [(1, "save", NOTE), (3, "replace", REPLACE)] {
        let follow = requests[index]["messages"].as_array().unwrap();
        let result = follow
            .iter()
            .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
            .unwrap();
        let receipt: Value = serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
        assert_eq!("saved", receipt["status"], "{receipt}");
        assert_eq!(text, receipt["text"]);
    }
    let expected = [
        json!({"scope":"project","before":NOTE,"after":REPLACE}),
        json!({"scope":"global","before":BEFORE,"after":AFTER}),
        json!({"scope":"global","before":AFTER,"after":BEFORE}),
        json!({"scope":"global","before":BEFORE,"after":null}),
    ];
    for (index, body) in requests.iter().enumerate() {
        assert!(!body.to_string().contains("EXTERNAL_ADDITION"));
        assert_eq!(
            memory_notices(body),
            &expected[1..1 + index.saturating_sub(3)]
        );
    }

    // Only the explicit checkpoint may shorten history. It cannot revive a
    // forgotten instruction even when its generated summary omits the change.
    session.compact_command("compact", "main").unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("resume", "main", "Resume work"))
        .unwrap();
    idle(&session, "main").await;
    session.close().await.unwrap();
    let requests = common::take_http_requests(&path);
    assert_eq!(2, requests.len());
    assert!(
        requests[1]["messages"]
            .to_string()
            .contains("<kuku_checkpoint>")
    );
    assert_eq!(memory_notices(&requests[1]), expected);
}

#[tokio::test]
async fn checkpoint_keeps_a_saved_memory_correction_after_a_truncated_receipt() {
    checkpoint_after_correction(false).await;
}

#[tokio::test]
async fn checkpoint_after_a_route_change_does_not_reinstate_an_undone_correction() {
    checkpoint_after_correction(true).await;
}

async fn checkpoint_after_correction(undo_and_switch: bool) {
    const QUOTE: &str = "Change my global note for all projects";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    config.allow_memory_writes = true;
    if undo_and_switch {
        add_alternate_connection(&mut config);
    } else {
        config.limits.max_batch_evidence_bytes = 1024;
    }
    let before = format!("ORIGINAL_{}", "abc ".repeat(145).trim());
    let after = format!("CORRECTED_{}", "def ".repeat(145).trim());
    let file = kuku::session::global_memory_path(data.path());
    std::fs::write(&file, format!("- {before}\n")).unwrap();
    let correct = server
        .mock_async(|when, then| {
            when.method(POST).path(&path).matches(|request| {
                let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
                body["messages"].as_array().unwrap().last().unwrap()["content"]
                    .as_str()
                    .is_some_and(|text| text.ends_with(QUOTE))
                    && common::capture_http_request(request)
            });
            let args = json!({"scope":"global","before":before,"text":after,"quote":QUOTE});
            let call = json!({"id":"correct","type":"function","function":{
                "name":"update_memory","arguments":args.to_string()
            }});
            then.status(200)
                .body(response(json!({"tool_calls":[call]}), "tool_calls"));
        })
        .await;
    let answer = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(config.clone()).await.unwrap();
    let mut selection = agent();
    selection.tools = Some(vec!["update_memory".into()]);
    session
        .create_agent("create", "main", selection.clone())
        .unwrap();
    let goal = format!("{}\n{after}\n{QUOTE}", "Some history. ".repeat(1400));
    session.send(Input::new("goal", "main", goal)).unwrap();
    idle(&session, "main").await;
    correct.assert_hits_async(1).await;
    assert!(std::fs::read_to_string(&file).unwrap().contains(&after));
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let session = Session::open(config).await.unwrap();
    if undo_and_switch {
        let id = session
            .agent("main")
            .unwrap()
            .memory
            .updates
            .last()
            .unwrap()
            .id
            .clone();
        session
            .manage_memory("undo", "main", kuku::memory::MemoryAction::Undo { id })
            .await
            .unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains(&before));
        selection.connection = Some("other".into());
        selection.model = Some("context-fixture".into());
        session
            .configure_agent("switch", "main", selection)
            .unwrap();
        session
            .send(Input::new("fresh", "main", "Use the current notes."))
            .unwrap();
        idle(&session, "main").await;
    }
    session.compact_command("compact", "main").unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("next", "main", "Resume work"))
        .unwrap();
    idle(&session, "main").await;
    session.close().await.unwrap();
    answer
        .assert_hits_async(3 + usize::from(undo_and_switch))
        .await;
    let requests = common::take_http_requests(&path);
    let [initial, follow, .., resumed] = requests.as_slice() else {
        panic!("expected correction, follow-up, checkpoint and resumed task");
    };
    let added = assert_wire_prefix(initial, follow);
    let receipt = added
        .iter()
        .find(|message| message["tool_call_id"] == "correct")
        .unwrap();
    let receipt: Value = serde_json::from_str(receipt["content"].as_str().unwrap()).unwrap();
    assert!(
        resumed["messages"]
            .to_string()
            .contains("<kuku_checkpoint>")
    );
    if undo_and_switch {
        assert_eq!(receipt["text"], after);
        assert!(
            requests[2]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| message["tool_call_id"] == "correct")
        );
        assert!(resumed["messages"].to_string().contains(&before));
        assert!(memory_notices(resumed).is_empty());
        assert!(!resumed["messages"].to_string().contains(&after));
        return;
    }
    assert_eq!(receipt["batch_truncated"], true);
    let expected = [json!({"scope":"global","before":before,"after":after})];
    assert_eq!(memory_notices(follow), expected);
    assert_eq!(memory_notices(resumed), expected);
}

#[tokio::test]
async fn provider_context_reflects_each_agents_tools_and_keeps_main_frozen() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("AGENTS.md"), "PROJECT_POLICY_MARKER").unwrap();
    let prompts = tempfile::tempdir().unwrap();
    let blocks = prompts.path().join("blocks");
    std::fs::create_dir(&blocks).unwrap();
    let catalog = kuku::builtin_prompt_catalog();
    let policy = catalog.blocks["project-policy"]
        .text
        .replace("\r\n", "\n")
        .replace('\n', "\r\n");
    std::fs::write(blocks.join("project-policy.md"), policy).unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    original.prompts_dir = Some(prompts.path().to_owned());
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(original).await.unwrap();
    for (address, tools) in [
        ("main", None),
        (
            "reader",
            Some(vec!["read_output".into(), "list_values".into()]),
        ),
        ("tool-free", Some(vec![])),
    ] {
        session
            .create_agent(
                &format!("create-{address}"),
                address,
                AgentConfig {
                    tools,
                    instructions: Some(format!("ROLE_{address}")),
                    ..Default::default()
                },
            )
            .unwrap();
        let mut input = Input::new(format!("input-{address}"), address, "reply to this task");
        if address != "main" {
            input.source = kuku::InputSource::Agent("main".into());
        }
        session.send(input).unwrap();
        idle(&session, address).await;
    }
    let mut reader = session.agent("reader").unwrap().config;
    reader.tools = Some(vec![]);
    session
        .configure_agent("restrict-reader", "reader", reader)
        .unwrap();
    session
        .send(Input::new("reader-restricted", "reader", "reply directly"))
        .unwrap();
    idle(&session, "reader").await;
    session
        .send(Input::new("input-main-again", "main", "follow up"))
        .unwrap();
    idle(&session, "main").await;
    let prepared = facts(
        &session.events(0, 256).unwrap(),
        "runtime.step_prepared",
        "main",
    );
    session.close().await.unwrap();
    model.assert_hits_async(5).await;
    let bodies = common::take_http_requests(&path);
    let main = bodies[0]["messages"].to_string();
    assert!(!main.contains("<kuku_models>"));
    assert!(main.contains("<kuku_delegation>"));
    assert!(main.contains("Use list_skills"));
    assert!(main.contains("Use search_skills"));
    assert!(request_tool_names(&bodies[0]).contains(&"delegate".into()));
    assert!(request_tool_names(&bodies[0]).contains(&"list_models".into()));
    for (body, address) in bodies[1..3].iter().zip(["reader", "tool-free"]) {
        let messages = body["messages"].to_string();
        assert!(messages.contains("PROJECT_POLICY_MARKER"));
        assert!(messages.contains(&format!("ROLE_{address}")));
        let settings = channels::settings(body["messages"].as_array().unwrap());
        assert_eq!(settings.len(), 1);
        assert_eq!(settings[0]["agent"], address);
        assert_eq!(settings[0].get("title"), Some(&Value::Null));
        assert!(messages.contains("<kuku_memory_guidance>"), "{address}");
        assert!(body["messages"].as_array().unwrap().iter().any(|message| {
            message["content"]
                .as_str()
                .is_some_and(|text| text.starts_with(r#"<kuku_agent_message from="main">"#))
        }));
        for marker in [
            "<kuku_models>",
            "<kuku_skills>",
            "<kuku_delegation>",
            "run_command",
            "edit_file",
        ] {
            assert!(!messages.contains(marker), "{address} saw {marker}");
        }
    }
    assert_eq!(
        request_tool_names(&bodies[1]),
        ["read_output", "list_values"]
    );
    assert!(bodies[2]["tools"].is_null() || request_tool_names(&bodies[2]).is_empty());
    assert!(
        bodies[2]["messages"]
            .to_string()
            .contains("put the content in your reply")
    );
    assert!(
        !bodies[2]["messages"]
            .to_string()
            .contains("<kuku_tool_guidance>")
    );
    assert!(bodies[3]["tools"].is_null() || request_tool_names(&bodies[3]).is_empty());
    assert!(
        !bodies[3]["messages"]
            .to_string()
            .contains("<kuku_tool_guidance>")
    );
    assert_prepared_body(&prepared[0], &bodies[0]);
    assert_prepared_body(&prepared[1], &bodies[4]);
    assert_wire_prefix(&bodies[0], &bodies[4]);
    assert_eq!(prepared[0]["prefix_hash"], prepared[1]["prefix_hash"]);
}

#[tokio::test]
async fn identical_inputs_keep_their_authors_at_admission_and_after_reopen() {
    use kuku::InputSource;

    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut options, path) = options(&server, workspace.path(), data.path());
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(options.clone()).await.unwrap();
    for address in ["main", "helper", "reviewer"] {
        session.create_agent(address, address, agent()).unwrap();
    }
    let inputs = [
        (InputSource::User, "same words"),
        (
            InputSource::Agent("helper".into()),
            "<kuku_agent_message from=\"helper\">\nsame words\n</kuku_agent_message>",
        ),
        (
            InputSource::Agent("reviewer".into()),
            "<kuku_agent_message from=\"reviewer\">\nsame words\n</kuku_agent_message>",
        ),
        (
            InputSource::External("inbox".into()),
            "<kuku_external_event from=\"inbox\">\nsame words\n</kuku_external_event>",
        ),
        (
            InputSource::Host("monitor".into()),
            "<kuku_host_message from=\"monitor\">\nsame words\n</kuku_host_message>",
        ),
    ];
    for (index, (source, expected)) in inputs.iter().enumerate() {
        let mut input = Input::new(format!("input-{index}"), "main", "same words");
        input.source = source.clone();
        session.send(input).unwrap();
        idle(&session, "main").await;
        let body = common::take_http_requests(&path).pop().unwrap();
        assert_eq!(
            body["messages"].as_array().unwrap().last().unwrap()["content"],
            *expected
        );
    }
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let session = Session::open(options).await.unwrap();
    let (history, _) = session.history_snapshot().unwrap();
    let (editable, _) = history.user_messages_before("main", None, 20).unwrap();
    assert_eq!(editable.len(), 1);
    let messages = session
        .events(0, 256)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::MessageUser {
                text, source, turn, ..
            } => Some((event.id, turn, source, text)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), inputs.len());
    for ((id, turn, source, text), (expected, _)) in messages.iter().zip(&inputs) {
        assert_eq!(text, "same words");
        assert_eq!(source, expected);
        assert_eq!(editable[0].id == *id, source.is_user());
        assert_eq!(
            history.editable_messages("main", *turn).len(),
            usize::from(source.is_user())
        );
    }
    session
        .send(Input::new("resume", "main", "continue"))
        .unwrap();
    idle(&session, "main").await;
    model.assert_hits_async(inputs.len() + 1).await;
    let body = common::take_http_requests(&path).pop().unwrap();
    let replayed: Vec<_> = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_str())
        .filter(|text| text.contains("same words"))
        .collect();
    assert_eq!(replayed, inputs.map(|(_, expected)| expected));
    session.close().await.unwrap();
}

#[tokio::test]
async fn agent_senders_remain_attached_to_each_input_in_one_turn_and_after_reopen() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    for (before, after, id) in [
        ("", "peer step one", "first"),
        ("peer step one", "peer step two", "second"),
    ] {
        let path = path.clone();
        let marker = if before.is_empty() {
            "begin worker turn"
        } else {
            before
        };
        server
            .mock_async(move |when, then| {
                when.method(POST)
                    .path(&path)
                    .matches(common::capture_http_request)
                    .body_contains(marker)
                    .matches(if after == "peer step one" {
                        |request| tool_count(request) == 0
                    } else {
                        |request| tool_count(request) == 1
                    });
                then.status(200).delay(Duration::from_millis(150)).body(response(json!({
                "tool_calls":[{
                    "id":id, "type":"function", "function":{"name":"list_values","arguments":"{}"}
                }]
            }), "tool_calls"));
            })
            .await;
    }
    let last = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request)
                .body_contains("peer step two");
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    for address in ["main", "helper", "worker"] {
        session
            .create_agent(
                address,
                address,
                AgentConfig {
                    tools: Some(vec!["list_values".into()]),
                    ..agent()
                },
            )
            .unwrap();
    }
    session
        .send(Input::new("start", "worker", "begin worker turn"))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !common::take_http_requests(&path).is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the first provider request started");
    for (sender, text) in [("main", "peer step one"), ("helper", "peer step two")] {
        let mut input = Input::new(format!("delivery-{sender}"), "worker", text);
        input.source = kuku::InputSource::Agent(sender.into());
        input.activation = kuku::Activation::Enqueue;
        session.send(input).unwrap();
    }
    idle(&session, "worker").await;
    last.assert_hits_async(1).await;
    let messages = session
        .events(0, 256)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::MessageUser {
                turn,
                source: kuku::InputSource::Agent(sender),
                text,
                ..
            } => Some((turn, sender, text)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let turn = messages[0].0;
    assert_eq!(
        messages,
        [
            (turn, "main".into(), "peer step one".into()),
            (turn, "helper".into(), "peer step two".into()),
        ]
    );
    let before = common::take_http_requests(&path).pop().unwrap();
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let reopened = Session::open(original).await.unwrap();
    reopened
        .send(Input::new("after", "worker", "continue after reopen"))
        .unwrap();
    idle(&reopened, "worker").await;
    let after = common::take_http_requests(&path).pop().unwrap();
    let prefix = before["messages"].as_array().unwrap();
    let history = after["messages"].as_array().unwrap();
    assert_eq!(
        serde_json::to_vec(prefix).unwrap(),
        serde_json::to_vec(&history[..prefix.len()]).unwrap()
    );
    for (sender, text) in [("main", "peer step one"), ("helper", "peer step two")] {
        let expected =
            format!("<kuku_agent_message from=\"{sender}\">\n{text}\n</kuku_agent_message>");
        assert!(history.iter().any(|message| message["content"] == expected));
    }
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn unprepared_catalog_does_not_freeze_the_first_model_request() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let prompts = tempfile::tempdir().unwrap();
    std::fs::write(prompts.path().join("system.md"), "UNPREPARED_SYSTEM").unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    original.prompts_dir = Some(prompts.path().into());
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    original.session_id = Some(session.id().into());
    let events_path = session.events_path().to_path_buf();
    session.close().await.unwrap();
    let catalog = kuku::PromptCatalog::load_from_dir(prompts.path()).unwrap();
    let orphan = EventStore::open(&events_path)
        .unwrap()
        .append(EventPayload::Unknown(json!({
            "kind":"runtime.context_segment", "agent":"main", "catalog":catalog,
            "workspace":workspace.path(),
            "memory":[{"scope":"global","content":"UNPREPARED_MEMORY","entries":[],"version":"unconfirmed"}],
            "memory_unavailable":["project"],
        })))
        .unwrap();
    std::fs::write(prompts.path().join("system.md"), "CURRENT_SYSTEM").unwrap();
    let unopened = Session::read_view(&events_path, "main")
        .unwrap()
        .snapshot
        .memory;
    assert!(unopened.supplied.is_empty() && unopened.unavailable.is_empty());
    let session = Session::open(original.clone()).await.unwrap();
    assert_eq!(unopened, session.agent("main").unwrap().memory);
    session
        .send(Input::new("first", "main", "first request"))
        .unwrap();
    idle(&session, "main").await;
    let events = session.events(0, 256).unwrap();
    session.close().await.unwrap();
    model.assert_hits_async(1).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!("CURRENT_SYSTEM", bodies[0]["messages"][0]["content"]);
    assert!(!bodies[0].to_string().contains("UNPREPARED_SYSTEM"));
    let prepared = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(1, prepared.len());
    assert_ne!(json!(orphan.id), prepared[0]["segment"]);

    // A truncated successor cannot replace an already confirmed memory view.
    let mut successor = facts(&events, "runtime.context_segment", "main")
        .pop()
        .unwrap();
    successor["memory"] = json!([{"scope":"project","content":"UNPREPARED_MEMORY","entries":[],"version":"unconfirmed"}]);
    successor["memory_unavailable"] = json!(["global"]);
    EventStore::open(&events_path)
        .unwrap()
        .append(EventPayload::Unknown(successor))
        .unwrap();
    let session = Session::open(original).await.unwrap();
    let memory = session.agent("main").unwrap().memory;
    assert!(memory.supplied.is_empty() && memory.unavailable.is_empty());
    session.close().await.unwrap();
}

#[tokio::test]
async fn history_selects_the_confirmed_memory_prelude_before_another_request() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    let model = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let notes = kuku::session::global_memory_path(data.path());
    std::fs::write(&notes, "- FIRST_VIEW\n").unwrap();
    let session = Session::open(original.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session.send(Input::new("one", "main", "first")).unwrap();
    idle(&session, "main").await;
    let first = session.agent("main").unwrap().memory;
    let first_point = session.history_points("main", u64::MAX, 1).pop().unwrap();
    std::fs::write(&notes, "- SECOND_VIEW\n").unwrap();
    session
        .configure_agent(
            "tools",
            "main",
            AgentConfig {
                tools: Some(Vec::new()),
                ..agent()
            },
        )
        .unwrap();
    session.send(Input::new("two", "main", "second")).unwrap();
    idle(&session, "main").await;
    let second = session.agent("main").unwrap().memory;
    let second_point = session.history_points("main", u64::MAX, 1).pop().unwrap();
    assert!(first.supplied[0].content.contains("FIRST_VIEW"));
    assert!(second.supplied[0].content.contains("SECOND_VIEW"));
    std::fs::write(&notes, "- UNSEEN_EDIT\n").unwrap();
    session
        .jump_history("first-view", "main", first_point.event_id)
        .unwrap();
    assert_eq!(
        first.supplied,
        session.agent("main").unwrap().memory.supplied
    );
    let path = session.events_path().to_owned();
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();
    assert_eq!(
        first.supplied,
        Session::read_view(&path, "main")
            .unwrap()
            .snapshot
            .memory
            .supplied
    );
    let session = Session::open(original).await.unwrap();
    assert_eq!(
        first.supplied,
        session.agent("main").unwrap().memory.supplied
    );
    session
        .jump_history("second-view", "main", second_point.event_id)
        .unwrap();
    assert_eq!(
        second.supplied,
        session.agent("main").unwrap().memory.supplied
    );
    session.close().await.unwrap();
    model.assert_hits_async(2).await;
}

#[tokio::test]
async fn changing_the_role_appends_a_notice_without_rewriting_a_similar_policy() {
    for (policy, behavior) in [
        ("", "OLD_BEHAVIOR"),
        ("OLD_BEHAVIOR", "OLD_BEHAVIOR"),
        ("", ""),
    ] {
        let server = MockServer::start_async().await;
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let prompts = tempfile::tempdir().unwrap();
        std::fs::create_dir(prompts.path().join("blocks")).unwrap();
        std::fs::write(prompts.path().join("blocks/project-policy.md"), policy).unwrap();
        let (mut original, path) = options(&server, workspace.path(), data.path());
        original.prompts_dir = Some(prompts.path().into());
        let model = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path(&path)
                    .matches(common::capture_http_request);
                then.status(200)
                    .body(response(json!({"content":"done"}), "stop"));
            })
            .await;
        let session = Session::open(original.clone()).await.unwrap();
        let mut config = agent();
        config.instructions = Some(behavior.into());
        session
            .create_agent("create", "main", config.clone())
            .unwrap();
        session.send(Input::new("first", "main", "first")).unwrap();
        idle(&session, "main").await;
        original.session_id = Some(session.id().into());
        session.close().await.unwrap();
        std::fs::remove_dir_all(prompts.path()).unwrap();
        let session = Session::open(original).await.unwrap();
        config.instructions = Some("NEW_BEHAVIOR".into());
        session
            .configure_agent("configure", "main", config)
            .unwrap();
        session.send(Input::new("next", "main", "next")).unwrap();
        idle(&session, "main").await;
        let events = session.events(0, 256).unwrap();
        session.close().await.unwrap();
        model.assert_hits_async(2).await;
        let bodies = common::take_http_requests(&path);
        let segments = facts(&events, "runtime.context_segment", "main");
        let added = assert_wire_prefix(&bodies[0], &bodies[1]);
        let notice = added
            .iter()
            .find_map(|message| {
                message["content"]
                    .as_str()
                    .filter(|text| text.starts_with("<kuku_agent_behavior>"))
            })
            .unwrap();
        assert!(notice.contains("NEW_BEHAVIOR"));
        assert_eq!(1, segments.len());
        assert_eq!(
            bodies[0].to_string().matches("OLD_BEHAVIOR").count(),
            usize::from(!behavior.is_empty()) + usize::from(!policy.is_empty())
        );
    }
}

#[tokio::test]
async fn role_changes_survive_reopen_and_compaction_including_clear_and_return_to_initial() {
    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut options, path) = options(&server, root.path(), data.path());
    options.config.handoff.enabled = true;
    options
        .config
        .models
        .get_mut(&options.config.default_model)
        .unwrap()
        .context_window = Some(65_536);
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200).body(response(
                json!({"content":"role exercise complete"}),
                "stop",
            ));
        })
        .await;
    let mut config = agent();
    config.instructions = Some("INITIAL_ROLE".into());
    let first = Session::open(options.clone()).await.unwrap();
    first
        .create_agent("create", "main", config.clone())
        .unwrap();
    first
        .send(Input::new("one", "main", "prior work ".repeat(500)))
        .unwrap();
    idle(&first, "main").await;
    config.instructions = Some("ACTIVE_ROLE".into());
    first
        .configure_agent("change", "main", config.clone())
        .unwrap();
    first.send(Input::new("two", "main", "follow up")).unwrap();
    idle(&first, "main").await;
    options.session_id = Some(first.id().into());
    first.close().await.unwrap();

    let next = Session::open(options).await.unwrap();
    next.compact_command("compact", "main").unwrap();
    idle(&next, "main").await;
    next.send(Input::new("three", "main", "continue")).unwrap();
    idle(&next, "main").await;
    for (id, role) in [("clear", ""), ("return", "INITIAL_ROLE")] {
        config.instructions = Some(role.into());
        next.configure_agent(id, "main", config.clone()).unwrap();
        next.send(Input::new(format!("after-{id}"), "main", "check role"))
            .unwrap();
        idle(&next, "main").await;
    }
    next.close().await.unwrap();
    model.assert_hits_async(6).await;
    let bodies = common::take_http_requests(&path);
    let [a, b, summary, c, d, e] = bodies.as_slice() else {
        panic!("expected six requests")
    };
    assert_wire_prefix(a, b);
    assert_wire_prefix(b, summary);
    assert!(summary.to_string().contains("Write a checkpoint"));
    for body in [b, summary, c] {
        assert_eq!(body.to_string().matches("ACTIVE_ROLE").count(), 1);
    }
    assert!(c.to_string().contains("<kuku_checkpoint>"));
    let clear = assert_wire_prefix(c, d);
    assert!(
        clear
            .iter()
            .any(|msg| msg.to_string().contains("role has been cleared"))
    );
    let restored = assert_wire_prefix(d, e);
    assert!(
        restored
            .iter()
            .any(|msg| msg.to_string().contains("INITIAL_ROLE"))
    );
}

#[tokio::test]
async fn unconfirmed_runtime_suffix_can_be_replaced_before_a_retried_preparation() {
    const CATALOG_SKILL: &str = "retry-catalog-entry";
    const SKILL_BODY: &str = "Instructions explicitly selected by the retried input.";
    const INTERRUPTED: &str = "Turn interrupted. Stop source: unknown.";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let prompts = fixed_date_prompts();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    original.prompts_dir = Some(prompts.path().into());
    let skills_root = workspace.path().join(".fixture");
    original.config.discovery.extra_project_paths = vec![skills_root.clone()];
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                no_skills: false,
                tools: Some(vec!["list_skills".into()]),
                ..agent()
            },
        )
        .unwrap();
    session
        .send(Input::new("first", "main", "first-input"))
        .unwrap();
    idle(&session, "main").await;
    let mut pending = Input::new("candidate", "main", "retry-input");
    pending.activation = kuku::Activation::Enqueue;
    pending.bootstrap_skill = Some(CATALOG_SKILL.into());
    let candidate = session.send(pending).unwrap();
    original.session_id = Some(session.id().into());
    let events_path = session.events_path().to_path_buf();
    let initial_events = session.events(0, 256).unwrap();
    let prepared = facts(&initial_events, "runtime.step_prepared", "main");
    let head = prepared[0]["context_head"].as_u64().unwrap();
    let segment = prepared[0]["segment"].as_u64().unwrap();
    let initial_turn = prepared[0]["turn"].as_u64().unwrap();
    let reply_id = initial_events
        .iter()
        .find(|event| {
            matches!(&event.payload, EventPayload::ModelResponse { turn, .. } if *turn == initial_turn)
        })
        .unwrap()
        .id;
    session.close().await.unwrap();
    let skill = skills_root.join("skills").join(CATALOG_SKILL);
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: {CATALOG_SKILL}\ndescription: Retry fixture.\n---\n{SKILL_BODY}"),
    )
    .unwrap();
    let unconfirmed_source_head = {
        let mut writer = EventStore::open(&events_path).unwrap();
        // Crash after the Session has accepted and written the delivery, but
        // before step_prepared confirms this batch of context admissions.
        writer
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.operation", "ts":"fixture",
                "record":{"operation":"execution_started", "address":"main"}
            })))
            .unwrap();
        let turn = writer
            .append(EventPayload::Unknown(
                json!({"kind":"runtime.operation", "ts":"fixture", "record":{
                    "operation":"inputs_accepted", "address":"main", "receipt_ids":[candidate.event_id],
                    "message_indices":[0]
                }}),
            ))
            .unwrap()
            .id;
        writer
            .append(EventPayload::TurnStarted {
                ts: "fixture".into(),
                conversation: "main".into(),
                turn,
            })
            .unwrap();
        let source_head = writer
            .append(EventPayload::MessageUser {
                ts: "fixture".into(),
                conversation: "main".into(),
                turn,
                text: "retry-input".into(),
                source: kuku::InputSource::User,
                delivery: MessageDelivery {
                    command_id: "candidate".into(),
                    channel: None,
                    steering: false,
                    values: Vec::new(),
                },
                images: Vec::new(),
            })
            .unwrap()
            .id;
        for (ordinal, origin, turn, admitted_at, message) in [
            (
                head,
                "response",
                initial_turn,
                reply_id,
                CanonicalMessage::assistant(vec![MessageBlock::Text("done".into())]),
            ),
            (
                head + 1,
                "input",
                turn,
                source_head,
                CanonicalMessage::user_text("retry-input"),
            ),
            (
                head + 2,
                "runtime",
                turn,
                source_head,
                CanonicalMessage::user_text("UNCONFIRMED_DYNAMIC_NOTICE"),
            ),
        ] {
            writer
                .append(EventPayload::Unknown(json!({
                    "kind":"runtime.context_admitted", "ts":"fixture", "agent":"main",
                    "segment":segment, "ordinal":ordinal, "origin":origin, "turn":turn,
                    "source_head":source_head, "admitted_at":admitted_at, "message":message
                })))
                .unwrap();
        }
        source_head
    };
    let session = Session::open(original.clone()).await.unwrap();
    assert_eq!(
        AgentStatus::Interrupted,
        session.agent("main").unwrap().status
    );
    session.advance("main").unwrap();
    idle(&session, "main").await;
    let retry_events = session.events(0, 256).unwrap();
    let admissions = facts(&retry_events, "runtime.context_admitted", "main");
    let preparations = facts(&retry_events, "runtime.step_prepared", "main");
    assert_eq!(2, preparations.len());
    let retried = &preparations[1];
    assert_eq!(segment, retried["segment"]);
    assert_eq!(head, retried["prefix_context_head"]);
    assert_eq!(head + 5, retried["context_head"]);
    assert_eq!(
        1,
        admissions
            .iter()
            .filter(|entry| entry["origin"] == "runtime"
                && entry["message"].to_string().contains(INTERRUPTED))
            .count()
    );
    assert_eq!(head + 1, retried["current_input"]);
    let retried_source_head = retried["source_head"].as_u64().unwrap();
    assert!(retried_source_head > unconfirmed_source_head);
    for ordinal in [head, head + 1] {
        let versions = admissions
            .iter()
            .filter(|value| value["segment"] == segment && value["ordinal"] == ordinal)
            .collect::<Vec<_>>();
        assert_eq!(2, versions.len(), "ordinal {ordinal}");
        assert_eq!(versions[0]["message"], versions[1]["message"]);
        assert_eq!(versions[0]["admitted_at"], versions[1]["admitted_at"]);
        assert_eq!(unconfirmed_source_head, versions[0]["source_head"]);
        assert_eq!(retried_source_head, versions[1]["source_head"]);
    }
    let abandoned_sources: Vec<_> = admissions
        .iter()
        .filter(|value| {
            value["segment"] == segment
                && value["message"]
                    .to_string()
                    .contains("UNCONFIRMED_DYNAMIC_NOTICE")
        })
        .map(|value| value["source_head"].as_u64().unwrap())
        .collect();
    assert_eq!(vec![unconfirmed_source_head], abandoned_sources);
    session.close().await.unwrap();
    let session = Session::open(original).await.unwrap();
    session
        .send(Input::new("after-retry", "main", "after-retry"))
        .unwrap();
    idle(&session, "main").await;
    let reopened_events = session.events(0, 256).unwrap();
    let input_events: Vec<_> = reopened_events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::MessageUser { text, delivery, .. } if text == "retry-input" => {
                Some((event.id, delivery.command_id.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(input_events, [(unconfirmed_source_head, "candidate")]);
    let reopened_preparations = facts(&reopened_events, "runtime.step_prepared", "main");
    assert_eq!(3, reopened_preparations.len());
    let reopened = &reopened_preparations[2];
    assert_eq!(segment, reopened["segment"]);
    assert_eq!(head + 5, reopened["prefix_context_head"]);
    assert_eq!(head + 7, reopened["context_head"]);
    let reopened_admissions = facts(&reopened_events, "runtime.context_admitted", "main");
    let replacement = reopened_admissions
        .iter()
        .find(|value| {
            value["segment"] == segment
                && value["ordinal"] == head + 5
                && value["source_head"] == reopened["source_head"]
        })
        .unwrap();
    assert_eq!("response", replacement["origin"]);
    assert_eq!(
        serde_json::to_value(CanonicalMessage::assistant(vec![MessageBlock::Text(
            "done".into()
        )]))
        .unwrap(),
        replacement["message"]
    );
    std::fs::remove_dir_all(skill).unwrap();
    session
        .rewind_message("rewind", "main", unconfirmed_source_head, "retry-input")
        .unwrap();
    session
        .send(Input::new("after-rewind", "main", "after-rewind"))
        .unwrap();
    idle(&session, "main").await;
    session.close().await.unwrap();
    model.assert_hits_async(4).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(4, bodies.len());
    assert_eq!(request_tool_names(&bodies[0]), ["list_skills"]);
    for (step, body) in reopened_preparations.iter().zip(&bodies) {
        assert_prepared_body(step, body);
    }
    let [response, input, interruption, catalog, skill] =
        assert_wire_prefix(&bodies[0], &bodies[1])
    else {
        panic!("retry should replace the unconfirmed suffix with five messages");
    };
    assert_eq!(json!({"role":"assistant","content":"done"}), *response);
    assert_eq!(json!({"role":"user","content":"retry-input"}), *input);
    let added = format!("Added: {CATALOG_SKILL}");
    for (message, marker) in [
        (interruption, INTERRUPTED),
        (catalog, added.as_str()),
        (skill, SKILL_BODY),
    ] {
        assert_eq!("user", message["role"]);
        assert!(message["content"].as_str().unwrap().contains(marker));
    }
    let next = assert_wire_prefix(&bodies[1], &bodies[2]);
    assert_eq!(
        next,
        [
            response.clone(),
            json!({"role":"user","content":"after-retry"})
        ]
    );
    for body in &bodies[1..3] {
        let wire = body.to_string();
        for marker in ["retry-input", INTERRUPTED, added.as_str(), SKILL_BODY] {
            assert_eq!(1, wire.matches(marker).count(), "{marker}");
        }
    }
    assert!(
        !bodies
            .iter()
            .any(|body| body.to_string().contains("UNCONFIRMED_DYNAMIC_NOTICE"))
    );
    let rewound = bodies[3].to_string();
    assert!(!rewound.contains("Turn interrupted."));
    assert!(!rewound.contains(SKILL_BODY));
    assert!(!rewound.contains(CATALOG_SKILL));
}

fn tool_count(request: &HttpMockRequest) -> usize {
    let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .count()
}

#[tokio::test]
async fn tool_result_first_view_is_frozen_and_continued_steps_read_only_new_facts() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("value.txt"), "ORIGINAL_FILE\n").unwrap();
    let (original, path) = options(&server, workspace.path(), data.path());
    let first = server.mock_async(|when, then| {
        when.method(POST).path(&path).matches(common::capture_http_request).matches(|request| tool_count(request) == 0);
        then.status(200).body(response(json!({"tool_calls":[{"id":"read","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"value.txt\"}"}}]}), "tool_calls"));
    }).await;
    let second = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request)
                .matches(|request| tool_count(request) == 1);
            then.status(200)
                .body(response(json!({"content":"read complete"}), "stop"));
        })
        .await;
    let session = Session::open(original).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new("first", "main", "read value.txt"))
        .unwrap();
    idle(&session, "main").await;
    std::fs::write(workspace.path().join("value.txt"), "CHANGED_FILE\n").unwrap();
    session
        .send(Input::new("followup", "main", "keep the previous evidence"))
        .unwrap();
    idle(&session, "main").await;
    let events = session.events(0, 256).unwrap();
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    second.assert_hits_async(2).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(3, bodies.len());
    assert!(
        bodies[1]["messages"]
            .as_array()
            .unwrap()
            .starts_with(bodies[0]["messages"].as_array().unwrap())
    );
    assert!(
        bodies[2]["messages"]
            .as_array()
            .unwrap()
            .starts_with(bodies[1]["messages"].as_array().unwrap())
    );
    assert!(bodies[2].to_string().contains("ORIGINAL_FILE"));
    assert!(!bodies[2].to_string().contains("CHANGED_FILE"));
    let source_view = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                model_content,
                structured,
                ..
            } if tool_call_id == "read" => {
                assert!(structured.is_some());
                Some(model_content.clone())
            }
            _ => None,
        })
        .unwrap();
    let views = facts(&events, "runtime.context_admitted", "main");
    let results = views
        .iter()
        .flat_map(|value| {
            serde_json::from_value::<CanonicalMessage>(value["message"].clone())
                .unwrap()
                .blocks
        })
        .filter_map(|block| match block {
            MessageBlock::ToolResult(result) => Some(result),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(1, results.len());
    assert_eq!(source_view, results[0].model_content);
    assert!(results[0].structured.is_none());
    for body in &bodies[1..] {
        let wire_result = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "tool")
            .unwrap();
        assert_eq!(
            json!({"role":"tool","tool_call_id":"read","content":source_view}),
            *wire_result
        );
    }
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_incremental_read(&steps[0], &steps[1]);
    assert_incremental_read(&steps[1], &steps[2]);
}

#[tokio::test]
async fn custom_runtime_date_template_is_deduplicated_by_rendered_message() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let prompts = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(prompts.path().join("runtime")).unwrap();
    std::fs::write(
        prompts.path().join("runtime/current-date.md"),
        "<kuku_custom_runtime_date>\n今天：{{current_date}}\n</kuku_custom_runtime_date>",
    )
    .unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    original.prompts_dir = Some(prompts.path().into());
    let model = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"answer"}), "stop"));
        })
        .await;
    let session = Session::open(original).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    for (command, text) in [("first", "FIRST_INPUT"), ("second", "SECOND_INPUT")] {
        session.send(Input::new(command, "main", text)).unwrap();
        idle(&session, "main").await;
    }
    let events = session.events(0, 256).unwrap();
    session.close().await.unwrap();
    model.assert_hits_async(2).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(2, bodies.len());
    for body in &bodies {
        assert_eq!(
            1,
            body.to_string()
                .matches("<kuku_custom_runtime_date>")
                .count()
        );
    }
    let date_admissions = facts(&events, "runtime.context_admitted", "main")
        .iter()
        .filter(|event| event["origin"] == "runtime")
        .filter_map(|event| {
            serde_json::from_value::<CanonicalMessage>(event["message"].clone()).ok()
        })
        .filter(|message| {
            text_message(message)["content"]
                .as_str()
                .is_some_and(|text| text.contains("<kuku_custom_runtime_date>"))
        })
        .count();
    assert_eq!(1, date_admissions);
}

#[tokio::test]
async fn non_main_text_and_tool_response_is_one_assistant_message() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("value.txt"), "review evidence\n").unwrap();
    let (original, path) = options(&server, workspace.path(), data.path());
    let first = server.mock_async(|when, then| {
        when.method(POST).path(&path).matches(common::capture_http_request).matches(|request| tool_count(request) == 0);
        then.status(200).body(response(json!({"content":"READING_REVIEW_FILE","tool_calls":[{"id":"review-read","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"value.txt\"}"}}]}), "tool_calls"));
    }).await;
    let second = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request)
                .matches(|request| tool_count(request) == 1);
            then.status(200)
                .body(response(json!({"content":"review complete"}), "stop"));
        })
        .await;
    let session = Session::open(original).await.unwrap();
    session.create_agent("create", "reviewer", agent()).unwrap();
    session
        .send(Input::new("review", "reviewer", "read the review file"))
        .unwrap();
    idle(&session, "reviewer").await;
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    second.assert_hits_async(1).await;
    let bodies = common::take_http_requests(&path);
    let assistant = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "assistant")
        .collect::<Vec<_>>();
    assert_eq!(1, assistant.len());
    assert_eq!("READING_REVIEW_FILE", assistant[0]["content"]);
    assert_eq!(1, assistant[0]["tool_calls"].as_array().unwrap().len());
    assert_eq!("review-read", assistant[0]["tool_calls"][0]["id"]);
}

fn add_alternate_connection(original: &mut SessionOptions) {
    original
        .config
        .providers
        .insert("other".into(), original.config.providers["openai"].clone());
    original.config.models.insert(
        kuku::ModelRef::new("other", "context-fixture"),
        original.config.models[&original.config.default_model].clone(),
    );
}

#[tokio::test]
async fn switching_routes_after_two_interruptions_keeps_all_unfinished_inputs_once() {
    const INPUTS: [&str; 3] = ["ORIGINAL_GOAL", "INITIAL_CONSTRAINT", "LATER_CLARIFICATION"];
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    original.config.handoff.keep_turns = 1;
    add_alternate_connection(&mut original);
    let failed = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(400).body("request failed");
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    for (id, text) in ["goal", "constraint", "clarify"].into_iter().zip(INPUTS) {
        let mut input = Input::new(id, "main", text);
        input.activation = kuku::Activation::Enqueue;
        session.send(input).unwrap();
        if id != "goal" {
            session.advance("main").unwrap();
            assert_eq!(
                AgentStatus::Interrupted,
                settled(&session, "main").await.status
            );
        }
    }
    failed.assert_hits_async(2).await;
    failed.delete_async().await;
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let resumed = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let reopened = Session::open(original).await.unwrap();
    let mut config = agent();
    config.connection = Some("other".into());
    config.model = Some("context-fixture".into());
    reopened.configure_agent("switch", "main", config).unwrap();
    reopened.advance("main").unwrap();
    idle(&reopened, "main").await;
    let events = reopened.events(0, 256).unwrap();
    reopened.close().await.unwrap();
    resumed.assert_hits_async(1).await;
    let bodies = common::take_http_requests(&path);
    let inputs = bodies[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "user")
        .filter_map(|message| message["content"].as_str())
        .filter(|text| INPUTS.contains(text))
        .collect::<Vec<_>>();
    assert_eq!(INPUTS, inputs.as_slice());
    let turns = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::MessageUser { turn, .. } => Some(*turn),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(3, turns.len());
    assert_eq!(turns[0], turns[1]);
    assert_ne!(turns[1], turns[2]);
    let segments = facts(&events, "runtime.context_segment", "main");
    assert_eq!(2, segments.len());
    assert_eq!("other", segments[1]["connection"]);
}

#[tokio::test]
async fn explicit_endpoint_reopen_keeps_the_prefix_and_blocks_passive_query_drift() {
    use kuku::session::runtime::ModelRequestRoute;

    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    let private_path = format!("{path}/PRIVATE_GATEWAY_PATH");
    let first_url = server.url(format!("{private_path}?token=FIRST_URL_SECRET"));
    let next_url = server.url(format!("{private_path}?token=NEXT_URL_SECRET"));
    let first = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&private_path)
                .query_param("token", "FIRST_URL_SECRET")
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"answered"}), "stop"));
        })
        .await;
    let next = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&private_path)
                .query_param("token", "NEXT_URL_SECRET");
            then.status(200)
                .body(response(json!({"content":"switched"}), "stop"));
        })
        .await;
    original
        .config
        .providers
        .get_mut("openai")
        .unwrap()
        .options
        .endpoint_url = Some(first_url.clone());
    let session = Session::open(original.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session.send(Input::new("seed", "main", "seed")).unwrap();
    idle(&session, "main").await;
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();

    // Only the resolved request URL matters when an explicit override is present.
    original
        .config
        .providers
        .get_mut("openai")
        .unwrap()
        .base_url = server.url("/unused");
    let reopened = Session::open(original.clone()).await.unwrap();
    let previous = reopened.agent("main").unwrap().last_model_route.unwrap();
    let selected =
        ModelRequestRoute::from_selection(&reopened.agent_selection("main").unwrap()).unwrap();
    assert!(previous.same_route(&selected));
    reopened
        .send(Input::new("same", "main", "same endpoint"))
        .unwrap();
    idle(&reopened, "main").await;
    reopened.close().await.unwrap();
    first.assert_hits_async(2).await;
    let bodies = common::take_http_requests(&private_path);
    assert_wire_prefix(&bodies[0], &bodies[1]);

    // Same base, path, model, selectors and capabilities. Only the query changed.
    original
        .config
        .providers
        .get_mut("openai")
        .unwrap()
        .options
        .endpoint_url = Some(next_url.clone());
    add_alternate_connection(&mut original);
    let changed = Session::open(original).await.unwrap();
    let selected =
        ModelRequestRoute::from_selection(&changed.agent_selection("main").unwrap()).unwrap();
    assert!(!previous.same_route(&selected));
    changed
        .send(Input::new("blocked", "main", "authorize a route change"))
        .unwrap();
    let blocked = settled(&changed, "main").await;
    assert_eq!(AgentStatus::Interrupted, blocked.status);
    assert!(
        blocked
            .last_error
            .unwrap()
            .contains("frozen provider route")
    );
    next.assert_hits_async(0).await;

    let mut config = agent();
    config.connection = Some("other".into());
    config.model = Some("context-fixture".into());
    changed.configure_agent("switch", "main", config).unwrap();
    changed.advance("main").unwrap();
    idle(&changed, "main").await;
    next.assert_hits_async(1).await;
    let events = changed.events(0, 256).unwrap();
    changed.close().await.unwrap();
    let segments = facts(&events, "runtime.context_segment", "main");
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(2, segments.len());
    assert_eq!(3, steps.len());
    assert_eq!(steps[0]["segment"], steps[1]["segment"]);
    assert_eq!(steps[0]["prefix_hash"], steps[1]["prefix_hash"]);
    for (segment, url) in segments.iter().zip([first_url, next_url]) {
        assert_eq!(
            segment["endpoint_hash"],
            format!("{:x}", Sha256::digest(url.as_bytes()))
        );
    }
    for (step, segment) in steps.iter().zip([&segments[0], &segments[0], &segments[1]]) {
        assert_eq!(step["segment"], segment["id"]);
        assert_eq!(step["endpoint_hash"], segment["endpoint_hash"]);
    }
    let journal = serde_json::to_string(&events).unwrap();
    for private in [
        "PRIVATE_GATEWAY_PATH",
        "FIRST_URL_SECRET",
        "NEXT_URL_SECRET",
    ] {
        assert!(!journal.contains(private));
    }
}

#[tokio::test]
async fn undoing_compaction_replays_only_the_returning_routes_native_state() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    add_alternate_connection(&mut original);
    let other = format!("{path}/other");
    original
        .config
        .providers
        .get_mut("other")
        .unwrap()
        .options
        .endpoint_url = Some(server.url(&other));
    let first = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200).body(native_response("FIRST"));
        })
        .await;
    let second = server
        .mock_async(|when, then| {
            when.method(POST).path(&other);
            then.status(200).body(native_response("SECOND"));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    let route = |connection: &str| AgentConfig {
        connection: Some(connection.into()),
        model: Some("context-fixture".into()),
        ..agent()
    };
    session
        .create_agent("create", "main", route("openai"))
        .unwrap();
    session
        .send(Input::new("seed", "main", "ORIGINAL_GOAL ".repeat(420)))
        .unwrap();
    idle(&session, "main").await;
    session.compact_command("compact", "main").unwrap();
    idle(&session, "main").await;
    first.assert_hits_async(2).await;
    first.delete_async().await;
    session
        .configure_agent("switch", "main", route("other"))
        .unwrap();
    session
        .send(Input::new("other", "main", "OTHER_TASK"))
        .unwrap();
    idle(&session, "main").await;
    second.assert_hits_async(1).await;

    let returned = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200).body(native_response("RETURNED"));
        })
        .await;
    session
        .configure_agent("return", "main", route("openai"))
        .unwrap();
    session
        .send(Input::new("back", "main", "RETURN_TASK"))
        .unwrap();
    idle(&session, "main").await;
    session.restore_context_command("undo", "main").unwrap();
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let reopened = Session::open(original).await.unwrap();
    for id in ["restored", "warm"] {
        reopened.send(Input::new(id, "main", id)).unwrap();
        idle(&reopened, "main").await;
    }
    let events = EventStore::replay(reopened.events_path()).unwrap();
    reopened.close().await.unwrap();
    returned.assert_hits_async(3).await;
    let requests = common::take_http_requests(&path);
    assert_eq!(requests.len(), 5);
    assert_wire_prefix(&requests[0], &requests[3]);
    assert_wire_prefix(&requests[3], &requests[4]);
    for request in &requests[2..] {
        let history = request["messages"].to_string();
        assert_eq!(history.matches("SECOND_COMPLETE").count(), 1);
        assert!(!history.contains("SECOND_STATE"));
        assert!(!history.contains("SECOND_THINKING"));
    }
    let restored = requests[3]["messages"].to_string();
    assert!(restored.contains("FIRST_STATE"));
    assert!(restored.contains("RETURNED_STATE"));
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(steps[0]["segment"], steps[3]["segment"]);
    assert_eq!(steps[3]["segment"], steps[4]["segment"]);
    // The restored cursor only reads the new suffix and one authorization record.
    let suffix = steps[4]["source_head"].as_u64().unwrap() - steps[3]["id"].as_u64().unwrap();
    assert!(steps[4]["context_events_read"].as_u64().unwrap() <= suffix + 1);
}

#[tokio::test]
async fn undoing_compaction_measures_the_restored_prefix_before_dispatch() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    original.config.handoff.enabled = true;
    let model = original.config.default_model.clone();
    original
        .config
        .models
        .get_mut(&model)
        .unwrap()
        .context_window = Some(64_000);
    let reply = |tokens: u32| {
        common::openai_sse_response(json!({
            "choices":[{"message":{"content":"ANSWER"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":tokens,"completion_tokens":10},
        }))
    };
    let seed = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200).body(reply(15_350));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(Vec::new()),
                ..agent()
            },
        )
        .unwrap();
    session
        .send(Input::new("seed", "main", "abc ".repeat(14_000)))
        .unwrap();
    idle(&session, "main").await;
    seed.assert_hits_async(1).await;
    seed.delete_async().await;

    let short = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200).body(reply(1_430));
        })
        .await;
    session.compact_command("compact", "main").unwrap();
    idle(&session, "main").await;
    session
        .send(Input::new("small", "main", "SHORT_PREFIX"))
        .unwrap();
    idle(&session, "main").await;
    session.restore_context_command("undo", "main").unwrap();
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();
    short.assert_hits_async(2).await;
    assert_eq!(common::take_http_requests(&path).len(), 2);

    // A smaller window changes the request limit without changing the route.
    original
        .config
        .models
        .get_mut(&model)
        .unwrap()
        .context_window = Some(6_837);
    let reopened = Session::open(original).await.unwrap();
    reopened
        .send(Input::new("next", "main", "AFTER_UNDO"))
        .unwrap();
    idle(&reopened, "main").await;
    let events = EventStore::replay(reopened.events_path()).unwrap();
    reopened.close().await.unwrap();
    let started = facts(&events, "runtime.compaction_started", "main");
    assert_eq!(started.len(), 2);
    assert_eq!(started[1]["trigger"], "token_budget");
    assert_eq!(started[1]["input_limit_tokens"], 5_000);
    assert!(started[1]["estimated_input_tokens"].as_u64().unwrap() >= 15_350);
    let requests = common::take_http_requests(&path);
    assert_eq!(requests.len(), 2);
    assert!(requests[0].to_string().contains("Write a checkpoint"));
    assert!(requests[1].to_string().contains("AFTER_UNDO"));
    assert!(!requests[1].to_string().contains("abc abc abc"));
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_prepared_body(steps.last().unwrap(), &requests[1]);
}

#[tokio::test]
async fn undoing_compaction_does_not_reauthorize_a_changed_endpoint() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    add_alternate_connection(&mut original);
    let other = format!("{path}/other");
    original
        .config
        .providers
        .get_mut("other")
        .unwrap()
        .options
        .endpoint_url = Some(server.url(format!("{other}?version=1")));
    let initial = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200)
                .body(response(json!({"content":"A_COMPLETE"}), "stop"));
        })
        .await;
    let approved = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&other)
                .query_param("version", "1")
                .matches(common::capture_http_request);
            then.status(200).body(native_response("B"));
        })
        .await;
    let drifted = server
        .mock_async(|when, then| {
            when.method(POST).path(&other).query_param("version", "2");
            then.status(200)
                .body(response(json!({"content":"unexpected"}), "stop"));
        })
        .await;
    let session = Session::open(original.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new("seed", "main", "A_HISTORY ".repeat(420)))
        .unwrap();
    idle(&session, "main").await;
    session.compact_command("compact", "main").unwrap();
    idle(&session, "main").await;
    initial.assert_hits_async(2).await;

    let mut config = agent();
    config.connection = Some("other".into());
    config.model = Some("context-fixture".into());
    session.configure_agent("switch", "main", config).unwrap();
    session
        .send(Input::new("other", "main", "B_HISTORY"))
        .unwrap();
    idle(&session, "main").await;
    approved.assert_hits_async(1).await;
    session.restore_context_command("undo", "main").unwrap();
    original.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let mut changed = original.clone();
    changed
        .config
        .providers
        .get_mut("other")
        .unwrap()
        .options
        .endpoint_url = Some(server.url(format!("{other}?version=2")));
    let reopened = Session::open(changed).await.unwrap();
    reopened
        .send(Input::new("continue", "main", "AFTER_UNDO"))
        .unwrap();
    let blocked = settled(&reopened, "main").await;
    assert_eq!(AgentStatus::Interrupted, blocked.status);
    assert!(
        blocked
            .last_error
            .unwrap()
            .contains("frozen provider route")
    );
    reopened.close().await.unwrap();
    drifted.assert_hits_async(0).await;

    // B1 is still authorized. The restored history includes B's later answer.
    let restored = Session::open(original).await.unwrap();
    restored.advance("main").unwrap();
    idle(&restored, "main").await;
    restored.close().await.unwrap();
    approved.assert_hits_async(2).await;
    let requests = common::take_http_requests(&other);
    let history = requests.last().unwrap()["messages"].to_string();
    assert!(history.contains("A_HISTORY"));
    for marker in ["B_HISTORY", "B_COMPLETE", "B_STATE", "AFTER_UNDO"] {
        assert_eq!(1, history.matches(marker).count(), "{marker}");
    }
}

#[tokio::test]
async fn a_named_connection_change_commits_a_successor_without_native_state_transfer() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut original, path) = options(&server, workspace.path(), data.path());
    add_alternate_connection(&mut original);
    let first = server.mock_async(|when, then| {
        when.method(POST).path(&path).matches(common::capture_http_request).matches(|request| !request.body.as_ref().unwrap().windows(b"SECOND_CONNECTION".len()).any(|window| window == b"SECOND_CONNECTION"));
        then.status(200).body(format!("data: {}\n\ndata: {}\n\ndata: [DONE]\n\n", json!({"id":"native","choices":[{"delta":{"content":"PORTABLE_ANSWER","reasoning":"PRIVATE_THINKING","reasoning_details":[{"index":0,"type":"reasoning.encrypted","data":"PRIVATE_NATIVE_STATE"}]},"finish_reason":null}]}), json!({"id":"native","choices":[{"delta":{},"finish_reason":"stop"}]})));
    }).await;
    let second = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request)
                .body_contains("SECOND_CONNECTION");
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await;
    let session = Session::open(original).await.unwrap();
    let mut config = agent();
    config.instructions = Some("ORIGINAL_BEHAVIOR".into());
    session
        .create_agent("create", "main", config.clone())
        .unwrap();
    session
        .send(Input::new("first", "main", "FIRST_CONNECTION"))
        .unwrap();
    idle(&session, "main").await;
    config.connection = Some("other".into());
    config.model = Some("context-fixture".into());
    config.instructions = Some("REPLACEMENT_BEHAVIOR".into());
    session
        .configure_agent("configure", "main", config)
        .unwrap();
    session
        .send(Input::new("second", "main", "SECOND_CONNECTION"))
        .unwrap();
    idle(&session, "main").await;
    let events = session.events(0, 256).unwrap();
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    second.assert_hits_async(1).await;
    let bodies = common::take_http_requests(&path);
    let continuation = bodies[1].to_string();
    assert!(continuation.contains("PORTABLE_ANSWER"));
    assert!(continuation.contains("REPLACEMENT_BEHAVIOR"));
    for incompatible in [
        "PRIVATE_THINKING",
        "PRIVATE_NATIVE_STATE",
        "ORIGINAL_BEHAVIOR",
    ] {
        assert!(!continuation.contains(incompatible));
    }
    let segments = facts(&events, "runtime.context_segment", "main");
    assert_eq!(2, segments.len());
    assert_eq!(segments[0]["id"], segments[1]["predecessor"]);
    assert_eq!("other", segments[1]["connection"]);
}

#[tokio::test]
async fn ambiguous_chat_stream_keeps_partial_reply_out_of_the_reopened_context() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut options, path) = options(&server, workspace.path(), data.path());
    let partial = "PARTIAL_VISIBLE_REPLY";
    let failure = "provider reasoning fragment matches multiple items";
    let malformed = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"PARTIAL_VISIBLE_REPLY\",\"tool_calls\":[{\"index\":0,\"id\":\"never-dispatch\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_details\":[{\"index\":0,\"id\":\"a\",\"type\":\"reasoning.encrypted\",\"data\":\"OPAQUE_A\"},{\"index\":0,\"id\":\"b\",\"type\":\"reasoning.encrypted\",\"data\":\"OPAQUE_B\"}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_details\":[{\"index\":0,\"data\":\"ambiguous-fragment\"}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let first = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200).body(malformed);
        })
        .await;
    let session = Session::open(options.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session
        .send(Input::new("first", "main", "fail the stream"))
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while session.agent("main").unwrap().status == kuku::AgentStatus::Running {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        session.agent("main").unwrap().status,
        kuku::AgentStatus::Interrupted
    );
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();
    first.assert_hits_async(1).await;
    first.delete_async().await;

    let reopened = Session::open(options).await.unwrap();
    let events = reopened.events(0, 256).unwrap();
    assert_eq!(events.iter().filter(|event| matches!(&event.payload,
        EventPayload::TurnInterrupted { partial_reply: Some(reply), .. } if reply.text == partial && !reply.truncated
    )).count(), 1);
    assert!(events.iter().any(|event| matches!(&event.payload,
        EventPayload::ModelError { kind, message, .. } if kind == "invalid_response" && message == failure
    )));
    assert!(!events.iter().any(|event| matches!(&event.payload,
        EventPayload::ModelResponse { .. } | EventPayload::ToolCall { .. }
    ) || matches!(&event.payload, EventPayload::Unknown(value) if value["kind"] == "runtime.provider_replay")));

    let followup = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"recovered"}), "stop"));
        })
        .await;
    reopened
        .send(Input::new("followup", "main", "continue after failure"))
        .unwrap();
    reopened.advance("main").unwrap();
    idle(&reopened, "main").await;
    followup.assert_hits_async(1).await;
    let body = common::take_http_requests(&path).remove(0).to_string();
    for text in [partial, "OPAQUE_A", "OPAQUE_B", "never-dispatch"] {
        assert!(!body.contains(text), "{text}");
    }
    reopened.close().await.unwrap();
}

#[path = "context_runtime/context_runtime_channels.rs"]
mod channels;

#[path = "context_runtime/project_rules.rs"]
mod project_rules;
