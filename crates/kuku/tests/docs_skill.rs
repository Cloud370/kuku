mod common;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kuku::event::{EventPayload, EventStore, ModelStopReason};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{
    AdapterFuture, AgentConfig, AgentSnapshot, AgentStatus, Input, ModelAdapter, ModelEvent,
    ModelRequest, ModelStream, Session, SessionOptions,
};
use serde_json::{Value, json};

#[path = "docs_skill/lifecycle.rs"]
mod lifecycle;

const NAME: &str = "kuku-docs";
const TOOL: &str = "read_file";
const SKILL_BODY: &str = "Use the bundled docs for this build";
const INDEX: &str = "references/docs/en/index.md";

#[derive(Debug)]
enum Reply {
    Text,
    Hold(
        tokio::sync::oneshot::Sender<()>,
        tokio::sync::oneshot::Receiver<()>,
    ),
    Call(&'static str, &'static str, Value),
    Batch(Vec<(&'static str, &'static str, Value)>),
}

#[derive(Debug)]
struct Model {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<(Value, bool)>>,
    cache_root: PathBuf,
}

impl Model {
    fn new(data: &Path, replies: impl IntoIterator<Item = Reply>) -> Arc<Self> {
        Arc::new(Self {
            cache_root: data.join("skill-resources").join(NAME),
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Mutex::default(),
        })
    }

    fn skill_dir(&self) -> PathBuf {
        std::fs::read_dir(&self.cache_root)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.join("SKILL.md").is_file())
            .expect("the real Skill directory is ready before the first model request")
    }

    fn extracted(&self) -> bool {
        std::fs::read_dir(&self.cache_root)
            .ok()
            .into_iter()
            .flatten()
            .any(|entry| {
                let entry = entry.unwrap();
                entry.file_name().len() == 64 && entry.file_type().unwrap().is_dir()
            })
    }
}

impl ModelAdapter for Model {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            self.requests
                .lock()
                .unwrap()
                .push((request.body, self.extracted()));
            let reply = self
                .replies
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected request");
            let mut events = vec![ModelEvent::StreamStart {
                request_id: "docs-fixture".into(),
            }];
            let calls = match reply {
                Reply::Text => Vec::new(),
                Reply::Hold(started, resume) => {
                    started.send(()).expect("fixture is waiting");
                    resume.await.expect("fixture released the request");
                    Vec::new()
                }
                Reply::Call(id, name, args) => vec![(id, name, args)],
                Reply::Batch(calls) => calls,
            };
            let reason = if calls.is_empty() {
                events.push(ModelEvent::TextDelta {
                    text: "fixture reply".into(),
                });
                ModelStopReason::EndTurn
            } else {
                for (index, (id, name, mut args)) in (0_u64..).zip(calls) {
                    if let Some(path) = args["path"].as_str()
                        && path.starts_with("references/docs/")
                    {
                        args["path"] = json!(self.skill_dir().join(path));
                    }
                    events.extend([
                        ModelEvent::ToolCallStart {
                            index,
                            id: id.into(),
                            name: name.into(),
                        },
                        ModelEvent::ToolCallArgDelta {
                            index,
                            fragment: args.to_string(),
                        },
                        ModelEvent::ToolCallStop { index },
                    ]);
                }
                ModelStopReason::ToolUse
            };
            events.push(ModelEvent::StopReason { reason });
            events.push(ModelEvent::StreamEnd);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

#[derive(Debug, Default)]
struct Gate(Mutex<Vec<ToolAuthorization>>);

impl ToolAuthorizer for Gate {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        self.0.lock().unwrap().push(action.clone());
        Ok(match action.tool_call_id.as_str() {
            "denied" => AuthorizationDecision::Deny,
            "defer" => AuthorizationDecision::Defer,
            _ => AuthorizationDecision::Allow,
        })
    }
}

fn options(workspace: &Path, data: &Path, model: Arc<Model>, gate: Arc<Gate>) -> SessionOptions {
    let mut config = common::test_config();
    let model_config = common::set_test_model(&mut config, "openai", "docs-fixture");
    model_config.think = kuku::config::ThinkLevel::Off;
    model_config.max_output_tokens = Some(256);
    config.plugin.enabled = false;
    config.discovery.auto_discover = false;
    config.handoff.enabled = false;
    let mut options = SessionOptions::new(workspace, data, config);
    options.model_adapter = Some(model);
    options.authorizer = gate;
    options
}

