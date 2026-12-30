use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kuku::event::{EventPayload, EventStore};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{
    Action, AdapterFuture, AgentConfig, AgentStatus, BatchDecision, DefaultHarness, Error, Harness,
    Input, InputSource, ProposedCall, Session, SessionOptions, ToolAccess, ToolAdapter,
    ToolCancellation, ToolOutput, ToolSpec, Turn,
};
use serde_json::json;

use super::{ArgumentReply, ToolArgumentModel, settled};

#[derive(Debug)]
struct Probe {
    decision: Mutex<AuthorizationDecision>,
    checks: Mutex<Vec<String>>,
    executions: Mutex<Vec<String>>,
}

impl ToolAuthorizer for Probe {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        assert_eq!(action.agent, "main");
        assert_eq!(
            action.sources.as_ref(),
            &[InputSource::External("ticket".into())]
        );
        assert_eq!(action.args["key"], action.tool_call_id);
        self.checks
            .lock()
            .unwrap()
            .push(action.tool_call_id.clone());
        Ok(*self.decision.lock().unwrap())
    }
}

#[derive(Debug)]
struct RecordCall {
    access: ToolAccess,
    probe: Arc<Probe>,
}

impl ToolAdapter for RecordCall {
    fn definition(&self) -> ToolSpec {
        ToolSpec::new(
            "record_call",
            "Record one action.",
            json!({"type":"object","properties":{"key":{"type":"string"}},"required":["key"]}),
            self.access,
        )
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        _: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async move {
            assert_eq!(action.args["key"], action.tool_call_id);
            self.probe
                .executions
                .lock()
                .unwrap()
                .push(action.tool_call_id.clone());
            Ok(ToolOutput::success(format!(
                "recorded {}",
                action.tool_call_id
            )))
        })
    }
}

struct Fixture {
    _root: tempfile::TempDir,
    options: SessionOptions,
    model: Arc<ToolArgumentModel>,
    probe: Arc<Probe>,
    turn: u64,
}

impl Fixture {
    async fn waiting() -> (Self, Session) {
        Self::waiting_with(ToolAccess::Write, None).await
    }

    async fn waiting_with(
        access: ToolAccess,
        harness: Option<Arc<dyn Harness>>,
    ) -> (Self, Session) {
        let root = tempfile::tempdir().unwrap();
        let mut config = crate::common::test_config();
        crate::common::set_test_model(&mut config, "openai", "runtime-test").think =
            kuku::config::ThinkLevel::Off;
        let mut options = SessionOptions::new(root.path(), root.path().join("data"), config);
        let model = Arc::new(ToolArgumentModel {
            requests: Mutex::new(Vec::new()),
            replies: &[ArgumentReply::Pair, ArgumentReply::Done],
        });
        let probe = Arc::new(Probe {
            decision: Mutex::new(AuthorizationDecision::Defer),
            checks: Mutex::new(Vec::new()),
            executions: Mutex::new(Vec::new()),
        });
        options.session_id = Some("batch-crash".into());
        options.authorizer = probe.clone();
        options.tools.push(Arc::new(RecordCall {
            access,
            probe: probe.clone(),
        }));
        options.model_adapter = Some(model.clone());
        if let Some(harness) = harness {
            options = options.with_harness("main", harness);
        }
        let session = Session::open(options.clone()).await.unwrap();
        session
            .create_agent(
                "create",
                "main",
                AgentConfig {
                    tools: Some(vec!["record_call".into()]),
                    no_skills: true,
                    no_agents: true,
                    ..Default::default()
                },
            )
            .unwrap();
        session
            .send(Input {
                source: InputSource::External("ticket".into()),
                ..Input::new("input", "main", "record both calls")
            })
            .unwrap();
        let snapshot = settled(&session, "main").await;
        assert_eq!(
            snapshot.status,
            AgentStatus::Waiting,
            "{:?}",
            snapshot.last_error
        );
        assert_eq!(snapshot.permission.unwrap().tool_call_id, "first");
        assert!(probe.executions.lock().unwrap().is_empty());
        let turn = snapshot.turn.unwrap();
        (
            Self {
                _root: root,
                options,
                model,
                probe,
                turn,
            },
            session,
        )
    }

    async fn decide_first(&self, session: &Session, allowed: bool) -> String {
        let first = session.agent("main").unwrap().permission.unwrap();
        session
            .reply_permission("first-decision", "main", &first.id, allowed)
            .unwrap();
        let next = settled(session, "main").await;
        assert_eq!(next.permission.unwrap().tool_call_id, "second");
        assert_eq!(
            self.probe.executions.lock().unwrap().len(),
            usize::from(allowed)
        );
        first.id
    }

