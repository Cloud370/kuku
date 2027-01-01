//! An embedding can change Turn and batch decisions using only the public SDK.

#[path = "session_harness/arguments.rs"]
mod arguments;
mod common;
#[path = "session_harness/guidance.rs"]
mod guidance;
#[path = "session_harness/large_batch.rs"]
mod large_batch;
#[path = "session_harness/permissions.rs"]
mod permissions;
#[path = "session_harness/portable.rs"]
mod portable;
#[path = "session_harness/recovery.rs"]
mod recovery;
#[path = "session_harness/script.rs"]
mod script;
#[path = "session_harness/settlement.rs"]
mod settlement;
#[path = "session_harness/startup.rs"]
mod startup;

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use common::SESSION_EVENT_TIMEOUT as WAIT;
use kuku::event::{EventPayload, EventStore, ModelStopReason};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{
    Action, Activation, AdapterFuture, AgentConfig, AgentStatus, BatchDecision, DefaultHarness,
    DelegationStatus, Harness, Input, InputOutcome, InputSource, InputStatus, ModelAdapter,
    ModelEvent, ModelRequest, ModelStream, ProposedCall, Receipt, Session, SessionOptions,
    ToolAccess, ToolAdapter, ToolCancellation, ToolOutput, ToolSpec, Turn,
};

type Call = (ModelRequest, oneshot::Sender<Reply>);

#[derive(Debug)]
struct Model(mpsc::UnboundedSender<Call>);

