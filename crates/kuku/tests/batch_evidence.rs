//! First admission can shorten the model's view without changing the tool receipt.

mod common;

use std::fs;
use std::sync::{Arc, Mutex};

use kuku::event::{EventPayload, EventStore, ModelStopReason};
use kuku::permission::ToolAuthorization;
use kuku::{
    AdapterFuture, AgentConfig, Input, InputOutcome, ModelAdapter, ModelEvent, ModelRequest,
    ModelStream, NamedValueSource, OutputRead, RuntimeLimits, Session, SessionOptions, ToolAccess,
    ToolAdapter, ToolCancellation, ToolOutput, ToolSpec, ToolStatus,
};
use serde_json::{Value, json};

const BUDGET: usize = 4096;

#[derive(Debug, Default)]
struct Fixture {
    requests: Mutex<Vec<Value>>,
}

impl ModelAdapter for Fixture {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let mut requests = self.requests.lock().unwrap();
            requests.push(request.body);
            let calls = match requests.len() {
                1 => vec![
                    (
                        "file",
                        "read_file",
                        json!({"path":"log.txt","start_line":1,"limit":301}).to_string(),
                    ),
                    ("page", "read_output", json!({"name":"report"}).to_string()),
                    ("failure", "check", "{}".into()),
                    (
                        "write",
                        "write_file",
                        json!({"path":"done.txt","content":"saved"}).to_string(),
                    ),
                ],
                // Regeneration must reuse the exact first view, with no new admissions.
                2 => vec![("retry", "read_file", "{".into())],
                3 => vec![(
                    "detail",
                    "read_file",
                    json!({"path":"log.txt","start_line":301,"limit":1}).to_string(),
                )],
                _ => Vec::new(),
            };
            let mut events = vec![ModelEvent::StreamStart {
                request_id: request.request_id,
            }];
            let reason = if calls.is_empty() {
                events.push(ModelEvent::TextDelta {
                    text: "done".into(),
                });
                ModelStopReason::EndTurn
            } else {
                for (index, (id, name, fragment)) in (0..).zip(calls) {
                    events.extend([
                        ModelEvent::ToolCallStart {
                            index,
                            id: id.into(),
                            name: name.into(),
                        },
                        ModelEvent::ToolCallArgDelta { index, fragment },
                        ModelEvent::ToolCallStop { index },
                    ]);
                }
                ModelStopReason::ToolUse
            };
            events.extend([ModelEvent::StopReason { reason }, ModelEvent::StreamEnd]);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

impl ToolAdapter for Fixture {
    fn definition(&self) -> ToolSpec {
        ToolSpec::new(
            "check",
            "Check the report.",
            json!({"type":"object"}),
            ToolAccess::Read,
        )
    }

    fn execute(&self, _: ToolAuthorization, _: ToolCancellation) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async {
            Ok(ToolOutput {
                status: ToolStatus::Error,
                summary: "invalid report".into(),
                ..ToolOutput::success(format!(
                    "Unknown column\n{}END_OF_DIAGNOSTIC",
                    "错".repeat(2000)
                ))
            })
        })
    }
}