    // Keep an exact committed journal prefix, excluding any shutdown bookkeeping.
    // The probe counts executions across adapter replacements and reopens.
    async fn cut(&self, session: Session, kind: &str) -> PathBuf {
        let path = session.events_path().to_owned();
        let events = session.events(0, 256).unwrap();
        let end = events
            .iter()
            .rposition(|event| event.payload.kind_name() == kind
                || matches!(&event.payload, EventPayload::Unknown(value) if value["record"]["operation"] == kind))
            .unwrap();
        session.close().await.unwrap();
        drop(session);
        let bytes = fs::read(&path).unwrap();
        let length: usize = bytes
            .split_inclusive(|&byte| byte == b'\n')
            .take(end + 1)
            .map(<[u8]>::len)
            .sum();
        fs::write(&path, &bytes[..length]).unwrap();
        assert_eq!(
            EventStore::replay(&path).unwrap().last().unwrap(),
            &events[end]
        );
        path
    }

    async fn reopen(&self, decision: AuthorizationDecision) -> Session {
        *self.probe.decision.lock().unwrap() = decision;
        self.probe.checks.lock().unwrap().clear();
        let session = Session::open(self.options.clone()).await.unwrap();
        let snapshot = session.agent("main").unwrap();
        assert_eq!(snapshot.status, AgentStatus::Interrupted);
        assert_eq!(snapshot.turn, Some(self.turn));
        assert!(self.probe.checks.lock().unwrap().is_empty());
        assert_eq!(self.model.requests.lock().unwrap().len(), 1);
        session
    }

    fn record_allow_before_dispatch(&self, path: PathBuf) {
        EventStore::open(path)
            .unwrap()
            .append(EventPayload::PermissionAllow {
                turn: self.turn,
                ts: "2026-12-01T00:00:00Z".into(),
                tool_call_id: "first".into(),
                tool: "record_call".into(),
                source: "host".into(),
            })
            .unwrap();
    }

    fn assert_blocked(&self, session: &Session) {
        assert!(session.agent("main").unwrap().resume_blocked);
        assert!(matches!(
            session.advance_command("retry", "main"),
            Err(Error::InterruptedOpenTool(_))
        ));
        assert!(session.receipt("retry").unwrap().is_none());
        assert!(self.probe.checks.lock().unwrap().is_empty());
        assert_eq!(self.model.requests.lock().unwrap().len(), 1);
        assert!(
            !session
                .events(0, 128)
                .unwrap()
                .iter()
                .any(|e| matches!(e.payload, EventPayload::ToolResult { .. }))
        );
    }

    async fn assert_finished(&self, session: &Session, expected: [&str; 2]) {
        let done = settled(session, "main").await;
        assert_eq!(done.status, AgentStatus::Idle, "{:?}", done.last_error);
        assert_eq!(done.turn, Some(self.turn));
        let events = session.events(0, 256).unwrap();
        let results = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    turn,
                    tool_call_id,
                    status,
                    ..
                } => {
                    assert_eq!(*turn, self.turn);
                    Some((tool_call_id.as_str(), status.as_str()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(results, [("first", expected[0]), ("second", expected[1])]);
        for (id, status) in results {
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(&event.payload,
                        EventPayload::ToolCall { tool_call_id, .. } if tool_call_id == id
                    ))
                    .count(),
                1
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(&event.payload,
                        EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched"
                            && value["tool_call_id"] == id
                    ))
                    .count(),
                usize::from(status == "ok")
            );
        }
        for kind in [
            "turn.started",
            "message.user",
            "runtime.tool_batch_submitted",
        ] {
            assert_eq!(
                events
                    .iter()
                    .filter(|event| event.payload.kind_name() == kind)
                    .count(),
                1,
                "{kind}"
            );
        }
        assert_eq!(
            events
                .iter()
                .filter(|event| { event.payload.completed_turn() == Some(("main", self.turn)) })
                .count(),
            1
        );
        let requests = self.model.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        let received = requests[1]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|message| message["role"] == "tool")
            .map(|message| message["tool_call_id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(received, ["first", "second"]);
    }
}

#[derive(Debug, Default)]
struct ReadOnlyReview(AtomicUsize);

