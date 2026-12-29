//! Public delivery receipts stay tied to their own Turn across waits and reopens.

mod common;

use std::sync::Arc;

use tokio::sync::{mpsc, oneshot};
use tokio::time::timeout;

use common::SESSION_EVENT_TIMEOUT as WAIT;
use kuku::event::{EventPayload, ModelStopReason};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{
    Action, Activation, AdapterFuture, AgentConfig, Error, Harness, Input, InputOutcome,
    InputSource, InputStatus, InputTiming, ModelAdapter, ModelEvent, ModelRequest, ModelStream,
    Receipt, Session, SessionOptions, Turn,
};

type Call = (ModelRequest, oneshot::Sender<Reply>);

#[derive(Debug)]
struct Fixture(mpsc::Sender<Call>);

#[derive(Debug)]
enum Reply {
    RequestApproval,
    Answer(&'static str),
    Fail,
}

impl ToolAuthorizer for Fixture {
    fn authorize(&self, _: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(AuthorizationDecision::Defer)
    }
}

impl ModelAdapter for Fixture {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let (response, receive) = oneshot::channel();
            let request_id = request.request_id.clone();
            self.0.send((request, response)).await.unwrap();
            let mut events = vec![ModelEvent::StreamStart { request_id }];
            let reason = match receive.await.unwrap() {
                Reply::RequestApproval => {
                    events.extend([
                        ModelEvent::ToolCallStart {
                            index: 0,
                            id: "command".into(),
                            name: "run_command".into(),
                        },
                        ModelEvent::ToolCallArgDelta {
                            index: 0,
                            fragment: common::shell_args("echo fixture").to_string(),
                        },
                        ModelEvent::ToolCallStop { index: 0 },
                    ]);
                    ModelStopReason::ToolUse
                }
                Reply::Answer(text) => {
                    events.push(ModelEvent::TextDelta { text: text.into() });
                    ModelStopReason::EndTurn
                }
                Reply::Fail => return Err(Error::InvalidArgument("fixture failure".into())),
            };
            events.extend([ModelEvent::StopReason { reason }, ModelEvent::StreamEnd]);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

async fn open(root: &tempfile::TempDir) -> (Session, mpsc::Receiver<Call>) {
    open_with_limit(root, kuku::RuntimeLimits::default().max_input_bytes).await
}

async fn open_with_limit(
    root: &tempfile::TempDir,
    limit: usize,
) -> (Session, mpsc::Receiver<Call>) {
    let (requests, calls) = mpsc::channel(1);
    let fixture = Arc::new(Fixture(requests));
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some("input-receipts".into());
    options.limits.max_input_bytes = limit;
    options.model_adapter = Some(fixture.clone());
    options.authorizer = fixture;
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    (session, calls)
}

async fn next(calls: &mut mpsc::Receiver<Call>) -> Call {
    timeout(WAIT, calls.recv()).await.unwrap().unwrap()
}

async fn wait(session: &Session, receipt: &Receipt) -> InputOutcome {
    timeout(WAIT, session.wait_for_input(receipt))
        .await
        .unwrap()
        .unwrap()
}

fn completed(turn: u64, answer: &str) -> InputOutcome {
    InputOutcome::Completed {
        turn,
        output: Some(answer.into()),
    }
}

fn rewind_input(session: &Session, receipt: &Receipt) {
    let (id, text) = session
        .events(receipt.event_id, 32)
        .unwrap()
        .into_iter()
        .find_map(|event| match event.payload {
            EventPayload::MessageUser { delivery, text, .. }
                if delivery.command_id == receipt.command_id =>
            {
                Some((event.id, text))
            }
            _ => None,
        })
        .expect("admitted user message");
    session
        .rewind_message("rewind", &receipt.agent, id, &text, false)
        .unwrap();
    assert_eq!(
        session
            .input_status(&receipt.agent, &receipt.command_id)
            .unwrap(),
        InputStatus::Withdrawn
    );
}

#[tokio::test]
async fn approval_reopen_joins_steering_and_keeps_the_next_turn_separate() {
    let root = tempfile::tempdir().unwrap();
    let (session, mut calls) = open(&root).await;
    session
        .create_agent("create-other", "other", AgentConfig::default())
        .unwrap();
    let batched = session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("batch", "main", "initial context")
        })
        .unwrap();
    let original = session
        .send(Input::new("start", "main", "start work"))
        .unwrap();
    let (request, reply) = next(&mut calls).await;
    let turn = request.turn;
    assert_eq!(
        session.input_outcome(&batched).unwrap(),
        InputOutcome::Accepted { turn }
    );
    assert_eq!(
        session.input_outcome(&original).unwrap(),
        InputOutcome::Accepted { turn }
    );
    // Poll once and abandon the waiter before the approval is requested.
    assert!(
        tokio_test::task::spawn(session.wait_for_input(&original))
            .poll()
            .is_pending()
    );
    reply.send(Reply::RequestApproval).unwrap();
    assert_eq!(
        wait(&session, &original).await,
        InputOutcome::Waiting { turn }
    );
    assert!(matches!(
        session.foreground_wait("main").unwrap(),
        Some(kuku::ForegroundWait::Permission(_))
    ));
    assert!(session.foreground_wait("other").unwrap().is_none());
    let queued = session
        .send(Input {
            timing: InputTiming::NextTurn,
            ..Input::new("later", "main", "separate work")
        })
        .unwrap();
    let steering = session
        .send(Input::new("steer", "main", "extra detail"))
        .unwrap();
    session.close().await.unwrap();