async fn submit(session: &Session, id: &str, text: &str) {
    let receipt = session.send(Input::new(id, "main", text)).unwrap();
    let outcome = tokio::time::timeout(
        common::SESSION_EVENT_TIMEOUT,
        session.wait_for_input(&receipt),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(
        matches!(outcome, InputOutcome::Completed { .. }),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn first_admission_keeps_receipts_and_freezes_the_same_view_on_retry_and_reopen() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut config = common::test_config();
    common::set_test_model(&mut config, "openai", "fixture").think = kuku::config::ThinkLevel::Off;
    let mut options = SessionOptions::new(workspace.path(), data.path(), config);
    let fixture = Arc::new(Fixture::default());
    options.session_id = Some("batch-evidence".into());
    options.model_adapter = Some(fixture.clone());
    options.tools.push(fixture.clone());
    options.limits.max_batch_evidence_bytes = BUDGET;
    let log = format!("{}OMITTED_LINE\n", "测试 record 123456\n".repeat(300));
    fs::write(workspace.path().join("log.txt"), log).unwrap();
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec![
                    "read_file".into(),
                    "read_output".into(),
                    "check".into(),
                    "write_file".into(),
                ]),
                no_skills: true,
                ..Default::default()
            },
        )
        .unwrap();
    let report = session
        .save_named_value(
            "main",
            "report",
            NamedValueSource::Text("data\n".repeat(1200)),
            false,
        )
        .await
        .unwrap();
    let instruction = "Preserve this exact instruction. ".repeat(180);
    submit(&session, "run", &instruction).await;
    let requests = fixture.requests.lock().unwrap().clone();
    let [initial, first, retry, hot] = requests.as_slice() else {
        panic!(
            "expected a proposal, retry and detail request, got {} requests",
            requests.len()
        );
    };
    assert_eq!(first, retry);
    let messages = first["messages"].as_array().unwrap();
    assert!(messages.starts_with(initial["messages"].as_array().unwrap()));
    assert!(
        messages
            .iter()
            .any(|message| message["content"] == instruction)
    );
    let results: Vec<_> = messages
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(results.len(), 4);
    let mut bytes = 0;
    let events = EventStore::replay(session.events_path()).unwrap();
    for (result, id) in results.iter().zip(["file", "page", "failure", "write"]) {
        assert_eq!(result["tool_call_id"], id);
        let text = result["content"].as_str().unwrap();
        bytes += text.len();
        let (raw, facts) = events
            .iter()
            .find_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    model_content,
                    structured: Some(facts),
                    truncated: false,
                    ..
                } if tool_call_id == id => Some((model_content, facts)),
                _ => None,
            })
            .expect("the source result is intact");
        if id == "write" {
            assert_eq!(text, raw);
            assert_eq!(facts["commit_state"], "committed");
            assert_eq!(
                fs::read_to_string(workspace.path().join("done.txt")).unwrap(),
                "saved"
            );
            continue;
        }
        assert!(text.len() < raw.len() && text.contains("tool.result") && text.contains(id));
        match id {
            "file" => {
                assert!(text.contains("测试 record") && !text.contains("OMITTED_LINE"));
                assert!(raw.contains("OMITTED_LINE"));
                assert_eq!(facts["is_full_file_snapshot"], true);
            }
            "page" => {
                let page: Value = serde_json::from_str(text).unwrap();
                assert_eq!(page["batch_truncated"], true);
                assert_eq!(page["status"], "ok");
                assert_eq!(page["source"]["tool_call_id"], id);
                assert_eq!(page["fields"]["output_id"], report.reference.id);
                let original: Value = serde_json::from_str(raw).unwrap();
                for key in [
                    "offset",
                    "next_offset",
                    "total_bytes",
                    "has_more",
                    "complete",
                    "capture_truncated",
                    "cleanup_incomplete",
                    "filtered",
                    "lossy_utf8",
                ] {
                    assert_eq!(page["fields"][key], original[key], "{key}");
                }
            }
            "failure" => {
                assert!(text.contains("Unknown column") && text.contains("invalid report"));
                let id = facts["output_id"].as_str().unwrap();
                assert!(text.contains(id) && !text.contains("END_OF_DIAGNOSTIC"));
                let full = session.read_output(id, &OutputRead::default()).unwrap();
                assert!(
                    full.segments
                        .iter()
                        .any(|part| part.text.contains("END_OF_DIAGNOSTIC"))
                );
            }
            _ => unreachable!(),
        }
    }
    assert!(bytes <= BUDGET, "first admission used {bytes} bytes");
    let hot_messages = hot["messages"].as_array().unwrap();
    assert!(hot_messages.starts_with(messages));
    assert!(hot_messages.iter().any(|message| {
        message["tool_call_id"] == "detail"
            && message["content"]
                .as_str()
                .unwrap()
                .contains("OMITTED_LINE")
    }));
    assert_eq!(
        events
            .iter()
            .filter(
                |event| matches!(&event.payload, EventPayload::Unknown(value)
        if value["kind"] == "runtime.context_admitted" && value["origin"] == "tool_results")
            )
            .count(),
        2
    );

    let destination = tempfile::tempdir().unwrap();
    let journal =
        kuku::session::session_events_path(destination.path(), workspace.path(), session.id())
            .unwrap();
    let source = session.events_path().to_owned();
    session.close().await.unwrap();
    drop(session);
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    fs::copy(source, journal).unwrap();
    options.data_dir = destination.path().into();
    options.limits.max_batch_evidence_bytes = 1024;
    let session = Session::open(options).await.unwrap();
    submit(&session, "next", "Continue.").await;
    let requests = std::mem::take(&mut *fixture.requests.lock().unwrap());
    assert_eq!(requests.len(), 5);
    assert!(
        requests[4]["messages"]
            .as_array()
            .unwrap()
            .starts_with(hot_messages)
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn batch_budget_has_a_default_and_rejects_invalid_limits() {
    let mut limits = serde_json::to_value(RuntimeLimits::default()).unwrap();
    assert_eq!(
        limits
            .as_object_mut()
            .unwrap()
            .remove("max_batch_evidence_bytes"),
        Some(json!(65536))
    );
    assert_eq!(
        serde_json::from_value::<RuntimeLimits>(limits)
            .unwrap()
            .max_batch_evidence_bytes,
        65536
    );
    let root = tempfile::tempdir().unwrap();
    for invalid in [1023, 16 * 1024 * 1024 + 1] {
        let mut options =
            SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
        options.limits.max_batch_evidence_bytes = invalid;
        assert!(matches!(Session::open(options).await,
            Err(kuku::Error::InvalidArgument(message)) if message.contains("batch evidence")));
    }
}