#[derive(Debug)]
enum Reply {
    Text(&'static str),
    Batch(Vec<(&'static str, &'static str, serde_json::Value)>),
}

impl ModelAdapter for Model {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let mut events = vec![ModelEvent::StreamStart {
                request_id: request.request_id.clone(),
            }];
            let (reply, receive) = oneshot::channel();
            self.0.send((request, reply)).unwrap();
            let reason = match receive.await.unwrap() {
                Reply::Text(text) => {
                    events.push(ModelEvent::TextDelta { text: text.into() });
                    ModelStopReason::EndTurn
                }
                Reply::Batch(calls) => {
                    for (index, (id, name, args)) in (0..).zip(calls) {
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
                }
            };
            events.extend([ModelEvent::StopReason { reason }, ModelEvent::StreamEnd]);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

fn options(root: &tempfile::TempDir) -> (SessionOptions, mpsc::UnboundedReceiver<Call>) {
    let mut config = common::test_config();
    common::set_test_model(&mut config, "openai", "fixture").think = kuku::config::ThinkLevel::Off;
    let mut options = SessionOptions::new(root.path(), root.path().join("data"), config);
    let (model, calls) = mpsc::unbounded_channel();
    options.session_id = Some("harness".into());
    options.model_adapter = Some(Arc::new(Model(model)));
    (options, calls)
}

async fn next(calls: &mut mpsc::UnboundedReceiver<Call>, agent: &str) -> Call {
    let call = timeout(WAIT, calls.recv()).await.unwrap().unwrap();
    assert_eq!(call.0.agent, agent);
    call
}

async fn wait(session: &Session, receipt: &Receipt) -> InputOutcome {
    timeout(WAIT, session.wait_for_input(receipt))
        .await
        .unwrap()
        .unwrap()
}

fn completed(turn: u64, text: &str) -> InputOutcome {
    InputOutcome::Completed {
        turn,
        output: Some(text.into()),
    }
}

const TASK: &str = "Check the parser's last column.";
const FINDING: &str = "The last column is missing.";

#[derive(Debug, Default)]
struct Coordinator {
    delegations: AtomicUsize,
}

impl Harness for Coordinator {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        assert_eq!(turn.agent, "main");
        assert!(turn.candidate.is_none());
        let inputs = turn.inputs()?;
        let task = &inputs[0].input;
        assert_eq!(task.source, InputSource::User);
        if task.command_id == "later" {
            assert_eq!(inputs.len(), 1);
            return Ok(Action::Deliver(task.text.clone()));
        }
        if let Some(review) = turn.delegations()?.pop() {
            assert_eq!(review.request.agent, "reviewer");
            if let Some(reply) = review.reply {
                assert_eq!(reply.status, DelegationStatus::Completed);
                return Ok(Action::Deliver(reply.text));
            }
            return Ok(if task.command_id == "optional" {
                Action::Deliver("Review requested.".into())
            } else {
                Action::WaitFor(review.request.command_id)
            });
        }
        // A synchronous retry loop can starve the Tokio timer on a single thread.
        if self.delegations.fetch_add(1, Ordering::SeqCst) != 0 {
            return Err(kuku::Error::InvalidArgument(
                "unexpected repeat delegation".into(),
            ));
        }
        Ok(Action::Delegate {
            to: "reviewer".into(),
            task: task.text.clone(),
            values: inputs[0].values.clone(),
        })
    }
}

fn create_agents(session: &Session) {
    for address in ["main", "reviewer"] {
        session
            .create_agent(
                &format!("create-{address}"),
                address,
                AgentConfig::default(),
            )
            .unwrap();
    }
}

async fn create_pair(options: SessionOptions) -> Session {
    let session = Session::open(options.with_harness("main", Arc::new(Coordinator::default())))
        .await
        .unwrap();
    create_agents(&session);
    session
}

fn assert_one_review(session: &Session, turn: u64, request: &str) {
    let main = session.agent("main").unwrap();
    assert_eq!(main.usage.model_requests, 0);
    assert!(main.pending_delegations.is_empty());
    assert_eq!(session.agent("reviewer").unwrap().usage.model_requests, 1);
    let events = session.events(0, 128).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(&event.payload,
                EventPayload::ToolCall { tool, .. } if tool == "delegate"
            ))
            .count(),
        1
    );
    let responses: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ModelResponse { conversation, .. } => Some(conversation.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(responses, ["reviewer"]);
    let messages: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::MessageUser {
                conversation,
                source,
                text,
                turn: owner,
                ..
            } => {
                if conversation == "main" {
                    assert_eq!(*owner, turn);
                }
                Some((conversation.as_str(), source.clone(), text.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        messages,
        [
            ("main", InputSource::User, TASK),
            (
                "reviewer",
                InputSource::Delegation {
                    agent: "main".into(),
                    request: request.into()
                },
                TASK
            ),
            (
                "main",
                InputSource::Result {
                    agent: "reviewer".into(),
                    request: request.into(),
                    status: DelegationStatus::Completed,
                },
                FINDING
            ),
        ]
    );
}

#[tokio::test]
async fn coordinator_can_forward_references_from_a_queued_input_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let session = create_pair(options.clone()).await;
    let evidence = "source data, not inline context";
    let value = session
        .save_named_value(
            "main",
            "source",
            kuku::NamedValueSource::Text(evidence.into()),
            false,
        )
        .await
        .unwrap();
    let mut input = Input::new("with-data", "main", TASK);
    input.activation = Activation::Enqueue;
    let receipt = session
        .send_with_values(input.clone(), std::slice::from_ref(&value.reference))
        .unwrap();
    assert!(
        session
            .read_agent_output(
                "reviewer",
                &value.reference.id,
                &kuku::OutputRead::default()
            )
            .is_err()
    );
    session.close().await.unwrap();
    drop(session);

    let mut restricted = options
        .clone()
        .with_harness("main", Arc::new(Coordinator::default()));
    restricted.limits.max_input_bytes = 8;
    let session = Session::open(restricted).await.unwrap();
    assert_eq!(
        session
            .send_with_values(input.clone(), std::slice::from_ref(&value.reference))
            .unwrap(),
        receipt
    );
    assert!(
        session.send(input).is_err(),
        "an id cannot be reused without the attachment"
    );
    assert!(session.advance("main").is_err());
    assert_eq!(session.agent("main").unwrap().pending_inputs, 1);
    session.close().await.unwrap();
    drop(session);

    let session = Session::open(options.with_harness("main", Arc::new(Coordinator::default())))
        .await
        .unwrap();
    session.advance("main").unwrap();
    let (review, reply) = next(&mut calls, "reviewer").await;
    let body = review.body.to_string();
    assert!(body.contains(&value.reference.id));
    assert!(!body.contains(evidence));
    assert!(!body.contains("<kuku_identity>"));
    let assignment = session.agent("reviewer").unwrap().assignment.unwrap();
    let chunk = session
        .read_agent_output(
            "reviewer",
            &value.reference.id,
            &kuku::OutputRead::default(),
        )
        .unwrap();
    assert_eq!(evidence.as_bytes(), chunk.segments[0].as_bytes());
    assert!(session.named_values("reviewer").unwrap().is_empty());
    let InputOutcome::Waiting { turn } = wait(&session, &receipt).await else {
        panic!("coordinator should wait for the reviewer");
    };
    reply.send(Reply::Text(FINDING)).unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    assert_eq!(wait(&session, &receipt).await, completed(turn, FINDING));
    assert_one_review(&session, turn, &assignment.request);
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_retry_restores_the_admitted_review_before_the_first_decision() {
    #[derive(Debug, Default)]
    struct FailsAfterReply(Coordinator);
    impl Harness for FailsAfterReply {
        fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
            if turn.delegations()?.iter().any(|task| task.reply.is_some()) {
                return Err(kuku::Error::InvalidArgument(
                    "interrupted after reply".into(),
                ));
            }
            self.0.next(turn)
        }
    }
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let session = Session::open(
        options
            .clone()
            .with_harness("main", Arc::new(FailsAfterReply::default())),
    )
    .await
    .unwrap();
    create_agents(&session);
    let receipt = session.send(Input::new("task", "main", TASK)).unwrap();
    let (_, reply) = next(&mut calls, "reviewer").await;
    assert!(matches!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { .. }
    ));
    reply.send(Reply::Text(FINDING)).unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    let interrupted = session.wait_for_agent("main").await.unwrap();
    assert_eq!(interrupted.status, AgentStatus::Interrupted);
    session.close().await.unwrap();
    drop(session);

    // A worker can be stopped between requeue and admission. Its first
    // decision must still see the task and reply together after another open.
    let paused = Session::open(
        options
            .clone()
            .with_harness("main", Arc::new(Coordinator::default())),
    )
    .await
    .unwrap();
    paused.advance("main").unwrap();
    paused.close().await.unwrap();
    drop(paused);

    let coordinator = Arc::new(Coordinator::default());
    let session = Session::open(options.with_harness("main", coordinator.clone()))
        .await
        .unwrap();
    session.advance("main").unwrap();
    let final_state = timeout(WAIT, session.wait_for_agent("main"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(coordinator.delegations.load(Ordering::SeqCst), 0);
    assert_eq!(final_state.status, AgentStatus::Idle);
    assert_ne!(final_state.turn, interrupted.turn);
    assert_eq!(final_state.last_output.as_deref(), Some(FINDING));
    // The original receipt still reports the first Turn's committed outcome.
    assert!(
        matches!(wait(&session, &receipt).await, InputOutcome::Interrupted { turn, .. } if Some(turn) == interrupted.turn)
    );
    assert_eq!(session.agent("reviewer").unwrap().usage.model_requests, 1);
    session.close().await.unwrap();
}

#[tokio::test]
async fn coordinator_delivers_the_selected_reply_and_resumes_only_with_its_harness() {
    let root = tempfile::tempdir().unwrap();
    let (options, calls) = options(&root);
    let session = create_pair(options.clone()).await;
    assert_coordinator_recovery(session, options, calls).await;
}

#[tokio::test]
async fn harness_bound_after_agent_creation_is_required_on_the_next_reopen() {
    let root = tempfile::tempdir().unwrap();
    let (options, calls) = options(&root);
    let initial = Session::open(options.clone()).await.unwrap();
    create_agents(&initial);
    initial.close().await.unwrap();
    drop(initial);

    let bound = options
        .clone()
        .with_harness("main", Arc::new(Coordinator::default()));
    let session = Session::open(bound).await.unwrap();
    assert_coordinator_recovery(session, options, calls).await;
}

async fn assert_coordinator_recovery(
    session: Session,
    options: SessionOptions,
    mut calls: mpsc::UnboundedReceiver<Call>,
) {
    let receipt = session.send(Input::new("review", "main", TASK)).unwrap();
    let (review, reply) = next(&mut calls, "reviewer").await;
    assert!(review.body.to_string().contains(TASK));
    let assignment = session.agent("reviewer").unwrap().assignment.unwrap();
    assert_eq!(assignment.sender, "main");
    let InputOutcome::Waiting { turn } = wait(&session, &receipt).await else {
        panic!("main must wait for the held review");
    };
    assert_eq!(
        session.agent("main").unwrap().pending_delegations[&assignment.request],
        "reviewer"
    );
    assert_eq!(session.active_execution_groups(), [["main", "reviewer"]]);
    assert!(!session.advance_needs_capacity("main").unwrap());
    reply.send(Reply::Text(FINDING)).unwrap();
    // The reviewer's settlement delivers the result and schedules its waiting sender.
    session.wait_for_agent("reviewer").await.unwrap();
    let answer = completed(turn, FINDING);
    assert_eq!(wait(&session, &receipt).await, answer);
    assert_one_review(&session, turn, &assignment.request);

    // Save the original bytes through delivery, before main admits the result.
    let path = session.events_path().to_owned();
    let events = session.events(0, 128).unwrap();
    let end = events
        .iter()
        .position(|event| event.payload.completed_turn() == Some(("reviewer", review.turn)))
        .unwrap();
    let journal = fs::read(&path).unwrap();
    let length: usize = journal
        .split_inclusive(|&byte| byte == b'\n')
        .take(end + 1)
        .map(<[u8]>::len)
        .sum();
    session.close().await.unwrap();
    drop(session);

    let reopened = Session::open(options.clone()).await.unwrap();
    assert_eq!(reopened.input_outcome(&receipt).unwrap(), answer);
    reopened.close().await.unwrap();
    drop(reopened);

    fs::write(&path, &journal[..length]).unwrap();
    assert_eq!(EventStore::read_head(&path).unwrap(), events[end].id);
    let missing = Session::open(options.clone()).await.unwrap();
    assert!(missing.needs_harness("main").unwrap());
    assert!(!missing.needs_harness("reviewer").unwrap());
    assert!(missing.active_executions().is_empty());
    assert_eq!(
        missing.input_outcome(&receipt).unwrap(),
        InputOutcome::Waiting { turn }
    );
    let pending = missing.pending_inputs("main").unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].input.text, FINDING);
    assert!(
        matches!(&pending[0].input.source, InputSource::Result { request, .. }
        if *request == assignment.request)
    );
    assert!(matches!(missing.advance("main"),
        Err(kuku::Error::InvalidArgument(message))
            if message.contains("main") && message.contains("requires its external Harness")
    ));
    assert!(missing.active_executions().is_empty());
    assert_eq!(missing.pending_inputs("main").unwrap(), pending);
    missing.close().await.unwrap();

    let restored = Session::open(options.with_harness("main", Arc::new(Coordinator::default())))
        .await
        .unwrap();
    assert!(!restored.needs_harness("main").unwrap());
    assert!(restored.active_executions().is_empty());
    assert_eq!(restored.pending_inputs("main").unwrap(), pending);
    restored.advance("main").unwrap();
    assert_eq!(wait(&restored, &receipt).await, answer);
    assert_one_review(&restored, turn, &assignment.request);
    restored.close().await.unwrap();
    assert!(calls.try_recv().is_err());
}

static LONG_REPLY: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| "First review. ".repeat(1000));