    let (session, mut calls) = open(&root).await;
    assert_eq!(
        wait(&session, &original).await,
        InputOutcome::Waiting { turn }
    );
    for receipt in [&queued, &steering] {
        assert_eq!(
            session.input_outcome(receipt).unwrap(),
            InputOutcome::Queued
        );
    }
    let permission = session.pending_approvals().pop().unwrap().request;
    assert_eq!(permission.turn, turn);
    let decision = session
        .reply_permission("deny", "main", &permission.id, false)
        .unwrap();
    assert!(session.input_outcome(&decision).is_err());
    let (resumed, reply) = next(&mut calls).await;
    assert_eq!(resumed.turn, turn);
    let body = resumed.body.to_string();
    assert!(body.contains("extra detail"));
    assert!(!body.contains("separate work"));
    assert_eq!(
        session.input_outcome(&steering).unwrap(),
        InputOutcome::Accepted { turn }
    );
    assert_eq!(
        session.input_outcome(&queued).unwrap(),
        InputOutcome::Queued
    );

    let (result, second) = tokio::join!(
        biased;
        wait(&session, &queued),
        async {
            reply.send(Reply::Answer("combined")).unwrap();
            let (later, reply) = next(&mut calls).await;
            assert_ne!(later.turn, turn);
            assert!(later.body.to_string().contains("separate work"));
            assert_eq!(wait(&session, &original).await, completed(turn, "combined"));
            assert_eq!(wait(&session, &steering).await, completed(turn, "combined"));
            reply.send(Reply::Answer("second")).unwrap();
            later.turn
        }
    );
    assert_eq!(result, completed(second, "second"));
    session.close().await.unwrap();

    let (session, mut calls) = open(&root).await;
    for id in ["batch", "start", "steer"] {
        let recovered = session.receipt(id).unwrap().unwrap();
        assert_eq!(
            wait(&session, &recovered).await,
            completed(turn, "combined")
        );
    }
    assert_eq!(wait(&session, &queued).await, result);
    assert!(calls.try_recv().is_err());
    session.close().await.unwrap();
}

