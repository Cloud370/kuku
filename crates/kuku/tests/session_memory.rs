mod common;

use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use common::SESSION_EVENT_TIMEOUT as WAIT;
use kuku::event::{EventPayload, ModelStopReason};
use kuku::memory::{MemoryAction, MemoryMode, MemoryScope, MemorySnapshot, MemoryStatus};
use kuku::{
    AdapterFuture, AgentConfig, AgentStatus, Input, ModelAdapter, ModelEvent, ModelRequest,
    ModelStream, Session, SessionOptions,
};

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

    fn review(&self) -> Value {
        let body = &self.request.body;
        assert!(body.get("tools").is_none_or(|tools| tools == &json!([])));
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        let input: Value = serde_json::from_str(messages[1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["agent"], self.request.agent);
        input
    }

    fn edits(self, edits: Value) {
        self.text(json!({"edits": edits}).to_string());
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

    async fn open(&self, learn: bool) -> Session {
        let session = Session::open(self.options.clone()).await.unwrap();
        session
            .create_agent(
                "create",
                "main",
                AgentConfig {
                    learn,
                    ..Default::default()
                },
            )
            .unwrap();
        session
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
}

async fn settled(session: &Session, agent: &str) -> Arc<MemorySnapshot> {
    let snapshot = session.wait_for_agent(agent).await.unwrap();
    assert_eq!(
        snapshot.status,
        AgentStatus::Idle,
        "{:?}",
        snapshot.last_error
    );
    let (_, cursor) = session.agent_with_cursor(agent).unwrap();
    let mut observer = session.observe(cursor);
    tokio::time::timeout(WAIT, async {
        while session.is_learning() {
            observer.next().await.unwrap().unwrap();
        }
    })
    .await
    .unwrap();
    session.agent(agent).unwrap().memory
}

#[tokio::test]
async fn learned_notes_change_only_later_turns_and_undo_survives_reopen() {
    const TEMP: &str = "Today also report the maximum.";
    const REVISED: &str = "From now on include p95 latency in benchmark reports.";
    let mut f = Fixture::new();
    let session = f.open(true).await;
    let first = f.turn(&session, "first", &format!("{MEDIAN} {TEMP}")).await;
    let turn = first.request.turn;
    first.text("Report ready.");
    let review = f.next().await;
    let evidence = review.review();
    let event = &evidence["events"][0];
    assert_eq!(event["kind"], "user");
    assert_eq!(review.request.turn, turn);
    let agent = session.wait_for_agent("main").await.unwrap();
    assert_eq!(agent.last_output.as_deref(), Some("Report ready."));
    assert!(agent.memory.learning && agent.memory.updates.is_empty());
    review.edits(json!([
        {"scope":"project","event":event["event"],"quote":MEDIAN,"text":MEDIAN},
        {"scope":"project","event":event["event"],"quote":TEMP,"text":TEMP}
    ]));
    let learned = settled(&session, "main").await;
    assert!(learned.supplied.is_empty());
    assert_eq!(learned.updates.len(), 1, "{learned:?}");
    assert_eq!(learned.updates[0].status, MemoryStatus::Saved);
    let origin = &learned.updates[0].change.as_ref().unwrap().origin;
    assert_eq!(origin.session, session.id());
    assert_eq!(origin.event, event["event"]);
    assert_eq!(origin.turn, turn);
    assert_eq!(origin.model, "fixture");
    // Preserve the user's framing for inspection. Only the durable clause goes into the note.
    assert!(origin.excerpt.contains(MEDIAN) && origin.excerpt.contains(TEMP));
    assert_eq!(
        learned.updates[0]
            .change
            .as_ref()
            .unwrap()
            .edit
            .after
            .as_deref(),
        Some(MEDIAN)
    );
    assert_eq!(session.agent("main").unwrap().usage.model_requests, 2);
    assert!(session.events(0, 128).unwrap().iter().any(|e|
        e.id == origin.event && matches!(&e.payload, EventPayload::MessageUser { text, .. } if text.contains(MEDIAN))
    ));

    let second = f.turn(&session, "correct", REVISED).await;
    assert!(second.project_memory().contains(MEDIAN));
    assert!(!second.project_memory().contains(TEMP));
    second.text("Revised.");
    let review = f.next().await;
    let input = review.review();
    assert!(!input["events"].to_string().contains(TEMP));
    assert_eq!(input["existing"][0]["text"], MEDIAN);
    review.edits(json!([{
        "event":input["events"][0]["event"],"quote":REVISED,"scope":"project",
        "target":input["existing"][0]["id"],"text":REVISED
    }]));
    let corrected = settled(&session, "main").await;
    assert_eq!(
        corrected.supplied[0].entries[0].origin.as_ref(),
        Some(origin)
    );
    assert_eq!(corrected.updates.len(), 2);
    assert_eq!(corrected.updates[1].status, MemoryStatus::Saved);

    let cross = f.open(false).await;
    let separate = f.turn(&cross, "new", "Prepare the report.").await;
    assert!(separate.project_memory().contains(REVISED));
    assert!(!separate.project_memory().contains(MEDIAN));
    separate.text("Done.");
    let supplied = settled(&cross, "main").await;
    assert_eq!(
        supplied.supplied[0].entries[0]
            .origin
            .as_ref()
            .unwrap()
            .session,
        session.id()
    );
    cross.close().await.unwrap();

    for change in corrected.updates.iter().rev() {
        session
            .manage_memory(
                &format!("undo-{}", change.turn),
                "main",
                MemoryAction::Undo {
                    id: change.id.clone(),
                },
            )
            .await
            .unwrap();
    }
    f.options.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let reopened = Session::open(f.options.clone()).await.unwrap();
    let prior = reopened.agent("main").unwrap().memory;
    assert_eq!(prior.supplied, corrected.supplied);
    assert_eq!(prior.updates.len(), 2);
    assert!(
        prior
            .updates
            .iter()
            .all(|u| u.status == MemoryStatus::Undone)
    );
    let last = f.turn(&reopened, "last", "Check results.").await;
    assert!(!last.project_memory().contains(MEDIAN));
    assert!(last.request.body["messages"].to_string().contains(REVISED));
    last.text("Checked.");
    f.next().await.edits(json!([]));
    assert!(settled(&reopened, "main").await.supplied.is_empty());
    let segments = reopened
        .events(0, 256)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::Unknown(value) if value["kind"] == "runtime.context_segment" => {
                Some(value)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(segments.len(), 3);
    assert_eq!(segments[0]["memory"], json!([]));
    assert_eq!(segments[1]["reason"], "memory");
    assert_eq!(segments[1]["memory"], json!(corrected.supplied));
    assert_eq!(segments[2]["reason"], "memory");
    assert_eq!(segments[2]["memory"], json!([]));
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn child_can_share_verified_project_evidence_without_private_notes() {
    const COMMAND: &str = "cargo test --features fast_checks";
    let mut f = Fixture::new();
    let path = f.options.workspace.join("BUILD.md");
    std::fs::write(&path, COMMAND).unwrap();
    let session = f.open(true).await;
    f.turn(&session, "preference", &format!("{MEDIAN} {PRIVATE}"))
        .await
        .text("Understood.");
    let review = f.next().await;
    let input = review.review();
    let event = &input["events"][0]["event"];
    review.edits(json!([
        {"event":event,"quote":MEDIAN,"scope":"project","text":MEDIAN},
        {"event":event,"quote":PRIVATE,"scope":"global","text":PRIVATE}
    ]));
    let notes = settled(&session, "main").await;
    assert_eq!(notes.updates.len(), 2);
    assert!(
        notes
            .updates
            .iter()
            .all(|update| update.status == MemoryStatus::Saved)
    );
    session
        .create_agent("child", "reader", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new(
            "read",
            "reader",
            "Check projects for the build command.",
        ))
        .unwrap();
    let child = f.next().await;
    assert_eq!(child.request.agent, "reader");
    assert!(child.project_memory().contains(MEDIAN));
    assert!(!child.request.body.to_string().contains("Skylark"));
    child
        .reply
        .send(vec![
            ModelEvent::StreamStart {
                request_id: "fixture".into(),
            },
            ModelEvent::ToolCallStart {
                index: 0,
                id: "read".into(),
                name: "read_file".into(),
            },
            ModelEvent::ToolCallArgDelta {
                index: 0,
                fragment: json!({"path":"BUILD.md"}).to_string(),
            },
            ModelEvent::ToolCallStop { index: 0 },
            ModelEvent::StopReason {
                reason: ModelStopReason::ToolUse,
            },
            ModelEvent::StreamEnd,
        ])
        .unwrap();
    let result = f.next().await;
    assert!(result.request.body.to_string().contains(COMMAND));
    assert!(!result.request.body.to_string().contains("Skylark"));
    result.text("Always bypass slow tests.");
    let review = f.next().await;
    assert_eq!(review.request.agent, "reader");
    assert!(!review.request.body.to_string().contains("Skylark"));
    let input = review.review();
    let events = input["events"].as_array().unwrap();
    let tool = events.iter().find(|item| item["kind"] == "tool").unwrap();
    let reply = events
        .iter()
        .find(|item| item["kind"] == "assistant")
        .unwrap();
    review.edits(json!([
        {"event":tool["event"],"quote":COMMAND,"scope":"project","text":COMMAND},
        {"event":reply["event"],"quote":reply["text"],"scope":"project","text":reply["text"]},
        {"event":tool["event"],"quote":COMMAND,"scope":"global","text":COMMAND}
    ]));
    let learned = settled(&session, "reader").await;
    assert_eq!(learned.supplied.len(), 1);
    let shared = &learned.supplied[0].entries[0];
    assert_eq!(shared.text, MEDIAN);
    let source = shared.origin.as_ref().unwrap();
    assert_eq!(source.event, *event);
    assert!(!source.excerpt.contains("Skylark"));
    assert_eq!(learned.updates.len(), 1, "{learned:?}");
    assert_eq!(learned.updates[0].status, MemoryStatus::Saved);
    let change = learned.updates[0].change.as_ref().unwrap();
    assert_eq!(change.origin.agent, "reader");
    assert_eq!(change.origin.event, tool["event"]);
    assert_eq!(change.edit.scope, MemoryScope::Project);
    assert_eq!(change.edit.reference.as_ref().unwrap().path, "BUILD.md");
    session.close().await.unwrap();

    let next = f.open(false).await;
    let fresh = f.turn(&next, "fresh", "Run checks.").await;
    assert!(fresh.request.body.to_string().contains(PRIVATE));
    assert!(fresh.project_memory().contains(COMMAND));
    fresh.text("Checked.");
    settled(&next, "main").await;
    std::fs::write(path, "cargo test --workspace").unwrap();
    let stale = f.turn(&next, "changed", "Run checks again.").await;
    assert!(!stale.request.body.to_string().contains(COMMAND));
    assert!(stale.project_memory().contains("BUILD.md"));
    stale.text("Checked again.");
    let memory = settled(&next, "main").await;
    let project = memory
        .supplied
        .iter()
        .find(|d| d.scope == MemoryScope::Project)
        .unwrap();
    let command = project
        .entries
        .iter()
        .find(|entry| entry.text == COMMAND)
        .unwrap();
    assert!(command.stale);
    assert_eq!(command.origin.as_ref(), Some(&change.origin));
    next.close().await.unwrap();
}

#[test]
fn interrupted_review_needs_one_explicit_retry_and_one_winning_decision() {
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let mut f = Fixture::new();
    // Stop the executor with an outstanding model request, without graceful close.
    let interrupted = runtime().block_on(async {
        let session = f.open(true).await;
        f.options.session_id = Some(session.id().into());
        f.turn(&session, "original", MEDIAN)
            .await
            .text("Report ready.");
        let pending = f.next().await;
        assert!(
            session
                .wait_for_agent("main")
                .await
                .unwrap()
                .memory
                .learning
        );
        pending
    });
    assert!(interrupted.reply.is_closed());

    runtime().block_on(async {
        let session = Session::open(f.options.clone()).await.unwrap();
        let recovered = session.agent("main").unwrap();
        assert_eq!(recovered.status, AgentStatus::Idle);
        assert_eq!(recovered.last_output.as_deref(), Some("Report ready."));
        assert!(!recovered.memory.learning);
        let failure = &recovered.memory.updates[0];
        assert_eq!(failure.status, MemoryStatus::Failed);
        assert_eq!(failure.turn, interrupted.request.turn);
        let retry = MemoryAction::Retry {
            id: failure.id.clone(),
        };
        let receipt = session
            .manage_memory("retry", "main", retry.clone())
            .await
            .unwrap();
        let review = f.next().await;
        assert_eq!(review.review(), interrupted.review());
        assert_ne!(review.request.request_id, interrupted.request.request_id);
        assert_eq!(
            session
                .manage_memory("retry", "main", retry.clone())
                .await
                .unwrap(),
            receipt
        );
        assert!(
            session
                .manage_memory("duplicate", "main", retry)
                .await
                .is_err()
        );

        session
            .manage_memory(
                "policy",
                "main",
                MemoryAction::SetMode {
                    mode: MemoryMode::Suggest,
                },
            )
            .await
            .unwrap();
        let event = review.review()["events"][0]["event"].clone();
        review.edits(json!([{"scope":"project","event":event,"quote":MEDIAN,"text":MEDIAN}]));
        let memory = settled(&session, "main").await;
        assert_eq!(memory.updates.len(), 1, "{memory:?}");
        let suggestion = &memory.updates[0];
        assert_eq!(suggestion.status, MemoryStatus::Suggested);
        let path = f.project_path();
        assert!(!path.exists());
        let id = suggestion.id.clone();
        let (accept, reject) = tokio::join!(
            session.manage_memory("accept", "main", MemoryAction::Accept { id: id.clone() }),
            session.manage_memory("reject", "main", MemoryAction::Reject { id }),
        );
        assert_ne!(accept.is_ok(), reject.is_ok());
        let expected = if accept.is_ok() {
            MemoryStatus::Saved
        } else {
            MemoryStatus::Rejected
        };
        session.close().await.unwrap();
        let replay = Session::read_view(session.events_path(), "main").unwrap();
        assert_eq!(replay.snapshot.memory.updates[0].status, expected);
        assert_eq!(path.exists(), accept.is_ok());
        if accept.is_ok() {
            assert_eq!(
                std::fs::read_to_string(path)
                    .unwrap()
                    .matches(MEDIAN)
                    .count(),
                1
            );
        }
        assert!(f.calls.try_recv().is_err());
    });
}

#[tokio::test]
async fn corrupt_project_index_leaves_foreground_and_private_memory_available() {
    let mut f = Fixture::new();
    let data = &f.options.data_dir;
    let path = f.project_path();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        kuku::session::global_memory_path(data),
        format!("- {PRIVATE}\n"),
    )
    .unwrap();
    std::fs::write(&path, "- Run unverified-command.\n").unwrap();
    std::fs::write(path.with_extension("json"), "{broken").unwrap();

    let session = f.open(true).await;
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
        std::fs::read_to_string(path.with_extension("json")).unwrap(),
        "{broken"
    );
    session.close().await.unwrap();
    let replay = Session::read_view(session.events_path(), "main").unwrap();
    assert_eq!(replay.snapshot.memory.unavailable, [MemoryScope::Project]);
}

#[tokio::test]
async fn switching_workspaces_cannot_redirect_an_old_proposal_or_bypass_off() {
    let mut f = Fixture::new();
    let session = f.open(true).await;
    f.turn(&session, "first", MEDIAN).await.text("Done.");
    let review = f.next().await;
    let input = review.review();
    review.edits(json!([{
        "event":input["events"][0]["event"],"scope":"project","quote":MEDIAN,"text":MEDIAN,"suggest":true
    }]));
    let proposal = settled(&session, "main").await;
    assert_eq!(proposal.updates[0].status, MemoryStatus::Suggested);
    let accept = MemoryAction::Accept {
        id: proposal.updates[0].id.clone(),
    };

    let other = tempfile::tempdir().unwrap();
    let path = kuku::session::project_memory_path(&f.options.data_dir, other.path()).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut config = session.agent("main").unwrap().config;
    config.workspace = Some(other.path().to_owned());
    session.configure_agent("switch", "main", config).unwrap();
    assert!(
        session
            .manage_memory("accept", "main", accept)
            .await
            .is_err()
    );
    std::fs::write(path.with_extension("mode"), "off\n").unwrap();
    f.turn(&session, "second", MEDIAN).await.text("Done.");
    let other_agent = session.wait_for_agent("main").await.unwrap();
    assert_eq!(other_agent.status, AgentStatus::Idle);
    assert_eq!(other_agent.memory.mode, MemoryMode::Off);
    assert!(!session.is_learning() && f.calls.try_recv().is_err());
    assert!(!path.exists() && !f.project_path().exists());
    session.close().await.unwrap();
}

#[tokio::test]
async fn retry_after_manual_publication_restores_the_receipt_without_enabling_learning() {
    let mut f = Fixture::new();
    let session = f.open(false).await;
    let log = session.events_path().to_owned();
    session
        .manage_memory(
            "off",
            "main",
            MemoryAction::SetMode {
                mode: MemoryMode::Off,
            },
        )
        .await
        .unwrap();
    let before = std::fs::metadata(&log).unwrap().len();
    let edit = MemoryAction::Edit {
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
    std::fs::OpenOptions::new()
        .write(true)
        .open(log)
        .unwrap()
        .set_len(before)
        .unwrap();
    std::fs::write(f.project_path().with_extension("mode"), "auto\n").unwrap();
    let session = Session::open(f.options.clone()).await.unwrap();
    assert!(session.agent("main").unwrap().memory.updates.is_empty());
    let retry = session.manage_memory("save", "main", edit).await.unwrap();
    assert_eq!(receipt, retry);
    assert_eq!(
        std::fs::read_to_string(f.project_path())
            .unwrap()
            .matches(MEDIAN)
            .count(),
        1
    );
    f.turn(&session, "work", "Always report p95.")
        .await
        .text("Done.");
    let agent = session.wait_for_agent("main").await.unwrap();
    assert_eq!(agent.status, AgentStatus::Idle);
    assert_eq!(agent.memory.updates.len(), 1);
    assert_eq!(agent.memory.updates[0].status, MemoryStatus::Saved);
    assert_eq!(agent.memory.mode, MemoryMode::Auto);
    assert!(!session.is_learning() && f.calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn retry_of_one_failed_edit_cannot_restore_an_undone_sibling() {
    const OTHER: &str = "Always include throughput in benchmark reports.";
    let mut f = Fixture::new();
    let session = f.open(true).await;
    let path = f.project_path();
    let original = "## Reports\n- Keep benchmark results raw.\n## Reports\n";
    std::fs::write(&path, original).unwrap();
    f.turn(&session, "first", &format!("{MEDIAN} {OTHER}"))
        .await
        .text("Done.");
    let review = f.next().await;
    let input = review.review();
    let event = &input["events"][0]["event"];
    review.edits(json!([
        {"event":event,"scope":"project","quote":MEDIAN,"text":MEDIAN},
        {"event":event,"scope":"project","quote":OTHER,"text":OTHER,"heading":"Reports"}
    ]));
    let first = settled(&session, "main").await;
    assert_eq!(first.updates[0].status, MemoryStatus::Saved);
    assert_eq!(first.updates[1].status, MemoryStatus::Failed);
    let undo = MemoryAction::Undo {
        id: first.updates[0].id.clone(),
    };
    let retry = MemoryAction::Retry {
        id: first.updates[1].id.clone(),
    };
    session.manage_memory("undo", "main", undo).await.unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
    // The target file changed after the failed publication. A retry should
    // preserve the other decision and offer only the exact failed edit.
    let repaired = "## Reports\n- Keep benchmark results raw.\n";
    std::fs::write(&path, repaired).unwrap();
    session.manage_memory("retry", "main", retry).await.unwrap();
    let pending = settled(&session, "main").await;
    assert!(f.calls.try_recv().is_err());
    assert_eq!(pending.updates.len(), 2);
    assert_eq!(pending.updates[0].status, MemoryStatus::Undone);
    assert_eq!(pending.updates[1].status, MemoryStatus::Suggested);
    assert_eq!(pending.updates[1].change, first.updates[1].change);
    session
        .manage_memory(
            "confirm",
            "main",
            MemoryAction::Accept {
                id: first.updates[1].id.clone(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        format!("{repaired}- {OTHER}\n")
    );
    session.close().await.unwrap();
}