#[derive(Debug)]
struct TwoReviews(&'static str);

impl Harness for TwoReviews {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        let tasks = turn.delegations()?;
        assert_eq!(
            turn.first_pending_delegation()?,
            tasks
                .iter()
                .find(|task| task.reply.is_none())
                .map(|task| task.request.clone())
        );
        let recipients = ["reviewer", self.0];
        if let Some(to) = recipients.get(tasks.len()) {
            return Ok(Action::Delegate {
                to: (*to).into(),
                task: format!("Inspect part {}", tasks.len()),
                values: Vec::new(),
            });
        }
        assert_eq!(tasks.len(), 2);
        assert!(tasks[0].request.event_id < tasks[1].request.event_id);
        for (task, recipient) in tasks.iter().zip(recipients) {
            assert_eq!(task.request.agent, recipient);
            if task.reply.is_none() {
                return Ok(Action::WaitFor(task.request.command_id.clone()));
            }
        }
        let first = tasks[0].reply.as_ref().unwrap();
        assert_eq!(first.status, DelegationStatus::Completed);
        assert!(first.text.starts_with("First review."));
        assert!(first.text.len() < LONG_REPLY.len());
        assert_eq!(first.values.len(), 1);
        assert_eq!(first.values[0].bytes, LONG_REPLY.len() as u64);
        let second = tasks[1].reply.as_ref().unwrap();
        assert!(second.values.is_empty());
        assert_eq!(second.text, FINDING);
        Ok(Action::Deliver("Both reviewed.".into()))
    }
}

#[tokio::test]
async fn delegations_keep_dispatch_order_and_values_when_another_result_arrives_first() {
    for target in ["reviewer", "other"] {
        let root = tempfile::tempdir().unwrap();
        let (options, mut calls) = options(&root);
        let options = options.with_harness("main", Arc::new(TwoReviews(target)));
        let session = Session::open(options.clone()).await.unwrap();
        create_agents(&session);
        if target != "reviewer" {
            session
                .create_agent("create-other", target, AgentConfig::default())
                .unwrap();
        }
        let receipt = session.send(Input::new("review", "main", TASK)).unwrap();
        let InputOutcome::Waiting { turn } = wait(&session, &receipt).await else {
            panic!("main must wait for the first review");
        };
        let waiting = session.agent("main").unwrap();
        assert_eq!(waiting.pending_delegations.len(), 2);
        let request = waiting.waiting_for_delegation.as_ref().unwrap();
        assert_eq!(waiting.pending_delegations[request], "reviewer");
        let last = if target == "reviewer" {
            let (_, first) = next(&mut calls, target).await;
            first.send(Reply::Text(&LONG_REPLY)).unwrap();
            let (review, second) = next(&mut calls, target).await;
            second.send(Reply::Text(FINDING)).unwrap();
            review
        } else {
            let a = timeout(WAIT, calls.recv()).await.unwrap().unwrap();
            let b = timeout(WAIT, calls.recv()).await.unwrap().unwrap();
            let ((review, first), (other, second)) =
                if a.0.agent == target { (b, a) } else { (a, b) };
            assert_eq!(review.agent, "reviewer");
            assert_eq!(other.agent, target);
            assert_eq!(
                session.active_execution_groups(),
                [["main", "other", "reviewer"]]
            );
            let queued = session
                .send(Input {
                    activation: Activation::Enqueue,
                    ..Input::new("steer", "main", "Include both findings.")
                })
                .unwrap();
            second.send(Reply::Text(FINDING)).unwrap();
            session.wait_for_agent(target).await.unwrap();
            let still_waiting = session.wait_for_agent("main").await.unwrap();
            assert_eq!(still_waiting.status, AgentStatus::Waiting);
            assert_eq!(
                still_waiting.waiting_for_delegation,
                waiting.waiting_for_delegation
            );
            assert_eq!(
                session.input_outcome(&queued).unwrap(),
                InputOutcome::Queued
            );
            assert!(session.advance_needs_capacity("main").unwrap());
            assert_eq!(session.active_execution_groups(), [["main", "reviewer"]]);
            session.advance("main").unwrap();
            assert_eq!(
                wait(&session, &queued).await,
                InputOutcome::Waiting { turn }
            );
            first.send(Reply::Text(&LONG_REPLY)).unwrap();
            review
        };
        session.wait_for_agent("reviewer").await.unwrap();
        let answer = completed(turn, "Both reviewed.");
        assert_eq!(wait(&session, &receipt).await, answer);
        assert!(
            session
                .agent("main")
                .unwrap()
                .waiting_for_delegation
                .is_none()
        );
        assert!(calls.try_recv().is_err());

        // Reopen just before accepting the last outstanding reply.
        let path = session.events_path().to_owned();
        let end = session
            .events(0, 192)
            .unwrap()
            .iter()
            .position(|event| event.payload.completed_turn() == Some(("reviewer", last.turn)))
            .unwrap();
        let journal = fs::read(&path).unwrap();
        let len: usize = journal
            .split_inclusive(|&b| b == b'\n')
            .take(end + 1)
            .map(<[u8]>::len)
            .sum();
        session.close().await.unwrap();
        drop(session);
        fs::write(path, &journal[..len]).unwrap();
        let session = Session::open(options).await.unwrap();
        session.advance("main").unwrap();
        assert_eq!(wait(&session, &receipt).await, answer);
        assert!(calls.try_recv().is_err());
        session.close().await.unwrap();
    }
}

