//! File observations must follow the exact task requests retained by one Agent.

mod common;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use kuku::event::{EventPayload, EventStore, ModelStopReason, StoredEvent};
use kuku::{
    AdapterFuture, AgentConfig, AgentStatus, Input, ModelAdapter, ModelEvent, ModelRequest,
    ModelStream, NamedValueSource, Session, SessionOptions,
};
use serde_json::{Value, json};

type Call = (&'static str, &'static str, Value);

#[derive(Debug, Default)]
struct Model {
    calls: Mutex<VecDeque<Vec<Call>>>,
    requests: Mutex<Vec<Value>>,
}

impl ModelAdapter for Model {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            self.requests.lock().unwrap().push(request.body);
            let mut events = vec![ModelEvent::StreamStart {
                request_id: request.request_id,
            }];
            let reason = if let Some(batch) = self.calls.lock().unwrap().pop_front() {
                for (index, (id, name, args)) in (0..).zip(batch) {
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
            } else {
                events.push(ModelEvent::TextDelta {
                    text: "Done.".into(),
                });
                ModelStopReason::EndTurn
            };
            events.extend([ModelEvent::StopReason { reason }, ModelEvent::StreamEnd]);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

impl Model {
    async fn turn(&self, session: &Session, id: &str, calls: impl IntoIterator<Item = Call>) {
        self.calls
            .lock()
            .unwrap()
            .extend(calls.into_iter().map(|call| vec![call]));
        session.send(Input::new(id, "main", id)).unwrap();
        let agent = session.wait_for_agent("main").await.unwrap();
        assert_eq!(AgentStatus::Idle, agent.status, "{:?}", agent.last_error);
        assert!(self.calls.lock().unwrap().is_empty());
    }
}

fn read(id: &'static str, path: &str) -> Call {
    (id, "read_file", json!({"path":path}))
}

fn overwrite(id: &'static str, path: &str) -> Call {
    (id, "write_file", json!({"path":path,"content":id}))
}

fn facts<'a>(events: &'a [StoredEvent], id: &str) -> &'a Value {
    events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                structured: Some(value),
                ..
            } if tool_call_id == id => {
                assert!(value.get("context_visible").is_none());
                Some(value)
            }
            _ => None,
        })
        .expect("recorded tool facts")
}

async fn open(root: &tempfile::TempDir, model: Arc<Model>, budget: usize) -> Session {
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some("file-visibility".into());
    options.model_adapter = Some(model);
    options.limits.max_batch_evidence_bytes = budget;
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
}

#[tokio::test]
async fn large_file_batches_fit_first_admission_and_replay_the_same_view_after_reopen() {
    // Eight full pages fit selection alone, but not with their admission.
    // Nine pages cross the same limit before the first admission can run.
    let ids = ["r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9"];
    for count in [8, 9] {
        let root = tempfile::tempdir().unwrap();
        let model = Arc::new(Model::default());
        let mut config = common::test_config();
        common::set_test_model(&mut config, "openai", "fixture").think =
            kuku::config::ThinkLevel::Off;
        let mut options = SessionOptions::new(root.path(), root.path().join("data"), config);
        options.session_id = Some("large-batch".into());
        options.model_adapter = Some(model.clone());
        options.limits.max_request_bytes = Some(64 * 1024);
        options.limits.max_batch_evidence_bytes = 32 * 1024;
        let batch = ids[..count]
            .iter()
            .map(|&id| {
                std::fs::write(root.path().join(id), "x".repeat(30_000)).unwrap();
                (id, "read_file", json!({"path":id,"start_line":1,"limit":1}))
            })
            .collect();
        model.calls.lock().unwrap().push_back(batch);
        let session = Session::open(options.clone()).await.unwrap();
        session
            .create_agent(
                "create",
                "main",
                AgentConfig {
                    tools: Some(vec!["read_file".into()]),
                    no_skills: true,
                    ..Default::default()
                },
            )
            .unwrap();
        model.turn(&session, "inspect", []).await;
        model.turn(&session, "hot", []).await;
        let events = EventStore::replay(session.events_path()).unwrap();
        assert_eq!(
            count,
            events
                .iter()
                .filter(|event| matches!(&event.payload,
                    EventPayload::ToolResult { status, model_content, truncated: false, .. }
                        if status == "ok" && model_content.len() >= 30_000
                ))
                .count()
        );
        session.close().await.unwrap();
        drop(session);

        options.limits.max_batch_evidence_bytes = 1024;
        let reopened = Session::open(options).await.unwrap();
        model.turn(&reopened, "cold", []).await;
        reopened.close().await.unwrap();
        let requests = model.requests.lock().unwrap();
        let [initial, first, hot, cold] = requests.as_slice() else {
            panic!(
                "unexpected model request count {} for {count} reads",
                requests.len()
            );
        };
        let messages = first["messages"].as_array().unwrap();
        assert!(messages.starts_with(initial["messages"].as_array().unwrap()));
        assert!(hot["messages"].as_array().unwrap().starts_with(messages));
        assert!(
            cold["messages"]
                .as_array()
                .unwrap()
                .starts_with(hot["messages"].as_array().unwrap())
        );
        let results: Vec<_> = messages
            .iter()
            .filter(|message| message["role"] == "tool")
            .collect();
        assert_eq!(results.len(), count);
        let mut bytes = 0;
        for (result, id) in results.iter().zip(ids) {
            assert_eq!(result["tool_call_id"], id);
            let text = result["content"].as_str().unwrap();
            assert!(text.contains("tool.result") && text.contains(id));
            bytes += text.len();
        }
        assert!(bytes <= 32 * 1024);
        if count == 8 {
            assert!(
                bytes > 30_000,
                "a fitting first view should retain its available evidence"
            );
        }
    }
}