async fn settled(session: &Session, status: AgentStatus) -> AgentSnapshot {
    let snapshot = tokio::time::timeout(Duration::from_secs(12), async {
        loop {
            let snapshot = session.agent("main").unwrap();
            if snapshot.status != AgentStatus::Running {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("docs Agent should settle");
    assert_eq!(snapshot.status, status, "{:?}", snapshot.last_error);
    snapshot
}

fn tool_result(session: &Session, id: &str) -> (String, String, Value) {
    let mut result = None;
    EventStore::visit_committed_before(session.events_path(), None, |event| {
        if let EventPayload::ToolResult {
            tool_call_id,
            status,
            model_content,
            structured,
            ..
        } = event.payload
            && tool_call_id == id
        {
            result = Some((status, model_content, structured.unwrap_or(Value::Null)));
        }
        Ok(result.is_none())
    })
    .unwrap();
    result.unwrap_or_else(|| panic!("missing result for {id}"))
}

#[tokio::test]
async fn loading_bundled_skill_repairs_references_but_browsing_does_not_scan_them() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let model = Model::new(
        data.path(),
        [
            Reply::Text,
            Reply::Call("browse", "list_skills", json!({})),
            Reply::Text,
            Reply::Text,
            Reply::Call("load", "use_skill", json!({"skill_name": NAME})),
            Reply::Text,
        ],
    );
    let session = Session::open(options(
        workspace.path(),
        data.path(),
        model.clone(),
        Arc::new(Gate::default()),
    ))
    .await
    .unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new(
            "publish",
            "main",
            "Publish the initial catalog.",
        ))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    let index = model.skill_dir().join(INDEX);
    let original = std::fs::read(&index).unwrap();
    let mut damaged = original.clone();
    damaged[0] ^= 1;
    std::fs::write(&index, &damaged).unwrap();

    session
        .send(Input::new(
            "browse",
            "main",
            "Browse Skills without loading one.",
        ))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    assert_eq!(tool_result(&session, "browse").0, "ok");
    assert_eq!(std::fs::read(&index).unwrap(), damaged);

    let mut selected = Input::new("explicit", "main", "Load these docs.");
    selected.bootstrap_skill = Some(NAME.into());
    session.send(selected).unwrap();
    settled(&session, AgentStatus::Idle).await;
    assert_eq!(std::fs::read(&index).unwrap(), original);

    std::fs::remove_file(&index).unwrap();
    session
        .send(Input::new(
            "use-tool",
            "main",
            "Read the bundled references.",
        ))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    assert_eq!(tool_result(&session, "load").0, "ok");
    assert_eq!(std::fs::read(&index).unwrap(), original);
    session.close().await.unwrap();
}

#[tokio::test]
async fn explicit_skill_admission_survives_reopening_a_waiting_turn() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let model = Model::new(
        data.path(),
        [
            Reply::Call("defer", TOOL, json!({"path": INDEX})),
            Reply::Text,
        ],
    );
    let mut options = options(
        workspace.path(),
        data.path(),
        model.clone(),
        Arc::new(Gate::default()),
    );
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let mut input = Input::new("explicit", "main", "Explain this version of kuku.");
    input.bootstrap_skill = Some(NAME.into());
    session.send(input).unwrap();
    let waiting = settled(&session, AgentStatus::Waiting).await;
    let permission = waiting.permission.unwrap();
    assert!(model.cache_root.is_dir());
    assert!(model.extracted());
    let original_directory = model.skill_dir().canonicalize().unwrap();
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();
    std::fs::remove_dir_all(&original_directory).unwrap();

    let session = Session::open(options).await.unwrap();
    session
        .reply_permission("approve", "main", &permission.id, true)
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    let (status, page, _) = tool_result(&session, "defer");
    assert_eq!(status, "ok");
    assert!(page.contains("kuku"), "{page}");
    assert_eq!(
        model.skill_dir().canonicalize().unwrap(),
        original_directory
    );
    let requests = model.requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 2);
    for (body, _) in &requests {
        assert_eq!(body.to_string().matches(SKILL_BODY).count(), 1);
    }
    assert!(requests[0].1);
    assert!(requests[1].1);
    session.close().await.unwrap();
}

