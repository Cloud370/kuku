mod common;
#[path = "session_interactive/message_rewind_tests.rs"]
mod message_rewind_tests;
#[path = "session_interactive/questions.rs"]
mod questions;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::sync::{Notify, mpsc, oneshot};

use kuku::event::{EventPayload, EventStore, ModelStopReason};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer, TrustedLocal};
use kuku::{
    Activation, AdapterFuture, AgentConfig, AgentStatus, Error, Input, InputSource, InputStatus,
    InputTiming, ModelAdapter, ModelEvent, ModelRequest, ModelStream, Observation,
    ProviderFailureKind, Session, SessionOptions, ToolAccess, ToolAdapter, ToolCancellation,
    ToolOutput, ToolSpec,
};

use common::SESSION_EVENT_TIMEOUT as WAIT;

#[derive(Debug)]
struct Model(mpsc::UnboundedSender<Call>);

#[derive(Debug)]
struct Call {
    request: ModelRequest,
    response: oneshot::Sender<Reply>,
}

#[derive(Debug)]
enum Reply {
    Tools(Vec<String>),
    Tool(&'static str, serde_json::Value),
    LongAnswer,
    Text(&'static str),
    TemporaryFailure(ProviderFailureKind),
}

impl ModelAdapter for Model {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let (response, receive) = oneshot::channel();
            self.0.send(Call { request, response }).unwrap();
            let mut events = vec![ModelEvent::StreamStart {
                request_id: "fixture".into(),
            }];
            match receive.await.unwrap() {
                Reply::Tools(ids) => {
                    for (index, id) in ids.into_iter().enumerate() {
                        let index = index as u64;
                        events.extend([
                            ModelEvent::ToolCallStart {
                                index,
                                id,
                                name: "hold".into(),
                            },
                            ModelEvent::ToolCallArgDelta {
                                index,
                                fragment: "{}".into(),
                            },
                            ModelEvent::ToolCallStop { index },
                        ]);
                    }
                    events.push(ModelEvent::StopReason {
                        reason: ModelStopReason::ToolUse,
                    });
                }
                Reply::Tool(name, args) => {
                    events.extend([
                        ModelEvent::ToolCallStart {
                            index: 0,
                            id: "assignment".into(),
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
                    ]);
                }
                Reply::LongAnswer => {
                    events.extend([
                        ModelEvent::TextDelta {
                            text: "长文".repeat(2048),
                        },
                        ModelEvent::StopReason {
                            reason: ModelStopReason::EndTurn,
                        },
                    ]);
                }
                Reply::Text(text) => {
                    events.extend([
                        ModelEvent::TextDelta { text: text.into() },
                        ModelEvent::StopReason {
                            reason: ModelStopReason::EndTurn,
                        },
                    ]);
                }
                Reply::TemporaryFailure(kind) => {
                    return Err(Error::Provider {
                        kind,
                        message: "temporary fixture outage".into(),
                        provider: None,
                        model: None,
                    });
                }
            }
            events.push(ModelEvent::StreamUsage {
                input_tokens: Some(100),
                output_tokens: Some(20),
                cache_read_input_tokens: Some(30),
                cache_creation_input_tokens: Some(5),
            });
            events.push(ModelEvent::StreamEnd);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

#[derive(Debug, Default)]
struct HoldTool {
    started: Notify,
    finished: Notify,
    hold_cleanup: AtomicBool,
    cleanup_started: Notify,
    cleanup_finished: Notify,
}

#[derive(Debug)]
struct Defer;

impl ToolAuthorizer for Defer {
    fn authorize(&self, _: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(AuthorizationDecision::Defer)
    }
}

impl ToolAdapter for HoldTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec {
            name: "hold".into(),
            description: "Wait for the fixture to resume.".into(),
            input_schema: serde_json::json!({"type":"object"}),
            access: ToolAccess::Read,
            max_result_bytes: 2048,
            deferred: false,
            scriptable: false,
            binding: None,
        }
    }

    fn execute(
        &self,
        _: ToolAuthorization,
        cancellation: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async move {
            self.started.notify_one();
            tokio::select! {
                _ = self.finished.notified() => Ok(ToolOutput::success("held tool finished")),
                _ = cancellation.cancelled() => {
                    if self.hold_cleanup.load(Ordering::SeqCst) {
                        self.cleanup_started.notify_one();
                        self.cleanup_finished.notified().await;
                    }
                    Ok(ToolOutput {
                        status: kuku::ToolStatus::Cancelled,
                        summary: "held tool cancelled".into(),
                        content: "held tool cleaned up".into(),
                        data: None,
                        outcome_unknown: false,
                        cleanup_incomplete: false,
                    })
                },
            }
        })
    }
}

async fn ready(session: &Session, status: AgentStatus) {
    tokio::time::timeout(WAIT, async {
        while session.agent("main").unwrap().status != status {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "expected {status:?}, got {:?}",
            session.agent("main").unwrap()
        )
    });
}

async fn open_model() -> (
    tempfile::TempDir,
    Session,
    mpsc::UnboundedReceiver<Call>,
    Arc<HoldTool>,
) {
    open_authorized(Arc::new(TrustedLocal), Default::default()).await
}

async fn open_authorized(
    authorizer: Arc<dyn ToolAuthorizer>,
    limits: kuku::RuntimeLimits,
) -> (
    tempfile::TempDir,
    Session,
    mpsc::UnboundedReceiver<Call>,
    Arc<HoldTool>,
) {
    let root = tempfile::tempdir().unwrap();
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.config.models.insert(
        kuku::ModelRef::new("anthropic", "updated-fixture-model"),
        options.config.models[&options.config.default_model].clone(),
    );
    let (model, calls) = mpsc::unbounded_channel();
    let tool = Arc::new(HoldTool::default());
    options.model_adapter = Some(Arc::new(Model(model)));
    options.authorizer = authorizer;
    options.limits = limits;
    options.limits.max_tools_per_agent = 1;
    options.tools = vec![tool.clone()];
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    (root, session, calls, tool)
}

#[tokio::test]
async fn message_rewind_targets_one_event_survives_reopen_and_keeps_new_inputs_in_context() {
    let root = tempfile::tempdir().unwrap();
    let (model, mut calls) = mpsc::unbounded_channel();
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some("message-rewind-test".into());
    options.model_adapter = Some(Arc::new(Model(model)));
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();

    let sentinel = root.path().join("untouched.txt");
    std::fs::write(&sentinel, "leave this file alone").unwrap();
    session
        .send(Input::new("first-input", "main", "original message"))
        .unwrap();
    next_call(&mut calls)
        .await
        .response
        .send(Reply::Text("first response"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;

    let before = session.events(0, 128).unwrap();
    let target = before
        .iter()
        .find(|event| {
            matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "original message")
        })
        .unwrap();
    let target_id = target.id;
    let target_turn = match &target.payload {
        EventPayload::MessageUser { turn, .. } => *turn,
        _ => unreachable!(),
    };
    assert!(
        session
            .rewind_message(
                "wrong-agent",
                "reviewer",
                target_id,
                "original message",
                false
            )
            .is_err()
    );
    assert!(
        session
            .rewind_message(
                "missing-target",
                "main",
                target_id + 100,
                "original message",
                false
            )
            .is_err()
    );
    assert_eq!(
        "leave this file alone",
        std::fs::read_to_string(&sentinel).unwrap()
    );

    let head_before = before.last().unwrap().id;
    let (receipt, warnings) = session
        .rewind_message(
            "rewind-command",
            "main",
            target_id,
            "original message",
            false,
        )
        .unwrap();
    assert!(warnings.is_empty());
    assert_eq!(None, session.agent("main").unwrap().last_output.as_deref());
    let raw_after = EventStore::replay(session.events_path()).unwrap();
    assert_eq!(head_before + 1, raw_after.last().unwrap().id);
    assert!(
        !kuku::context::revert::filter_rolled_back_events(&raw_after)
            .iter()
            .any(|event| event.id == target_id)
    );

    session.close().await.unwrap();
    let reopened = Session::open(options).await.unwrap();
    assert_eq!(None, reopened.agent("main").unwrap().last_output.as_deref());
    let reopened_head = EventStore::replay(reopened.events_path())
        .unwrap()
        .last()
        .unwrap()
        .id;
    let (replayed, _) = reopened
        .rewind_message(
            "rewind-command",
            "main",
            target_id,
            "original message",
            false,
        )
        .unwrap();
    assert_eq!(receipt, replayed);
    assert_eq!(
        reopened_head,
        EventStore::replay(reopened.events_path())
            .unwrap()
            .last()
            .unwrap()
            .id
    );

    reopened
        .send(Input::new("fresh-input", "main", "new input after rewind"))
        .unwrap();
    let next = next_call(&mut calls).await;
    let body = next.request.body.to_string();
    assert!(body.contains("new input after rewind"), "{body}");
    assert!(!body.contains("original message"), "{body}");
    next.response.send(Reply::Text("second response")).unwrap();
    ready(&reopened, AgentStatus::Idle).await;
    assert_eq!(
        Some("second response"),
        reopened.agent("main").unwrap().last_output.as_deref()
    );
    let after_new_input = EventStore::replay(reopened.events_path()).unwrap();
    let new_message = after_new_input.iter().find(|event| {
        matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "new input after rewind")
    }).unwrap();
    let new_turn = match &new_message.payload {
        EventPayload::MessageUser { turn, .. } => *turn,
        _ => unreachable!(),
    };
    assert!(new_turn > target_turn);
    assert!(
        kuku::context::revert::filter_rolled_back_events(&after_new_input)
            .iter()
            .any(|event| event.id == new_message.id)
    );
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn separate_authorization_replies_restore_only_undispatched_batch_calls() {
    let (_root, session, mut calls, _) = open_authorized(Arc::new(Defer), Default::default()).await;
    session
        .send(Input::new("start", "main", "authorize the batch"))
        .unwrap();
    let first = next_call(&mut calls).await;
    first
        .response
        .send(Reply::Tools(vec!["a".into(), "b".into()]))
        .unwrap();
    ready(&session, AgentStatus::Waiting).await;
    let first_wait = session.agent("main").unwrap().permission.unwrap();
    assert_eq!("a", first_wait.tool_call_id);
    let declined = session
        .reply_permission("deny-first", "main", &first_wait.id, false)
        .unwrap();
    ready(&session, AgentStatus::Waiting).await;
    let next_wait = session.agent("main").unwrap().permission.unwrap();
    assert_eq!("b", next_wait.tool_call_id);
    assert_eq!(
        declined,
        session
            .reply_permission("deny-first", "main", &first_wait.id, false)
            .unwrap()
    );
    assert!(matches!(
        session.reply_permission("stale-other-window", "main", &first_wait.id, true),
        Err(Error::PermissionRequestNotPending(_))
    ));
    assert_eq!(
        Some(next_wait.clone()),
        session.agent("main").unwrap().permission
    );
    session
        .reply_permission("deny-next", "main", &next_wait.id, false)
        .unwrap();
    let continuation = next_call(&mut calls).await;
    assert_eq!(first.request.turn, continuation.request.turn);
    continuation
        .response
        .send(Reply::Text("both decisions applied"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();
}

async fn next_call(calls: &mut mpsc::UnboundedReceiver<Call>) -> Call {
    tokio::time::timeout(WAIT, calls.recv())
        .await
        .unwrap()
        .unwrap()
}

fn next_turn(key: &str, text: &str) -> Input {
    Input {
        timing: InputTiming::NextTurn,
        ..Input::new(key, "main", text)
    }
}

#[tokio::test]
async fn queued_replacement_recovers_from_a_torn_record_and_from_a_lost_receipt() {
    let root = tempfile::tempdir().unwrap();
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some("replace-queued".into());
    options.limits.max_pending_inputs = 2;
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let original = Input {
        activation: Activation::Enqueue,
        correlation: Some("original submission metadata".into()),
        bootstrap_skill: Some("inspect-fixture".into()),
        ..next_turn("old", "same text")
    };
    let other = Input {
        activation: Activation::Enqueue,
        ..Input::new("other", "main", "same text")
    };
    let old_receipt = session.send(original.clone()).unwrap();
    let other_receipt = session.send(other.clone()).unwrap();
    let path = session.events_path().to_owned();
    drop(session);
    let prefix = std::fs::read(&path).unwrap();
    let session = Session::open(options.clone()).await.unwrap();

    let replace = |session: &Session| {
        session.replace_queued("new", "main", "old", "edited 界", &original.source)
    };
    let lost_receipt = replace(&session).unwrap();
    assert_eq!(other_receipt.event_id + 1, lost_receipt.event_id);
    drop(session);
    let complete = std::fs::read(&path).unwrap();
    assert!(complete.starts_with(&prefix));
    assert!(complete.ends_with(b"\n"));
    assert_eq!(
        1,
        complete[prefix.len()..]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
    );
    std::fs::write(&path, &complete[..complete.len() - 1]).unwrap();

    let reopened = Session::open(options.clone()).await.unwrap();
    let pending = reopened.pending_inputs("main").unwrap();
    assert_eq!(original, pending[0].input);
    assert_eq!(old_receipt, pending[0].receipt);
    assert_eq!(other, pending[1].input);
    assert_eq!(None, reopened.receipt("new").unwrap());
    assert!(matches!(
        reopened.replace_queued(
            "bad-source",
            "main",
            "old",
            "new text",
            &InputSource::Host("other".into())
        ),
        Err(Error::InvalidArgument(_))
    ));
    assert!(matches!(
        reopened.replace_queued("empty", "main", "old", " \n", &original.source),
        Err(Error::InvalidArgument(_))
    ));
    assert_eq!(pending, reopened.pending_inputs("main").unwrap());
    let replacement = replace(&reopened).unwrap();
    assert_eq!(lost_receipt, replacement);
    drop(reopened);

    let session = Session::open(options).await.unwrap();
    assert_eq!(replacement, replace(&session).unwrap());
    let pending = session.pending_inputs("main").unwrap();
    let edited = Input {
        command_id: "new".into(),
        text: "edited 界".into(),
        ..original
    };
    assert_eq!(2, pending.len());
    assert_eq!(edited, pending[0].input);
    assert_eq!(replacement, pending[0].receipt);
    assert_eq!(other, pending[1].input);
    assert_eq!(other_receipt, pending[1].receipt);
    assert_eq!(
        InputStatus::Withdrawn,
        session.input_status("main", "old").unwrap()
    );
    assert_eq!(
        InputStatus::Queued,
        session.input_status("main", "new").unwrap()
    );
    assert!(matches!(
        session.replace_queued("new", "main", "old", "changed retry", &edited.source),
        Err(Error::CommandConflict(id)) if id == "new"
    ));
    assert!(matches!(
        session.replace_queued("too-late", "main", "old", "another edit", &edited.source),
        Err(Error::InputNotQueued(id)) if id == "old"
    ));
    assert_eq!(None, session.receipt("too-late").unwrap());
    assert_eq!(pending, session.pending_inputs("main").unwrap());
    session.close().await.unwrap();
    assert_eq!(
        Some((replacement, Some(InputStatus::Queued))),
        Session::read_receipt(&path, "new").unwrap()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_replacement_and_admission_deliver_exactly_one_version() {
    let (_root, session, mut calls, _) = open_model().await;
    let source = InputSource::User;
    session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("old", "main", "original race text")
        })
        .unwrap();
    let ready_to_race = Arc::new(tokio::sync::Barrier::new(2));
    let replace = tokio::spawn({
        let ready_to_race = ready_to_race.clone();
        let session = session.clone();
        let source = source.clone();
        async move {
            ready_to_race.wait().await;
            session.replace_queued("new", "main", "old", "replacement race text", &source)
        }
    });
    ready_to_race.wait().await;
    session.advance("main").unwrap();
    let call = next_call(&mut calls).await;
    let body = call.request.body.to_string();
    match replace.await.unwrap() {
        Ok(receipt) => {
            assert!(body.contains("replacement race text"));
            assert!(!body.contains("original race text"));
            assert_eq!(
                InputStatus::Withdrawn,
                session.input_status("main", "old").unwrap()
            );
            assert_eq!(
                InputStatus::Accepted,
                session.input_status("main", "new").unwrap()
            );
            assert_eq!(
                receipt,
                session
                    .replace_queued("new", "main", "old", "replacement race text", &source)
                    .unwrap()
            );
        }
        Err(Error::InputNotQueued(id)) => {
            assert_eq!("old", id);
            assert!(body.contains("original race text"));
            assert!(!body.contains("replacement race text"));
            assert_eq!(
                InputStatus::Accepted,
                session.input_status("main", "old").unwrap()
            );
            assert_eq!(None, session.receipt("new").unwrap());
        }
        result => panic!("unexpected race result: {result:?}"),
    }
    call.response
        .send(Reply::Text("one input accepted"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    assert!(session.pending_inputs("main").unwrap().is_empty());
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn an_edited_input_preserves_its_order_and_admitted_text_when_retried() {
    let root = tempfile::tempdir().unwrap();
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    let (model, mut calls) = mpsc::unbounded_channel();
    options.model_adapter = Some(Arc::new(Model(model)));
    options.limits.retry_transient_provider_errors = false;
    options.session_id = Some("retry-edited-input".into());
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let first = Input {
        activation: Activation::Enqueue,
        ..Input::new("first", "main", "original first input")
    };
    let later = Input {
        source: InputSource::Host("another client".into()),
        activation: Activation::Enqueue,
        ..next_turn("later", "subsequent input")
    };
    session.send(first.clone()).unwrap();
    let later_receipt = session.send(later.clone()).unwrap();
    let replacement = session
        .replace_queued(
            "edited",
            "main",
            "first",
            "edited first input",
            &first.source,
        )
        .unwrap();
    assert!(replacement.event_id > later_receipt.event_id);

    session.advance("main").unwrap();
    let attempt = next_call(&mut calls).await;
    let admission = session.events(attempt.request.turn - 1, 1).unwrap();
    assert!(matches!(&admission[0].payload, EventPayload::Unknown(data)
        if data["record"]["receipt_ids"] == serde_json::json!([replacement.event_id])));
    let body = attempt.request.body.to_string();
    assert!(body.contains("edited first input"));
    assert!(!body.contains("subsequent input"));
    attempt
        .response
        .send(Reply::TemporaryFailure(
            ProviderFailureKind::ProviderUnavailable,
        ))
        .unwrap();
    ready(&session, AgentStatus::Interrupted).await;
    session.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    reopened.advance("main").unwrap();
    assert!(matches!(
        reopened.replace_queued("late-edit", "main", "edited", "changed after admission", &first.source),
        Err(Error::InputNotQueued(id)) if id == "edited"
    ));
    assert_eq!(None, reopened.receipt("late-edit").unwrap());
    assert_eq!(Some(replacement), reopened.receipt("edited").unwrap());
    let retried = next_call(&mut calls).await;
    let body = retried.request.body.to_string();
    assert!(body.contains("edited first input"));
    assert!(!body.contains("changed after admission"));
    assert!(!body.contains("subsequent input"));
    let pending = reopened.pending_inputs("main").unwrap();
    assert_eq!(1, pending.len());
    assert_eq!(later, pending[0].input);
    assert_eq!(later_receipt, pending[0].receipt);
    retried
        .response
        .send(Reply::Text("replayed first input"))
        .unwrap();
    ready(&reopened, AgentStatus::Idle).await;
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn steering_waits_for_tools_and_skips_an_earlier_next_turn_receipt() {
    let (root, session, mut calls, tool) = open_model().await;
    let skill = root.path().join(".fixture/skills/inspect-fixture");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: inspect-fixture\ndescription: A sample selected skill.\n---\nSELECTED_SKILL_INSTRUCTIONS\n").unwrap();
    session
        .send(Input::new("start", "main", "original task"))
        .unwrap();
    let first = next_call(&mut calls).await;
    let first_execution = session.agent("main").unwrap().execution_id.unwrap();
    first.response.send(Reply::Tools(vec!["a".into()])).unwrap();
    tokio::time::timeout(WAIT, tool.started.notified())
        .await
        .unwrap();

    let later = session
        .send(next_turn("later", "work in the next turn"))
        .unwrap();
    let steer = session
        .send(Input {
            bootstrap_skill: Some("inspect-fixture".into()),
            ..Input::new("steer1", "main", "first steering message")
        })
        .unwrap();
    let abandoned = Input::new("abandoned", "main", "withdraw this material");
    session.send(abandoned.clone()).unwrap();
    let removed = session
        .withdraw_input("withdraw", "main", "abandoned")
        .unwrap();
    assert_eq!(InputStatus::Withdrawn, removed.status);
    assert_eq!(
        removed,
        session
            .withdraw_input("withdraw", "main", "abandoned")
            .unwrap()
    );
    assert_eq!(
        InputStatus::Accepted,
        session
            .withdraw_input("already", "main", "start")
            .unwrap()
            .status
    );
    let steer2 = session
        .send(Input::new("steer2", "main", "second steering message"))
        .unwrap();
    let view = session.agent_view("main").unwrap();
    assert_eq!(Some(first_execution), view.snapshot.execution_id);
    assert_eq!(
        vec![later, steer, steer2],
        view.pending_inputs
            .into_iter()
            .map(|entry| entry.receipt)
            .collect::<Vec<_>>()
    );
    assert!(calls.try_recv().is_err());
    tool.finished.notify_one();

    let continuation = next_call(&mut calls).await;
    assert_eq!(first.request.turn, continuation.request.turn);
    let body = continuation.request.body.to_string();
    let tool_result = body.find("held tool finished").unwrap();
    let first_steer = body.find("first steering message").unwrap();
    let second_steer = body.find("second steering message").unwrap();
    assert!(
        tool_result < first_steer && first_steer < second_steer,
        "{body}"
    );
    assert!(!body.contains("work in the next turn"), "{body}");
    assert!(!body.contains("withdraw this material"), "{body}");
    assert!(body.contains("SELECTED_SKILL_INSTRUCTIONS"), "{body}");
    assert!(
        session
            .agent("main")
            .unwrap()
            .config
            .bootstrap_skill
            .is_none()
    );
    continuation
        .response
        .send(Reply::Text("current turn finished"))
        .unwrap();

    let next = next_call(&mut calls).await;
    assert!(next.request.turn > first.request.turn);
    assert!(
        next.request
            .body
            .to_string()
            .contains("work in the next turn")
    );
    let execution = session.agent("main").unwrap().execution_id.unwrap();
    assert!(execution > first_execution);
    assert!(
        matches!(session.cancel_execution("stale", "main", first_execution, kuku::StopRequester::User).await, Err(Error::ExecutionNotActive(id)) if id == first_execution)
    );
    assert_eq!(Some(execution), session.agent("main").unwrap().execution_id);
    next.response
        .send(Reply::Text("next turn finished"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    assert_eq!(
        InputStatus::Accepted,
        session.input_status("main", "steer1").unwrap()
    );
    assert_eq!(
        InputStatus::Withdrawn,
        session.input_status("main", "abandoned").unwrap()
    );
    session.close().await.unwrap();
    let detached = Session::read_view(session.events_path(), "main").unwrap();
    assert_eq!(AgentStatus::Idle, detached.snapshot.status);
    assert!(detached.pending_inputs.is_empty());
}

#[tokio::test]
async fn stopped_execution_retains_pending_inputs_and_deduplicates_cancel_and_advance() {
    let (_root, session, mut calls, _) = open_model().await;
    session
        .send(Input::new("start", "main", "start blocking model"))
        .unwrap();
    let first = next_call(&mut calls).await;
    let prefix = first.request.body["messages"].as_array().unwrap().clone();
    let dispatched = session.agent("main").unwrap().last_model_route.unwrap();
    assert_eq!(dispatched.model, first.request.model);
    let execution = session.agent("main").unwrap().execution_id.unwrap();
    let input = next_turn("queued", "retain this work");
    let delivery = session.send(input.clone()).unwrap();
    let stopped = session
        .cancel_execution("stop", "main", execution, kuku::StopRequester::User)
        .await
        .unwrap();
    assert!(first.response.send(Reply::Text("cancelled")).is_err());
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    assert_eq!(
        session.agent("main").unwrap().last_model_route.as_ref(),
        Some(&dispatched)
    );
    let replayed = Session::read_view(session.events_path(), "main").unwrap();
    assert_eq!(replayed.snapshot.last_model_route, Some(dispatched));
    assert!(
        session
            .cancel_execution("stop", "main", execution, kuku::StopRequester::Host)
            .await
            .is_err()
    );
    assert_eq!(delivery, session.send(input).unwrap());
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    assert!(calls.try_recv().is_err());
    assert_eq!(
        InputStatus::Queued,
        session.input_status("main", "queued").unwrap()
    );
    let advanced = session.advance_command("continue", "main").unwrap();
    let next = next_call(&mut calls).await;
    let new_execution = session.agent("main").unwrap().execution_id.unwrap();
    assert!(new_execution > execution);
    assert_eq!(
        stopped,
        session
            .cancel_execution("stop", "main", execution, kuku::StopRequester::User)
            .await
            .unwrap()
    );
    assert_eq!(
        advanced,
        session.advance_command("continue", "main").unwrap()
    );
    let messages = next.request.body["messages"].as_array().unwrap();
    assert!(messages.starts_with(&prefix));
    let suffix = serde_json::to_string(&messages[prefix.len()..]).unwrap();
    assert_eq!(
        suffix.matches("Turn cancelled. Stop source: user.").count(),
        1
    );
    assert!(suffix.contains("retain this work"));
    next.response.send(Reply::Text("continued")).unwrap();
    ready(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();
}

#[tokio::test]
async fn interrupt_before_retry_admission_advances_only_new_work() {
    for queued in [false, true] {
        let (_root, session, mut calls, _) = open_model().await;
        let original = session
            .send(Input::new("first", "main", "Retry me."))
            .unwrap();
        let attempt = next_call(&mut calls).await;
        let later = queued.then(|| session.send(next_turn("later", "Separate task.")).unwrap());
        attempt
            .response
            .send(Reply::TemporaryFailure(ProviderFailureKind::InvalidRequest))
            .unwrap();
        ready(&session, AgentStatus::Interrupted).await;
        let failure = session.input_outcome(&original).unwrap();
        assert!(matches!(failure, kuku::InputOutcome::Interrupted { .. }));

        // On the current thread, stop the new execution before it can readmit
        // the failed input that advance just returned to the inbox.
        session.advance("main").unwrap();
        let execution = session.agent("main").unwrap().execution_id.unwrap();
        session
            .interrupt_execution("escape", "main", execution, kuku::StopRequester::User)
            .await
            .unwrap();
        if let Some(later) = later {
            let fresh = next_call(&mut calls).await;
            assert_eq!(
                session.input_outcome(&later).unwrap(),
                kuku::InputOutcome::Accepted {
                    turn: fresh.request.turn
                }
            );
            fresh.response.send(Reply::Text("Done.")).unwrap();
            ready(&session, AgentStatus::Idle).await;
        } else {
            assert_eq!(session.agent("main").unwrap().status, AgentStatus::Stopped);
            assert!(session.active_executions().is_empty());
        }
        assert_eq!(session.input_outcome(&original).unwrap(), failure);
        assert_eq!(session.agent("main").unwrap().pending_inputs, 0);
        assert!(calls.try_recv().is_err());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn interrupted_execution_advances_existing_queue_only_after_cleanup_once() {
    let (_root, session, mut calls, tool) = open_model().await;
    tool.hold_cleanup.store(true, Ordering::SeqCst);
    session
        .send(Input::new("start", "main", "first reply"))
        .unwrap();
    let first = next_call(&mut calls).await;
    let first_turn = first.request.turn;
    first
        .response
        .send(Reply::Tools(vec!["held".into()]))
        .unwrap();
    tokio::time::timeout(WAIT, tool.started.notified())
        .await
        .unwrap();
    let execution = session.agent("main").unwrap().execution_id.unwrap();
    let first = next_turn("queued-a", "first queued input");
    let second = next_turn("queued-b", "second queued input");
    let receipts = [
        session.send(first.clone()).unwrap(),
        session.send(second.clone()).unwrap(),
    ];
    let interruption = {
        let session = session.clone();
        tokio::spawn(async move {
            session
                .interrupt_execution("escape", "main", execution, kuku::StopRequester::User)
                .await
        })
    };
    tokio::time::timeout(WAIT, tool.cleanup_started.notified())
        .await
        .unwrap();
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    assert_eq!(
        receipts.to_vec(),
        session
            .agent_view("main")
            .unwrap()
            .pending_inputs
            .into_iter()
            .map(|entry| entry.receipt)
            .collect::<Vec<_>>()
    );
    assert!(calls.try_recv().is_err());
    assert!(!interruption.is_finished());
    let replay = session
        .interrupt_execution("escape", "main", execution, kuku::StopRequester::User)
        .await
        .unwrap();
    tool.cleanup_finished.notify_one();
    assert_eq!(replay, interruption.await.unwrap().unwrap());

    let replacement = next_call(&mut calls).await;
    assert!(replacement.request.turn > first_turn);
    let body = replacement.request.body.to_string();
    assert_eq!(
        1,
        body.matches("Turn cancelled. Stop source: user.").count()
    );
    assert!(body.find("Turn cancelled.").unwrap() < body.find("first queued input").unwrap());
    assert!(body.find("first queued input").unwrap() < body.find("second queued input").unwrap());
    let replacement_id = session.agent("main").unwrap().execution_id.unwrap();
    assert!(replacement_id > execution);
    assert!(matches!(
        session.interrupt_execution("stale", "main", execution, kuku::StopRequester::User).await,
        Err(Error::ExecutionNotActive(id)) if id == execution
    ));
    assert_eq!(
        replay,
        session
            .interrupt_execution("escape", "main", execution, kuku::StopRequester::User)
            .await
            .unwrap()
    );
    assert_eq!(receipts[0], session.send(first).unwrap());
    assert_eq!(receipts[1], session.send(second).unwrap());
    assert_eq!(
        Some(replacement_id),
        session.agent("main").unwrap().execution_id
    );
    replacement
        .response
        .send(Reply::Text("queued turn finished"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    assert!(calls.try_recv().is_err());
    for command in ["queued-a", "queued-b"] {
        assert_eq!(
            InputStatus::Accepted,
            session.input_status("main", command).unwrap()
        );
    }
    let journal = session.events(0, 256).unwrap();
    assert!(journal.iter().any(|event| matches!(&event.payload,
        EventPayload::TurnCancelled { turn, .. } if *turn == first_turn)));
    assert_eq!(
        1,
        journal
            .iter()
            .filter(|event| matches!(&event.payload,
        EventPayload::MessageUser { text, .. } if text.contains("first queued input")))
            .count()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn explicit_stop_during_interrupt_cleanup_retains_queue_for_original_receipt_recovery() {
    let (_root, session, mut calls, tool) = open_model().await;
    tool.hold_cleanup.store(true, Ordering::SeqCst);
    session
        .send(Input::new("start", "main", "first reply"))
        .unwrap();
    let first = next_call(&mut calls).await;
    let first_turn = first.request.turn;
    first
        .response
        .send(Reply::Tools(vec!["held".into()]))
        .unwrap();
    tokio::time::timeout(WAIT, tool.started.notified())
        .await
        .unwrap();
    let execution = session.agent("main").unwrap().execution_id.unwrap();
    let queued = next_turn("queued", "recover the original input");
    let receipt = session.send(queued.clone()).unwrap();
    let interruption = {
        let session = session.clone();
        tokio::spawn(async move {
            session
                .interrupt_execution("escape", "main", execution, kuku::StopRequester::User)
                .await
        })
    };
    tokio::time::timeout(WAIT, tool.cleanup_started.notified())
        .await
        .unwrap();
    let stop = {
        let session = session.clone();
        tokio::spawn(async move { session.cancel("main").await })
    };
    tokio::time::timeout(WAIT, async {
        loop {
            let events = session.events(0, 256).unwrap();
            let stops = events
                .iter()
                .filter_map(|event| {
                    let EventPayload::Unknown(value) = &event.payload else {
                        return None;
                    };
                    (value["record"]["operation"] == "agent_stopped").then_some(&value["record"])
                })
                .collect::<Vec<_>>();
            if let [interrupt, stop] = stops.as_slice() {
                assert_eq!("interrupt", interrupt["mode"]);
                assert_eq!("cancel", stop["mode"]);
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    tool.cleanup_finished.notify_one();
    let interrupted = interruption.await.unwrap().unwrap();
    stop.await.unwrap().unwrap();
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    assert_eq!(
        InputStatus::Queued,
        session.input_status("main", "queued").unwrap()
    );
    assert_eq!(receipt, session.send(queued).unwrap());
    assert!(calls.try_recv().is_err());
    assert_eq!(
        interrupted,
        session
            .interrupt_execution("escape", "main", execution, kuku::StopRequester::User)
            .await
            .unwrap()
    );
    assert!(calls.try_recv().is_err());
    session.advance_command("continue-queue", "main").unwrap();
    let next = next_call(&mut calls).await;
    assert!(next.request.turn > first_turn);
    assert!(
        next.request
            .body
            .to_string()
            .contains("recover the original input")
    );
    next.response.send(Reply::Text("recovered")).unwrap();
    ready(&session, AgentStatus::Idle).await;
    assert_eq!(
        InputStatus::Accepted,
        session.input_status("main", "queued").unwrap()
    );
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn interrupted_cleanup_recovery_closes_old_permission_or_blocks_unknown_dispatched_work() {
    interrupted_cleanup_recovery(false, true).await;
}

#[tokio::test]
async fn mixed_stop_cleanup_recovery_keeps_cancelled_turn_out_of_the_queue() {
    interrupted_cleanup_recovery(true, true).await;
    interrupted_cleanup_recovery(true, false).await;
}

async fn interrupted_cleanup_recovery(stop_after_interrupt: bool, retain_queue: bool) {
    for dispatch in [
        None,
        Some("run_command"),
        Some("list_agents"),
        Some("read_output"),
        Some("search_output"),
    ] {
        let tool = dispatch.unwrap_or("run_command");
        let root = tempfile::tempdir().unwrap();
        let (model, mut calls) = mpsc::unbounded_channel();
        let mut options =
            SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
        options.session_id = Some("recovered-interrupt".into());
        options.model_adapter = Some(Arc::new(Model(model)));
        let session = Session::open(options.clone()).await.unwrap();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        let first = session
            .send(Input {
                activation: Activation::Enqueue,
                ..Input::new("first", "main", "old interrupted input")
            })
            .unwrap();
        let follow_up = Input {
            activation: Activation::Enqueue,
            ..next_turn("queued", "queued work after recovery")
        };
        let original = retain_queue.then(|| session.send(follow_up.clone()).unwrap());
        let path = session.events_path().to_owned();
        session.close().await.unwrap();
        drop(session);

        // Reproduce a durable journal prefix from a crash after stop but before
        // the cancellation worker closes the old query's permission lifecycle.
        let ts = "2026-11-25T00:00:00Z";
        let mut writer = EventStore::open(&path).unwrap();
        let operation = |writer: &mut EventStore, record| {
            writer
                .append(EventPayload::Unknown(serde_json::json!({
                    "kind":"runtime.operation","ts":ts,"record":record,
                })))
                .unwrap()
                .id
        };
        let execution = operation(
            &mut writer,
            serde_json::json!({
                "operation":"execution_started","address":"main",
            }),
        );
        let turn = operation(
            &mut writer,
            serde_json::json!({
                "operation":"inputs_accepted","address":"main","receipt_ids":[first.event_id],
                "message_indices":[0],"turn":null,
            }),
        );
        writer
            .append(EventPayload::TurnStarted {
                ts: ts.into(),
                conversation: "main".into(),
                turn,
            })
            .unwrap();
        writer
            .append(EventPayload::MessageUser {
                ts: ts.into(),
                conversation: "main".into(),
                turn,
                text: "old interrupted input".into(),
                source: kuku::InputSource::User,
                delivery: kuku::event::types::MessageDelivery {
                    command_id: first.command_id.clone(),
                    channel: None,
                    steering: false,
                    values: Vec::new(),
                },
                images: vec![],
            })
            .unwrap();
        writer
            .append(EventPayload::ToolCall {
                turn,
                ts: ts.into(),
                conversation: "main".into(),
                tool_call_id: "old-tool".into(),
                request_id: "old-request".into(),
                index: 0,
                tool: tool.into(),
                args: serde_json::json!({}),
            })
            .unwrap();
        writer
            .append(EventPayload::Unknown(serde_json::json!({
                "kind":"runtime.tool_batch_submitted","ts":ts,"agent":"main","turn":turn,
                "request_id":"old-request","origin":"model","tool_call_ids":["old-tool"],
                "definitions":{(tool):"reviewed"},
            })))
            .unwrap();
        writer
            .append(EventPayload::Unknown(serde_json::json!({
                "kind":"runtime.tool_prepared","ts":ts,"agent":"main","turn":turn,
                "tool_call_id":"old-tool","source_fingerprint":kuku::util::fingerprint(&[InputSource::User]).unwrap(),"workspace":root.path(),"args":{},
            })))
            .unwrap();
        writer
            .append(EventPayload::PermissionRequested {
                turn,
                ts: ts.into(),
                tool_call_id: "old-tool".into(),
                tool: tool.into(),
                risk: "modifies_files".into(),
                summary: "obsolete approval".into(),
                candidate: "{}".into(),
                source: "tool_policy".into(),
                workspace: None,
            })
            .unwrap();
        if let Some(tool) = dispatch {
            writer
                .append(EventPayload::PermissionAllow {
                    turn,
                    ts: ts.into(),
                    tool_call_id: "old-tool".into(),
                    tool: tool.into(),
                    source: "host".into(),
                })
                .unwrap();
            writer
                .append(EventPayload::Unknown(serde_json::json!({
                    "kind":"runtime.tool_dispatched","ts":ts,"agent":"main",
                    "turn":turn,"tool_call_id":"old-tool","tool":tool,
                })))
                .unwrap();
        }
        let stopped = operation(
            &mut writer,
            serde_json::json!({
                "operation":"agent_stopped","address":"main","cleanup_pending":true,"stop_source":"user",
                "mode":"interrupt",
                "command":{"command_id":"escape","fingerprint":"fixture"},
                "interruption":{"execution_id":execution,"turn":turn,"usage":kuku::UsageTotals::default()},
            }),
        );
        if stop_after_interrupt {
            operation(
                &mut writer,
                serde_json::json!({
                    "operation":"agent_stopped","address":"main","cleanup_pending":true,"stop_source":"user",
                    "mode":"cancel",
                }),
            );
        }
        drop(writer);

        let blocked = dispatch == Some("run_command");
        let closed_view = Session::read_view(&path, "main").unwrap();
        assert_eq!(closed_view.snapshot.resume_blocked, blocked);
        let reopened = Session::open(options).await.unwrap();
        assert_eq!(
            AgentStatus::Interrupted,
            reopened.agent("main").unwrap().status
        );
        let pending_receipts = |session: &Session| {
            session
                .pending_inputs("main")
                .unwrap()
                .into_iter()
                .map(|entry| entry.receipt)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            original.clone().into_iter().collect::<Vec<_>>(),
            pending_receipts(&reopened)
        );
        assert!(calls.try_recv().is_err());
        assert_eq!(reopened.agent("main").unwrap().resume_blocked, blocked);
        let advance = reopened.advance_command("recover", "main");
        if blocked {
            assert!(matches!(advance, Err(Error::InterruptedOpenTool(_))));
            assert_eq!(None, reopened.receipt("recover").unwrap());
            if retain_queue {
                assert_eq!(
                    InputStatus::Queued,
                    reopened.input_status("main", "queued").unwrap()
                );
            }
            assert_eq!(
                original.clone().into_iter().collect::<Vec<_>>(),
                pending_receipts(&reopened)
            );
            assert!(calls.try_recv().is_err());
        } else {
            advance.unwrap();
            if let Some(original) = original {
                let next = next_call(&mut calls).await;
                assert!(next.request.turn > turn);
                assert_eq!(
                    next.request
                        .body
                        .to_string()
                        .matches("Turn cancelled. Stop source: user.")
                        .count(),
                    1
                );
                assert!(
                    next.request
                        .body
                        .to_string()
                        .contains("queued work after recovery")
                );
                next.response.send(Reply::Text("recovered")).unwrap();
                ready(&reopened, AgentStatus::Idle).await;
                assert_eq!(original, reopened.send(follow_up).unwrap());
            } else {
                assert_eq!(AgentStatus::Idle, reopened.agent("main").unwrap().status);
                assert!(calls.try_recv().is_err());
            }
            assert!(reopened.agent("main").unwrap().permission.is_none());
            assert!(reopened.pending_inputs("main").unwrap().is_empty());
            let journal = reopened.events(0, 256).unwrap();
            assert!(journal.iter().any(|event| matches!(&event.payload,
                EventPayload::TurnCancelled { turn: cancelled, stop_event_id: Some(stop), stop_source: kuku::StopSource::User, .. }
                    if *cancelled == turn && *stop == stopped)));
            assert!(journal.iter().any(|event| matches!(&event.payload,
                EventPayload::ToolResult { tool_call_id, status, .. }
                    if tool_call_id == "old-tool" && status == "cancelled")));
            assert_eq!(
                usize::from(retain_queue),
                journal
                    .iter()
                    .filter(|event| matches!(&event.payload,
                EventPayload::MessageUser { text, .. } if text == "queued work after recovery"))
                    .count()
            );
            assert_eq!(
                1,
                journal
                    .iter()
                    .filter(
                        |event| matches!(&event.payload, EventPayload::Unknown(value)
                        if value["record"]["operation"] == "inputs_accepted"
                            && value["record"]["receipt_ids"].as_array().is_some_and(|inputs|
                                inputs.iter().any(|input| input == first.event_id)))
                    )
                    .count(),
                "the cancelled original input must never be admitted again"
            );
        }
        reopened.close().await.unwrap();
    }
}

async fn start_delegation(
    session: &Session,
    calls: &mut mpsc::UnboundedReceiver<Call>,
) -> (Call, Call) {
    session
        .send(Input::new("start", "main", "collect the result"))
        .unwrap();
    let parent = next_call(calls).await;
    let pair = delegate_pair(
        parent,
        calls,
        serde_json::json!({"name":"worker","task":"verify the change"}),
    )
    .await;
    assert!(
        pair.1
            .request
            .body
            .to_string()
            .contains("verify the change")
    );
    assert_eq!(session.agent("main").unwrap().pending_delegations.len(), 1);
    pair
}

async fn delegate_pair(
    parent: Call,
    calls: &mut mpsc::UnboundedReceiver<Call>,
    args: serde_json::Value,
) -> (Call, Call) {
    parent.response.send(Reply::Tool("delegate", args)).unwrap();
    let a = next_call(calls).await;
    let b = next_call(calls).await;
    let (progress, worker) = if a.request.turn == parent.request.turn {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(progress.request.turn, parent.request.turn);
    assert_ne!(worker.request.turn, parent.request.turn);
    (progress, worker)
}

async fn queue_second_review(
    session: &Session,
    calls: &mut mpsc::UnboundedReceiver<Call>,
) -> (u64, u64, u64, String) {
    let (parent, worker) = start_delegation(session, calls).await;
    parent
        .response
        .send(Reply::Text("waiting on worker"))
        .unwrap();
    let (worker, reviewer) = delegate_pair(
        worker,
        calls,
        serde_json::json!({
            "name":"reviewer", "task":"read the report"
        }),
    )
    .await;
    worker
        .response
        .send(Reply::Text("waiting on reviewer"))
        .unwrap();
    reviewer
        .response
        .send(Reply::Tool(
            "ask_user",
            serde_json::json!({"question":"Which report?","options":["First","Second"],"required":true}),
        ))
        .unwrap();
    next_call(calls)
        .await
        .response
        .send(Reply::Text("waiting for the choice"))
        .unwrap();
    let question = session
        .wait_for_agent("reviewer")
        .await
        .unwrap()
        .questions
        .into_iter()
        .next()
        .unwrap();

    // A second sender queues a task for the same recipient while it awaits a reply.
    session
        .create_agent("second-agent", "other", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new(
            "other-task",
            "other",
            "request the second report",
        ))
        .unwrap();
    next_call(calls)
        .await
        .response
        .send(Reply::Tool(
            "delegate",
            serde_json::json!({
                "to":"reviewer", "task":"second independent review"
            }),
        ))
        .unwrap();
    let other = next_call(calls).await;
    let other_turn = other.request.turn;
    // Delivery can queue behind an older assignment. Report both requests separately.
    let events = session.events(0, 512).unwrap();
    let receipt = events
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::ToolResult {
                turn,
                structured: Some(data),
                ..
            } if *turn == other_turn => Some(data),
            _ => None,
        })
        .unwrap();
    assert_eq!(receipt["task_preview"], "second independent review");
    assert_eq!(receipt["status"], "waiting");
    assert_eq!(receipt["needs_reply"], true);
    assert_eq!(receipt["assignment_task"], "read the report");
    assert_eq!(receipt["assignment"]["sender"], "worker");
    assert_ne!(receipt["assignment"]["request"], receipt["request"]);
    other
        .response
        .send(Reply::Text("waiting for second report"))
        .unwrap();
    (
        parent.request.turn,
        worker.request.turn,
        other_turn,
        question.id,
    )
}

#[tokio::test]
async fn nested_delegation_keeps_question_and_long_result_with_the_requester() {
    let (_root, session, mut calls, _tool) = open_authorized(
        Arc::new(TrustedLocal),
        kuku::RuntimeLimits {
            max_pending_inputs: 1,
            ..Default::default()
        },
    )
    .await;
    let (parent_turn, worker_turn, other_turn, question) =
        queue_second_review(&session, &mut calls).await;
    session
        .reply_question("answer", "reviewer", &question, "use the first report")
        .unwrap();
    // There has been no yield since the answer was committed.
    assert!(
        session
            .withdraw_input("withdraw-answer", "reviewer", "answer")
            .is_err()
    );
    let answer = next_call(&mut calls).await;
    assert!(
        answer
            .request
            .body
            .to_string()
            .contains("use the first report")
    );
    assert!(
        !answer
            .request
            .body
            .to_string()
            .contains("second independent review")
    );
    answer.response.send(Reply::LongAnswer).unwrap();

    let a = next_call(&mut calls).await;
    let b = next_call(&mut calls).await;
    let (worker_result, second_review) = if a.request.turn == worker_turn {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(worker_result.request.turn, worker_turn);
    assert!(
        worker_result
            .request
            .body
            .to_string()
            .contains("<kuku_output_refs>")
    );
    assert!(
        second_review
            .request
            .body
            .to_string()
            .contains("second independent review")
    );
    let deliveries = session.events(0, 512).unwrap();
    let (text, delivery) = deliveries
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::MessageUser {
                conversation,
                text,
                source: InputSource::Result { agent, .. },
                delivery,
                ..
            } if conversation == "worker" && agent == "reviewer" => Some((text, delivery)),
            _ => None,
        })
        .unwrap();
    assert!(text.len() <= 8192 && text.contains("Truncated"));
    let output = &delivery.values[0].id;
    let read = |agent| session.read_agent_output(agent, output, &kuku::OutputRead::default());
    assert_eq!(
        "长文".repeat(2048),
        read("worker")
            .unwrap()
            .segments
            .into_iter()
            .map(|s| s.text)
            .collect::<String>()
    );
    assert!(read("main").is_err() && read("other").is_err());
    second_review
        .response
        .send(Reply::Text("second report complete"))
        .unwrap();
    let second = next_call(&mut calls).await;
    assert_eq!(other_turn, second.request.turn);
    assert!(
        second
            .request
            .body
            .to_string()
            .contains("second report complete")
    );
    assert!(!second.request.body.to_string().contains("长文"));
    second.response.send(Reply::Text("other finished")).unwrap();
    worker_result
        .response
        .send(Reply::Text("first report verified"))
        .unwrap();
    let final_call = next_call(&mut calls).await;
    assert_eq!(parent_turn, final_call.request.turn);
    let body = final_call.request.body.to_string();
    assert!(body.contains("first report verified") && !body.contains("second report complete"));
    final_call
        .response
        .send(Reply::Text("main finished"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();
}

async fn reopen_in_flight(
    root: &tempfile::TempDir,
    session: Session,
) -> (Session, mpsc::UnboundedReceiver<Call>) {
    // Keep exactly the committed journal before shutdown, while the model is in flight.
    let lines = session.events(0, 512).unwrap().len();
    reopen_through(root, session, lines).await
}

async fn reopen_through(
    root: &tempfile::TempDir,
    session: Session,
    lines: usize,
) -> (Session, mpsc::UnboundedReceiver<Call>) {
    let path = session.events_path().to_owned();
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some(session.id().into());
    let (model, calls) = mpsc::unbounded_channel();
    options.model_adapter = Some(Arc::new(Model(model)));
    options.authorizer = Arc::new(TrustedLocal);
    session.close().await.unwrap();
    drop(session);
    let bytes = std::fs::read(&path).unwrap();
    let end: usize = bytes
        .split_inclusive(|b| *b == b'\n')
        .take(lines)
        .map(<[u8]>::len)
        .sum();
    std::fs::write(&path, &bytes[..end]).unwrap();

    (Session::open(options).await.unwrap(), calls)
}

#[tokio::test]
async fn foreground_wait_distinguishes_a_running_descendant_from_an_interrupted_one() {
    let (root, session, mut calls, _) = open_model().await;
    let (parent, worker) = start_delegation(&session, &mut calls).await;
    parent
        .response
        .send(Reply::Text("waiting for worker"))
        .unwrap();
    let (worker, _review) = delegate_pair(
        worker,
        &mut calls,
        serde_json::json!({"name":"reviewer", "task":"verify the report"}),
    )
    .await;
    worker
        .response
        .send(Reply::Text("waiting for review"))
        .unwrap();
    for agent in ["main", "worker"] {
        assert_eq!(
            session.wait_for_agent(agent).await.unwrap().status,
            AgentStatus::Waiting
        );
        assert!(session.foreground_wait(agent).unwrap().is_none());
    }

    let (session, mut calls) = reopen_in_flight(&root, session).await;
    assert_eq!(
        session.agent("reviewer").unwrap().status,
        AgentStatus::Interrupted
    );
    let receipt = session
        .send(Input::new("note", "main", "check again"))
        .unwrap();
    let progress = next_call(&mut calls).await;
    assert_eq!(progress.request.agent, "main");
    progress
        .response
        .send(Reply::Text("still waiting"))
        .unwrap();
    assert!(matches!(
        tokio::time::timeout(WAIT, session.wait_for_input(&receipt))
            .await
            .unwrap()
            .unwrap(),
        kuku::InputOutcome::Waiting { .. }
    ));
    for agent in ["main", "worker"] {
        assert!(matches!(
            session.foreground_wait(agent).unwrap(),
            Some(kuku::ForegroundWait::Blocked)
        ));
    }
    assert!(session.pending_wakes().is_empty());
    assert!(calls.try_recv().is_err());
    session.advance("reviewer").unwrap();
    let review = next_call(&mut calls).await;
    assert_eq!(review.request.agent, "reviewer");
    assert!(session.foreground_wait("main").unwrap().is_none());
    review.response.send(Reply::Text("verified")).unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    let Some(kuku::ForegroundWait::Wake(result)) = session.foreground_wait("main").unwrap() else {
        panic!("the reopened worker must be ready for the review result");
    };
    assert_eq!(result.agent, "worker");
    assert!(session.wake_input(&result).unwrap());
    for agent in ["worker", "main"] {
        let resumed = next_call(&mut calls).await;
        assert_eq!(resumed.request.agent, agent);
        resumed.response.send(Reply::Text("done")).unwrap();
    }
    assert_eq!(
        session.wait_for_agent("main").await.unwrap().status,
        AgentStatus::Idle
    );
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn list_agents_and_foreground_wait_only_offer_unanswered_approvals() {
    #[derive(Debug)]
    struct DeferCommands;
    impl ToolAuthorizer for DeferCommands {
        fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
            Ok(if action.tool.name == "run_command" {
                AuthorizationDecision::Defer
            } else {
                AuthorizationDecision::Allow
            })
        }
    }

    async fn check_page(session: &Session, calls: &mut mpsc::UnboundedReceiver<Call>, id: &str) {
        session
            .send(Input::new(id, "observer", "check status"))
            .unwrap();
        let inspect = next_call(calls).await;
        assert_eq!(inspect.request.agent, "observer");
        inspect
            .response
            .send(Reply::Tool(
                "list_agents",
                serde_json::json!({"after":"observer", "limit":1}),
            ))
            .unwrap();
        let listed = next_call(calls).await;
        let page = session
            .events(0, 512)
            .unwrap()
            .into_iter()
            .find_map(|event| match event.payload {
                EventPayload::ToolResult {
                    turn, structured, ..
                } if turn == inspect.request.turn => structured,
                _ => None,
            })
            .unwrap();
        let worker = session.agent("worker").unwrap();
        let row = &page["agents"][0];
        assert_eq!(row["address"], worker.address);
        assert_eq!(row["status"], serde_json::json!(worker.status));
        assert_eq!(
            row["needs_approval"].as_bool(),
            worker.permission.is_some().then_some(true)
        );
        listed.response.send(Reply::Text("checked")).unwrap();
        session.wait_for_agent("observer").await.unwrap();
    }

    let (root, session, mut calls, _) =
        open_authorized(Arc::new(DeferCommands), Default::default()).await;
    session
        .create_agent("watch", "observer", AgentConfig::default())
        .unwrap();
    let (parent, worker) = start_delegation(&session, &mut calls).await;
    parent.response.send(Reply::Text("waiting")).unwrap();
    worker
        .response
        .send(Reply::Tool(
            "run_command",
            common::shell_args("echo pending"),
        ))
        .unwrap();
    let permission = session
        .wait_for_agent("worker")
        .await
        .unwrap()
        .permission
        .unwrap();
    ready(&session, AgentStatus::Waiting).await;
    check_page(&session, &mut calls, "before").await;
    let (session, mut calls) = reopen_in_flight(&root, session).await;
    assert!(matches!(
        session.foreground_wait("main").unwrap(),
        Some(kuku::ForegroundWait::Permission(approval))
            if approval.kind == kuku::ApprovalKind::Tool && approval.request == permission
    ));
    check_page(&session, &mut calls, "pending").await;

    let reply = session
        .reply_permission("deny", "worker", &permission.id, false)
        .unwrap();
    assert!(session.agent("worker").unwrap().permission.is_none());
    let through = session
        .events(0, 512)
        .unwrap()
        .iter()
        .position(|event| event.id == reply.event_id)
        .unwrap()
        + 1;
    let (session, mut calls) = reopen_through(&root, session, through).await;
    let recovered = session.agent("worker").unwrap();
    assert_eq!(recovered.status, AgentStatus::Idle);
    assert!(recovered.permission.is_none() && session.pending_approvals().is_empty());
    check_page(&session, &mut calls, "replied").await;
    assert!(matches!(
        session.foreground_wait("main").unwrap(),
        Some(kuku::ForegroundWait::Blocked)
    ));
    assert!(calls.try_recv().is_err());
    session.advance("worker").unwrap();
    let resumed = next_call(&mut calls).await;
    assert_eq!(resumed.request.agent, "worker");
    resumed.response.send(Reply::Text("denied")).unwrap();
    session.wait_for_agent("worker").await.unwrap();
    check_page(&session, &mut calls, "done").await;
    session.close().await.unwrap();
}

#[tokio::test]
async fn history_switch_preserves_queued_delegations_but_cancels_abandoned_work() {
    let (root, session, mut calls, _tool) = open_model().await;
    session
        .create_agent("create-worker", "worker", AgentConfig::default())
        .unwrap();
    session
        .send(Input::new("old", "worker", "old task"))
        .unwrap();
    next_call(&mut calls)
        .await
        .response
        .send(Reply::Text("done"))
        .unwrap();
    session.wait_for_agent("worker").await.unwrap();
    let point = session.history_points("worker", u64::MAX, 1).pop().unwrap();

    session
        .send(Input::new("active", "worker", "in progress"))
        .unwrap();
    let _busy = next_call(&mut calls).await;
    session
        .send(Input::new("start", "main", "collect the result"))
        .unwrap();
    next_call(&mut calls)
        .await
        .response
        .send(Reply::Tool(
            "delegate",
            serde_json::json!({"to":"worker", "task":"review the change"}),
        ))
        .unwrap();
    let _parent = next_call(&mut calls).await;
    session
        .jump_history_command("switch", "worker", point.event_id, None)
        .await
        .unwrap();
    assert_eq!(session.pending_inputs("worker").unwrap().len(), 1);
    session.advance("worker").unwrap();
    let _review = next_call(&mut calls).await;
    let assignment = session.agent("worker").unwrap().assignment.unwrap();
    assert_eq!(assignment.sender, "main");

    let (session, mut calls) = reopen_in_flight(&root, session).await;
    session
        .jump_history_command("abandon", "worker", point.event_id, None)
        .await
        .unwrap();
    assert!(session.agent("worker").unwrap().assignment.is_none());
    session
        .send(Input::new("private", "worker", "unrelated question"))
        .unwrap();
    next_call(&mut calls)
        .await
        .response
        .send(Reply::Text("private answer"))
        .unwrap();
    session.wait_for_agent("worker").await.unwrap();
    let results = session.pending_inputs("main").unwrap();
    assert_eq!(results.len(), 1);
    assert!(matches!(&results[0].input.source, InputSource::Result {
        request, status: kuku::DelegationStatus::Cancelled, ..
    } if *request == assignment.request));
    session.close().await.unwrap();
}

#[tokio::test]
async fn recovery_resumes_the_admitted_reply_ahead_of_an_earlier_queued_assignment() {
    let (root, session, mut calls, _tool) = open_model().await;
    let (_, _, _, question) = queue_second_review(&session, &mut calls).await;
    session
        .reply_question("answer", "reviewer", &question, "use the first report")
        .unwrap();
    let _in_flight = next_call(&mut calls).await;

    let (session, mut calls) = reopen_in_flight(&root, session).await;
    session.advance("reviewer").unwrap();
    let first = next_call(&mut calls).await;
    let body = first.request.body.to_string();
    assert_eq!(body.matches("use the first report").count(), 1);
    assert!(!body.contains("second independent review"));
    first.response.send(Reply::Text("first recovered")).unwrap();
    let second = next_call(&mut calls).await;
    assert!(
        second
            .request
            .body
            .to_string()
            .contains("second independent review")
    );
    second
        .response
        .send(Reply::Text("second recovered"))
        .unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    for (sender, expected) in [("worker", "first recovered"), ("other", "second recovered")] {
        let pending = session.pending_inputs(sender).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].input.text, expected);
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn withdrawing_a_queued_assignment_and_ending_the_active_one_notify_each_sender_once() {
    for failed in [false, true] {
        let (_root, session, mut calls, _tool) = open_model().await;
        let (parent, worker) = start_delegation(&session, &mut calls).await;
        parent.response.send(Reply::Text("checking")).unwrap();
        session
            .create_agent("other-agent", "other", AgentConfig::default())
            .unwrap();
        session
            .send(Input::new("other-task", "other", "get another review"))
            .unwrap();
        next_call(&mut calls)
            .await
            .response
            .send(Reply::Tool(
                "delegate",
                serde_json::json!({
                    "to":"worker","task":"queued review"
                }),
            ))
            .unwrap();
        let other = next_call(&mut calls).await;
        other.response.send(Reply::Text("in progress")).unwrap();
        let queued = session.pending_inputs("worker").unwrap().pop().unwrap();
        let withdraw = || {
            session
                .withdraw_input("withdraw", "worker", &queued.receipt.command_id)
                .unwrap()
        };
        assert_eq!(withdraw(), withdraw());
        let withdrawn = next_call(&mut calls).await;
        assert_eq!(other.request.turn, withdrawn.request.turn);
        assert_eq!(
            1,
            withdrawn
                .request
                .body
                .to_string()
                .matches("Request withdrawn.")
                .count()
        );
        withdrawn.response.send(Reply::Text("withdrawn")).unwrap();
        if failed {
            worker
                .response
                .send(Reply::TemporaryFailure(ProviderFailureKind::InvalidRequest))
                .unwrap();
        } else {
            session.cancel("worker").await.unwrap();
        }
        let final_call = next_call(&mut calls).await;
        assert_eq!(parent.request.turn, final_call.request.turn);
        let expected = if failed { "failed" } else { "cancelled" };
        let body = final_call.request.body.to_string();
        if !failed {
            assert_eq!(
                body.matches("Execution cancelled. Stop source: host.")
                    .count(),
                1
            );
        }
        assert!(
            body.contains(&format!("status=\\\"{expected}\\\"")),
            "{expected}"
        );
        assert!(
            session
                .agent("main")
                .unwrap()
                .pending_delegations
                .is_empty()
        );
        final_call.response.send(Reply::Text("reported")).unwrap();
        ready(&session, AgentStatus::Idle).await;
        assert!(calls.try_recv().is_err());
        if failed {
            // The accepted task is staged for retry, but its failure has already been delivered.
            session.advance("worker").unwrap();
            session.cancel("worker").await.unwrap();
            assert_eq!(session.agent("main").unwrap().pending_inputs, 0);
            assert_eq!(session.agent("main").unwrap().status, AgentStatus::Idle);
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn a_late_result_survives_reopen_without_restarting_a_stopped_parent() {
    let root = tempfile::tempdir().unwrap();
    let (model, mut calls) = mpsc::unbounded_channel();
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some("stopped-parent".into());
    options.model_adapter = Some(Arc::new(Model(model)));
    options.authorizer = Arc::new(TrustedLocal);
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let (parent, worker) = start_delegation(&session, &mut calls).await;
    parent.response.send(Reply::Text("checking")).unwrap();
    session.cancel("main").await.unwrap();
    assert_eq!(
        AgentStatus::Running,
        session.agent("worker").unwrap().status
    );
    worker
        .response
        .send(Reply::Text("late completion"))
        .unwrap();
    session.wait_for_agent("worker").await.unwrap();
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    session.close().await.unwrap();
    drop(session);
    let reopened = Session::open(options).await.unwrap();
    let stopped = reopened.agent("main").unwrap();
    assert_eq!(AgentStatus::Stopped, stopped.status);
    assert_eq!(1, stopped.pending_inputs);
    assert!(calls.try_recv().is_err());
    reopened.advance("main").unwrap();
    let resumed = next_call(&mut calls).await;
    assert_eq!(
        1,
        resumed
            .request
            .body
            .to_string()
            .matches("late completion")
            .count()
    );
    resumed.response.send(Reply::Text("final")).unwrap();
    ready(&reopened, AgentStatus::Idle).await;
    assert_eq!(0, reopened.agent("main").unwrap().pending_inputs);
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn cancelling_a_tool_batch_settles_undispatched_calls_and_new_send_restarts() {
    let (_root, session, mut calls, tool) = open_model().await;
    session
        .send(Input::new("start", "main", "start tool batch"))
        .unwrap();
    let first = next_call(&mut calls).await;
    first
        .response
        .send(Reply::Tools(vec!["a".into(), "b".into()]))
        .unwrap();
    tokio::time::timeout(WAIT, tool.started.notified())
        .await
        .unwrap();
    let execution = session.agent("main").unwrap().execution_id.unwrap();
    session
        .cancel_execution("cancel-batch", "main", execution, kuku::StopRequester::User)
        .await
        .unwrap();
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    let events = session.events(0, 128).unwrap();
    let cancelled = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                ..
            } if status == "cancelled" => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(vec!["a", "b"], cancelled);
    assert!(!events.iter().any(|event| matches!(&event.payload, EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched" && value["tool_call_id"] == "b")));
    session
        .send(Input::new("again", "main", "continue with fresh input"))
        .unwrap();
    let fresh = next_call(&mut calls).await;
    assert!(fresh.request.turn > first.request.turn);
    fresh
        .response
        .send(Reply::Text("done after restart"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();
}

#[tokio::test]
async fn retry_uses_the_prepared_body_and_leaves_new_input_and_selection_for_the_next_step() {
    let (_root, session, mut calls, tool) = open_model().await;
    let mut observer = session.observe(0);
    session
        .send(Input::new(
            "start",
            "main",
            "start with the original selection",
        ))
        .unwrap();
    let first = next_call(&mut calls).await;
    let original_execution = session.agent("main").unwrap().execution_id.unwrap();
    session
        .configure_agent(
            "select",
            "main",
            AgentConfig {
                connection: Some("anthropic".into()),
                model: Some("updated-fixture-model".into()),
                ..AgentConfig::default()
            },
        )
        .unwrap();
    assert_ne!(
        session.agent("main").unwrap().active_config.unwrap().model,
        Some("updated-fixture-model".into())
    );
    session
        .send(Input::new(
            "steer",
            "main",
            "wait for the next prepared request",
        ))
        .unwrap();
    first
        .response
        .send(Reply::TemporaryFailure(ProviderFailureKind::RateLimited))
        .unwrap();

    let retry = next_call(&mut calls).await;
    assert_eq!(first.request.request_id, retry.request.request_id);
    assert_eq!(first.request.turn, retry.request.turn);
    assert_eq!(first.request.body, retry.request.body);
    let first_body_hash = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&first.request.body).unwrap())
    );
    assert_eq!(
        first_body_hash,
        format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&retry.request.body).unwrap())
        )
    );
    assert_eq!(first.request.model, retry.request.model);
    assert_eq!(
        InputStatus::Queued,
        session.input_status("main", "steer").unwrap()
    );
    retry.response.send(Reply::Tools(vec!["a".into()])).unwrap();
    tokio::time::timeout(WAIT, tool.started.notified())
        .await
        .unwrap();
    tool.finished.notify_one();
    let next = next_call(&mut calls).await;
    assert_eq!(first.request.turn, next.request.turn);
    assert_eq!("updated-fixture-model", next.request.model);
    assert!(
        next.request
            .body
            .to_string()
            .contains("wait for the next prepared request")
    );
    next.response.send(Reply::Text("finished")).unwrap();
    ready(&session, AgentStatus::Idle).await;
    let facts = session.events(0, 256).unwrap();
    let prepared_hash = facts
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.step_prepared"
                    && value["request_id"].as_str() == Some(first.request.request_id.as_str()) =>
            {
                value["body_hash"].as_str()
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(first_body_hash, prepared_hash);
    assert_eq!(2, facts.iter().filter(|event| matches!(&event.payload, EventPayload::Unknown(value) if value["kind"] == "runtime.step_prepared")).count());
    assert_eq!(1, facts.iter().filter(|event| matches!(&event.payload, EventPayload::Unknown(value) if value["kind"] == "runtime.model_retry" && value["phase"] == "started" && value["attempt"] == 2)).count());
    assert_eq!(3, session.agent("main").unwrap().usage.model_requests);
    let mut tagged = false;
    while let Some(observation) = observer.try_next().unwrap() {
        if let Observation::Live {
            execution_id,
            turn,
            after,
            ..
        } = observation
        {
            assert_eq!(original_execution, execution_id);
            assert_eq!(first.request.turn, turn);
            assert!(
                execution_id < after
                    && after <= EventStore::read_head(session.events_path()).unwrap()
            );
            tagged = true;
        }
    }
    assert!(tagged);
    session.close().await.unwrap();
}

#[tokio::test]
async fn long_turn_accepts_input_and_can_finish_or_be_cancelled() {
    for complete in [true, false] {
        let (_root, session, mut calls, tool) = open_model().await;
        session
            .send(Input::new(
                "start",
                "main",
                "continue through several tool steps",
            ))
            .unwrap();
        for step in 1..=21 {
            let call = next_call(&mut calls).await;
            assert_eq!(format!("req_{step}"), call.request.request_id);
            if step == 20 {
                session
                    .send(Input::new("steer", "main", "consider this active update"))
                    .unwrap();
            }
            call.response
                .send(Reply::Tools(vec![format!("tool-{step}")]))
                .unwrap();
            tokio::time::timeout(WAIT, tool.started.notified())
                .await
                .unwrap();
            tool.finished.notify_one();
        }
        let last = next_call(&mut calls).await;
        assert_eq!("req_22", last.request.request_id);
        assert!(
            last.request
                .body
                .to_string()
                .contains("consider this active update")
        );
        if complete {
            last.response
                .send(Reply::Text("finished naturally"))
                .unwrap();
            ready(&session, AgentStatus::Idle).await;
            assert_eq!(
                Some("finished naturally"),
                session.agent("main").unwrap().last_output.as_deref()
            );
        } else {
            session.cancel("main").await.unwrap();
            assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
            assert!(last.response.send(Reply::Text("stale response")).is_err());
        }
        assert_eq!(22, session.agent("main").unwrap().usage.model_requests);
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn original_creation_intent_recovers_a_claim_only_journal() {
    let root = tempfile::tempdir().unwrap();
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some("partial-create".into());
    let input = Input {
        activation: Activation::Enqueue,
        ..Input::new("initial", "main", "initial material")
    };
    let config = AgentConfig::default();
    let session = Session::open_for_creation(options.clone(), &input, &config)
        .await
        .unwrap();
    let path = session.events_path().to_path_buf();
    drop(session);
    let bytes = std::fs::read(&path).unwrap();
    let first = bytes.iter().position(|byte| *byte == b'\n').unwrap();
    std::fs::write(&path, &bytes[..=first]).unwrap();

    let collision = Input::new("different", "main", "initial material");
    assert!(matches!(
        Session::open_for_creation(options.clone(), &collision, &config).await,
        Err(Error::SessionCreationConflict(_))
    ));
    assert_eq!(1, EventStore::read_head(&path).unwrap());
    let resumed = Session::open_for_creation(options.clone(), &input, &config)
        .await
        .unwrap();
    assert!(
        matches!(&resumed.events(1, 1).unwrap()[0].payload, EventPayload::SessionCreated { session_id, .. } if session_id == "partial-create")
    );
    let created = resumed
        .create_agent("create", "main", config.clone())
        .unwrap();
    drop(resumed);
    let resumed = Session::open_for_creation(options, &input, &config)
        .await
        .unwrap();
    assert_eq!(
        created,
        resumed.create_agent("create", "main", config).unwrap()
    );
    let delivered = resumed.send(input.clone()).unwrap();
    assert_eq!(delivered, resumed.send(input).unwrap());
    resumed.close().await.unwrap();
    assert_eq!(
        Some((delivered, Some(InputStatus::Queued))),
        Session::read_receipt(&path, "initial").unwrap()
    );
}

#[tokio::test]
async fn a_directed_message_and_an_automatic_result_resume_the_same_turn() {
    let (_root, session, mut calls, _tool) = open_model().await;
    session
        .create_agent("create-reviewer", "reviewer", AgentConfig::default())
        .unwrap();
    let (parent, worker) = start_delegation(&session, &mut calls).await;
    let turn = parent.request.turn;
    parent.response.send(Reply::Text("checking")).unwrap();
    session
        .send(next_turn("later", "defer this separate task"))
        .unwrap();
    session
        .send(Input {
            source: InputSource::Agent("reviewer".into()),
            ..Input::new("finding", "main", "The parser drops the last column.")
        })
        .unwrap();
    let next = next_call(&mut calls).await;
    assert_eq!(turn, next.request.turn);
    let body = next.request.body.to_string();
    assert!(body.contains("The parser drops the last column."));
    assert!(!body.contains("defer this separate task"));
    assert_eq!(
        AgentStatus::Running,
        session.agent("worker").unwrap().status
    );
    next.response
        .send(Reply::Text("review in progress"))
        .unwrap();
    worker
        .response
        .send(Reply::Tool(
            "send_message",
            serde_json::json!({"to":"main","message":"for later","wake":false}),
        ))
        .unwrap();
    let worker = next_call(&mut calls).await;
    assert_ne!(worker.request.turn, turn);
    let note = session.pending_inputs("main").unwrap().pop().unwrap().input;
    assert_eq!(note.timing, InputTiming::NextTurn);
    assert_eq!(note.activation, Activation::Enqueue);
    worker
        .response
        .send(Reply::Text("verification complete"))
        .unwrap();
    let result = next_call(&mut calls).await;
    assert_eq!(turn, result.request.turn);
    let body = result.request.body.to_string();
    assert_eq!(1, body.matches("verification complete").count());
    assert!(!body.contains("for later"));
    assert!(!body.contains("defer this separate task"));
    assert!(
        session
            .agent("main")
            .unwrap()
            .pending_delegations
            .is_empty()
    );
    result.response.send(Reply::Text("verified")).unwrap();
    let later = next_call(&mut calls).await;
    assert!(later.request.turn > turn);
    assert!(
        later
            .request
            .body
            .to_string()
            .contains("defer this separate task")
    );
    later
        .response
        .send(Reply::Text("separate task completed"))
        .unwrap();
    ready(&session, AgentStatus::Idle).await;
    session.close().await.unwrap();
}