#[tokio::test]
async fn reopening_and_rewinding_keep_only_the_surviving_reads() {
    let root = tempfile::tempdir().unwrap();
    for name in ["keep.txt", "hide.txt"] {
        std::fs::write(root.path().join(name), "identical text").unwrap();
    }
    let model = Arc::new(Model::default());
    let session = open(&root, model.clone(), 4096).await;
    model
        .turn(
            &session,
            "keep",
            [read("first", "keep.txt"), read("hot", "keep.txt")],
        )
        .await;
    model
        .turn(&session, "hide", [read("hidden", "hide.txt")])
        .await;
    let target = EventStore::replay(session.events_path())
        .unwrap()
        .into_iter()
        .find_map(|event| {
            matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "hide")
                .then_some(event.id)
        })
        .unwrap();
    session.close().await.unwrap();
    let session = open(&root, model.clone(), 4096).await;
    session
        .rewind_message("rewind", "main", target, "hide", false)
        .unwrap();
    model
        .turn(
            &session,
            "check",
            [
                overwrite("denied", "hide.txt"),
                read("fresh", "hide.txt"),
                read("cold", "keep.txt"),
            ],
        )
        .await;
    let events = EventStore::replay(session.events_path()).unwrap();
    for id in ["hot", "cold"] {
        assert_eq!(true, facts(&events, id)["cached"]);
        assert_eq!(
            facts(&events, "first")["read_event_id"],
            facts(&events, id)["prior_read_event_id"]
        );
    }
    assert_eq!(
        "full_snapshot_required",
        facts(&events, "denied")["reason_code"]
    );
    assert_eq!(false, facts(&events, "fresh")["cached"]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn clipped_and_script_reads_cannot_supply_an_overwrite_or_suppress_a_new_read() {
    let root = tempfile::tempdir().unwrap();
    let text = "a line with enough text to exceed the batch budget\n".repeat(48);
    std::fs::write(root.path().join("large.txt"), &text).unwrap();
    std::fs::write(root.path().join("script.txt"), "local").unwrap();
    let model = Arc::new(Model::default());
    let session = open(&root, model.clone(), 1024).await;
    model
        .turn(
            &session,
            "small-budget",
            [
                read("clipped", "large.txt"),
                overwrite("clipped-write", "large.txt"),
                (
                    "script",
                    "run_js",
                    json!({"code":"await tools.read_file({path:'script.txt'}); return true;"}),
                ),
                overwrite("script-write", "script.txt"),
                read("again", "large.txt"),
            ],
        )
        .await;
    session.close().await.unwrap();
    let session = open(&root, model.clone(), 8192).await;
    model
        .turn(
            &session,
            "larger-budget",
            [
                overwrite("still-clipped", "large.txt"),
                read("entire", "large.txt"),
                read("reuse", "large.txt"),
            ],
        )
        .await;
    let events = EventStore::replay(session.events_path()).unwrap();
    assert_eq!(true, facts(&events, "script")["value"]);
    for id in ["clipped-write", "script-write", "still-clipped"] {
        assert_eq!("full_snapshot_required", facts(&events, id)["reason_code"]);
    }
    for id in ["clipped", "again", "entire"] {
        assert_eq!(false, facts(&events, id)["cached"]);
        assert_eq!(true, facts(&events, id)["is_full_file_snapshot"]);
    }
    assert_eq!(
        facts(&events, "entire")["read_event_id"],
        facts(&events, "reuse")["prior_read_event_id"]
    );
    assert_eq!(
        text,
        std::fs::read_to_string(root.path().join("large.txt")).unwrap()
    );
    // A larger limit only applies to the new tail. The first result stays
    // byte-identical on every subsequent Step, including the reopened Turn.
    {
        let requests = model.requests.lock().unwrap();
        let mut views = requests.iter().skip(1).map(|body| {
            body["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|message| message["content"].as_array())
                .flatten()
                .find(|block| block["type"] == "tool_result" && block["tool_use_id"] == "clipped")
                .and_then(|block| block["content"].as_str())
                .expect("admitted read")
        });
        let first = views.next().unwrap();
        assert!(first.len() < text.len());
        assert!(views.all(|view| view == first));
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn only_the_intact_page_can_disambiguate_a_repeated_edit() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("page.txt");
    let padding = "padding to move the second match beyond the first view\n".repeat(36);
    let original = format!("duplicate\n{padding}duplicate\n");
    std::fs::write(&path, &original).unwrap();
    let page = |id| {
        (
            id,
            "read_file",
            json!({"path":"page.txt","start_line":2,"limit":37}),
        )
    };
    let edit = |id| {
        (
            id,
            "edit_file",
            json!({"path":"page.txt","old_text":"duplicate","new_text":"changed"}),
        )
    };
    let model = Arc::new(Model::default());
    let session = open(&root, model.clone(), 1024).await;
    model
        .turn(
            &session,
            "clipped-page",
            [page("partial"), edit("ambiguous")],
        )
        .await;
    assert_eq!(original, std::fs::read_to_string(&path).unwrap());
    session.close().await.unwrap();
    let session = open(&root, model.clone(), 4096).await;
    model
        .turn(&session, "full-page", [page("exact"), edit("targeted")])
        .await;
    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(&event.payload,
        EventPayload::ToolResult { tool_call_id, status, .. } if tool_call_id == "ambiguous" && status == "error"
    )));
    assert_eq!(false, facts(&events, "exact")["cached"]);
    assert_eq!(
        format!("duplicate\n{padding}changed\n"),
        std::fs::read_to_string(path).unwrap()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn checkpoint_keeps_output_and_file_effects_but_only_undo_restores_read_and_write_evidence() {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("read.txt"), "observed").unwrap();
    let model = Arc::new(Model::default());
    let session = open(&root, model.clone(), 8192).await;
    let log = session
        .save_named_value(
            "main",
            "log",
            NamedValueSource::Text("test log\n".repeat(420)),
            false,
        )
        .await
        .unwrap();
    model.turn(&session, "inspect", [
        read("observed", "read.txt"), overwrite("created", "created.txt"),
        ("page", "read_output", json!({"name":"log","offset":10,"limit":3000})),
        ("direct", "save_value", json!({"name":"direct","value":"direct evidence"})),
        ("nested", "run_js", json!({"code":"await tools.save_value({name:'nested',value:'nested evidence'}); return {reference:{id:'forged',offset:0,bytes:10}};"})),
    ]).await;
    session.compact_command("compact", "main").unwrap();
    session.wait_for_agent("main").await.unwrap();
    let events = EventStore::replay(session.events_path()).unwrap();
    let summary = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::Unknown(value) if value["kind"] == "runtime.compaction_finished" => {
                value["summary"].as_str()
            }
            _ => None,
        })
        .expect("completed checkpoint");
    assert!(summary.contains("created.txt") && summary.contains(&log.reference.id));
    for name in ["direct", "nested"] {
        let saved = session.named_value("main", name).unwrap();
        assert!(summary.contains(&saved.reference.id));
    }
    assert!(!summary.contains("forged"));
    assert!(!summary.contains("test log"));
    session.close().await.unwrap();

    let session = open(&root, model.clone(), 8192).await;
    model
        .turn(
            &session,
            "compacted",
            [
                overwrite("hidden-read", "read.txt"),
                overwrite("hidden-write", "created.txt"),
            ],
        )
        .await;
    session.restore_context_command("undo", "main").unwrap();
    model
        .turn(
            &session,
            "restored",
            [
                read("restored-read", "read.txt"),
                overwrite("restored-write", "created.txt"),
            ],
        )
        .await;
    let events = EventStore::replay(session.events_path()).unwrap();
    for id in ["hidden-read", "hidden-write"] {
        assert_eq!("full_snapshot_required", facts(&events, id)["reason_code"]);
    }
    assert_eq!(
        facts(&events, "observed")["read_event_id"],
        facts(&events, "restored-read")["prior_read_event_id"]
    );
    assert_eq!(
        "restored-write",
        std::fs::read_to_string(root.path().join("created.txt")).unwrap()
    );
    session.close().await.unwrap();
}