#[tokio::test]
async fn configured_docs_skill_remains_loaded_while_the_body_is_in_context() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let model = Model::new(
        data.path(),
        [
            Reply::Text,
            Reply::Call("loaded-list", "list_skills", json!({})),
            Reply::Call("configured-read", TOOL, json!({"path": INDEX})),
            Reply::Text,
            Reply::Call("unloaded-list", "list_skills", json!({})),
            Reply::Call("builtin-reuse", "use_skill", json!({"skill_name":NAME})),
            Reply::Call("unloaded-read", TOOL, json!({"path": INDEX})),
            Reply::Text,
        ],
    );
    let mut settings = options(
        workspace.path(),
        data.path(),
        model.clone(),
        Arc::new(Gate::default()),
    );
    let session = Session::open(settings.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("ordinary", "main", "Say hello."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    settings.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let session = Session::open(settings).await.unwrap();
    session
        .configure_agent(
            "enable",
            "main",
            AgentConfig {
                bootstrap_skill: Some(NAME.into()),
                ..AgentConfig::default()
            },
        )
        .unwrap();
    session
        .send(Input::new("selected", "main", "How do I use this version?"))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    assert_eq!(tool_result(&session, "configured-read").0, "ok");
    assert_eq!(
        tool_result(&session, "loaded-list").2["skills"][0]["loaded"],
        true
    );

    session
        .configure_agent("disable", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("following", "main", "Say hello again."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    assert_eq!(
        tool_result(&session, "unloaded-list").2["skills"][0]["loaded"],
        true
    );
    assert_eq!(tool_result(&session, "unloaded-read").0, "ok");
    assert_eq!(tool_result(&session, "builtin-reuse").2["reused"], true);
    let requests = model.requests.lock().unwrap().clone();
    assert!(!requests[0].0.to_string().contains(SKILL_BODY));
    assert!(
        requests[1..]
            .iter()
            .all(|(body, _)| body.to_string().matches(SKILL_BODY).count() == 1)
    );
    let events = session.events(0, 512).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.payload.kind_name() == "runtime.skill_catalog")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event.payload, EventPayload::ContextSkills { .. }))
            .count(),
        3
    );
    assert!(events.iter().all(|record| {
        !matches!(&record.payload, EventPayload::Unknown(value) if value["kind"] == "runtime.context_segment"
            && value["prelude"].to_string().contains(SKILL_BODY))
    }));
    session.close().await.unwrap();
}

#[tokio::test]
async fn first_request_keeps_one_hundred_descriptions_that_fit() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path().join(".fixture");
    let description = "短句帮助索引。".repeat(10);
    for index in 0..100 {
        let name = format!("entire-{index:03}");
        let dir = root.join("skills").join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n---\nDo not preload these instructions.\n"),
        )
        .unwrap();
    }
    let model = Model::new(data.path(), [Reply::Text]);
    let mut options = options(
        workspace.path(),
        data.path(),
        model.clone(),
        Arc::new(Gate::default()),
    );
    options.config.discovery.extra_project_paths = vec![root];
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("first", "main", "First request."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();
    let wire = model.requests.lock().unwrap()[0].0.to_string();
    assert!(wire.contains("Complete Skill catalog: 101 names."));
    assert!(!wire.contains("descriptions were shortened"));
    for index in 0..100 {
        assert!(wire.contains(&format!("entire-{index:03} — {description}")));
    }
    assert!(!wire.contains("Do not preload these instructions."));
}

#[tokio::test]
async fn a_large_skill_retries_the_same_revision_in_full_and_reuses_it_after_reopen() {
    const TARGET: &str = "large-skill";
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path().join(".kuku");
    let dir = root.join("skills").join(TARGET);
    std::fs::create_dir_all(&dir).unwrap();
    let body = format!("START_MARKER {} END_MARKER", "读".repeat(32_000));
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {TARGET}\ndescription: Test full admission.\n---\n{body}"),
    )
    .unwrap();
    let load = |id| Reply::Call(id, "use_skill", json!({"skill_name":TARGET}));
    let model = Model::new(
        data.path(),
        [
            Reply::Batch(vec![
                ("crowded", "use_skill", json!({"skill_name":TARGET})),
                ("other", "list_skills", json!({})),
            ]),
            load("single"),
            load("repeat"),
            Reply::Call("check", "search_skills", json!({"query":TARGET})),
            Reply::Text,
            load("reopen"),
            Reply::Text,
        ],
    );
    let mut settings = options(
        workspace.path(),
        data.path(),
        model.clone(),
        Arc::new(Gate::default()),
    );
    settings.config.discovery.extra_project_paths = vec![root];
    settings
        .config
        .models
        .get_mut(&settings.config.default_model)
        .unwrap()
        .context_window = Some(262_144);
    let session = Session::open(settings.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("first", "main", "Load project instructions."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    let (_, _, crowded) = tool_result(&session, "crowded");
    let (_, full, single) = tool_result(&session, "single");
    assert!(crowded.get("loaded").is_none());
    assert_eq!(crowded["revision"], single["revision"]);
    assert_eq!(single["reused"], false);
    assert!(full.contains(&body));
    assert_eq!(tool_result(&session, "repeat").2["reused"], true);
    let hit = &tool_result(&session, "check").2["skills"][0];
    assert_eq!(hit["name"], TARGET);
    assert_eq!(hit["loaded"], true);
    settings.session_id = Some(session.id().into());
    session.close().await.unwrap();
    let reopened = Session::open(settings).await.unwrap();
    reopened
        .send(Input::new("next", "main", "Confirm reuse."))
        .unwrap();
    settled(&reopened, AgentStatus::Idle).await;
    assert_eq!(tool_result(&reopened, "reopen").2["reused"], true);
    reopened.close().await.unwrap();

    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 7);
    let batch = requests[1].0.to_string();
    assert!(batch.contains("Skill not loaded") && batch.contains("use_skill alone"));
    assert!(!batch.contains("START_MARKER"));
    for (request, _) in &requests[2..] {
        let messages = request["messages"].as_array().unwrap();
        assert_eq!(
            messages
                .iter()
                .filter(|message| message["content"] == full)
                .count(),
            1
        );
        assert_eq!(request.to_string().matches("START_MARKER").count(), 1);
    }
}