impl Harness for ReadOnlyReview {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        DefaultHarness.next(turn)
    }

    fn review(&self, _: &Turn<'_>, calls: &[ProposedCall<'_>]) -> kuku::Result<BatchDecision> {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(
            calls.iter().map(|call| call.id).collect::<Vec<_>>(),
            ["first", "second"]
        );
        Ok(if calls.iter().all(|call| call.read_only) {
            BatchDecision::Submit
        } else {
            BatchDecision::Decline("Only reads are permitted.".into())
        })
    }
}

#[tokio::test]
async fn a_submitted_read_cannot_become_a_write_before_first_preparation() {
    let review = Arc::new(ReadOnlyReview::default());
    let (mut fixture, session) =
        Fixture::waiting_with(ToolAccess::Read, Some(review.clone())).await;
    assert_eq!(review.0.load(Ordering::SeqCst), 1);
    fixture.cut(session, "runtime.tool_batch_submitted").await;

    // Keep the name, schema, Harness and counters. Only the access level changes.
    fixture.options.tools = vec![Arc::new(RecordCall {
        access: ToolAccess::Write,
        probe: fixture.probe.clone(),
    })];
    let session = fixture.reopen(AuthorizationDecision::Allow).await;
    assert!(
        !session
            .events(0, 128)
            .unwrap()
            .iter()
            .any(|event| event.payload.kind_name() == "runtime.tool_prepared")
    );
    session.advance("main").unwrap();
    fixture
        .assert_finished(&session, ["blocked", "blocked"])
        .await;
    assert!(fixture.probe.executions.lock().unwrap().is_empty());
    assert_eq!(review.0.load(Ordering::SeqCst), 1);
    session.close().await.unwrap();
}

#[tokio::test]
async fn proposals_without_a_submission_do_not_enter_authorization_or_dispatch() {
    let (fixture, session) = Fixture::waiting().await;
    let path = fixture.cut(session, "tool.call").await;
    assert!(
        Session::read_view(&path, "main")
            .unwrap()
            .snapshot
            .resume_blocked
    );
    let session = fixture.reopen(AuthorizationDecision::Allow).await;
    fixture.assert_blocked(&session);
    assert!(fixture.probe.executions.lock().unwrap().is_empty());
    session.close().await.unwrap();
}

#[tokio::test]
async fn undispatched_batch_rechecks_current_policy_even_after_an_allow() {
    use AuthorizationDecision::{Allow, Deny};
    for (approved, decision) in [(false, Allow), (true, Allow), (true, Deny)] {
        let (fixture, session) = Fixture::waiting().await;
        if approved {
            // Stop just before dispatch, without ever entering the adapter.
            let path = fixture.cut(session, "runtime.tool_prepared").await;
            fixture.record_allow_before_dispatch(path);
        } else {
            fixture.cut(session, "runtime.tool_batch_submitted").await;
        }
        let session = fixture.reopen(decision).await;
        assert!(fixture.probe.executions.lock().unwrap().is_empty());
        session.advance("main").unwrap();
        let expected = if decision == Allow { "ok" } else { "blocked" };
        fixture.assert_finished(&session, [expected; 2]).await;
        assert_eq!(*fixture.probe.checks.lock().unwrap(), ["first", "second"]);
        if decision == Allow {
            assert_eq!(
                *fixture.probe.executions.lock().unwrap(),
                ["first", "second"]
            );
        } else {
            assert!(fixture.probe.executions.lock().unwrap().is_empty());
        }
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "current_thread")]
async fn cancelling_after_reopening_a_committed_reply_settles_the_batch() {
    assert_cancel_on_reopen(&["permission_replied"]).await;
}

#[tokio::test(flavor = "current_thread")]
async fn cancelling_after_reopening_a_scheduled_approval_settles_the_batch() {
    assert_cancel_on_reopen(&["execution_started"]).await;
    assert_cancel_on_reopen(&["execution_started", "agent_resumed"]).await;
}