#[derive(Debug)]
struct DelegationPolicy(AuthorizationDecision);

impl ToolAuthorizer for DelegationPolicy {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        assert_eq!(action.agent, "main");
        assert_eq!(action.tool.name, "delegate");
        assert_eq!(action.args["to"], "reviewer");
        Ok(self.0)
    }
}

#[tokio::test]
async fn failed_harness_delegation_interrupts_once_with_the_underlying_error() {
    for (decision, status, cause) in [
        (AuthorizationDecision::Deny, "blocked", "denied"),
        (AuthorizationDecision::Defer, "blocked", "denied"),
        (AuthorizationDecision::Allow, "error", "does not exist"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (mut options, mut calls) = options(&root);
        options.authorizer = Arc::new(DelegationPolicy(decision));
        let coordinator = Arc::new(Coordinator::default());
        let session = Session::open(options.clone().with_harness("main", coordinator.clone()))
            .await
            .unwrap();
        session
            .create_agent("create-main", "main", AgentConfig::default())
            .unwrap();
        if decision != AuthorizationDecision::Allow {
            session
                .create_agent("create-reviewer", "reviewer", AgentConfig::default())
                .unwrap();
        }

        let receipt = session.send(Input::new("review", "main", TASK)).unwrap();
        if decision == AuthorizationDecision::Defer {
            assert!(matches!(
                wait(&session, &receipt).await,
                InputOutcome::Waiting { .. }
            ));
            let approval = session.agent("main").unwrap().permission.unwrap();
            session
                .reply_permission("deny", "main", &approval.id, false)
                .unwrap();
        }
        let outcome = wait(&session, &receipt).await;
        assert_eq!(coordinator.delegations.load(Ordering::SeqCst), 1);
        let InputOutcome::Interrupted {
            turn,
            error: Some(error),
        } = outcome
        else {
            panic!("expected an interrupted delegation, got {outcome:?}");
        };
        assert!(error.contains(cause), "{error}");
        let main = session.agent("main").unwrap();
        assert_eq!(main.status, AgentStatus::Interrupted);
        assert!(main.pending_delegations.is_empty());
        assert_eq!(main.usage.model_requests, 0);
        let events = session.events(0, 128).unwrap();
        let mut proposals = events.iter().filter_map(|event| match &event.payload {
            EventPayload::ToolCall {
                tool_call_id,
                tool,
                turn: owner,
                ..
            } if *owner == turn && tool == "delegate" => Some(tool_call_id),
            _ => None,
        });
        let id = proposals.next().unwrap();
        assert!(proposals.next().is_none());
        let results: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    turn: owner,
                    ..
                } if *owner == turn && tool_call_id == id => Some(status.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(results, [status]);
        assert!(calls.try_recv().is_err());
        let path = session.events_path().to_owned();
        let journal = fs::read(&path).unwrap();
        session.close().await.unwrap();
        drop(session);

        // Simulate an abrupt exit on either side of a denied action's paired result.
        for (index, event) in events.iter().enumerate().filter(|(_, event)| {
            matches!(
                &event.payload,
                EventPayload::PermissionDeny { tool_call_id, .. } |
                EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == id
            )
        }) {
            let length: usize = journal
                .split_inclusive(|&byte| byte == b'\n')
                .take(index + 1)
                .map(<[u8]>::len)
                .sum();
            fs::write(&path, &journal[..length]).unwrap();
            assert_eq!(EventStore::read_head(&path).unwrap(), event.id);
            let fresh = Arc::new(Coordinator::default());
            let reopened = Session::open(options.clone().with_harness("main", fresh.clone()))
                .await
                .unwrap();
            reopened.advance("main").unwrap();
            let after = reopened.wait_for_agent("main").await.unwrap();
            assert_eq!(fresh.delegations.load(Ordering::SeqCst), 0);
            assert_eq!(after.status, AgentStatus::Interrupted);
            assert!(after.permission.is_none());
            assert!(matches!(reopened.input_outcome(&receipt).unwrap(),
                InputOutcome::Interrupted { turn: original, error: Some(message) }
                    if original == turn && message.contains(status)));
            let recovered = reopened.events(0, 128).unwrap();
            assert_eq!(
                recovered
                    .iter()
                    .filter(|event| matches!(&event.payload, EventPayload::ToolCall { .. }))
                    .count(),
                1
            );
            assert_eq!(
                recovered
                    .iter()
                    .filter(|event| matches!(&event.payload, EventPayload::ToolResult { .. }))
                    .count(),
                1
            );
            reopened.close().await.unwrap();
        }
        assert!(calls.try_recv().is_err());
    }
}

#[tokio::test]
async fn approved_delegation_wakes_on_the_review_result_without_reopening() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    options.authorizer = Arc::new(DelegationPolicy(AuthorizationDecision::Defer));
    let session = create_pair(options).await;
    let receipt = session.send(Input::new("review", "main", TASK)).unwrap();
    let InputOutcome::Waiting { turn } = wait(&session, &receipt).await else {
        panic!("main should be waiting for approval");
    };
    let approval = session.agent("main").unwrap().permission.unwrap();
    assert_eq!(approval.tool, "delegate");
    assert!(calls.try_recv().is_err());
    session
        .reply_permission("approve", "main", &approval.id, true)
        .unwrap();

    let (_, reply) = next(&mut calls, "reviewer").await;
    let request = session
        .agent("reviewer")
        .unwrap()
        .assignment
        .unwrap()
        .request;
    // Hold the reviewer until the coordinator has committed its second wait.
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    let main = session.agent("main").unwrap();
    assert_eq!(main.pending_delegations[&request], "reviewer");
    assert!(main.permission.is_none());
    assert!(session.pending_approvals().is_empty());
    reply.send(Reply::Text(FINDING)).unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    assert_eq!(wait(&session, &receipt).await, completed(turn, FINDING));
    assert_one_review(&session, turn, &request);
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn withdrawing_steering_before_admission_preserves_the_delegation_wait() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let session = create_pair(options).await;
    let receipt = session.send(Input::new("review", "main", TASK)).unwrap();
    let (_, reply) = next(&mut calls, "reviewer").await;
    let request = session
        .agent("reviewer")
        .unwrap()
        .assignment
        .unwrap()
        .request;
    let InputOutcome::Waiting { turn } = wait(&session, &receipt).await else {
        panic!("main should be waiting for the reviewer");
    };

    // Keep both operations on this thread before the scheduled worker can run.
    let steering = session
        .send(Input::new("steer", "main", "Also check the header."))
        .unwrap();
    let withdrawn = session
        .withdraw_input("undo", "main", &steering.command_id)
        .unwrap();
    assert_eq!(withdrawn.status, InputStatus::Withdrawn);
    assert_eq!(
        session.input_outcome(&steering).unwrap(),
        InputOutcome::Withdrawn
    );
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    assert_eq!(
        session.agent("main").unwrap().pending_delegations[&request],
        "reviewer"
    );

    reply.send(Reply::Text(FINDING)).unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    assert_eq!(wait(&session, &receipt).await, completed(turn, FINDING));
    assert_one_review(&session, turn, &request);
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn queued_delegation_does_not_claim_the_reviewers_current_execution() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let session = create_pair(options).await;
    session
        .send(Input::new("own", "reviewer", "Separate work."))
        .unwrap();
    let (_, first) = next(&mut calls, "reviewer").await;
    let receipt = session.send(Input::new("review", "main", TASK)).unwrap();
    let InputOutcome::Waiting { turn } = wait(&session, &receipt).await else {
        panic!("the coordinator should be waiting for the queued task");
    };
    assert!(session.agent("reviewer").unwrap().assignment.is_none());
    assert_eq!(session.active_execution_groups(), [["reviewer"]]);
    first.send(Reply::Text("Separate answer.")).unwrap();
    let (_, review) = next(&mut calls, "reviewer").await;
    assert_eq!(session.active_execution_groups(), [["main", "reviewer"]]);
    review.send(Reply::Text(FINDING)).unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    assert_eq!(wait(&session, &receipt).await, completed(turn, FINDING));
    assert!(session.active_execution_groups().is_empty());
    session.close().await.unwrap();
}