#[tokio::test]
async fn thousand_plus_skills_are_discovered_on_demand_and_revision_reuse_survives() {
    const FILLER_SKILLS: usize = 1_200;
    const TARGET: &str = "zz-project-fixture";
    const FIRST_REVISION: &str = "unique project revision AAA with catalogneedle-aaa";
    const NEXT_REVISION: &str = "unique project revision BBB with catalogneedle-bbb";
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path().join(".kuku/skills");
    let write_skill = |name: &str, body: &str| {
        let path = root.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(
            path.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: A detailed fixture description. This Skill controls a synthetic revision for the catalog budget and discovery contract.\n---\n{body}"),
        )
        .unwrap();
    };
    let filler_body = "bystander-body-mark ".repeat(120);
    for index in 0..FILLER_SKILLS {
        write_skill(&format!("other-{index:04}"), &filler_body);
    }
    let load = |id| Reply::Call(id, "use_skill", json!({"skill_name":TARGET}));
    let set_modified = |modified| {
        std::fs::OpenOptions::new()
            .write(true)
            .open(root.join(TARGET).join("SKILL.md"))
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(modified))
            .unwrap();
    };
    write_skill(TARGET, FIRST_REVISION);
    set_modified(std::time::UNIX_EPOCH + Duration::from_secs(86_400));
    let model = Model::new(
        data.path(),
        [
            Reply::Batch(vec![
                ("front-page", "list_skills", json!({})),
                ("tail-page", "list_skills", json!({"offset": FILLER_SKILLS})),
                (
                    "search-first",
                    "search_skills",
                    json!({"query": "catalogneedle-aaa"}),
                ),
            ]),
            load("project-first"),
            load("project-repeat"),
            Reply::Text,
            Reply::Call(
                "search-next",
                "search_skills",
                json!({"query": "catalogneedle-bbb"}),
            ),
            load("project-next"),
            Reply::Text,
            Reply::Call("sort-only", "list_skills", json!({})),
            Reply::Text,
        ],
    );
    let mut options = options(
        workspace.path(),
        data.path(),
        model.clone(),
        Arc::new(Gate::default()),
    );
    options.config.discovery.extra_project_paths = vec![workspace.path().join(".kuku")];
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("first", "main", "Read project fixture."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    let (_, _, first_page) = tool_result(&session, "front-page");
    assert_eq!(first_page["total"], FILLER_SKILLS + 2);
    assert_eq!(first_page["skills"].as_array().unwrap().len(), 20);
    assert!(
        first_page["skills"]
            .as_array()
            .unwrap()
            .iter()
            .all(|skill| skill["name"] != TARGET)
    );
    let (_, _, last_page) = tool_result(&session, "tail-page");
    assert_eq!(last_page["skills"].as_array().unwrap().len(), 2);
    assert_eq!(last_page["skills"][0]["name"], TARGET);
    let (_, _, first_hit) = tool_result(&session, "search-first");
    assert_eq!(first_hit["total"], 1);
    assert_eq!(first_hit["skills"][0]["name"], TARGET);
    assert_eq!(first_hit["skills"][0]["loaded"], false);
    assert_eq!(tool_result(&session, "project-repeat").2["reused"], true);
    write_skill(TARGET, NEXT_REVISION);
    write_skill(
        "added-catalog-skill",
        "A new Skill unrelated to the target.",
    );
    std::fs::remove_file(root.join("other-0001").join("SKILL.md")).unwrap();
    session
        .send(Input::new(
            "second",
            "main",
            "Read updated project fixture.",
        ))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    let (_, _, next_hit) = tool_result(&session, "search-next");
    assert_eq!(next_hit["total"], 1);
    assert_eq!(next_hit["skills"][0]["name"], TARGET);
    assert_eq!(next_hit["skills"][0]["loaded"], false);
    assert_eq!(tool_result(&session, "project-next").2["reused"], false);
    set_modified(std::time::SystemTime::now() + Duration::from_secs(86_400));
    session
        .send(Input::new("sort-only", "main", "List the latest Skills."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    assert_eq!(
        tool_result(&session, "sort-only").2["skills"][0]["name"],
        TARGET
    );
    {
        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 9);
        for pair in requests.windows(2) {
            let [previous, next] = pair else {
                unreachable!()
            };
            assert!(
                next.0["messages"]
                    .as_array()
                    .unwrap()
                    .starts_with(previous.0["messages"].as_array().unwrap())
            );
        }
        let initial = requests[0].0.to_string();
        assert!(initial.contains("Complete Skill catalog: 1202 names."));
        assert!(initial.contains("descriptions were shortened"));
        assert!(initial.contains(TARGET));
        assert!(initial.find("other-1199").unwrap() < initial.find(TARGET).unwrap());
        for index in 0..FILLER_SKILLS {
            assert!(initial.contains(&format!("other-{index:04} — ")));
        }
        assert!(!initial.contains("<kuku_skill_changes>"));
        for (body, _) in &requests[4..] {
            let wire = body.to_string();
            assert_eq!(wire.matches("<kuku_skill_changes>").count(), 1);
            assert!(wire.contains("Added: added-catalog-skill"));
            assert!(wire.contains("Updated: zz-project-fixture (new revision)"));
            assert!(!wire.contains("Updated: kuku-docs"));
            assert!(wire.contains("Removed: other-0001"));
        }
        assert!(
            requests
                .iter()
                .all(|(body, _)| !body.to_string().contains("bystander-body-mark"))
        );
        assert_eq!(requests[3].0.to_string().matches(FIRST_REVISION).count(), 1);
        assert!(!requests[4].0.to_string().contains(NEXT_REVISION));
        assert_eq!(requests[6].0.to_string().matches(NEXT_REVISION).count(), 1);
    }
    let records = EventStore::replay(session.events_path()).unwrap();
    assert!(
        !serde_json::to_string(&records)
            .unwrap()
            .contains("bystander-body-mark")
    );
    let refs: Vec<_> = records
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ContextSkills { catalog_id, .. } => Some(catalog_id),
            _ => None,
        })
        .collect();
    assert_eq!(refs.len(), 3);
    assert!(refs.iter().all(|value| value.len() == 64));
    assert_ne!(refs[0], refs[1]);
    assert_ne!(refs[1], refs[2]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn local_rules_and_shadowed_definitions_preserve_the_request_prefix_on_reopen() {
    use std::fs;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let other = workspace.path().join(".unknown-editor");
    let native = workspace.path().join(".kuku");
    let write_skill = |parent: &Path, label: &str| {
        let dir = parent.join("skills/project-task");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!("---\ndescription: {label}\n---\nUNREQUESTED_BODY"),
        )
        .unwrap();
    };
    write_skill(&native, "PROJECT_REVISION_ONE");
    write_skill(data.path(), "PERSONAL_REVISION");
    write_skill(&other, "FOREIGN_REVISION");
    fs::create_dir_all(data.path().join("agents")).unwrap();
    fs::write(
        data.path().join("agents/reader.md"),
        "---\ntools: [read_file, use_skill]\n---\nPERSONAL_PRESET",
    )
    .unwrap();
    fs::create_dir_all(other.join("agents")).unwrap();
    fs::write(other.join("AGENTS.md"), "EDITOR_LOCAL_RULE").unwrap();
    fs::write(other.join("agents/AGENTS.md"), "PRESET_LOCAL_RULE").unwrap();
    fs::write(
        other.join("agents/reader.md"),
        "---\ntools: Bad\n---\nUNRELATED",
    )
    .unwrap();
    fs::write(other.join("agents/example.md"), "READ_PAYLOAD").unwrap();

    let model = Model::new(
        data.path(),
        [
            Reply::Call(
                "open",
                "read_file",
                json!({"path":".unknown-editor/agents/example.md"}),
            ),
            Reply::Text,
            Reply::Text,
            Reply::Text,
        ],
    );
    let mut settings = options(
        workspace.path(),
        data.path(),
        model.clone(),
        Arc::new(Gate::default()),
    );
    settings.config.discovery.extra_project_paths = vec![other.clone()];
    let session = Session::open(settings.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                preset: Some("reader".into()),
                ..Default::default()
            },
        )
        .unwrap();
    session
        .send(Input::new("first", "main", "Inspect example."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    settings.session_id = Some(session.id().into());
    session.close().await.unwrap();

    write_skill(&other, "FOREIGN_REVISION_CHANGED");
    fs::write(other.join("agents/reader.md"), "UNRELATED").unwrap();
    let session = Session::open(settings).await.unwrap();
    session
        .send(Input::new("second", "main", "Continue."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    write_skill(&native, "PROJECT_REVISION_TWO");
    session
        .send(Input::new("third", "main", "Continue again."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();

    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    for pair in requests.windows(2) {
        common::assert_wire_prefix(&pair[0].0, &pair[1].0);
    }
    let first = requests[0].0.to_string();
    assert!(first.contains("PERSONAL_PRESET") && first.contains("PROJECT_REVISION_ONE"));
    assert!(!first.contains("_LOCAL_RULE"));
    let after_read = requests[1].0.to_string();
    let reopened = requests[2].0.to_string();
    assert!(after_read.contains("READ_PAYLOAD"));
    for marker in ["EDITOR_LOCAL_RULE", "PRESET_LOCAL_RULE"] {
        assert_eq!(after_read.matches(marker).count(), 1);
        assert_eq!(reopened.matches(marker).count(), 1);
    }
    assert!(!reopened.contains("<kuku_skill_changes>"));
    let updated = requests[3].0.to_string();
    assert_eq!(updated.matches("<kuku_skill_changes>").count(), 1);
    assert!(updated.contains("PROJECT_REVISION_TWO"));
    for hidden in [
        "UNREQUESTED_BODY",
        "UNRELATED",
        "PERSONAL_REVISION",
        "FOREIGN_REVISION",
    ] {
        assert!(!updated.contains(hidden), "{hidden}");
    }
}

fn relocation_fixture(
    workspace: &Path,
    data: &Path,
    requests: usize,
) -> (SessionOptions, Arc<Model>, PathBuf, PathBuf) {
    let first_root = workspace.join(".first");
    let second_root = workspace.join(".second");
    let skill = first_root.join("skills/relocated");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::create_dir_all(second_root.join("skills")).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: relocated\ndescription: Relocation fixture.\n---\nUse the files beside this Skill.\n",
    )
    .unwrap();
    let model = Model::new(data, (0..requests).map(|_| Reply::Text));
    let mut options = options(workspace, data, model.clone(), Arc::new(Gate::default()));
    options.config.discovery.extra_project_paths = vec![first_root, second_root.clone()];
    (options, model, skill, second_root.join("skills/relocated"))
}

async fn catalog_turn(session: &Session, id: &str, text: impl Into<String>) -> u64 {
    session.send(Input::new(id, "main", text)).unwrap();
    settled(session, AgentStatus::Idle).await.turn.unwrap()
}

fn catalog_updates(session: &Session, expected: &[&str]) -> Vec<(String, u64)> {
    session
        .events(0, 256)
        .unwrap()
        .into_iter()
        .filter_map(|e| match e.payload {
            EventPayload::Unknown(v) if v["catalog_changes"].is_array() => {
                assert_eq!(v["catalog_changes"], json!(expected));
                Some((
                    v["kind"].as_str().unwrap().to_owned(),
                    v["turn"].as_u64().unwrap(),
                ))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn catalog_announces_a_relocated_skill_without_changing_the_frozen_prefix() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut options, model, skill, destination) =
        relocation_fixture(workspace.path(), data.path(), 4);
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    catalog_turn(&session, "first", "First request.").await;
    std::fs::rename(skill, destination).unwrap();
    let changed = catalog_turn(&session, "second", "Second request.").await;
    session.compact_command("compact", "main").unwrap();
    assert_eq!(settled(&session, AgentStatus::Idle).await.last_error, None);
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    // The checkpoint drops the delta. Restoring it on reopen is not a second change.
    let session = Session::open(options).await.unwrap();
    catalog_turn(&session, "third", "Continue.").await;
    assert_eq!(
        catalog_updates(&session, &["skills"]),
        [("runtime.step_prepared".to_owned(), changed)]
    );
    session.close().await.unwrap();

    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 4);
    let first = requests[0].0["messages"].as_array().unwrap();
    let second = requests[1].0["messages"].as_array().unwrap();
    assert!(second.starts_with(first));
    for index in [1, 3] {
        let wire = requests[index].0.to_string();
        assert_eq!(wire.matches("<kuku_skill_catalog>").count(), 1);
        assert_eq!(wire.matches("<kuku_skill_changes>").count(), 1);
        assert!(wire.contains("Updated: relocated (new revision)"));
        assert_eq!(wire.matches("Relocation fixture.").count(), 1);
    }
}

#[tokio::test]
async fn catalog_rebuild_announces_only_actual_skill_revisions() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut options, model, skill, destination) =
        relocation_fixture(workspace.path(), data.path(), 3);
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    catalog_turn(&session, "first", "First request.").await;
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    std::fs::rename(skill, destination).unwrap();
    let session = Session::open(options).await.unwrap();
    session
        .configure_agent(
            "shrink",
            "main",
            AgentConfig {
                tools: Some(vec!["list_skills".into(), "use_skill".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let changed = catalog_turn(&session, "move", "Rebuild.").await;
    session
        .configure_agent("expand", "main", AgentConfig::default())
        .unwrap();
    catalog_turn(&session, "same", "Rebuild again.").await;
    assert_eq!(
        catalog_updates(&session, &["skills"]),
        [("runtime.step_prepared".to_owned(), changed)]
    );
    session.close().await.unwrap();

    let requests = model.requests.lock().unwrap();
    assert_ne!(requests[0].0["tools"], requests[1].0["tools"]);
    assert_ne!(requests[1].0["tools"], requests[2].0["tools"]);
    for (body, _) in &requests[1..] {
        let wire = body.to_string();
        assert_eq!(wire.matches("Relocation fixture.").count(), 1);
        assert_eq!(wire.matches("<kuku_skill_catalog>").count(), 1);
        assert!(!wire.contains("<kuku_skill_changes>"));
    }
}

#[tokio::test]
async fn rebuilding_the_catalog_marks_loaded_skill_instructions_outdated_once() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (options, model, skill, _) = relocation_fixture(workspace.path(), data.path(), 3);
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let mut first = Input::new("first", "main", "Load the Skill.");
    first.bootstrap_skill = Some("relocated".into());
    session.send(first).unwrap();
    settled(&session, AgentStatus::Idle).await;

    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: relocated\ndescription: Relocation fixture.\n---\nNEW_PRIVATE_BODY\n",
    )
    .unwrap();
    session
        .configure_agent(
            "rebuild",
            "main",
            AgentConfig {
                tools: Some(vec!["list_skills".into(), "use_skill".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let changed = catalog_turn(&session, "changed", "Continue with the new revision.").await;
    catalog_turn(&session, "same", "Continue.").await;
    assert_eq!(
        catalog_updates(&session, &["skills"]),
        [("runtime.step_prepared".to_owned(), changed)]
    );
    session.close().await.unwrap();

    let requests = model.requests.lock().unwrap();
    let revised = &requests[1].0;
    common::assert_wire_prefix(revised, &requests[2].0);
    let wire = revised["messages"].to_string();
    let old = wire.find("Use the files beside this Skill.").unwrap();
    let update = wire.find("Updated: relocated (new revision)").unwrap();
    assert!(old < update && update < wire.find("Continue with the new revision.").unwrap());
    assert_eq!(wire.matches("Relocation fixture.").count(), 1);
    assert!(!wire.contains("NEW_PRIVATE_BODY"));
    assert_eq!(
        requests[2]
            .0
            .to_string()
            .matches("Updated: relocated")
            .count(),
        1
    );
}

#[derive(Debug)]
struct DirectoryTool(&'static str);

impl kuku::ToolAdapter for DirectoryTool {
    fn definition(&self) -> kuku::ToolSpec {
        kuku::ToolSpec::new(
            "lookup",
            self.0,
            json!({"type":"object"}),
            kuku::ToolAccess::Read,
        )
        .mcp("fixture", "lookup", "test")
    }

    fn execute(
        &self,
        _: ToolAuthorization,
        _: kuku::ToolCancellation,
    ) -> AdapterFuture<'_, kuku::ToolOutput> {
        panic!("directory discovery must not execute the tool")
    }
}

#[tokio::test]
async fn manual_compaction_defers_catalog_changes_and_undo_preserves_their_confirmation() {
    for return_to_original in [false, true] {
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (mut options, model, skill, destination) =
            relocation_fixture(workspace.path(), data.path(), 5);
        options
            .tools
            .push(Arc::new(DirectoryTool("TOOL_REVISION_A")));
        let session = Session::open(options.clone()).await.unwrap();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        catalog_turn(&session, "first", "Previous detail. ".repeat(256)).await;
        options.session_id = Some(session.id().into());
        session.close().await.unwrap();

        // Both catalogs changed while idle. The summary still belongs to the
        // old Turn and the next task request must announce them together.
        std::fs::rename(&skill, &destination).unwrap();
        options.tools[0] = Arc::new(DirectoryTool("TOOL_REVISION_B"));
        let session = Session::open(options.clone()).await.unwrap();
        session.compact_command("compact", "main").unwrap();
        assert_eq!(settled(&session, AgentStatus::Idle).await.last_error, None);
        let changed = catalog_turn(&session, "changed", "First after checkpoint.").await;
        session.restore_context_command("undo", "main").unwrap();
        session.close().await.unwrap();

        // Undo selects A's prefix while B remains the last confirmed catalog.
        if return_to_original {
            std::fs::rename(destination, skill).unwrap();
            options.tools[0] = Arc::new(DirectoryTool("TOOL_REVISION_A"));
        }
        let session = Session::open(options).await.unwrap();
        let restored = catalog_turn(&session, "restored", "Continue after undo.").await;
        catalog_turn(&session, "same", "Continue.").await;
        let mut expected = vec![("runtime.step_prepared".to_owned(), changed)];
        if return_to_original {
            expected.push(("runtime.step_prepared".to_owned(), restored));
        }
        assert_eq!(catalog_updates(&session, &["tools", "skills"]), expected);
        session.close().await.unwrap();

        let requests = model.requests.lock().unwrap();
        assert_eq!(requests.len(), 5);
        let summary = requests[1].0["messages"].to_string();
        assert!(summary.contains("TOOL_REVISION_A") && !summary.contains("TOOL_REVISION_B"));
        let after = requests[2].0["messages"].to_string();
        assert!(after.contains("TOOL_REVISION_A") && after.contains("TOOL_REVISION_B"));
        common::assert_wire_prefix(&requests[0].0, &requests[3].0);
        common::assert_wire_prefix(&requests[3].0, &requests[4].0);
        let wire = requests[4].0["messages"].to_string();
        assert_eq!(wire.matches("TOOL_REVISION_A").count(), 1);
        assert_eq!(
            wire.matches("TOOL_REVISION_B").count(),
            usize::from(!return_to_original)
        );
    }
}

#[tokio::test]
async fn automatic_checkpoint_confirms_the_skill_update_once_before_the_replacement_step() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut options, model, skill, destination) =
        relocation_fixture(workspace.path(), data.path(), 5);
    options.config.handoff.enabled = true;
    options.limits.max_request_bytes = Some(64 * 1024);
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec!["list_skills".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    catalog_turn(&session, "first", "First request.").await;
    std::fs::rename(skill, &destination).unwrap();
    let moved = catalog_turn(&session, "move", "a".repeat(36 * 1024)).await;

    // The new delta depends on an earlier one that the checkpoint will remove.
    std::fs::write(
        destination.join("SKILL.md"),
        "---\nname: relocated\ndescription: Revised description.\n---\nRevised instructions.\n",
    )
    .unwrap();
    let revised = catalog_turn(&session, "update", "b".repeat(36 * 1024)).await;
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let session = Session::open(options).await.unwrap();
    catalog_turn(&session, "same", "Continue.").await;
    assert_eq!(
        catalog_updates(&session, &["skills"]),
        [
            ("runtime.step_prepared".to_owned(), moved),
            ("runtime.compaction_finished".to_owned(), revised),
        ]
    );
    session.close().await.unwrap();
    let requests = model.requests.lock().unwrap();
    assert_eq!(requests.len(), 5);
    let replacement = &requests[3].0["messages"];
    assert!(
        requests[4].0["messages"]
            .as_array()
            .unwrap()
            .starts_with(replacement.as_array().unwrap())
    );
    let wire = replacement.to_string();
    assert_eq!(wire.matches("Revised description.").count(), 1);
    assert_eq!(wire.matches("<kuku_skill_catalog>").count(), 1);
    assert_eq!(wire.matches("<kuku_skill_changes>").count(), 1);
    assert!(!wire.contains("Revised instructions."));
}

#[tokio::test]
async fn a_skill_disabled_successor_drops_catalog_notices_after_reopening() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let root = workspace.path().join(".fixture");
    let model = Model::new(
        data.path(),
        [Reply::Text, Reply::Text, Reply::Text, Reply::Text],
    );
    let mut options = options(
        workspace.path(),
        data.path(),
        model.clone(),
        Arc::new(Gate::default()),
    );
    options.config.discovery.extra_project_paths = vec![root.clone()];
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("first", "main", "Initial request."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    let skill = root.join("skills/late-skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: late-skill\ndescription: Late arrival.\n---\nA new Skill.\n",
    )
    .unwrap();
    session
        .send(Input::new("addition", "main", "Request after addition."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let session = Session::open(options).await.unwrap();
    session
        .configure_agent(
            "disable",
            "main",
            AgentConfig {
                no_skills: true,
                ..AgentConfig::default()
            },
        )
        .unwrap();
    session
        .send(Input::new("disabled", "main", "Request without Skills."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    session
        .configure_agent("enable", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("enabled", "main", "Request with Skills again."))
        .unwrap();
    settled(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();

    let requests = model.requests.lock().unwrap();
    assert!(requests[1].0.to_string().contains("Added: late-skill"));
    let disabled = requests[2].0.to_string();
    assert!(disabled.contains("Initial request.") && disabled.contains("Request after addition."));
    assert!(!disabled.contains("<kuku_skill_catalog>"));
    assert!(!disabled.contains("<kuku_skill_changes>"));
    let enabled = requests[3].0.to_string();
    assert_eq!(enabled.matches("<kuku_skill_catalog>").count(), 1);
    assert!(enabled.contains("late-skill — Late arrival."));
    assert!(!enabled.contains("<kuku_skill_changes>"));
}