async fn assert_cancel_on_reopen(boundaries: &[&str]) {
    let (fixture, mut session) = Fixture::waiting().await;
    let receipt = session.receipt("input").unwrap().unwrap();
    let request = session.agent("main").unwrap().permission.unwrap();
    let grant = session
        .reply_permission("grant", "main", &request.id, true)
        .unwrap();
    for (index, boundary) in boundaries.iter().enumerate() {
        if index > 0 {
            session.advance("main").unwrap();
        }
        fixture.cut(session, boundary).await;
        session = Session::open(fixture.options.clone()).await.unwrap();
    }
    assert_eq!(session.receipt("grant").unwrap(), Some(grant));
    session.cancel("main").await.unwrap();
    assert_eq!(
        session.input_outcome(&receipt).unwrap(),
        kuku::InputOutcome::Stopped { turn: fixture.turn }
    );
    let events = session.events(0, 256).unwrap();
    let results: Vec<_> = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                ..
            } => Some((tool_call_id.as_str(), status.as_str())),
            _ => None,
        })
        .collect();
    assert_eq!(results, [("first", "cancelled"), ("second", "cancelled")]);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e.payload, EventPayload::TurnCancelled { .. }))
            .count(),
        1
    );
    assert!(fixture.probe.executions.lock().unwrap().is_empty());
    session.close().await.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn a_durable_reply_rechecks_only_its_own_prepared_action_before_dispatch() {
    for decision in [AuthorizationDecision::Defer, AuthorizationDecision::Deny] {
        let (fixture, session) = Fixture::waiting().await;
        let first = session.agent("main").unwrap().permission.unwrap();
        let receipt = session
            .reply_permission("grant", "main", &first.id, true)
            .unwrap();
        assert!(session.agent("main").unwrap().permission.is_none());
        assert!(session.pending_approvals().is_empty());
        // The current-thread worker cannot run until we yield. Capture the real
        // reply and execution start, then inject the last pre-dispatch fact.
        let path = fixture.cut(session, "runtime.operation").await;
        let view = Session::read_view(&path, "main").unwrap();
        assert!(view.snapshot.permission.is_none());
        assert!(Session::read_agents(&path).unwrap()[0].permission.is_none());
        fixture.record_allow_before_dispatch(path);
        let session = fixture.reopen(decision).await;
        assert!(session.agent("main").unwrap().permission.is_none());
        assert_eq!(
            session
                .reply_permission("grant", "main", &first.id, true)
                .unwrap(),
            receipt
        );
        assert_eq!(
            session.agent("main").unwrap().status,
            AgentStatus::Interrupted
        );
        assert!(fixture.probe.executions.lock().unwrap().is_empty());
        assert_eq!(session.receipt("grant").unwrap(), Some(receipt));
        assert!(session.pending_approvals().is_empty());
        session.advance("main").unwrap();
        if decision == AuthorizationDecision::Defer {
            let next = settled(&session, "main").await.permission.unwrap();
            assert_eq!(next.tool_call_id, "second");
            assert_eq!(*fixture.probe.executions.lock().unwrap(), ["first"]);
            session
                .reply_permission("deny-second", "main", &next.id, false)
                .unwrap();
            fixture.assert_finished(&session, ["ok", "blocked"]).await;
        } else {
            fixture
                .assert_finished(&session, ["blocked", "blocked"])
                .await;
            assert!(fixture.probe.executions.lock().unwrap().is_empty());
        }
        assert_eq!(*fixture.probe.checks.lock().unwrap(), ["first", "second"]);
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn recovery_rejects_mismatched_submission_and_displayed_approval_before_reply() {
    let (fixture, session) = Fixture::waiting().await;
    let path = fixture.cut(session, "runtime.operation").await;
    let journal = fs::read_to_string(&path).unwrap();
    fixture.probe.checks.lock().unwrap().clear();
    for (kind, field, replacement) in [
        (
            "runtime.tool_batch_submitted",
            "request_id",
            json!("another"),
        ),
        ("runtime.tool_batch_submitted", "origin", json!("another")),
        ("runtime.tool_batch_submitted", "agent", json!("another")),
        (
            "runtime.tool_batch_submitted",
            "tool_call_ids",
            json!(["first"]),
        ),
        (
            "runtime.tool_batch_submitted",
            "tool_call_ids",
            json!(["second", "first"]),
        ),
        ("runtime.tool_prepared", "args", json!({"key":"another"})),
        (
            "runtime.tool_prepared",
            "binding",
            json!({"server":"s","tool":"t","scope":"another"}),
        ),
        ("permission.requested", "source", json!("permission_mode")),
        ("permission.requested", "candidate", json!("another")),
    ] {
        let (line, mut event) = journal
            .lines()
            .find_map(|line| {
                let event = serde_json::from_str::<serde_json::Value>(line).unwrap();
                (event["kind"] == kind).then_some((line, event))
            })
            .unwrap();
        assert_ne!(event[field], replacement);
        event[field] = replacement;
        fs::write(&path, journal.replacen(line, &event.to_string(), 1)).unwrap();
        assert!(
            matches!(
                Session::read_view(&path, "main"),
                Err(Error::InvalidEventStream(_))
            ),
            "{kind} {field}"
        );
        assert!(
            matches!(
                Session::open(fixture.options.clone()).await,
                Err(Error::InvalidEventStream(_))
            ),
            "{kind} {field}"
        );
    }
    assert!(fixture.probe.checks.lock().unwrap().is_empty());
    assert!(fixture.probe.executions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn incomplete_dispatch_is_rejected_on_read_and_reopen() {
    let (fixture, session) = Fixture::waiting().await;
    fixture.decide_first(&session, true).await;
    let path = fixture.cut(session, "runtime.tool_dispatched").await;
    let journal = fs::read_to_string(&path).unwrap();
    fixture.probe.checks.lock().unwrap().clear();
    let dispatch = "runtime.tool_dispatched";
    // The second call has the same tool name as the first. Moving any one
    // piece of the first call's evidence to its sibling must break the match.
    for (kind, field, wrong) in [
        (dispatch, "agent", json!("other")),
        (dispatch, "turn", json!(fixture.turn + 1)),
        (dispatch, "tool_call_id", json!("nonexistent")),
        (dispatch, "tool_call_id", json!("second")),
        (dispatch, "tool", json!("run_js")),
        ("runtime.tool_prepared", "tool_call_id", json!("second")),
        ("permission.allow", "tool_call_id", json!("second")),
    ] {
        let (line, original) = journal
            .lines()
            .map(|line| {
                (
                    line,
                    serde_json::from_str::<serde_json::Value>(line).unwrap(),
                )
            })
            .find(|(_, event)| event["kind"] == kind && event["tool_call_id"] == "first")
            .unwrap();
        let mut missing = original.clone();
        missing.as_object_mut().unwrap().remove(field).unwrap();
        let mut mismatched = original;
        mismatched[field] = wrong;
        for record in [missing, mismatched] {
            fs::write(&path, journal.replacen(line, &record.to_string(), 1)).unwrap();
            let view = Session::read_view(&path, "main").err();
            let open = Session::open(fixture.options.clone()).await.err();
            assert!(
                matches!(view, Some(Error::InvalidEventStream(_)))
                    && matches!(open, Some(Error::InvalidEventStream(_))),
                "{kind} {field} = {:?}, read_view = {view:?}, open = {open:?}",
                record.get(field)
            );
            assert!(fixture.probe.checks.lock().unwrap().is_empty());
            assert_eq!(*fixture.probe.executions.lock().unwrap(), ["first"]);
        }
    }
}

#[tokio::test]
async fn dispatched_call_is_never_replayed_and_only_confirmed_results_release_its_sibling() {
    for boundary in ["runtime.tool_dispatched", "tool.result", "permission.deny"] {
        let (fixture, session) = Fixture::waiting().await;
        let allowed = boundary != "permission.deny";
        let first_id = fixture.decide_first(&session, allowed).await;
        let path = fixture.cut(session, boundary).await;
        let unknown = boundary == "runtime.tool_dispatched";
        assert_eq!(
            Session::read_view(&path, "main")
                .unwrap()
                .snapshot
                .resume_blocked,
            unknown
        );
        let session = fixture.reopen(AuthorizationDecision::Defer).await;
        assert!(session.agent("main").unwrap().permission.is_none());
        assert!(
            session
                .reply_permission("late", "main", &first_id, true)
                .is_err()
        );
        if unknown {
            fixture.assert_blocked(&session);
            session.cancel("main").await.unwrap();
            fixture.assert_blocked(&session);
            assert_eq!(*fixture.probe.executions.lock().unwrap(), ["first"]);
        } else {
            session.advance("main").unwrap();
            let waiting = settled(&session, "main").await;
            let second = waiting.permission.unwrap();
            assert_eq!(second.tool_call_id, "second");
            assert_eq!(fixture.model.requests.lock().unwrap().len(), 1);
            assert_eq!(*fixture.probe.checks.lock().unwrap(), ["second"]);
            session
                .reply_permission("second-decision", "main", &second.id, true)
                .unwrap();
            fixture
                .assert_finished(&session, [if allowed { "ok" } else { "blocked" }, "ok"])
                .await;
            if allowed {
                assert_eq!(
                    *fixture.probe.executions.lock().unwrap(),
                    ["first", "second"]
                );
            } else {
                assert_eq!(*fixture.probe.executions.lock().unwrap(), ["second"]);
            }
        }
        session.close().await.unwrap();
    }
}
