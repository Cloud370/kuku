use super::*;
use httpmock::prelude::{MockServer, POST};
use kuku::permission::PermissionMode;
use serde_json::Value;
use sha2::{Digest, Sha256};

const PATH: &str = "/guidance/chat/completions";

#[tokio::test]
async fn custom_role_and_policy_keep_markdown_and_emit_the_date_once_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    let prompts = root.path().join("prompts");
    for (name, text) in [
        (
            "agents/main.md",
            "---\nNever publish drafts.\n---\nReview changes.",
        ),
        (
            "blocks/project-policy.md",
            "{% if 'read_file' in tools %}Policy day {{ current_date | trim }}{% endif %}",
        ),
        ("runtime/current-date.md", "Date notice {{ current_date }}"),
    ] {
        let path = prompts.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    options.prompts_dir = Some(prompts);
    for command in ["first", "switch", "reopen"] {
        let session = Session::open(options.clone()).await.unwrap();
        if command == "first" {
            session
                .create_agent(
                    "create",
                    "main",
                    AgentConfig {
                        tools: Some(vec![]),
                        ..Default::default()
                    },
                )
                .unwrap();
        } else if command == "switch" {
            session
                .configure_agent(
                    "switch-tools",
                    "main",
                    AgentConfig {
                        tools: Some(vec!["read_file".into()]),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let receipt = session.send(Input::new(command, "main", TASK)).unwrap();
        let (request, reply) = next(&mut calls, "main").await;
        let body = request.body.to_string();
        assert!(body.contains("Never publish drafts."));
        assert_eq!(
            body.matches("Policy day ").count(),
            usize::from(command != "first")
        );
        assert_eq!(
            body.matches("Date notice ").count(),
            usize::from(command == "first")
        );
        reply.send(Reply::Text(FINDING)).unwrap();
        assert!(matches!(
            wait(&session, &receipt).await,
            InputOutcome::Completed { .. }
        ));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn role_instructions_match_the_recipient_and_granted_tools() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let session = Session::open(options).await.unwrap();
    for (address, tools, instructions) in [
        ("main", vec![], None),
        ("worker", vec![], None),
        ("editor", vec![], Some("Check only the glossary.")),
    ] {
        let config = AgentConfig {
            tools: Some(tools),
            instructions: instructions.map(String::from),
            ..Default::default()
        };
        session
            .create_agent(&format!("create-{address}"), address, config)
            .unwrap();
        let receipt = session
            .send(Input::new(format!("task-{address}"), address, TASK))
            .unwrap();
        let (request, reply) = next(&mut calls, address).await;
        let body = request.body.to_string();
        assert_eq!(body.contains("<kuku_identity>"), address == "main");
        assert_eq!(
            body.contains("Check only the glossary."),
            address == "editor"
        );
        assert!(!body.contains("name: main"));
        assert!(!body.contains("give each delegate"));
        reply.send(Reply::Text(FINDING)).unwrap();
        assert!(matches!(
            wait(&session, &receipt).await,
            InputOutcome::Completed { .. }
        ));
    }
    session.close().await.unwrap();
}

fn configured_session(root: &std::path::Path, server: &MockServer) -> SessionOptions {
    let config = root.join("config.toml");
    fs::write(
        &config,
        format!(
            r#"
default_model = {{ connection = "lab", model = "local/text.1" }}
discovery.auto_discover = false
handoff.keep_turns = 3

[provider.lab]
format = "openai-chat"
base_url = "{}"
api_key = "fixture"
request.body.channel = "default"
model_capabilities."local/vision.2".manual.input_modalities = ["text", "image"]

[model.lab."local/vision.2".request.body]
channel = "visual"
"#,
            server.url("/guidance")
        ),
    )
    .unwrap();
    let config = kuku::config::load_config(&config)
        .unwrap()
        .resolve()
        .unwrap();
    let prompts = root.join("prompts");
    for (name, template) in [
        ("system.md", "{% include 'blocks/reading.md' %}"),
        (
            "blocks/reading.md",
            "{% if 'read_file' in tools %}READ_GUIDE{% endif %}",
        ),
        (
            "runtime/permission-mode.md",
            "MODE={{ step.permission_mode }}",
        ),
        (
            "runtime/model-modalities.md",
            "IMAGES={{ agent.image_input.supported | lower }}",
        ),
    ] {
        let path = prompts.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, template).unwrap();
    }
    let mut options = SessionOptions::new(root, root.join("data"), config);
    options.session_id = Some("guidance".into());
    options.prompts_dir = Some(prompts);
    options.permission_mode = PermissionMode::ReadOnly;
    options
}

async fn submit(session: &Session, text: &str) {
    let receipt = session.send(Input::new(text, "main", text)).unwrap();
    let outcome = wait(session, &receipt).await;
    let turn = session.agent("main").unwrap().turn.unwrap();
    assert_eq!(outcome, completed(turn, "done"));
}

#[tokio::test]
async fn file_guidance_follows_steps_reopen_and_model_changes_on_the_wire() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("seed.txt"), "SEED_EVIDENCE").unwrap();
    let server = MockServer::start_async().await;
    let read = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(PATH)
                .matches(common::capture_http_request)
                .matches(|request| {
                    let body: Value =
                        serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
                    body["messages"].as_array().unwrap().last().unwrap()["content"] == "inspect"
                });
            then.status(200)
                .body(common::openai_sse_response(json!({"choices":[{
                    "message":{"tool_calls":[{"id":"read","function":{
                        "name":"read_file","arguments":r#"{"path":"seed.txt"}"#
                    }}]},"finish_reason":"tool_calls"
                }]})));
        })
        .await;
    let answer = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(PATH)
                .body_contains("SEED_EVIDENCE")
                .matches(common::capture_http_request);
            then.status(200)
                .body(common::openai_sse_response(json!({"choices":[{
                    "message":{"content":"done"},"finish_reason":"stop"
                }]})));
        })
        .await;
    let mut options = configured_session(root.path(), &server);
    let mut agent = AgentConfig {
        tools: Some(vec!["read_file".into()]),
        no_skills: true,
        no_agents: true,
        ..Default::default()
    };
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", agent.clone())
        .unwrap();
    submit(&session, "inspect").await;
    session.close().await.unwrap();
    drop(session);

    // The committed catalog must also render facts first encountered after reopen.
    options.prompts_dir = None;
    let session = Session::open(options).await.unwrap();
    submit(&session, "resume").await;
    session.set_permission_mode(PermissionMode::Ask);
    submit(&session, "changed").await;
    agent.connection = Some("lab".into());
    agent.model = Some("local/vision.2".into());
    session.configure_agent("switch", "main", agent).unwrap();
    submit(&session, "switched").await;
    session.set_permission_mode(PermissionMode::ReadOnly);
    submit(&session, "restored").await;
    let events = session.events(0, 256).unwrap();
    session.close().await.unwrap();

    read.assert_hits_async(1).await;
    answer.assert_hits_async(5).await;
    let bodies = common::take_http_requests(PATH);
    let steps: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(step) if step["kind"] == "runtime.step_prepared" => Some(step),
            _ => None,
        })
        .collect();
    let changes = [
        Some("read-only"),
        None,
        None,
        Some("ask"),
        None,
        Some("read-only"),
    ];
    assert_eq!(bodies.len(), changes.len());
    assert_eq!(steps.len(), bodies.len());
    let mut previous: &[Value] = &[];
    for (i, (body, step)) in bodies.iter().zip(steps).enumerate() {
        // Confirm the captured JSON encodes to the exact bytes prepared by the SDK.
        let bytes = serde_json::to_vec(body).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(bytes)), step["body_hash"]);
        let vision = i >= 4;
        assert_eq!(
            body["model"],
            if vision {
                "local/vision.2"
            } else {
                "local/text.1"
            }
        );
        assert_eq!(body["channel"], if vision { "visual" } else { "default" });
        assert_eq!(body["tools"], bodies[0]["tools"]);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages[0], json!({"role":"system","content":"READ_GUIDE"}));
        let wire = serde_json::to_string(messages).unwrap();
        assert_eq!(wire.matches("READ_GUIDE").count(), 1);
        assert_eq!(wire.matches("IMAGES=").count(), 1);
        let capability = format!("IMAGES={vision}");
        assert!(
            wire.contains(&capability),
            "request {i} expected {capability}"
        );

        // Only the capability notice changes in the old prefix on this route switch.
        let (retained, suffix) = messages.split_at(previous.len());
        let expected =
            serde_json::to_string(previous)
                .unwrap()
                .replacen("IMAGES=false", &capability, 1);
        assert_eq!(
            serde_json::to_string(retained).unwrap(),
            expected,
            "request {i}"
        );
        let notices: Vec<_> = suffix
            .iter()
            .filter_map(|m| m["content"].as_str()?.strip_prefix("MODE="))
            .collect();
        assert_eq!(notices, changes[i].as_slice(), "request {i}");
        previous = messages;
    }
}
