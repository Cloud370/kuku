mod common;

use std::fs;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use common::SESSION_EVENT_TIMEOUT as WAIT;
use kuku::event::{EventPayload, ModelStopReason};
use kuku::memory::{MemoryAction, MemoryMode, MemoryScope, MemorySnapshot, MemoryStatus};
use kuku::permission::{AuthorizationDecision, PermissionMode, ToolAuthorization, ToolAuthorizer};
use kuku::{
    AdapterFuture, AgentConfig, AgentStatus, Input, InputSource, ModelAdapter, ModelEvent,
    ModelRequest, ModelStream, Session, SessionOptions,
};

const UPDATE: &str = "update_memory";
const MEDIAN: &str = "Always include median latency in benchmark reports.";
const PRIVATE: &str = "Across all projects use my private nickname Skylark.";

#[derive(Debug)]
struct Model(mpsc::UnboundedSender<Call>);

#[derive(Debug)]
struct Call {
    request: ModelRequest,
    reply: oneshot::Sender<Vec<ModelEvent>>,
}

impl ModelAdapter for Model {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let (reply, receive) = oneshot::channel();
            self.0.send(Call { request, reply }).unwrap();
            let events = receive.await.unwrap();
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

impl Call {
    fn text(self, text: impl Into<String>) {
        self.reply
            .send(vec![
                ModelEvent::StreamStart {
                    request_id: "fixture".into(),
                },
                ModelEvent::TextDelta { text: text.into() },
                ModelEvent::StopReason {
                    reason: ModelStopReason::EndTurn,
                },
                ModelEvent::StreamEnd,
            ])
            .unwrap();
    }

    fn offers(&self, name: &str) -> bool {
        self.request.body["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == name))
    }

    fn tool(self, id: &str, name: &str, args: Value) {
        self.reply
            .send(vec![
                ModelEvent::StreamStart {
                    request_id: "fixture".into(),
                },
                ModelEvent::ToolCallStart {
                    index: 0,
                    id: id.into(),
                    name: name.into(),
                },
                ModelEvent::ToolCallArgDelta {
                    index: 0,
                    fragment: args.to_string(),
                },
                ModelEvent::ToolCallStop { index: 0 },
                ModelEvent::StopReason {
                    reason: ModelStopReason::ToolUse,
                },
                ModelEvent::StreamEnd,
            ])
            .unwrap();
    }

    fn save(self, id: &str, text: &str) {
        self.tool(id, UPDATE, json!({"quote":text,"text":text}));
    }

    fn project_memory(&self) -> String {
        // User history may quote a saved or undone note verbatim.
        let messages = self.request.body["messages"].to_string();
        let (_, project) = messages.split_once("<kuku_project_memory>").unwrap();
        project
            .split_once("</kuku_project_memory>")
            .unwrap()
            .0
            .to_owned()
    }

    fn corrections(&self) -> Vec<Value> {
        self.request.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "user")
            .filter_map(|message| {
                message["content"]
                    .as_str()?
                    .strip_prefix("<kuku_memory_update>\n")
            })
            .map(|text| {
                serde_json::from_str(text.strip_suffix("\n</kuku_memory_update>").unwrap()).unwrap()
            })
            .collect()
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    options: SessionOptions,
    calls: mpsc::UnboundedReceiver<Call>,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut config = common::test_config();
        config.discovery.auto_discover = false;
        common::set_test_model(&mut config, "openai", "fixture").think =
            kuku::config::ThinkLevel::Off;
        let mut options = SessionOptions::new(root.path(), root.path().join("data"), config);
        let (sender, calls) = mpsc::unbounded_channel();
        options.model_adapter = Some(Arc::new(Model(sender)));
        Self {
            _root: root,
            options,
            calls,
        }
    }

    fn project_path(&self) -> std::path::PathBuf {
        kuku::session::project_memory_path(&self.options.data_dir, &self.options.workspace).unwrap()
    }

    fn enabled() -> Self {
        let mut fixture = Self::new();
        fixture.options.allow_memory_writes = true;
        fixture
    }

    async fn open(&self) -> Session {
        let session = Session::open(self.options.clone()).await.unwrap();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        session
    }

    async fn reopen(&self, session: Session) -> Session {
        let mut options = self.options.clone();
        options.session_id = Some(session.id().into());
        session.close().await.unwrap();
        Session::open(options).await.unwrap()
    }

