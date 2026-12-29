mod visibility;

use std::fs;
use std::path::Path;

use httpmock::prelude::{MockServer, POST};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use kuku::event::StoredEvent;
use kuku::{Input, Session};

use super::{
    agent, assert_prepared_body, assert_wire_prefix, common, facts, idle, options, response,
    text_message,
};

async fn capture<'a>(server: &'a MockServer, path: &str) -> httpmock::Mock<'a> {
    server
        .mock_async(|when, then| {
            when.method(POST)
                .path(path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content":"done"}), "stop"));
        })
        .await
}

fn is_rule(message: &Value) -> bool {
    message["content"]
        .as_str()
        .is_some_and(|text| text.starts_with("<kuku_project_instructions "))
}

fn active(root: &Path, files: &[(&str, &str)]) -> Value {
    let sources = files
        .iter()
        .map(|(name, text)| {
            json!({
                "path": root.join(name),
                "hash": format!("sha256:{:x}", Sha256::digest(text.as_bytes())),
            })
        })
        .collect::<Vec<_>>();
    json!({"scope": ".", "sources": sources, "state": "active"})
}

// Each turn either appends one root change or reuses the last visible version.
fn assert_root_history(events: &[StoredEvent], address: &str, turns: &[(&Value, Option<Value>)]) {
    let segments = facts(events, "runtime.context_segment", address);
    assert_eq!(segments.len(), 1);
    assert!(
        !segments[0]["prelude"]
            .to_string()
            .contains("<kuku_project_instructions")
    );
    let steps = facts(events, "runtime.step_prepared", address);
    assert_eq!(steps.len(), turns.len());
    let mut changes = facts(events, "runtime.context_admitted", address)
        .into_iter()
        .filter(|entry| entry["origin"] == "project_instructions");
    for (index, (body, expected)) in turns.iter().enumerate() {
        let step = &steps[index];
        assert_prepared_body(step, body);
        assert_eq!(step["prefix_hash"], steps[0]["prefix_hash"]);
        let added = if index == 0 {
            body["messages"].as_array().unwrap().as_slice()
        } else {
            assert_eq!(
                step["prefix_context_head"],
                steps[index - 1]["context_head"]
            );
            assert_wire_prefix(turns[index - 1].0, body)
        };
        let mut rules = added.iter().filter(|message| is_rule(message));
        if let Some(expected) = expected {
            let change = changes.next().expect("missing root admission");
            assert_eq!(change["instructions"], *expected);
            assert_eq!(change["turn"], step["turn"]);
            assert_eq!(change["segment"], step["segment"]);
            let message = serde_json::from_value(change["message"].clone()).unwrap();
            let rule = rules.next().expect("missing root message");
            assert_eq!(*rule, text_message(&message));
            assert!(rule["content"].as_str().unwrap().contains(r#"scope=".""#));
        }
        assert!(rules.next().is_none(), "unexpected root message");
    }
    assert!(changes.next().is_none(), "unexpected root admission");
}

#[tokio::test]
async fn distinct_workspaces_share_guidance_and_behavior_before_project_policy() {
    let server = MockServer::start_async().await;
    let workspace_a = tempfile::tempdir().unwrap();
    let workspace_b = tempfile::tempdir().unwrap();
    let data_a = tempfile::tempdir().unwrap();
    let data_b = tempfile::tempdir().unwrap();
    let workspace_a_alias = workspace_a.path().join(".");
    let workspace_b_alias = workspace_b.path().join(".");
    fs::write(workspace_a.path().join("AGENTS.md"), "POLICY_A").unwrap();
    fs::write(workspace_b.path().join("AGENTS.md"), "POLICY_B").unwrap();
    let (first, path) = options(&server, &workspace_a_alias, data_a.path());
    let mut second = first.clone();
    second.workspace = workspace_b_alias.clone();
    second.data_dir = data_b.path().into();
    let model = capture(&server, &path).await;
    for original in [first, second] {
        let session = Session::open(original).await.unwrap();
        let mut config = agent();
        config.instructions = Some("SHARED_BEHAVIOR".into());
        session.create_agent("create", "main", config).unwrap();
        session.send(Input::new("first", "main", "first")).unwrap();
        idle(&session, "main").await;
        session.close().await.unwrap();
    }
    model.assert_hits_async(2).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(bodies[0]["tools"], bodies[1]["tools"]);
    let a = bodies[0]["messages"].as_array().unwrap();
    let b = bodies[1]["messages"].as_array().unwrap();
    assert_eq!(&a[..4], &b[..4]);
    assert!(
        a[1]["content"]
            .as_str()
            .unwrap()
            .starts_with("<kuku_tool_guidance>")
    );
    assert!(!a[1]["content"].as_str().unwrap().contains("<!-- tools:"));
    assert_eq!(
        kuku::builtin_prompt_catalog().blocks["memory"].text,
        a[2]["content"]
    );
    assert_eq!("SHARED_BEHAVIOR", a[3]["content"]);
    for (messages, policy, workspace) in [
        (a, "POLICY_A", workspace_a_alias.as_path()),
        (b, "POLICY_B", workspace_b_alias.as_path()),
    ] {
        let project = messages[4]["content"].as_str().unwrap();
        assert!(project.contains("- Platform: "));
        assert!(!project.contains(policy));
        assert!(!project.contains("<kuku_project_instructions"));
        let rules: Vec<_> = messages.iter().filter(|message| is_rule(message)).collect();
        assert_eq!(rules.len(), 1);
        assert!(rules[0]["content"].as_str().unwrap().contains(policy));
        let rendered_workspace = project
            .lines()
            .find_map(|line| line.strip_prefix("- Workspace root: "))
            .expect("project context names its workspace root");
        let expected_workspace = workspace.canonicalize().unwrap();
        assert_eq!(
            expected_workspace.components().collect::<Vec<_>>(),
            Path::new(rendered_workspace)
                .components()
                .collect::<Vec<_>>()
        );
    }
    assert_ne!(a[4], b[4]);
    assert!(
        a[5..]
            .iter()
            .filter(|m| !is_rule(m))
            .eq(b[5..].iter().filter(|m| !is_rule(m)))
    );
}

#[tokio::test]
async fn workspace_override_is_recorded_and_keeps_the_frozen_prefix_on_reopen() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let override_path = root.join("AGENTS.override.md");
    fs::write(root.join("AGENTS.md"), "BASE_AGENTS").unwrap();
    fs::write(root.join("CLAUDE.md"), "BASE_CLAUDE").unwrap();
    fs::write(root.join("GEMINI.md"), "BASE_GEMINI").unwrap();
    fs::write(root.join(".gitignore"), "AGENTS.override.md\n").unwrap();
    fs::write(&override_path, "FIRST_OVERRIDE").unwrap();
    let (options, path) = options(&server, &root, data.path());
    let model = capture(&server, &path).await;
    let session = Session::open(options.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session.send(Input::new("first", "main", "first")).unwrap();
    idle(&session, "main").await;
    let mut reopen = options.clone();
    reopen.session_id = Some(session.id().into());
    session.close().await.unwrap();

    fs::write(&override_path, "UPDATED_OVERRIDE").unwrap();
    let reopened = Session::open(reopen).await.unwrap();
    for (id, replacement) in [
        ("second", None),
        ("fallback", Some("  \n")),
        ("restore", Some("UPDATED_OVERRIDE")),
        ("same", Some("UPDATED_OVERRIDE")),
    ] {
        if let Some(text) = replacement {
            fs::write(&override_path, text).unwrap();
        }
        reopened.send(Input::new(id, "main", id)).unwrap();
        idle(&reopened, "main").await;
    }
    let events = reopened.events(0, 256).unwrap();
    reopened.close().await.unwrap();

    let fresh = Session::open(options).await.unwrap();
    fresh.create_agent("create", "main", agent()).unwrap();
    fresh.send(Input::new("fresh", "main", "fresh")).unwrap();
    idle(&fresh, "main").await;
    fresh.close().await.unwrap();

    model.assert_hits_async(6).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(bodies.len(), 6);
    let first = active(&root, &[("AGENTS.override.md", "FIRST_OVERRIDE")]);
    let updated = active(&root, &[("AGENTS.override.md", "UPDATED_OVERRIDE")]);
    let fallback = active(
        &root,
        &[
            ("AGENTS.md", "BASE_AGENTS"),
            ("CLAUDE.md", "BASE_CLAUDE"),
            ("GEMINI.md", "BASE_GEMINI"),
        ],
    );
    assert_root_history(
        &events,
        "main",
        &[
            (&bodies[0], Some(first)),
            (&bodies[1], Some(updated.clone())),
            (&bodies[2], Some(fallback)),
            (&bodies[3], Some(updated)),
            (&bodies[4], None),
        ],
    );
    for (index, body) in bodies.iter().enumerate() {
        let encoded = body.to_string();
        assert_eq!(encoded.contains("FIRST_OVERRIDE"), index < 5);
        assert_eq!(encoded.contains("UPDATED_OVERRIDE"), index > 0);
        for marker in ["BASE_AGENTS", "BASE_CLAUDE", "BASE_GEMINI"] {
            assert_eq!(encoded.contains(marker), matches!(index, 2..=4));
        }
    }
    let rules = bodies[3]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| is_rule(message))
        .map(|message| message["content"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(rules[2].find("BASE_AGENTS").unwrap() < rules[2].find("BASE_CLAUDE").unwrap());
    assert!(rules[2].find("BASE_CLAUDE").unwrap() < rules[2].find("BASE_GEMINI").unwrap());
    assert!(rules[2].contains("first file"));
    assert!(rules[3].contains("UPDATED_OVERRIDE"));
    assert!(!rules[3].contains("BASE_GEMINI"));
    assert!(!rules[3].contains("BASE_AGENTS") && !rules[3].contains("BASE_CLAUDE"));
}

#[tokio::test]
async fn companion_failures_preserve_readable_rules_and_the_request_prefix() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path();
    let companion = root.join("GEMINI.md");
    fs::write(root.join("AGENTS.md"), "KEEP_PRIMARY").unwrap();
    fs::write(root.join("CLAUDE.md"), "KEEP_PRIMARY").unwrap();
    fs::write(&companion, "TOO_LARGE".repeat(32 * 1024)).unwrap();
    let (options, path) = options(&server, root, data.path());
    let model = capture(&server, &path).await;
    let session = Session::open(options).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    // The byte limit and the JSON record limit produce the same visible omission.
    let escaped = vec![1; 180 * 1024];
    let turns = [
        ("oversized", None, Some("omitted")),
        ("escaped", Some(escaped.as_slice()), None),
        ("unreadable", Some([0xff].as_slice()), Some("unavailable")),
        ("unchanged", None, None),
        ("fixed", Some(b"NEW_GEMINI".as_slice()), Some("active")),
    ];
    for (id, contents, _) in turns {
        if let Some(contents) = contents {
            fs::write(&companion, contents).unwrap();
        }
        session.send(Input::new(id, "main", id)).unwrap();
        idle(&session, "main").await;
    }
    session.close().await.unwrap();
    model.assert_hits_async(turns.len()).await;
    let bodies = common::take_http_requests(&path);
    for (index, (id, _, expected)) in turns.into_iter().enumerate() {
        let added = if index == 0 {
            bodies[0]["messages"].as_array().unwrap().as_slice()
        } else {
            assert_wire_prefix(&bodies[index - 1], &bodies[index])
        };
        let mut rules = added.iter().filter(|message| is_rule(message));
        if let Some(state) = expected {
            let text = rules.next().unwrap()["content"].as_str().unwrap();
            assert!(text.contains(&format!(r#"state="{state}""#)));
            assert_eq!(text.matches("KEEP_PRIMARY").count(), 1);
            assert!(!text.contains("TOO_LARGE"));
            assert_eq!(text.contains("NEW_GEMINI"), id == "fixed");
        }
        assert!(rules.next().is_none());
    }
}

#[tokio::test]
async fn root_changes_follow_each_agents_latest_visible_version_across_reopen() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let policy = root.join("AGENTS.md");
    let (mut options, path) = options(&server, &root, data.path());
    let model = capture(&server, &path).await;
    let session = Session::open(options.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session.create_agent("reader", "reader", agent()).unwrap();
    for (id, address, version) in [
        ("empty", "main", None),
        ("added", "main", Some("RULE_A")),
        ("other", "reader", Some("RULE_B")),
        ("changed", "main", Some("RULE_B")),
        ("reverted", "main", Some("RULE_A")),
    ] {
        if let Some(text) = version {
            fs::write(&policy, text).unwrap();
        }
        session.send(Input::new(id, address, id)).unwrap();
        idle(&session, address).await;
    }
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    fs::write(&policy, "RULE_A").unwrap();
    let reopened = Session::open(options).await.unwrap();
    for address in ["main", "reader"] {
        reopened
            .send(Input::new(format!("next-{address}"), address, "next"))
            .unwrap();
        idle(&reopened, address).await;
    }
    let events = reopened.events(0, 256).unwrap();
    reopened.close().await.unwrap();
    model.assert_hits_async(7).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(bodies.len(), 7);
    let a = || Some(active(&root, &[("AGENTS.md", "RULE_A")]));
    let b = || Some(active(&root, &[("AGENTS.md", "RULE_B")]));
    assert_root_history(
        &events,
        "main",
        &[
            (&bodies[0], None),
            (&bodies[1], a()),
            (&bodies[3], b()),
            (&bodies[4], a()),
            (&bodies[5], None),
        ],
    );
    assert_root_history(&events, "reader", &[(&bodies[2], b()), (&bodies[6], a())]);
    assert!(!bodies[0].to_string().contains("<kuku_project_instructions"));
    for (body, (count_a, count_b)) in
        bodies
            .iter()
            .zip([(0, 0), (1, 0), (0, 1), (1, 1), (2, 1), (2, 1), (1, 1)])
    {
        let messages = body["messages"].to_string();
        assert_eq!(messages.matches("RULE_A").count(), count_a);
        assert_eq!(messages.matches("RULE_B").count(), count_b);
    }
}

#[tokio::test]
async fn reopened_context_keeps_the_admitted_policy_and_memory_versions_after_deletion() {
    use kuku::memory::MemoryScope;
    use kuku::session::{global_memory_path, project_memory_path};

    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path().canonicalize().unwrap();
    let policy = root.join("AGENTS.md");
    let global = global_memory_path(data.path());
    let project = project_memory_path(data.path(), &root).unwrap();
    fs::create_dir_all(project.parent().unwrap()).unwrap();
    fs::write(&policy, "ORIGINAL_POLICY").unwrap();
    fs::write(&global, "GLOBAL_NOTE").unwrap();
    fs::write(&project, "PROJECT_NOTE").unwrap();

    let (mut options, path) = options(&server, &root, data.path());
    let model = capture(&server, &path).await;
    let session = Session::open(options.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    session.send(Input::new("first", "main", "first")).unwrap();
    idle(&session, "main").await;
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    for file in [&policy, &global, &project] {
        fs::remove_file(file).unwrap();
    }
    let reopened = Session::open(options).await.unwrap();
    reopened
        .send(Input::new("second", "main", "second"))
        .unwrap();
    idle(&reopened, "main").await;
    let memory = reopened.agent("main").unwrap().memory;
    let events = reopened.events(0, 256).unwrap();
    reopened.close().await.unwrap();

    let hash = |text: &str| format!("sha256:{:x}", Sha256::digest(text.as_bytes()));
    assert_eq!(memory.supplied.len(), 2);
    for (scope, text) in [
        (MemoryScope::Global, "GLOBAL_NOTE"),
        (MemoryScope::Project, "PROJECT_NOTE"),
    ] {
        let note = memory
            .supplied
            .iter()
            .find(|doc| doc.scope == scope)
            .unwrap();
        assert_eq!(note.content, text);
        assert_eq!(note.version, hash(text));
    }
    let segments = facts(&events, "runtime.context_segment", "main");
    assert_eq!(segments.len(), 1);
    assert_eq!(segments[0]["memory"], json!(memory.supplied));
    assert_eq!(
        segments[0]["catalog"]["system"]["hash"],
        kuku::builtin_prompt_catalog().system.hash
    );
    let admitted = facts(&events, "runtime.context_admitted", "main");
    let steps = facts(&events, "runtime.step_prepared", "main");
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0]["prefix_hash"], steps[1]["prefix_hash"]);
    assert_eq!(steps[0]["context_head"], steps[1]["prefix_context_head"]);
    assert_eq!(steps[1]["context_head"], admitted.len());
    let inputs: Vec<_> = admitted
        .iter()
        .filter(|entry| entry["origin"] == "input")
        .collect();
    assert_eq!(inputs.len(), 2);
    for (step, input) in steps.iter().zip(inputs) {
        assert_eq!(step["segment"], input["segment"]);
        assert_eq!(step["turn"], input["turn"]);
    }

    model.assert_hits_async(2).await;
    let bodies = common::take_http_requests(&path);
    assert_eq!(bodies.len(), 2);
    assert_root_history(
        &events,
        "main",
        &[
            (
                &bodies[0],
                Some(active(&root, &[("AGENTS.md", "ORIGINAL_POLICY")])),
            ),
            (
                &bodies[1],
                Some(json!({"scope": ".", "sources": [], "state": "removed"})),
            ),
        ],
    );
    for text in ["ORIGINAL_POLICY", "GLOBAL_NOTE", "PROJECT_NOTE"] {
        assert_eq!(bodies[1]["messages"].to_string().matches(text).count(), 1);
    }
}