#[tokio::test]
async fn smaller_reopen_limit_keeps_the_blocked_head_editable_without_starting_a_worker() {
    let root = tempfile::tempdir().unwrap();
    let (session, _) = open(&root).await;
    let original = session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("oversized", "main", "x".repeat(1024))
        })
        .unwrap();
    let extra = session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("extra", "main", "y".repeat(256))
        })
        .unwrap();
    session.close().await.unwrap();

    let (session, mut calls) = open_with_limit(&root, 128).await;
    let later = session
        .send(Input::new("later", "main", "also queued"))
        .unwrap();
    let error = session.advance("main").unwrap_err().to_string();
    assert!(
        error.contains("oversized") && error.contains("128"),
        "{error}"
    );
    assert_eq!(
        session.agent("main").unwrap().last_error.as_ref(),
        Some(&error)
    );
    assert!(!session.input_retry_needs_capacity(&later).unwrap());
    assert_eq!(
        session
            .send(Input::new("later", "main", "also queued"))
            .unwrap(),
        later
    );
    assert_eq!(
        session
            .send(Input {
                activation: Activation::Enqueue,
                ..Input::new("oversized", "main", "x".repeat(1024))
            })
            .unwrap(),
        original
    );
    assert_eq!(
        session
            .advance_needs_capacity("main")
            .unwrap_err()
            .to_string(),
        error
    );
    for _ in 0..2 {
        assert_eq!(
            session
                .advance_command("advance", "main")
                .unwrap_err()
                .to_string(),
            error
        );
    }
    assert!(session.receipt("advance").unwrap().is_none());
    assert!(session.active_executions().is_empty());
    assert!(session.events(later.event_id, 16).unwrap().is_empty());
    assert_eq!(
        session.input_outcome(&original).unwrap(),
        InputOutcome::Queued
    );
    assert_eq!(session.input_outcome(&later).unwrap(), InputOutcome::Queued);
    assert!(calls.try_recv().is_err());

    let updated = session
        .replace_queued("edited", "main", "oversized", "shorter", &InputSource::User)
        .unwrap();
    assert_eq!(wait(&session, &original).await, InputOutcome::Withdrawn);
    session.withdraw_input("withdraw", "main", "extra").unwrap();
    assert_eq!(wait(&session, &extra).await, InputOutcome::Withdrawn);
    session.advance_command("advance", "main").unwrap();
    let (request, reply) = next(&mut calls).await;
    let body = request.body.to_string();
    assert!(body.contains("shorter") && body.contains("also queued"));
    reply.send(Reply::Answer("done")).unwrap();
    for receipt in [&updated, &later] {
        assert_eq!(
            wait(&session, receipt).await,
            completed(request.turn, "done")
        );
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn waiting_verifies_the_receipt_and_never_activates_queued_work() {
    let root = tempfile::tempdir().unwrap();
    let (session, mut calls) = open(&root).await;
    let queued = session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("original", "main", "queued")
        })
        .unwrap();
    let mut wrong = queued.clone();
    wrong.event_id += 1;
    assert!(matches!(
        session.input_outcome(&wrong),
        Err(Error::InvalidArgument(_))
    ));
    let (result, replacement) = tokio::join!(
        biased;
        wait(&session, &queued),
        async { session.replace_queued("edited", "main", "original", "updated", &InputSource::User).unwrap() }
    );
    assert_eq!(result, InputOutcome::Withdrawn);
    assert_eq!(
        session.input_outcome(&replacement).unwrap(),
        InputOutcome::Queued
    );
    let withdrawal = session
        .withdraw_input("withdraw", "main", "edited")
        .unwrap();
    assert!(matches!(
        timeout(WAIT, session.wait_for_input(&withdrawal.receipt))
            .await
            .unwrap(),
        Err(Error::InvalidArgument(_))
    ));
    assert_eq!(wait(&session, &replacement).await, InputOutcome::Withdrawn);
    let pending = session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("pending", "main", "still queued")
        })
        .unwrap();
    let (outcome, closed) = tokio::join!(biased; wait(&session, &pending), session.close());
    closed.unwrap();
    assert_eq!(outcome, InputOutcome::Queued);
    assert!(calls.try_recv().is_err());
}

#[tokio::test]
async fn a_later_success_cannot_replace_a_stop_or_an_interruption() {
    let root = tempfile::tempdir().unwrap();
    let (session, mut calls) = open(&root).await;
    let stopped = session
        .send(Input::new("stop", "main", "stop this"))
        .unwrap();
    let (first, pending) = next(&mut calls).await;
    session.cancel("main").await.unwrap();
    assert!(pending.is_closed());
    let stop = InputOutcome::Stopped { turn: first.turn };
    assert_eq!(wait(&session, &stopped).await, stop);

    let failed = session
        .send(Input::new("fail", "main", "fail this"))
        .unwrap();
    let (second, reply) = next(&mut calls).await;
    reply.send(Reply::Fail).unwrap();
    let failure = wait(&session, &failed).await;
    assert!(
        matches!(&failure, InputOutcome::Interrupted { turn, error: Some(error) }
        if *turn == second.turn && error.contains("fixture failure"))
    );
    let later = session
        .send(Input::new("retry", "main", "continue"))
        .unwrap();
    let (third, reply) = next(&mut calls).await;
    assert_ne!(second.turn, third.turn);
    reply.send(Reply::Answer("recovered")).unwrap();
    assert_eq!(
        wait(&session, &later).await,
        completed(third.turn, "recovered")
    );
    session.close().await.unwrap();

    let (session, _) = open(&root).await;
    assert_eq!(wait(&session, &stopped).await, stop);
    assert_eq!(wait(&session, &failed).await, failure);
    session.close().await.unwrap();
}

#[tokio::test]
async fn rewinding_a_failed_input_preserves_its_first_settlement() {
    let root = tempfile::tempdir().unwrap();
    let (session, mut calls) = open(&root).await;
    let receipt = session
        .send(Input::new("fail", "main", "fail this"))
        .unwrap();
    let (request, reply) = next(&mut calls).await;
    reply.send(Reply::Fail).unwrap();
    let failure = wait(&session, &receipt).await;
    assert!(
        matches!(&failure, InputOutcome::Interrupted { turn, error: Some(error) }
        if *turn == request.turn && error.contains("fixture failure"))
    );
    rewind_input(&session, &receipt);
    assert_eq!(session.input_outcome(&receipt).unwrap(), failure);
    session.close().await.unwrap();

    let (session, _) = open(&root).await;
    assert_eq!(wait(&session, &receipt).await, failure);
    session.close().await.unwrap();
}