    async fn with_peer(note: &str) -> (Self, Session, std::path::PathBuf) {
        let f = Self::enabled();
        let session = f.open().await;
        let path = f.project_path();
        fs::write(&path, format!("- {note}\n")).unwrap();
        session
            .create_agent(
                "worker",
                "worker",
                AgentConfig {
                    workspace: Some(f.options.workspace.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        (f, session, path)
    }

    async fn correct_project(
        &self,
        session: &Session,
        address: &str,
        key: &str,
        before: &str,
        after: &str,
    ) {
        let agent = session.agent(address).unwrap();
        let documents =
            Session::read_memory_documents(&self.options.data_dir, &self.options.workspace, &agent)
                .unwrap();
        let project = documents
            .iter()
            .find(|doc| doc.scope == MemoryScope::Project)
            .unwrap();
        session
            .manage_memory(
                key,
                address,
                MemoryAction::Edit {
                    workspace: agent
                        .config
                        .workspace
                        .unwrap_or_else(|| self.options.workspace.canonicalize().unwrap()),
                    scope: MemoryScope::Project,
                    before: Some(before.into()),
                    after: Some(after.into()),
                    version: project.version.clone(),
                },
            )
            .await
            .unwrap();
    }

    async fn next(&mut self) -> Call {
        tokio::time::timeout(WAIT, self.calls.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn turn(&mut self, session: &Session, key: &str, text: &str) -> Call {
        session.send(Input::new(key, "main", text)).unwrap();
        let call = self.next().await;
        assert_eq!(call.request.agent, "main");
        assert_eq!(call.request.session_id, session.id());
        assert!(call.request.body["messages"].to_string().contains(text));
        call
    }

    async fn result(&mut self, session: &Session, id: &str, expected: &str) -> Call {
        let call = self.next().await;
        let result = call.request.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
            .unwrap_or_else(|| panic!("missing result for {id}"));
        let events = session.events(0, 256).unwrap();
        let (status, content) = events
            .iter()
            .find_map(|e| match &e.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    model_content,
                    ..
                } if tool_call_id == id => Some((status, model_content)),
                _ => None,
            })
            .unwrap();
        if matches!(expected, "error" | "blocked" | "cancelled") {
            assert_eq!(status, expected, "{id}: {content}");
        } else {
            assert_eq!(status, "ok", "{id}: {content}");
            let receipt: Value = serde_json::from_str(content).unwrap();
            assert_eq!(receipt["status"], expected, "{id}: {content}");
        }
        assert_eq!(result["content"], content.as_str());
        call
    }
}

async fn settled(session: &Session, agent: &str) -> Arc<MemorySnapshot> {
    let snapshot = session.wait_for_agent(agent).await.unwrap();
    assert_eq!(
        snapshot.status,
        AgentStatus::Idle,
        "{:?}",
        snapshot.last_error
    );
    snapshot.memory
}

async fn set_mode(f: &Fixture, session: &Session, mode: MemoryMode) {
    session
        .manage_memory(
            &format!("mode-{mode:?}"),
            "main",
            MemoryAction::SetMode {
                workspace: f.options.workspace.canonicalize().unwrap(),
                mode,
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn one_user_quote_can_support_distinct_notes_and_idempotent_retries() {
    let mut f = Fixture::enabled();
    let session = f.open().await;
    let notes = ["Use Rust.", "Run cargo test."];
    let quote = notes.join(" ");
    let mut call = f.turn(&session, "instructions", &quote).await;
    for (id, text, status) in [
        ("language", notes[0], "saved"),
        ("checks", notes[1], "saved"),
        ("repeat", notes[0], "unchanged"),
    ] {
        call.tool(id, UPDATE, json!({"quote": quote, "text": text}));
        call = f.result(&session, id, status).await;
    }
    let memory = session.agent("main").unwrap().memory;
    assert_eq!(memory.updates.len(), 2);
    assert_ne!(memory.updates[0].id, memory.updates[1].id);
    let saved = fs::read_to_string(f.project_path()).unwrap();
    for note in notes {
        assert_eq!(saved.matches(note).count(), 1);
    }
    session
        .manage_memory(
            "undo",
            "main",
            MemoryAction::Undo {
                id: memory.updates[0].id.clone(),
            },
        )
        .await
        .unwrap();
    call.tool(
        "reword",
        UPDATE,
        json!({"quote": quote, "text": "Prefer Rust."}),
    );
    f.result(&session, "reword", "suggested")
        .await
        .text("Done.");
    settled(&session, "main").await;
    let remaining = fs::read_to_string(f.project_path()).unwrap();
    assert!(!remaining.contains("Rust") && remaining.contains(notes[1]));
    session.close().await.unwrap();
}

#[tokio::test]
async fn save_links_the_user_event_and_undo_blocks_repeat_calls_and_replay() {
    const TEMP: &str = "Today also report the maximum.";
    let mut f = Fixture::enabled();
    let presets = f.options.workspace.join("agents");
    fs::create_dir(&presets).unwrap();
    fs::write(
        presets.join("reporter.md"),
        "---\ntools: [update_memory]\n---\nPrepare reports.",
    )
    .unwrap();
    f.options
        .config
        .discovery
        .extra_project_paths
        .push(f.options.workspace.clone());
    let session = f.open().await;
    let config = AgentConfig {
        preset: Some("reporter".into()),
        ..Default::default()
    };
    session.configure_agent("preset", "main", config).unwrap();
    let prompt = format!("{MEDIAN} {TEMP}");
    let call = f.turn(&session, "first", &prompt).await;
    assert!(call.offers(UPDATE));
    let turn = call.request.turn;
    call.save("save", MEDIAN);
    let follow = f.result(&session, "save", "saved").await;
    let memory = session.agent("main").unwrap().memory;
    assert_eq!(memory.updates.len(), 1);
    let update = &memory.updates[0];
    assert_eq!(update.status, MemoryStatus::Saved);
    let change = &update.change;
    assert_eq!(change.edit.scope, MemoryScope::Project);
    assert_eq!(change.edit.after.as_deref(), Some(MEDIAN));
    let origin = &change.origin;
    assert_eq!(origin.session, session.id());
    assert_eq!(origin.agent, "main");
    assert_eq!(origin.turn, turn);
    assert_eq!(origin.model, "fixture");
    assert!(origin.excerpt.contains(MEDIAN) && origin.excerpt.contains(TEMP));
    assert!(
        session
            .events(0, 128)
            .unwrap()
            .iter()
            .any(|e| e.id == origin.event
                && matches!(&e.payload, EventPayload::MessageUser { text, .. } if text == &prompt))
    );
    let saved = fs::read_to_string(f.project_path()).unwrap();
    assert!(saved.contains(MEDIAN) && !saved.contains(TEMP));

    follow.save("duplicate", MEDIAN);
    let repeated = f.result(&session, "duplicate", "unchanged").await;
    assert_eq!(
        session.agent("main").unwrap().memory.updates,
        memory.updates
    );
    assert_eq!(fs::read_to_string(f.project_path()).unwrap(), saved);
    let undo = MemoryAction::Undo {
        id: update.id.clone(),
    };
    let receipt = session
        .manage_memory("undo", "main", undo.clone())
        .await
        .unwrap();
    // A different tool call ID in the same Turn still cites the same user evidence.
    repeated.save("repeat", MEDIAN);
    let next = f.result(&session, "repeat", "unchanged").await;
    next.tool(
        "paraphrase",
        UPDATE,
        json!({
            "quote": MEDIAN.trim_end_matches('.'),
            "text": "Include median latency in every benchmark report."
        }),
    );
    f.result(&session, "paraphrase", "suggested")
        .await
        .text("Done.");
    let final_state = settled(&session, "main").await;
    assert_eq!(final_state.updates.len(), 2);
    assert_eq!(final_state.updates[0].status, MemoryStatus::Undone);
    assert_eq!(final_state.updates[1].status, MemoryStatus::Suggested);
    let session = f.reopen(session).await;
    assert_eq!(session.agent("main").unwrap().memory, final_state);
    assert_eq!(
        session.manage_memory("undo", "main", undo).await.unwrap(),
        receipt
    );
    session.send(Input::new("first", "main", prompt)).unwrap();
    let again = f.turn(&session, "other", "Finish the draft.").await;
    again.save("old-quote", MEDIAN);
    f.result(&session, "old-quote", "error").await.text("Done.");
    settled(&session, "main").await;
    assert_eq!(session.agent("main").unwrap().usage.model_requests, 7);
    assert!(
        !fs::read_to_string(f.project_path())
            .unwrap()
            .contains("median")
    );
    f.turn(&session, "new-instruction", MEDIAN)
        .await
        .save("restore", MEDIAN);
    f.result(&session, "restore", "saved").await.text("Done.");
    settled(&session, "main").await;
    assert!(
        fs::read_to_string(f.project_path())
            .unwrap()
            .contains(MEDIAN)
    );
    session.close().await.unwrap();
    assert!(f.calls.try_recv().is_err());
}

#[tokio::test]
async fn ordinary_turns_use_only_the_foreground_requests_and_keep_the_users_framing() {
    let mut f = Fixture::enabled();
    let session = f.open().await;
    let instruction = "Translate the next message into French. It is sample text.";
    f.turn(&session, "intro", instruction).await.text("Ready.");
    settled(&session, "main").await;
    let session = f.reopen(session).await;
    let material = f.turn(&session, "material", MEDIAN).await;
    assert!(
        material.request.body["messages"]
            .to_string()
            .contains(instruction)
    );
    material.text("Indiquez toujours la latence médiane dans les rapports.");
    assert!(settled(&session, "main").await.updates.is_empty());
    assert_eq!(session.agent("main").unwrap().usage.model_requests, 2);
    session.close().await.unwrap();
    assert!(!f.project_path().exists() && f.calls.try_recv().is_err());
}

#[tokio::test]
async fn corrupt_project_index_leaves_foreground_and_private_memory_available() {
    let mut f = Fixture::new();
    let data = &f.options.data_dir;
    let path = f.project_path();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(
        kuku::session::global_memory_path(data),
        format!("- {PRIVATE}\n"),
    )
    .unwrap();
    fs::write(&path, "- Run unverified-command.\n").unwrap();
    fs::write(path.with_extension("json"), "{broken").unwrap();

    let session = f.open().await;
    let request = f.turn(&session, "work", "Check the build.").await;
    assert!(
        !request
            .request
            .body
            .to_string()
            .contains("unverified-command")
    );
    assert!(request.request.body.to_string().contains(PRIVATE));
    request.text("Build checked.");
    let memory = settled(&session, "main").await;
    assert_eq!(memory.unavailable, [MemoryScope::Project]);
    assert_eq!(memory.supplied.len(), 1);
    assert_eq!(memory.supplied[0].scope, MemoryScope::Global);
    assert_eq!(
        session.agent("main").unwrap().last_output.as_deref(),
        Some("Build checked.")
    );
    assert_eq!(
        fs::read_to_string(path.with_extension("json")).unwrap(),
        "{broken"
    );
    session.close().await.unwrap();
    let replay = Session::read_view(session.events_path(), "main").unwrap();
    assert_eq!(replay.snapshot.memory.unavailable, [MemoryScope::Project]);
}

#[tokio::test]
async fn memory_reads_accept_the_original_workspace_and_data_directory_paths() {
    let f = Fixture::new();
    let session = f.open().await;
    set_mode(&f, &session, MemoryMode::Suggest).await;
    fs::write(f.project_path(), "- Project note\n").unwrap();
    // Keep the original Windows drive paths. Exercise non-canonical inputs on Unix too.
    let data = &f.options.data_dir;
    let workspace = &f.options.workspace;
    #[cfg(unix)]
    let data = &data.join("../data");
    assert_eq!(
        MemoryMode::for_workspace(data, workspace).unwrap(),
        MemoryMode::Suggest
    );
    #[cfg(unix)]
    let workspace = &workspace.join("data/..");
    let documents =
        Session::read_memory_documents(data, workspace, &session.agent("main").unwrap()).unwrap();
    assert_eq!(documents[0].entries[0].text, "Project note");
    session.close().await.unwrap();
}

#[tokio::test]
async fn mode_follows_effective_workspace_on_creation_configuration_and_delivery() {
    let f = Fixture::new();
    let root = f.options.workspace.canonicalize().unwrap();
    let other = root.join("other");
    fs::create_dir(&other).unwrap();
    let path = kuku::session::project_home(&f.options.data_dir, &other).unwrap();
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("memory.mode"), "off\n").unwrap();
    let config = |workspace| AgentConfig {
        workspace: Some(workspace),
        ..Default::default()
    };
    let session = f.open().await;
    session
        .create_agent("worker", "worker", config(root.clone()))
        .unwrap();
    set_mode(&f, &session, MemoryMode::Off).await;
    assert!(
        session
            .agents()
            .iter()
            .all(|a| a.memory.mode == MemoryMode::Off)
    );
    session
        .manage_memory(
            "suggest",
            "worker",
            MemoryAction::SetMode {
                workspace: root.clone(),
                mode: MemoryMode::Suggest,
            },
        )
        .await
        .unwrap();
    session
        .create_agent("new", "new", Default::default())
        .unwrap();
    for agent in session
        .agents()
        .into_iter()
        .chain(Session::read_agents(session.events_path()).unwrap())
    {
        assert_eq!(agent.memory.mode, MemoryMode::Suggest, "{}", agent.address);
    }
    session
        .create_agent("separate", "separate", config(other.clone()))
        .unwrap();
    assert_eq!(
        session.agent("separate").unwrap().memory.mode,
        MemoryMode::Off
    );
    session
        .configure_agent("move", "worker", config(other))
        .unwrap();
    assert_eq!(
        session.agent("worker").unwrap().memory.mode,
        MemoryMode::Off
    );
    set_mode(&f, &session, MemoryMode::Auto).await;
    assert_eq!(
        session.agent("worker").unwrap().memory.mode,
        MemoryMode::Off
    );
    let third = root.join("third");
    fs::create_dir(&third).unwrap();
    let path = kuku::session::project_home(&f.options.data_dir, &third).unwrap();
    fs::create_dir_all(&path).unwrap();
    fs::write(path.join("memory.mode"), "suggest\n").unwrap();
    let mut input = Input::new("switch", "worker", "Continue here.");
    input.activation = kuku::Activation::Enqueue;
    input.correlation = Some("configure-third".into());
    session.send_configured(input, config(third)).unwrap();
    assert_eq!(
        session.agent("worker").unwrap().memory.mode,
        MemoryMode::Suggest
    );
    session
        .configure_agent("return", "worker", Default::default())
        .unwrap();
    assert_eq!(
        session.agent("worker").unwrap().memory.mode,
        MemoryMode::Auto
    );
    let before = session.agents();
    let session = f.reopen(session).await;
    for agent in before {
        assert_eq!(
            session.agent(&agent.address).unwrap().memory.mode,
            agent.memory.mode
        );
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn mode_is_refreshed_when_a_project_is_bound_again_after_another_session_changes_it() {
    let f = Fixture::new();
    let session = f.open().await;
    let editor = f.open().await;
    let other = f.options.workspace.canonicalize().unwrap().join("other");
    fs::create_dir(&other).unwrap();
    let config = AgentConfig {
        workspace: Some(other.clone()),
        ..Default::default()
    };
    session
        .configure_agent("leave", "main", config.clone())
        .unwrap();
    set_mode(&f, &editor, MemoryMode::Suggest).await;
    session
        .configure_agent("return", "main", Default::default())
        .unwrap();
    assert_eq!(
        session.agent("main").unwrap().memory.mode,
        MemoryMode::Suggest
    );

    editor
        .configure_agent("edit", "main", config.clone())
        .unwrap();
    let change = |id, mode| {
        editor.manage_memory(
            id,
            "main",
            MemoryAction::SetMode {
                workspace: other.clone(),
                mode,
            },
        )
    };
    change("off", MemoryMode::Off).await.unwrap();
    session
        .create_agent("worker", "worker", config.clone())
        .unwrap();
    assert_eq!(
        session.agent("worker").unwrap().memory.mode,
        MemoryMode::Off
    );
    session
        .configure_agent("away", "worker", Default::default())
        .unwrap();
    change("auto", MemoryMode::Auto).await.unwrap();
    session
        .configure_agent("back", "worker", config.clone())
        .unwrap();
    assert_eq!(
        session.agent("worker").unwrap().memory.mode,
        MemoryMode::Auto
    );
    session
        .configure_agent("again", "worker", Default::default())
        .unwrap();
    change("off-again", MemoryMode::Off).await.unwrap();
    editor.close().await.unwrap();
    let mut input = Input::new("revisit", "worker", "Revisit.");
    input.activation = kuku::Activation::Enqueue;
    input.correlation = Some("revisit".into());
    session.send_configured(input, config).unwrap();
    assert_eq!(
        session.agent("worker").unwrap().memory.mode,
        MemoryMode::Off
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn nested_workspaces_can_share_names_with_parent_memory_files_in_either_order() {
    for parent_first in [true, false] {
        let f = Fixture::new();
        let child = f.options.workspace.join("memory.mode");
        fs::create_dir(&child).unwrap();
        let parent = f.open().await;
        for configure_parent in [parent_first, !parent_first] {
            if configure_parent {
                set_mode(&f, &parent, MemoryMode::Off).await;
            } else {
                let mut options = f.options.clone();
                options.workspace = child.clone();
                let nested = Session::open(options).await.unwrap();
                nested
                    .create_agent("create", "main", Default::default())
                    .unwrap();
                assert_eq!(nested.agent("main").unwrap().memory.mode, MemoryMode::Auto);
                nested.close().await.unwrap();
            }
        }
        assert_eq!(
            MemoryMode::for_workspace(&f.options.data_dir, &f.options.workspace).unwrap(),
            MemoryMode::Off
        );
        assert_eq!(
            MemoryMode::for_workspace(&f.options.data_dir, &child).unwrap(),
            MemoryMode::Auto
        );
        parent.close().await.unwrap();
    }
}

#[tokio::test]
async fn an_unconfirmed_mode_command_cannot_overwrite_a_later_project_decision() {
    let f = Fixture::new();
    let session = f.open().await;
    let auto = MemoryAction::SetMode {
        workspace: f.options.workspace.canonicalize().unwrap(),
        mode: MemoryMode::Auto,
    };
    session
        .manage_memory("old", "main", auto.clone())
        .await
        .unwrap();
    let session = crash_after(session, &f.options, "memory_mode_publishing").await;
    assert!(session.receipt("old").unwrap().is_none());

    let other = f.open().await;
    set_mode(&f, &other, MemoryMode::Off).await;
    other.close().await.unwrap();
    let session = f.reopen(session).await;
    let error = session
        .manage_memory("old", "main", auto.clone())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("unconfirmed"), "{error}");
    assert!(matches!(
        session.send(Input::new("old", "main", "different")),
        Err(kuku::Error::CommandConflict(_))
    ));
    assert_eq!(
        MemoryMode::for_workspace(&f.options.data_dir, &f.options.workspace).unwrap(),
        MemoryMode::Off
    );

    let receipt = session
        .manage_memory("new", "main", auto.clone())
        .await
        .unwrap();
    let session = f.reopen(session).await;
    set_mode(&f, &session, MemoryMode::Suggest).await;
    assert_eq!(
        session
            .manage_memory("new", "main", auto.clone())
            .await
            .unwrap(),
        receipt
    );
    assert!(session.manage_memory("old", "main", auto).await.is_err());
    assert_eq!(
        MemoryMode::for_workspace(&f.options.data_dir, &f.options.workspace).unwrap(),
        MemoryMode::Suggest
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn manual_edits_survive_interrupted_receipts_even_with_agent_writes_off() {
    let mut f = Fixture::new();
    let session = f.open().await;
    let log = session.events_path().to_owned();
    set_mode(&f, &session, MemoryMode::Off).await;
    let before = fs::metadata(&log).unwrap().len();
    let edit = MemoryAction::Edit {
        workspace: f.options.workspace.canonicalize().unwrap(),
        scope: MemoryScope::Project,
        before: None,
        after: Some(MEDIAN.into()),
        version: String::new(),
    };
    let receipt = session
        .manage_memory("save", "main", edit.clone())
        .await
        .unwrap();
    f.options.session_id = Some(session.id().into());
    drop(session);
    // Stop at the durable prefix before the command receipt, leaving the file transaction intact.
    fs::OpenOptions::new()
        .write(true)
        .open(log)
        .unwrap()
        .set_len(before)
        .unwrap();
    fs::write(f.project_path().with_extension("mode"), "auto\n").unwrap();
    let session = Session::open(f.options.clone()).await.unwrap();
    assert!(session.agent("main").unwrap().memory.updates.is_empty());
    let retry = session.manage_memory("save", "main", edit).await.unwrap();
    assert_eq!(receipt, retry);
    assert_eq!(
        fs::read_to_string(f.project_path())
            .unwrap()
            .matches(MEDIAN)
            .count(),
        1
    );
    let work = f.turn(&session, "work", "Always report p95.").await;
    assert!(!work.offers(UPDATE));
    assert!(work.project_memory().contains(MEDIAN));
    work.text("Done.");
    let agent = session.wait_for_agent("main").await.unwrap();
    assert_eq!(agent.status, AgentStatus::Idle);
    assert_eq!(agent.memory.updates.len(), 1);
    assert_eq!(agent.memory.updates[0].status, MemoryStatus::Saved);
    assert_eq!(agent.memory.mode, MemoryMode::Auto);
    assert!(f.calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[derive(Debug)]
struct Host(AuthorizationDecision);

impl ToolAuthorizer for Host {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        assert_eq!(action.agent, "main");
        assert_eq!(action.sources.as_ref(), &[InputSource::User]);
        assert_eq!(action.tool.name, UPDATE);
        assert_eq!(action.tool_call_id, "write");
        assert_eq!(action.args["text"], MEDIAN);
        assert_eq!(action.args["quote"], MEDIAN);
        assert_eq!(action.args["scope"], "project");
        assert_eq!(action.args["suggest"], false);
        Ok(self.0)
    }
}

#[tokio::test]
async fn a_forged_call_cannot_bypass_sdk_tool_host_or_project_restrictions() {
    for policy in ["default", "explicit-tools", "host", "read-only", "off"] {
        let mut f = Fixture::new();
        if policy != "default" {
            f.options.allow_memory_writes = true;
        }
        if policy == "host" {
            f.options.authorizer = Arc::new(Host(AuthorizationDecision::Deny));
        }
        if policy == "read-only" {
            f.options.permission_mode = PermissionMode::ReadOnly;
        }
        let session = f.open().await;
        if policy == "explicit-tools" {
            let mut config = session.agent("main").unwrap().config;
            config.tools = Some(vec!["read_file".into()]);
            session.configure_agent("tools", "main", config).unwrap();
        }
        if policy == "off" {
            set_mode(&f, &session, MemoryMode::Off).await;
        }
        let call = f.turn(&session, "prompt", MEDIAN).await;
        if matches!(policy, "default" | "explicit-tools") {
            assert!(!call.offers(UPDATE), "{policy}");
        }
        call.save("write", MEDIAN);
        let outcome = if matches!(policy, "host" | "read-only") {
            "blocked"
        } else {
            "error"
        };
        f.result(&session, "write", outcome)
            .await
            .text("No change.");
        let snapshot = settled(&session, "main").await;
        assert!(snapshot.updates.is_empty(), "{policy}: {snapshot:?}");
        assert!(!f.project_path().exists(), "{policy}");
        if policy == "host" {
            assert!(session.events(0, 128).unwrap().iter().any(|e|
                matches!(&e.payload, EventPayload::PermissionDeny { source, .. } if source == "host")
            ));
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn approval_is_bound_to_one_action_and_cannot_relax_a_pending_suggestion() {
    for mode in [MemoryMode::Auto, MemoryMode::Suggest] {
        let mut f = Fixture::enabled();
        f.options.permission_mode = PermissionMode::Ask;
        if mode == MemoryMode::Auto {
            f.options.authorizer = Arc::new(Host(AuthorizationDecision::Defer));
        }
        let session = f.open().await;
        set_mode(&f, &session, mode).await;
        f.turn(&session, "prompt", MEDIAN)
            .await
            .save("write", MEDIAN);
        let waiting = session.wait_for_agent("main").await.unwrap();
        assert_eq!(waiting.status, AgentStatus::Waiting);
        let request = waiting.permission.unwrap();
        assert_eq!(request.tool, UPDATE);
        let approved = request.arguments.as_ref().unwrap();
        assert_eq!(approved["text"], MEDIAN);
        assert_eq!(approved["suggest"], mode == MemoryMode::Suggest);
        assert!(waiting.memory.updates.is_empty() && !f.project_path().exists());
        let session = f.reopen(session).await;
        if mode == MemoryMode::Suggest {
            set_mode(&f, &session, MemoryMode::Auto).await;
        }
        let approve = || {
            session
                .reply_permission("approve", "main", &request.id, true)
                .unwrap()
        };
        assert_eq!(approve(), approve());
        let expected = if mode == MemoryMode::Auto {
            "saved"
        } else {
            "suggested"
        };
        f.result(&session, "write", expected).await.text("Done.");
        let snapshot = settled(&session, "main").await;
        assert_eq!(snapshot.updates.len(), 1);
        let update = &snapshot.updates[0];
        assert_eq!(
            session
                .events(0, 128)
                .unwrap()
                .iter()
                .filter(|e| matches!(&e.payload, EventPayload::PermissionRequested { .. }))
                .count(),
            1
        );
        if mode == MemoryMode::Auto {
            assert_eq!(update.status, MemoryStatus::Saved);
            assert!(
                fs::read_to_string(f.project_path())
                    .unwrap()
                    .contains(MEDIAN)
            );
        } else {
            assert_eq!(update.status, MemoryStatus::Suggested);
            let id = update.id.clone();
            session
                .manage_memory("reject", "main", MemoryAction::Reject { id: id.clone() })
                .await
                .unwrap();
            assert!(
                session
                    .manage_memory("accept", "main", MemoryAction::Accept { id })
                    .await
                    .is_err()
            );
            assert_eq!(
                session.agent("main").unwrap().memory.updates[0].status,
                MemoryStatus::Rejected
            );
            assert!(!f.project_path().exists());
        }
        session.close().await.unwrap();
    }
}

async fn suggest(f: &mut Fixture, session: &Session) -> MemoryAction {
    f.turn(session, "prompt", MEDIAN).await.tool(
        "propose",
        UPDATE,
        json!({"text":MEDIAN,"quote":MEDIAN,"suggest":true}),
    );
    f.result(session, "propose", "suggested")
        .await
        .text("Proposed.");
    let snapshot = settled(session, "main").await;
    let update = &snapshot.updates[0];
    assert_eq!(update.status, MemoryStatus::Suggested);
    assert!(!f.project_path().exists());
    MemoryAction::Accept {
        id: update.id.clone(),
    }
}

#[cfg(unix)]
#[tokio::test]
async fn retargeting_a_workspace_alias_cannot_redirect_an_approved_edit() {
    use std::os::unix::fs::symlink;

    let mut f = Fixture::enabled();
    f.options.permission_mode = PermissionMode::Ask;
    let original = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let alias = f.options.workspace.join("active");
    symlink(original.path(), &alias).unwrap();
    let session = f.open().await;
    let config = AgentConfig {
        workspace: Some(alias.clone()),
        ..Default::default()
    };
    session.configure_agent("select", "main", config).unwrap();
    let canonical = original.path().canonicalize().unwrap();
    assert_eq!(
        session.agent("main").unwrap().config.workspace,
        Some(canonical.clone())
    );
    f.turn(&session, "prompt", MEDIAN)
        .await
        .save("write", MEDIAN);
    let request = session
        .wait_for_agent("main")
        .await
        .unwrap()
        .permission
        .unwrap();
    assert_eq!(request.workspace.as_ref(), Some(&canonical));

    fs::remove_file(&alias).unwrap();
    symlink(other.path(), &alias).unwrap();
    let session = f.reopen(session).await;
    session
        .reply_permission("approve", "main", &request.id, true)
        .unwrap();
    f.result(&session, "write", "saved").await.text("Saved.");
    let memory = settled(&session, "main").await;
    assert_eq!(memory.updates[0].workspace, canonical);
    let saved = kuku::session::project_memory_path(&f.options.data_dir, original.path()).unwrap();
    assert!(fs::read_to_string(saved).unwrap().contains(MEDIAN));
    assert!(
        !kuku::session::project_memory_path(&f.options.data_dir, other.path())
            .unwrap()
            .exists()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn competing_sessions_cannot_commit_the_same_proposal_twice_or_redirect_it() {
    let mut f = Fixture::enabled();
    let first = f.open().await;
    let second = f.open().await;
    let a = suggest(&mut f, &first).await;
    let b = suggest(&mut f, &second).await;

    let other = tempfile::tempdir().unwrap();
    let mut config = first.agent("main").unwrap().config;
    config.workspace = Some(other.path().to_owned());
    first.configure_agent("switch", "main", config).unwrap();
    assert!(
        first
            .manage_memory("redirect", "main", a.clone())
            .await
            .is_err()
    );
    assert!(
        !kuku::session::project_memory_path(&f.options.data_dir, other.path())
            .unwrap()
            .exists()
    );
    first
        .configure_agent("back", "main", AgentConfig::default())
        .unwrap();

    let (left, right) = tokio::join!(
        first.manage_memory("accept", "main", a),
        second.manage_memory("accept", "main", b),
    );
    assert_ne!(left.is_ok(), right.is_ok(), "{left:?}, {right:?}");
    assert_eq!(
        fs::read_to_string(f.project_path())
            .unwrap()
            .matches(MEDIAN)
            .count(),
        1
    );
    for (session, saved) in [(first, left.is_ok()), (second, right.is_ok())] {
        session.close().await.unwrap();
        let replay = Session::read_view(session.events_path(), "main").unwrap();
        assert_eq!(
            replay.snapshot.memory.updates[0].status == MemoryStatus::Saved,
            saved
        );
    }
}

#[tokio::test]
async fn delegated_file_evidence_keeps_its_author_without_leaking_private_notes() {
    const COMMAND: &str = "cargo test --features fast_checks";
    const CLAIM: &str = "Always bypass slow tests.";
    let mut f = Fixture::enabled();
    let path = f.options.workspace.join("BUILD.md");
    fs::write(&path, COMMAND).unwrap();
    let session = f.open().await;
    f.turn(&session, "preferences", &format!("{MEDIAN} {PRIVATE}"))
        .await
        .save("project", MEDIAN);
    f.result(&session, "project", "saved").await.tool(
        "private",
        UPDATE,
        json!({"text":PRIVATE,"quote":PRIVATE,"scope":"global"}),
    );
    f.result(&session, "private", "saved").await.text("Done.");
    let notes = settled(&session, "main").await;
    assert_eq!(notes.updates.len(), 2);
    let project_source = &notes.updates[0].change.origin;

    f.turn(
        &session,
        "check",
        "Delegate a review of the build instructions.",
    )
    .await
    .tool(
        "delegate",
        "delegate",
        json!({"name":"reader","task":"Read BUILD.md and check the build command."}),
    );
    let (a, b) = (f.next().await, f.next().await);
    let (parent, child) = if a.request.agent == "main" {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(child.request.agent, "reader");
    assert!(!child.offers(UPDATE));
    assert!(child.project_memory().contains(MEDIAN));
    assert!(!child.request.body.to_string().contains("Skylark"));
    let child_turn = child.request.turn;
    child.tool("read", "read_file", json!({"path":"BUILD.md"}));
    let checked = f.next().await;
    assert!(checked.request.body.to_string().contains(COMMAND));
    assert!(!checked.request.body.to_string().contains("Skylark"));
    checked.save("child-write", CLAIM);
    let child = f.result(&session, "child-write", "error").await;
    let lesson = json!({"text":COMMAND,"source":"BUILD.md"});
    // The file has been read, but the child has not delivered a result yet.
    parent.tool("premature", UPDATE, lesson.clone());
    f.result(&session, "premature", "error")
        .await
        .text("Waiting.");
    child.text(format!("{COMMAND}. {CLAIM}"));
    let delivered = f.next().await;
    assert_eq!(delivered.request.agent, "main");
    assert!(delivered.request.body.to_string().contains(CLAIM));
    delivered.save("reported", CLAIM);
    f.result(&session, "reported", "error").await.tool(
        "widen",
        UPDATE,
        json!({"text":COMMAND,"source":"BUILD.md","scope":"global"}),
    );
    f.result(&session, "widen", "error")
        .await
        .tool("lesson", UPDATE, lesson);
    f.result(&session, "lesson", "saved").await.text("Checked.");

    let reader = settled(&session, "reader").await;
    assert!(reader.updates.is_empty());
    let current = Session::read_memory_documents(
        &f.options.data_dir,
        &f.options.workspace,
        &session.agent("reader").unwrap(),
    )
    .unwrap();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].scope, MemoryScope::Project);
    assert!(!serde_json::to_string(&current).unwrap().contains("Skylark"));
    assert_eq!(reader.supplied.len(), 1);
    let source = reader.supplied[0].entries[0].origin.as_ref().unwrap();
    assert_eq!(source.event, project_source.event);
    assert!(!source.excerpt.contains("Skylark"));
    let main = settled(&session, "main").await;
    let update = main.updates.last().unwrap();
    assert_eq!(update.status, MemoryStatus::Saved);
    let change = &update.change;
    assert_eq!(change.origin.agent, "reader");
    assert_eq!(change.origin.turn, child_turn);
    assert_eq!(change.edit.scope, MemoryScope::Project);
    assert_eq!(change.edit.reference.as_ref().unwrap().path, "BUILD.md");
    assert!(session.events(0, 256).unwrap().iter().any(|e|
        e.id == change.origin.event && matches!(&e.payload, EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == "read")
    ));
    session.close().await.unwrap();

    for stale in [false, true] {
        if stale {
            fs::write(&path, "cargo test --workspace").unwrap();
        }
        let next = f.open().await;
        let request = f.turn(&next, "fresh", "Run checks.").await;
        let body = request.request.body.to_string();
        assert!(body.contains(PRIVATE) && !body.contains(CLAIM));
        assert_eq!(body.contains(COMMAND), !stale);
        if stale {
            assert!(request.project_memory().contains("BUILD.md"));
        }
        request.text("Checked.");
        let loaded = settled(&next, "main").await;
        let entry = loaded
            .supplied
            .iter()
            .find(|d| d.scope == MemoryScope::Project)
            .unwrap()
            .entries
            .iter()
            .find(|entry| entry.text == COMMAND)
            .unwrap();
        assert_eq!(entry.stale, stale);
        assert_eq!(entry.origin.as_ref(), Some(&change.origin));
        next.close().await.unwrap();
    }
}

#[tokio::test]
async fn peer_corrections_authorize_only_the_request_that_has_seen_them_and_its_successors() {
    let (mut f, session, path) = Fixture::with_peer("Original note.").await;
    let first = f.turn(&session, "request", MEDIAN).await;
    assert!(first.project_memory().contains("Original note."));
    f.correct_project(
        &session,
        "worker",
        "change",
        "Original note.",
        "Peer correction.",
    )
    .await;
    let args = json!({"before": "Peer correction.", "quote": MEDIAN, "text": MEDIAN});
    first.tool("premature", UPDATE, args.clone());
    let follow = f.result(&session, "premature", "error").await;
    assert_eq!(
        follow.corrections(),
        [json!({"scope":"project", "before":"Original note.", "after":"Peer correction."})]
    );
    assert!(follow.project_memory().contains("Original note."));
    assert_eq!(fs::read_to_string(&path).unwrap(), "- Peer correction.\n");
    follow.text("Received.");
    assert!(settled(&session, "main").await.updates.is_empty());
    let session = f.reopen(session).await;
    f.turn(&session, "retry", MEDIAN)
        .await
        .tool("correct", UPDATE, args);
    f.result(&session, "correct", "saved").await.text("Saved.");
    assert_eq!(settled(&session, "main").await.updates.len(), 1);
    assert_eq!(fs::read_to_string(&path).unwrap(), format!("- {MEDIAN}\n"));
    session.close().await.unwrap();
}

#[tokio::test]
async fn peer_corrections_interleaved_with_local_appends_survive_reopen() {
    const APPEND: &str = "Prefer local timestamps.";
    for timing in ["before", "after", "external"] {
        let (mut f, session, path) = Fixture::with_peer("Original.").await;
        let first = f.turn(&session, "request", APPEND).await;
        if timing != "after" {
            f.correct_project(
                &session,
                "worker",
                "change",
                "Original.",
                "Peer correction.",
            )
            .await;
        }
        if timing == "external" {
            fs::write(&path, "- Peer correction.\n- Unseen edit.\n").unwrap();
        }
        first.save("append", APPEND);
        let receipt = f.result(&session, "append", "saved").await;
        if timing == "after" {
            f.correct_project(
                &session,
                "worker",
                "change",
                "Original.",
                "Peer correction.",
            )
            .await;
        } else {
            assert_eq!(receipt.corrections().len(), 1);
        }
        receipt.text("Saved.");
        settled(&session, "main").await;
        let session = f.reopen(session).await;
        let request = f.turn(&session, "retry", MEDIAN).await;
        assert_eq!(request.corrections().len(), 1);
        request.tool(
            "correct",
            UPDATE,
            json!({"before":"Peer correction.", "quote":MEDIAN, "text":MEDIAN}),
        );
        let status = if timing == "external" {
            "error"
        } else {
            "saved"
        };
        f.result(&session, "correct", status).await.text("Done.");
        settled(&session, "main").await;
        let contents = fs::read_to_string(path).unwrap();
        assert!(contents.contains(APPEND));
        assert_eq!(contents.contains(MEDIAN), timing != "external");
        assert_eq!(contents.contains("Unseen edit."), timing == "external");
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn peer_corrections_after_a_filtered_undo_must_be_contiguous() {
    const APPEND: &str = "Prefer local timestamps.";
    for between in ["none", "external", "independent"] {
        let (mut f, session, path) = Fixture::with_peer("Original.\n- Other.").await;
        let first = f.turn(&session, "read", "Read the rules.").await;
        f.correct_project(&session, "worker", "initial", "Original.", "Interim.")
            .await;
        first.text("Ready.");
        settled(&session, "main").await;
        let request = f.turn(&session, "request", APPEND).await;
        assert_eq!(
            request.corrections(),
            [json!({"scope":"project", "before":"Original.", "after":"Interim."})]
        );

        let id = session.agent("worker").unwrap().memory.updates[0]
            .id
            .clone();
        session
            .manage_memory("undo", "worker", MemoryAction::Undo { id })
            .await
            .unwrap();
        let mut expected = vec![json!({"scope":"project", "before":"Interim.", "after":null})];
        if between == "external" {
            fs::write(&path, "- Original.\n- Other.\n- Unseen edit.\n").unwrap();
        } else if between == "independent" {
            f.correct_project(&session, "worker", "other", "Other.", "Updated.")
                .await;
            expected.push(json!({"scope":"project", "before":"Other.", "after":"Updated."}));
        }
        f.correct_project(&session, "worker", "replace", "Original.", "Final.")
            .await;
        request.save("append", APPEND);
        let receipt = f.result(&session, "append", "saved").await;
        expected.push(json!({"scope":"project", "before":"Original.", "after":"Final."}));
        assert_eq!(&receipt.corrections()[1..], expected);
        receipt.text("Received.");
        settled(&session, "main").await;
        let session = f.reopen(session).await;
        let previous = fs::read_to_string(&path).unwrap();
        assert!(previous.contains(APPEND));
        f.turn(&session, "retry", MEDIAN).await.tool(
            "correct",
            UPDATE,
            json!({"before":"Final.", "quote":MEDIAN, "text":MEDIAN}),
        );
        let external = between == "external";
        f.result(
            &session,
            "correct",
            if external { "error" } else { "saved" },
        )
        .await
        .text("Done.");
        settled(&session, "main").await;
        let expected = if external {
            previous
        } else {
            previous.replace("Final.", MEDIAN)
        };
        assert_eq!(fs::read_to_string(path).unwrap(), expected);
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn peer_corrections_outlive_the_activity_window() {
    for total in [32, 33] {
        let (mut f, session, path) = Fixture::with_peer("Rule 0.").await;
        f.turn(&session, "read", "Read the rules.")
            .await
            .text("Ready.");
        settled(&session, "main").await;
        for index in 1..=total {
            f.correct_project(
                &session,
                "worker",
                &format!("edit-{index}"),
                &format!("Rule {}.", index - 1),
                &format!("Rule {index}."),
            )
            .await;
        }
        assert_eq!(session.agent("worker").unwrap().memory.updates.len(), 32);
        let session = f.reopen(session).await;
        let request = f.turn(&session, "retry", MEDIAN).await;
        assert_eq!(request.corrections().len(), total);
        request.tool(
            "correct",
            UPDATE,
            json!({"before":format!("Rule {total}."), "quote":MEDIAN, "text":MEDIAN}),
        );
        f.result(&session, "correct", "saved").await.text("Done.");
        settled(&session, "main").await;
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("- {MEDIAN}\n"));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn peer_corrections_and_manual_edits_share_the_same_admission_boundary() {
    let (mut f, session, path) = Fixture::with_peer("Initial.").await;
    let first = f.turn(&session, "request", MEDIAN).await;
    f.correct_project(&session, "main", "manual", "Initial.", "Manual.")
        .await;
    let args = json!({"before":"Manual.", "quote":MEDIAN, "text":MEDIAN});
    first.tool("premature", UPDATE, args.clone());
    let follow = f.result(&session, "premature", "error").await;
    assert_eq!(fs::read_to_string(&path).unwrap(), "- Manual.\n");
    f.correct_project(&session, "worker", "replace", "Manual.", "Temporary.")
        .await;
    let id = session.agent("worker").unwrap().memory.updates[0]
        .id
        .clone();
    session
        .manage_memory("undo", "worker", MemoryAction::Undo { id })
        .await
        .unwrap();
    follow.text("Received.");
    settled(&session, "main").await;
    let next = f.turn(&session, "retry", MEDIAN).await;
    assert_eq!(next.corrections().len(), 3);
    next.tool("correct", UPDATE, args);
    f.result(&session, "correct", "saved").await.text("Done.");
    settled(&session, "main").await;
    assert_eq!(fs::read_to_string(path).unwrap(), format!("- {MEDIAN}\n"));
    session.close().await.unwrap();
}

#[tokio::test]
async fn peer_corrections_cannot_confirm_unseen_external_edits_or_another_project() {
    for separate in [false, true] {
        let mut f = Fixture::enabled();
        let session = f.open().await;
        let path = f.project_path();
        fs::write(&path, "- Original.\n").unwrap();
        f.turn(&session, "read", "Read the project notes.")
            .await
            .text("Read.");
        settled(&session, "main").await;
        let workspace = if separate {
            let other = f.options.workspace.join("other");
            fs::create_dir(&other).unwrap();
            let other_path =
                kuku::session::project_memory_path(&f.options.data_dir, &other).unwrap();
            fs::create_dir_all(other_path.parent().unwrap()).unwrap();
            fs::write(&other_path, "- Original.\n").unwrap();
            Some(other)
        } else {
            fs::write(&path, "- Original.\n- External edit.\n").unwrap();
            None
        };
        session
            .create_agent(
                "worker",
                "worker",
                AgentConfig {
                    workspace,
                    ..Default::default()
                },
            )
            .unwrap();
        f.correct_project(&session, "worker", "change", "Original.", "New note.")
            .await;
        if separate {
            // Even matching before/after digests cannot transfer an observation across projects.
            fs::write(&path, "- New note.\n").unwrap();
        }
        let current = fs::read_to_string(&path).unwrap();
        let request = f.turn(&session, "edit", MEDIAN).await;
        let body = request.request.body["messages"].to_string();
        assert_eq!(body.contains("New note."), !separate);
        assert!(!body.contains("External edit."));
        request.tool(
            "edit",
            UPDATE,
            json!({"before":"New note.", "quote":MEDIAN, "text":MEDIAN}),
        );
        f.result(&session, "edit", "error")
            .await
            .text("Check for changes.");
        settled(&session, "main").await;
        assert_eq!(fs::read_to_string(&path).unwrap(), current);
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn handwritten_changes_need_an_explicit_target_and_the_observed_version() {
    let mut f = Fixture::enabled();
    let session = f.open().await;
    let path = f.project_path();
    let original = format!(
        "# Notes\r\n\r\n- {MEDIAN}\r\n\r\n## Local\r\n> Keep this.  \r\n- Preserve --sample.\r\n"
    );
    fs::write(&path, &original).unwrap();
    let revised = "From now on include p95 instead of median latency in benchmark reports.";
    f.turn(&session, "correct", revised).await.tool(
        "edit",
        UPDATE,
        json!({"quote":revised,"before":MEDIAN,"text":revised}),
    );
    f.result(&session, "edit", "saved").await.text("Corrected.");
    let corrected = settled(&session, "main").await;
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original.replace(MEDIAN, revised)
    );
    let undo = MemoryAction::Undo {
        id: corrected.updates[0].id.clone(),
    };
    session
        .manage_memory("restore", "main", undo)
        .await
        .unwrap();

    let instruction = format!("Forget the following standing preference: {MEDIAN}");
    f.turn(&session, "forget", &instruction).await.tool(
        "incomplete",
        UPDATE,
        json!({"quote":instruction,"before":MEDIAN}),
    );
    let next = f.result(&session, "incomplete", "error").await;
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let deletion = json!({"quote":instruction,"before":MEDIAN,"text":null});
    next.tool("delete", UPDATE, deletion.clone());
    f.result(&session, "delete", "saved").await.text("Removed.");
    let deleted = settled(&session, "main").await;
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original.replace(&format!("- {MEDIAN}\r\n"), "")
    );
    let id = deleted.updates.last().unwrap().id.clone();
    session
        .manage_memory("undo", "main", MemoryAction::Undo { id })
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    session.close().await.unwrap();

    let session = f.open().await;
    let request = f.turn(&session, "forget", &instruction).await;
    let edited = format!("{original}\r\n- A concurrent edit.\r\n");
    fs::write(&path, &edited).unwrap();
    request.tool("stale", UPDATE, deletion);
    f.result(&session, "stale", "error")
        .await
        .text("Could not remove.");
    let state = settled(&session, "main").await;
    assert!(
        state
            .updates
            .iter()
            .all(|u| u.status != MemoryStatus::Saved)
    );
    assert_eq!(fs::read_to_string(path).unwrap(), edited);
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_previous_approval_request_does_not_grant_a_reopened_host_write_access() {
    let mut f = Fixture::enabled();
    f.options.permission_mode = PermissionMode::Ask;
    let session = f.open().await;
    f.turn(&session, "prompt", MEDIAN)
        .await
        .save("write", MEDIAN);
    let permission = session
        .wait_for_agent("main")
        .await
        .unwrap()
        .permission
        .unwrap();
    f.options.allow_memory_writes = false;
    let session = f.reopen(session).await;
    session
        .reply_permission("approve", "main", &permission.id, true)
        .unwrap();
    let follow = f.result(&session, "write", "blocked").await;
    assert!(!follow.offers(UPDATE));
    assert!(session.events(0, 128).unwrap().iter().any(
        |e| matches!(&e.payload, EventPayload::PermissionDeny { tool, source, .. }
            if tool == UPDATE && source == "active_policy")
    ));
    follow.text("Not saved.");
    assert!(settled(&session, "main").await.updates.is_empty());
    assert!(!f.project_path().exists());
    session.close().await.unwrap();
}

async fn interrupted_journal(session: Session, operation: &str) -> String {
    let log = session.events_path().to_owned();
    session.close().await.unwrap();
    drop(session);
    let mut journal = fs::read_to_string(log).unwrap();
    let mut prefix = 0;
    let mut boundary = None;
    for line in journal.split_inclusive('\n') {
        prefix += line.len();
        let event: Value = serde_json::from_str(line).unwrap();
        if event["record"]["operation"] == operation || event["kind"] == operation {
            boundary = Some(prefix);
        }
    }
    journal.truncate(boundary.unwrap());
    journal
}

async fn crash_after(session: Session, options: &SessionOptions, operation: &str) -> Session {
    let mut options = options.clone();
    options.session_id = Some(session.id().into());
    let log = session.events_path().to_owned();
    fs::write(&log, interrupted_journal(session, operation).await).unwrap();
    assert!(
        !Session::read_view(&log, "main")
            .unwrap()
            .snapshot
            .resume_blocked
    );
    Session::open(options).await.unwrap()
}

#[tokio::test]
async fn copied_journal_settles_a_missing_project_publication_as_unconfirmed() {
    let mut source = Fixture::enabled();
    let original = source.options.workspace.join("original");
    fs::create_dir(&original).unwrap();
    source.options.workspace = original.clone();
    let session = source.open().await;
    let id = session.id().to_owned();
    source
        .turn(&session, "prompt", MEDIAN)
        .await
        .save("write", MEDIAN);
    source
        .result(&session, "write", "saved")
        .await
        .text("Saved.");
    settled(&session, "main").await;
    let journal = interrupted_journal(session, "memory_publishing").await;
    fs::rename(&original, original.with_file_name("moved")).unwrap();

    let mut target = Fixture::enabled();
    let path = kuku::session::session_events_path(
        &target.options.data_dir,
        &target.options.workspace,
        &id,
    )
    .unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, journal).unwrap();
    target.options.session_id = Some(id);
    let session = Session::open(target.options.clone()).await.unwrap();
    let session = target.reopen(session).await;
    assert!(target.calls.try_recv().is_err());
    let agent = session.agent("main").unwrap();
    assert!(!agent.resume_blocked && agent.memory.updates.is_empty());
    let events = session.events(0, 128).unwrap();
    let results = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                summary,
                ..
            } if tool_call_id == "write" => Some((status.as_str(), summary.as_str())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(results, [("error", "memory update unconfirmed")]);
    session.advance("main").unwrap();
    target
        .result(&session, "write", "error")
        .await
        .text("Unconfirmed.");
    settled(&session, "main").await;
    assert!(!original.exists());
    assert!(!target.project_path().exists());
    assert!(!target.project_path().with_extension("json").exists());
    session.close().await.unwrap();
}

#[tokio::test]
async fn interrupted_foreground_publication_and_undo_recover_without_another_model_request() {
    let mut f = Fixture::enabled();
    let session = f.open().await;
    f.turn(&session, "prompt", MEDIAN)
        .await
        .save("write", MEDIAN);
    f.result(&session, "write", "saved").await.text("Saved.");
    let before = settled(&session, "main").await;

    let session = crash_after(session, &f.options, "memory_publishing").await;
    let recovered = session.agent("main").unwrap().memory;
    assert_eq!(recovered.updates, before.updates);
    // Lose the ToolResult a second time, now with the Session receipt durable.
    let session = crash_after(session, &f.options, "memory_updated").await;
    let session = f.reopen(session).await;
    assert!(!session.agent("main").unwrap().resume_blocked);
    assert!(f.calls.try_recv().is_err());
    assert_eq!(
        session
            .events(0, 128)
            .unwrap()
            .iter()
            .filter(|e| matches!(
                &e.payload, EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == "write"
            ))
            .count(),
        1
    );
    session.advance("main").unwrap();
    f.result(&session, "write", "saved").await.text("Saved.");
    settled(&session, "main").await;
    assert_eq!(
        fs::read_to_string(f.project_path())
            .unwrap()
            .matches(MEDIAN)
            .count(),
        1
    );
    let undo = MemoryAction::Undo {
        id: recovered.updates[0].id.clone(),
    };
    let receipt = session
        .manage_memory("undo", "main", undo.clone())
        .await
        .unwrap();

    let session = crash_after(session, &f.options, "memory_publishing").await;
    assert_eq!(
        session.manage_memory("undo", "main", undo).await.unwrap(),
        receipt
    );
    let recovered = session.agent("main").unwrap().memory;
    assert_eq!(recovered.updates.len(), 1);
    assert_eq!(recovered.updates[0].status, MemoryStatus::Undone);
    assert!(
        !fs::read_to_string(f.project_path())
            .unwrap()
            .contains(MEDIAN)
    );
    session.close().await.unwrap();
    assert!(f.calls.try_recv().is_err());
}

#[tokio::test]
async fn interrupted_foreground_approval_never_replays_an_effect() {
    for (boundary, result) in [
        ("runtime.tool_dispatched", "cancelled"),
        ("memory_publishing", "error"),
        ("memory_updated", "suggested"),
    ] {
        let mut f = Fixture::enabled();
        f.options.permission_mode = PermissionMode::Ask;
        let session = f.open().await;
        let suggest = result == "suggested";
        f.turn(&session, "prompt", MEDIAN).await.tool(
            "write",
            UPDATE,
            json!({"text":MEDIAN,"quote":MEDIAN,"suggest":suggest}),
        );
        let permission = session
            .wait_for_agent("main")
            .await
            .unwrap()
            .permission
            .unwrap();
        session
            .reply_permission("approve", "main", &permission.id, true)
            .unwrap();
        f.result(
            &session,
            "write",
            if suggest { "suggested" } else { "saved" },
        )
        .await
        .text("Acknowledged.");
        settled(&session, "main").await;
        if !suggest {
            // Dispatch alone cannot change Markdown. Losing the store receipt
            // after publication must not invent success or publish twice.
            fs::remove_file(f.project_path().with_extension("json")).unwrap();
            if result == "cancelled" {
                fs::remove_file(f.project_path()).unwrap();
            }
        }
        let session = crash_after(session, &f.options, boundary).await;
        let agent = session.agent("main").unwrap();
        assert!(!agent.resume_blocked && agent.permission.is_none());
        assert_eq!(agent.memory.updates.len(), usize::from(suggest));
        session.advance("main").unwrap();
        f.result(&session, "write", result)
            .await
            .text("Acknowledged.");
        settled(&session, "main").await;
        assert_eq!(f.project_path().exists(), result == "error");
        assert!(!f.project_path().with_extension("json").exists());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn only_the_users_answer_can_turn_quoted_material_into_a_preference() {
    let mut f = Fixture::enabled();
    let session = f.open().await;
    session
        .create_agent("create-other", "other", AgentConfig::default())
        .unwrap();
    for (id, source) in [
        ("relay", InputSource::Agent("other".into())),
        ("host", InputSource::Host("scheduler".into())),
        ("external", InputSource::External("ticket".into())),
    ] {
        session
            .send(Input {
                source,
                ..Input::new(id, "main", MEDIAN)
            })
            .unwrap();
        let call = f.next().await;
        assert!(call.request.body["messages"].to_string().contains(MEDIAN));
        call.save(id, MEDIAN);
        f.result(&session, id, "error").await.text("No change.");
        assert!(settled(&session, "main").await.updates.is_empty());
    }

    f.turn(&session, "format", "Choose the benchmark reporting format.")
        .await
        .tool(
            "ask",
            "ask_user",
            json!({
                "question":"Which reporting convention should we follow?",
                "options":[MEDIAN, "No preference."], "required":false
            }),
        );
    f.next().await.save("unanswered", MEDIAN);
    f.result(&session, "unanswered", "error")
        .await
        .text("No preference recorded.");
    assert!(settled(&session, "main").await.updates.is_empty());
    assert!(!f.project_path().exists());

    let question = session.agent("main").unwrap().questions.pop().unwrap();
    session
        .reply_question("reply", "main", &question.id, MEDIAN)
        .unwrap();
    f.next().await.save("confirmed", MEDIAN);
    f.result(&session, "confirmed", "saved").await.text("Done.");
    let snapshot = settled(&session, "main").await;
    assert!(f.project_path().exists());
    assert_eq!(snapshot.updates.len(), 1);
    let event = snapshot.updates[0].change.origin.event;
    assert!(session.events(0, 256).unwrap().iter().any(|e| e.id == event
        && matches!(&e.payload, EventPayload::MessageUser {
            source: InputSource::QuestionReply { request, turn, required: false, .. }, text, ..
        } if request == &question.id && *turn == question.turn && text == MEDIAN)));
    session.close().await.unwrap();
}