#[tokio::test]
async fn late_optional_result_does_not_wake_or_join_unrelated_work() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let session = create_pair(options).await;
    let original = session.send(Input::new("optional", "main", TASK)).unwrap();
    let (review, reply) = next(&mut calls, "reviewer").await;
    let request = session
        .agent("reviewer")
        .unwrap()
        .assignment
        .unwrap()
        .request;
    let delegated = session.receipt(&request).unwrap().unwrap();
    let answer = wait(&session, &original).await;
    let turn = session.agent("main").unwrap().turn.unwrap();
    assert_eq!(answer, completed(turn, "Review requested."));
    assert_eq!(session.active_execution_groups(), [["reviewer"]]);
    let later = session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("later", "main", "Separate task.")
        })
        .unwrap();
    reply.send(Reply::Text(FINDING)).unwrap();
    session.wait_for_agent("reviewer").await.unwrap();
    assert_eq!(
        session.input_outcome(&delegated).unwrap(),
        completed(review.turn, FINDING)
    );
    let main = session.agent("main").unwrap();
    assert_eq!(main.status, AgentStatus::Idle);
    assert_eq!(main.turn, Some(turn));
    assert_eq!(session.input_outcome(&later).unwrap(), InputOutcome::Queued);
    session.advance("main").unwrap();
    let result = wait(&session, &later).await;
    let later_turn = session.agent("main").unwrap().turn.unwrap();
    assert_ne!(turn, later_turn);
    assert_eq!(result, completed(later_turn, "Separate task."));
    assert_eq!(session.input_outcome(&original).unwrap(), answer);
    assert!(
        !session.events(0, 128).unwrap().iter().any(|event| matches!(
            event.payload,
            EventPayload::MessageUser {
                source: InputSource::Result { .. },
                ..
            }
        ))
    );
    session.close().await.unwrap();
    assert!(calls.try_recv().is_err());
}

#[derive(Debug, Default)]
struct ConfirmAnswer(AtomicUsize);

impl Harness for ConfirmAnswer {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        match self.0.fetch_add(1, Ordering::SeqCst) {
            // Ask the question, then generate a draft while the user decides.
            0 | 1 => Ok(Action::Model),
            2..=4 => {
                let inputs = turn.inputs()?;
                let reply = inputs.iter().find(|input| {
                    matches!(&input.input.source, InputSource::QuestionReply { turn: owner, .. }
                        if *owner == turn.id)
                });
                Ok(Action::Deliver(reply.map_or_else(
                    || "provisional".into(),
                    |input| input.input.text.clone(),
                )))
            }
            _ => Err(kuku::Error::InvalidArgument(
                "required reply was never admitted".into(),
            )),
        }
    }
}