#[tokio::test]
async fn reopening_before_settlement_cannot_reuse_the_previous_answer() {
    let root = tempfile::tempdir().unwrap();
    let (session, mut calls) = open(&root).await;
    let earlier = session.send(Input::new("one", "main", "first")).unwrap();
    let (first, reply) = next(&mut calls).await;
    reply.send(Reply::Answer("earlier answer")).unwrap();
    assert_eq!(
        wait(&session, &earlier).await,
        completed(first.turn, "earlier answer")
    );
    let unfinished = session.send(Input::new("two", "main", "second")).unwrap();
    let (second, pending) = next(&mut calls).await;

    // Reopen the exact committed prefix before shutdown can settle this Turn.
    let path = session.events_path().to_owned();
    let prefix = std::fs::read(&path).unwrap();
    session.close().await.unwrap();
    assert!(pending.is_closed());
    drop(session);
    std::fs::write(path, prefix).unwrap();

    let (session, _) = open(&root).await;
    assert!(matches!(wait(&session, &unfinished).await,
        InputOutcome::Interrupted { turn, .. } if turn == second.turn));
    rewind_input(&session, &unfinished);
    assert_eq!(wait(&session, &unfinished).await, InputOutcome::Withdrawn);
    assert_eq!(
        wait(&session, &earlier).await,
        completed(first.turn, "earlier answer")
    );
    session.close().await.unwrap();
}

#[test]
fn losing_the_active_worker_wakes_an_admitted_input_without_a_journal_write() {
    let root = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (session, receipt, reply) = runtime.block_on(async {
        let (session, mut calls) = open(&root).await;
        let receipt = session.send(Input::new("lost", "main", "work")).unwrap();
        let (_, reply) = next(&mut calls).await;
        (session, receipt, reply)
    });
    let mut waiter = tokio_test::task::spawn(session.wait_for_input(&receipt));
    assert!(waiter.poll().is_pending());
    drop(runtime);
    assert!(reply.is_closed());
    assert!(waiter.is_woken());
    assert!(matches!(
        waiter.poll(),
        std::task::Poll::Ready(Err(Error::InvalidEventStream(_)))
    ));
}

#[tokio::test]
async fn a_delayed_waiter_follows_the_resumed_turn_after_the_old_worker_exits() {
    let root = tempfile::tempdir().unwrap();
    let (session, mut calls) = open(&root).await;
    let receipt = session.send(Input::new("start", "main", "work")).unwrap();
    let (request, reply) = next(&mut calls).await;
    let mut waiter = tokio_test::task::spawn(session.wait_for_input(&receipt));
    assert!(waiter.poll().is_pending());
    reply.send(Reply::RequestApproval).unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn: request.turn }
    );
    let permission = session.pending_approvals().pop().unwrap().request;
    session
        .reply_permission("deny", "main", &permission.id, false)
        .unwrap();
    let (resumed, reply) = next(&mut calls).await;
    assert_eq!(request.turn, resumed.turn);
    assert!(waiter.poll().is_pending());
    reply.send(Reply::Answer("done")).unwrap();
    assert_eq!(
        timeout(WAIT, waiter).await.unwrap().unwrap(),
        completed(request.turn, "done")
    );
    session.close().await.unwrap();
}

#[derive(Debug)]
struct OversizedFailure;

impl Harness for OversizedFailure {
    fn next(&self, _: &Turn<'_>) -> kuku::Result<Action> {
        Err(Error::InvalidArgument(format!(
            "oversized harness failure: {}",
            "界".repeat(350_000)
        )))
    }
}

#[tokio::test]
async fn oversized_harness_failure_has_a_durable_interrupted_outcome() {
    let root = tempfile::tempdir().unwrap();
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config())
            .with_harness("main", Arc::new(OversizedFailure));
    options.session_id = Some("oversized-failure".into());
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let receipt = session.send(Input::new("fail", "main", "work")).unwrap();
    let failure = wait(&session, &receipt).await;
    assert!(
        matches!(&failure, InputOutcome::Interrupted { error: Some(error), .. }
        if error.contains("oversized harness failure") && error.len() < 1_048_576)
    );
    session.close().await.unwrap();

    let session = Session::open(options).await.unwrap();
    assert_eq!(wait(&session, &receipt).await, failure);
    session.close().await.unwrap();
}