#[tokio::test]
async fn required_reply_reaches_the_harness_before_delivery_without_another_model_step() {
    for during_generation in [true, false] {
        let root = tempfile::tempdir().unwrap();
        let (options, mut calls) = options(&root);
        let session =
            Session::open(options.with_harness("main", Arc::new(ConfirmAnswer::default())))
                .await
                .unwrap();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        let receipt = session
            .send(Input::new("request", "main", "Choose a report format."))
            .unwrap();
        let (first, ask) = next(&mut calls, "main").await;
        ask.send(Reply::Batch(vec![(
            "format",
            "ask_user",
            json!({
                "question": "Which format?", "options": ["csv", "txt"], "required": true
            }),
        )]))
        .unwrap();
        let (draft, finish) = next(&mut calls, "main").await;
        let turn = first.turn;
        assert_eq!(draft.turn, turn);
        let question = session.agent("main").unwrap().questions.pop().unwrap();
        let answer = || {
            session
                .reply_question("answer", "main", &question.id, "txt")
                .unwrap()
        };
        let reply = if during_generation {
            let reply = answer();
            finish.send(Reply::Text("provisional")).unwrap();
            reply
        } else {
            finish.send(Reply::Text("provisional")).unwrap();
            assert_eq!(
                wait(&session, &receipt).await,
                InputOutcome::Waiting { turn }
            );
            answer()
        };

        let expected = completed(turn, "txt");
        assert_eq!(wait(&session, &receipt).await, expected);
        assert_eq!(session.input_outcome(&reply).unwrap(), expected);
        assert_eq!(session.agent("main").unwrap().usage.model_requests, 2);
        assert_eq!(
            session
                .events(0, 128)
                .unwrap()
                .iter()
                .filter(|event| matches!(
                    &event.payload, EventPayload::MessageUser {
                        turn: owner, source: InputSource::QuestionReply { request, .. }, ..
                    } if *owner == turn && request == &question.id
                ))
                .count(),
            1
        );
        assert!(calls.try_recv().is_err());
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn reopened_ask_user_renders_frozen_guidance_before_dispatch() {
    let frozen = "{% if optional %}FROZEN_OPTIONAL{% endif %}";
    for (template, dispatches, reopen_limit) in [
        (frozen, 1, None),
        ("{{ missing_guidance }}", 0, None),
        (frozen, 1, Some(4096)),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (mut options, mut calls) = options(&root);
        let prompts = root.path().join("prompts");
        let guidance = prompts.join("runtime/question-pending.md");
        fs::create_dir_all(guidance.parent().unwrap()).unwrap();
        fs::write(&guidance, template).unwrap();
        options.prompts_dir = Some(prompts.clone());
        options.permission_mode = kuku::permission::PermissionMode::Ask;
        let session = Session::open(options.clone()).await.unwrap();
        session
            .create_agent(
                "create",
                "main",
                AgentConfig {
                    no_skills: true,
                    tools: Some(vec!["ask_user".into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        let text = if reopen_limit.is_some() {
            "x".repeat(32 * 1024)
        } else {
            TASK.to_owned()
        };
        let input = session.send(Input::new("input", "main", text)).unwrap();
        let (first, ask) = next(&mut calls, "main").await;
        let schema = &first.body["tools"][0]["function"]["parameters"];
        assert_eq!(schema["properties"]["required"]["type"], "boolean");
        assert_eq!(
            schema["required"],
            json!(["question", "options", "required"])
        );
        assert_eq!(schema["additionalProperties"], false);
        ask.send(Reply::Batch(vec![(
            "format",
            "ask_user",
            json!({"question":"Which format?", "options":["csv","txt"], "required":false}),
        )]))
        .unwrap();
        let turn = first.turn;
        assert_eq!(wait(&session, &input).await, InputOutcome::Waiting { turn });
        let approval = session.agent("main").unwrap().permission.unwrap();
        let approved = session
            .reply_permission("approve", "main", &approval.id, true)
            .unwrap();
        let (_, finish) = next(&mut calls, "main").await;
        finish.send(Reply::Text("Done.")).unwrap();
        assert_eq!(wait(&session, &input).await, completed(turn, "Done."));

        // Restore exactly the committed approval, before the action ran.
        let path = session.events_path().to_owned();
        session.close().await.unwrap();
        drop(session);
        let journal = fs::read(&path).unwrap();
        let end: usize = journal
            .split_inclusive(|&byte| byte == b'\n')
            .take(usize::try_from(approved.event_id).unwrap())
            .map(<[u8]>::len)
            .sum();
        fs::write(&path, &journal[..end]).unwrap();
        assert_eq!(EventStore::read_head(&path).unwrap(), approved.event_id);
        fs::write(prompts.join("system.md"), [0xff]).unwrap();
        fs::write(guidance, "REPLACED").unwrap();

        options.limits.max_request_bytes = reopen_limit;
        let reopened = Session::open(options).await.unwrap();
        reopened.advance("main").unwrap();
        if reopen_limit.is_some() {
            // Only the next model Step needs to replay the oversized input.
            let outcome = wait(&reopened, &input).await;
            assert!(
                matches!(&outcome,
                    InputOutcome::Interrupted { error: Some(error), .. }
                        if error.contains("request-byte budget")
                ),
                "{outcome:?}"
            );
            assert!(calls.try_recv().is_err());
            let events = reopened.events(approved.event_id, 128).unwrap();
            let question = events.iter().find(|event| matches!(&event.payload,
                EventPayload::Unknown(value) if value["record"]["operation"] == "question_requested"
                    && value["record"]["request"]["tool_call_id"] == "format"
                    && value["record"]["guidance"] == "FROZEN_OPTIONAL"
            )).expect("the approved question must precede model replay");
            let results: Vec<_> = events
                .iter()
                .filter_map(|event| match &event.payload {
                    EventPayload::ToolResult {
                        tool_call_id,
                        status,
                        model_content,
                        ..
                    } if tool_call_id == "format" => Some((event.id, status, model_content)),
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 1);
            let (id, status, content) = results[0];
            assert!(question.id < id);
            assert_eq!(status, "ok");
            let receipt: serde_json::Value = serde_json::from_str(content).unwrap();
            assert_eq!(receipt["required"], false);
            assert_eq!(receipt["guidance"], "FROZEN_OPTIONAL");
            reopened.close().await.unwrap();
            continue;
        }
        let (followup, finish) = next(&mut calls, "main").await;
        assert_eq!(followup.turn, turn);
        let messages = followup.body["messages"].as_array().unwrap();
        assert!(messages.starts_with(first.body["messages"].as_array().unwrap()));
        let result = messages
            .iter()
            .find(|m| m["tool_call_id"] == "format")
            .unwrap();
        let content = result["content"].as_str().unwrap();
        if dispatches == 1 {
            let receipt: serde_json::Value = serde_json::from_str(content).unwrap();
            assert_eq!(receipt["required"], false);
            assert_eq!(receipt["guidance"], "FROZEN_OPTIONAL");
        } else {
            assert!(content.contains("runtime/question-pending.md"), "{content}");
        }
        assert_eq!(reopened.agent("main").unwrap().questions.len(), dispatches);
        let events = reopened.events(0, 128).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.payload.kind_name() == "runtime.tool_dispatched")
                .count(),
            dispatches
        );
        finish.send(Reply::Text("Done.")).unwrap();
        assert_eq!(wait(&reopened, &input).await, completed(turn, "Done."));
        reopened.close().await.unwrap();
    }
}

const READ: &str = "inspect_file";
const WRITE: &str = "change_file";
const REASON: &str = "Review permits read-only plans.";

#[derive(Debug, Default)]
struct ReadOnly {
    reviews: AtomicUsize,
    oversized: bool,
}

impl Harness for ReadOnly {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        DefaultHarness.next(turn)
    }

    fn review(&self, turn: &Turn<'_>, calls: &[ProposedCall<'_>]) -> kuku::Result<BatchDecision> {
        assert_eq!(turn.agent, "main");
        self.reviews.fetch_add(1, Ordering::SeqCst);
        assert_eq!(calls.len(), 2);
        for (call, id) in calls.iter().zip(["first", "second"]) {
            assert_eq!(call.id, id);
            assert!(matches!(call.name, READ | WRITE));
            assert_eq!(call.arguments, &json!({"path": id}));
            assert_eq!(call.read_only, call.name == READ);
        }
        Ok(if calls.iter().all(|call| call.read_only) {
            BatchDecision::Submit
        } else if self.oversized {
            BatchDecision::Decline(format!("{REASON} {}", "审批\u{1}\\\"".repeat(150_000)))
        } else {
            BatchDecision::Decline(REASON.into())
        })
    }
}

#[derive(Debug, Default)]
struct Host {
    checked: Mutex<Vec<String>>,
    executed: Mutex<Vec<String>>,
}

impl ToolAuthorizer for Host {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        self.checked
            .lock()
            .unwrap()
            .push(action.tool_call_id.clone());
        Ok(if action.args["path"] == "second" {
            AuthorizationDecision::Deny
        } else {
            AuthorizationDecision::Allow
        })
    }
}

#[derive(Debug)]
struct FileTool(&'static str, ToolAccess, Arc<Host>);

impl ToolAdapter for FileTool {
    fn definition(&self) -> ToolSpec {
        ToolSpec::new(
            self.0,
            "Operate on a file.",
            json!({"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}),
            self.1,
        )
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        _: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        self.2.executed.lock().unwrap().push(action.tool_call_id);
        Box::pin(async { Ok(ToolOutput::success("inspected")) })
    }
}

fn assert_batch(session: &Session, host: &Host, second: &str, oversized: bool) {
    let events = session.events(0, 128).unwrap();
    let mut calls = Vec::new();
    let mut results = Vec::new();
    for event in &events {
        match &event.payload {
            EventPayload::ToolCall {
                tool_call_id,
                tool,
                args,
                ..
            } => {
                assert_eq!(*args, json!({"path": tool_call_id}));
                calls.push((tool_call_id.as_str(), tool.as_str()));
            }
            EventPayload::ToolResult {
                tool_call_id,
                status,
                model_content,
                truncated,
                ..
            } => {
                if second == WRITE {
                    assert!(model_content.contains(REASON));
                    assert_eq!(*truncated, oversized);
                    assert!(model_content.len() <= 1024);
                }
                results.push((tool_call_id.as_str(), status.as_str()));
            }
            _ => {}
        }
    }
    assert_eq!(calls, [("first", READ), ("second", second)]);
    results.sort_unstable();
    let count = |kind: &str| {
        events
            .iter()
            .filter(|event| event.payload.kind_name() == kind)
            .count()
    };
    let mut checked = host.checked.lock().unwrap().clone();
    checked.sort_unstable();
    let executed = host.executed.lock().unwrap();
    if second == WRITE {
        assert_eq!(count("runtime.tool_batch_submitted"), 0);
        assert_eq!(count("runtime.tool_prepared"), 0);
        assert_eq!(count("runtime.tool_dispatched"), 0);
        assert!(checked.is_empty());
        assert!(executed.is_empty());
        assert_eq!(results, [("first", "blocked"), ("second", "blocked")]);
    } else {
        assert_eq!(count("runtime.tool_batch_submitted"), 1);
        assert_eq!(count("runtime.tool_prepared"), 2);
        assert_eq!(count("runtime.tool_dispatched"), 1);
        assert_eq!(checked, ["first", "second"]);
        assert_eq!(*executed, ["first"]);
        assert_eq!(results, [("first", "ok"), ("second", "blocked")]);
    }
}

#[tokio::test]
async fn review_precedes_preparation_and_submission_still_requires_host_authorization() {
    for (second, oversized) in [(WRITE, true), (WRITE, false), (READ, false)] {
        let root = tempfile::tempdir().unwrap();
        let (mut options, mut calls) = options(&root);
        let host = Arc::new(Host::default());
        let policy = Arc::new(ReadOnly {
            oversized,
            ..Default::default()
        });
        options.limits.max_preview_bytes = 1024;
        options.tools = vec![
            Arc::new(FileTool(READ, ToolAccess::Read, host.clone())),
            Arc::new(FileTool(WRITE, ToolAccess::Write, host.clone())),
        ];
        options.authorizer = host.clone();
        let options = options.with_harness("main", policy.clone());
        let session = Session::open(options.clone()).await.unwrap();
        session
            .create_agent(
                "create",
                "main",
                AgentConfig {
                    tools: Some(vec![READ.into(), WRITE.into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        let receipt = session
            .send(Input::new("plan", "main", "Review two files."))
            .unwrap();
        let (first, propose) = next(&mut calls, "main").await;
        propose
            .send(Reply::Batch(vec![
                ("first", READ, json!({"path": "first"})),
                ("second", second, json!({"path": "second"})),
            ]))
            .unwrap();
        let (followup, finish) = next(&mut calls, "main").await;
        assert_eq!(followup.turn, first.turn);
        let paired: Vec<_> = followup.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| message["tool_call_id"].as_str().unwrap())
            .collect();
        assert_eq!(paired, ["first", "second"]);
        finish.send(Reply::Text("Review complete.")).unwrap();
        assert_eq!(
            wait(&session, &receipt).await,
            completed(first.turn, "Review complete.")
        );
        assert_batch(&session, &host, second, oversized);
        session.close().await.unwrap();

        let reopened = Session::open(options).await.unwrap();
        assert_batch(&reopened, &host, second, oversized);
        reopened.close().await.unwrap();
        assert_eq!(policy.reviews.load(Ordering::SeqCst), 1);
        assert!(calls.try_recv().is_err());
    }
}

#[derive(Debug)]
struct DeliverAnswers;

impl Harness for DeliverAnswers {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        let input = &turn.inputs()?[0].input;
        if matches!(input.source, InputSource::Delegation { .. }) {
            return Ok(Action::Deliver(FINDING.into()));
        }
        match input.command_id.as_str() {
            "direct" => Ok(Action::Deliver("Direct answer.".into())),
            "rewrite" if turn.candidate.is_some() => Ok(Action::Deliver("Edited answer.".into())),
            _ => DefaultHarness.next(turn),
        }
    }
}

#[tokio::test]
async fn delivery_and_delegation_skip_broken_prompts_until_a_model_step() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    fs::write(root.path().join("system.md"), [0xff]).unwrap();
    options.prompts_dir = Some(root.path().into());
    let session = create_pair(options.with_harness("reviewer", Arc::new(DeliverAnswers))).await;

    let direct = session
        .send(Input::new("direct", "reviewer", TASK))
        .unwrap();
    assert!(matches!(wait(&session, &direct).await,
        InputOutcome::Completed { output: Some(text), .. } if text == "Direct answer."
    ));
    let review = session.send(Input::new("review", "main", TASK)).unwrap();
    // The reply may arrive before or after the coordinator commits its wait.
    if matches!(wait(&session, &review).await, InputOutcome::Waiting { .. }) {
        timeout(WAIT, session.wait_for_agent("reviewer"))
            .await
            .unwrap()
            .unwrap();
    }
    assert!(matches!(wait(&session, &review).await,
        InputOutcome::Completed { output: Some(text), .. } if text == FINDING
    ));

    let model = session.send(Input::new("model", "reviewer", TASK)).unwrap();
    assert!(matches!(wait(&session, &model).await,
        InputOutcome::Interrupted { error: Some(error), .. } if error.contains("failed to load prompts")
    ));
    assert!(calls.try_recv().is_err());
    assert!(
        !session.events(0, 128).unwrap().iter().any(|event| matches!(
            event.payload.kind_name(),
            "runtime.context_segment" | "runtime.step_prepared"
        ))
    );
    session.close().await.unwrap();
}

fn answers(request: &ModelRequest) -> Vec<&str> {
    request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "assistant" && !message["tool_calls"].is_array())
        .map(|message| message["content"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn next_request_replays_only_delivered_answers_and_keeps_the_admitted_prefix() {
    let root = tempfile::tempdir().unwrap();
    let (options, mut calls) = options(&root);
    let options = options.with_harness("main", Arc::new(DeliverAnswers));
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let mut observer = session.observe_agent_with_activity(0, "main");
    let direct = session
        .send(Input::new("direct", "main", "Answer without a model."))
        .unwrap();
    assert!(matches!(wait(&session, &direct).await,
        InputOutcome::Completed { output: Some(text), .. } if text == "Direct answer."
    ));
    assert!(calls.try_recv().is_err());
    let mut started = None;
    let mut completed_turn = None;
    while let Some(item) = observer.try_next().unwrap() {
        if let kuku::Observation::Live { event, .. } = item {
            match *event {
                kuku::UiEvent::TurnStart { turn } => assert!(started.replace(turn).is_none()),
                kuku::UiEvent::Done { output } => {
                    let turn = output.turn;
                    assert_eq!(started, Some(turn));
                    assert!(completed_turn.replace(turn).is_none());
                }
                _ => {}
            }
        }
    }
    assert!(completed_turn.is_some());
    drop(observer);

    let rewrite = session
        .send(Input::new("rewrite", "main", "Edit this answer."))
        .unwrap();
    let (first, reply) = next(&mut calls, "main").await;
    assert_eq!(answers(&first), ["Direct answer."]);
    reply.send(Reply::Text("Undelivered draft.")).unwrap();
    assert_eq!(
        wait(&session, &rewrite).await,
        completed(first.turn, "Edited answer.")
    );
    session.close().await.unwrap();

    let session = Session::open(options).await.unwrap();
    let ordinary = session
        .send(Input::new("ordinary", "main", "Continue normally."))
        .unwrap();
    let (second, reply) = next(&mut calls, "main").await;
    assert!(
        second.body["messages"]
            .as_array()
            .unwrap()
            .starts_with(first.body["messages"].as_array().unwrap())
    );
    assert_eq!(answers(&second), ["Direct answer.", "Edited answer."]);
    assert!(!second.body.to_string().contains("Undelivered draft."));
    reply.send(Reply::Text("Original answer.")).unwrap();
    assert_eq!(
        wait(&session, &ordinary).await,
        completed(second.turn, "Original answer.")
    );

    let last = session
        .send(Input::new("last", "main", "One more turn."))
        .unwrap();
    let (third, reply) = next(&mut calls, "main").await;
    assert!(
        third.body["messages"]
            .as_array()
            .unwrap()
            .starts_with(second.body["messages"].as_array().unwrap())
    );
    assert_eq!(
        answers(&third),
        ["Direct answer.", "Edited answer.", "Original answer."]
    );
    reply
        .send(Reply::Batch(vec![(
            "lookup",
            "query_session",
            json!({"view":"assistant"}),
        )]))
        .unwrap();
    let (lookup, reply) = next(&mut calls, "main").await;
    let result = lookup.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["tool_call_id"] == "lookup")
        .unwrap();
    let page: serde_json::Value =
        serde_json::from_str(result["content"].as_str().unwrap()).unwrap();
    let retrieved = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["text"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(retrieved, answers(&third));
    reply.send(Reply::Text("Done.")).unwrap();
    assert_eq!(wait(&session, &last).await, completed(third.turn, "Done."));
    session.close().await.unwrap();
}
