use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use kuku::event::EventPayload;
use kuku_client::{
    Acknowledgement, Action, AgentProgress, ApiError, Client, Command, DraftRecovery, EventPage,
    HistoryKind, HistoryPage, InputDelivery, InputStatus, JobStatus, Observation, PendingStore,
    RetryFailureKind, RetryPhase, RetryStopReason, SubscriptionUpdate, Target, Timing,
};
use serde::Deserialize;
use serde_json::{Value, json};

const PROTOCOL: &str =
    include_str!("../../kuku-server/tests/common/fixtures/interactive-protocol.json");

#[tokio::test]
async fn ledger_events_decode_known_and_unknown_payloads_from_the_server_envelope() {
    #[derive(Deserialize)]
    struct LedgerQuery {
        workspace: PathBuf,
        agent: String,
        after: u64,
        limit: usize,
    }

    async fn events(Path(session): Path<String>, Query(query): Query<LedgerQuery>) -> Json<Value> {
        assert_eq!(target().session_id, session);
        assert_eq!(target().workspace, query.workspace);
        assert_eq!("main", query.agent);
        assert_eq!(8, query.after);
        assert_eq!(2, query.limit);
        Json(json!({"events":[
            {"id":9,"payload":EventPayload::MessageUser {
                ts:"2026-11-20T00:00:00Z".into(),conversation:"main".into(),turn:7,
                text:"retained input".into(),source: kuku::InputSource::User,
                delivery: kuku::event::types::MessageDelivery { command_id: "input".into(), channel: None, steering: false, values: Vec::new() },
                images: Vec::new(),
            }},
            {"id":10,"payload":EventPayload::Unknown(json!({
                "id":10,"kind":"runtime.step_prepared","agent":"main","turn":7,
                "request_id":"request-7","segment":6,"connection":"actual-provider",
                "model":"actual-model",
            }))}
        ],"next_after":12}))
    }

    let (client, _server) = start(Router::new().route("/sessions/{id}/events", get(events))).await;
    let target = target();
    let page = client
        .events(
            &target.workspace,
            &target.session_id,
            Some(&target.agent),
            8,
            2,
        )
        .await
        .unwrap();
    assert_eq!(12, page.next_after);
    assert_eq!(9, page.events[0].id);
    assert!(
        matches!(&page.events[0].payload, EventPayload::MessageUser {text, turn:7, ..}
        if text == "retained input")
    );
    assert_eq!(10, page.events[1].id);
    let EventPayload::Unknown(record) = &page.events[1].payload else {
        panic!("runtime event stays unknown to the SDK codec");
    };
    assert_eq!("runtime.step_prepared", record["kind"]);
    assert_eq!("request-7", record["request_id"]);
    assert_eq!(6, record["segment"]);
    assert_eq!(10, record["id"]);
}

#[test]
fn ledger_events_reject_non_wire_shapes_and_conflicting_event_ids() {
    for event in [
        json!({"id":9,"kind":"runtime.step_prepared"}),
        json!({"id":9,"payload":{"id":10,"kind":"runtime.step_prepared"}}),
        json!({"id":9,"payload":"not an event"}),
    ] {
        assert!(
            serde_json::from_value::<EventPage>(json!({
                "events":[event],"next_after":9
            }))
            .is_err()
        );
    }
}

#[tokio::test]
async fn background_job_requests_use_the_selected_workspace_and_agent() {
    async fn list(Path(session): Path<String>, Query(query): Query<JobQuery>) -> Json<Value> {
        assert_eq!(session, target().session_id);
        if let Some(cursor) = query.before {
            assert_eq!(cursor, 83);
            assert_eq!(query.workspace, target().workspace);
            assert!(query.agent.is_none());
            return Json(json!({"jobs": [],"next_before":null}));
        }
        check_job_query(query);
        Json(json!({"jobs": [job("running")],"next_before":83}))
    }

    async fn show(
        Path((session, id)): Path<(String, String)>,
        Query(query): Query<JobQuery>,
    ) -> Json<Value> {
        check_job_target(session, id, query);
        Json(job("running"))
    }

    async fn cancel(
        Path((session, id)): Path<(String, String)>,
        Query(query): Query<JobQuery>,
    ) -> Json<Value> {
        assert_eq!(query.requester, Some(kuku_client::StopRequester::User));
        check_job_target(session, id, query);
        let mut snapshot = job("cancelled");
        snapshot["result"] = json!({"status":"cancelled","stop_source":"user","summary":"cancelled",
            "cleanup_incomplete":false,"truncated":false,"output_persistence_failed":false});
        Json(snapshot)
    }

    fn check_job_target(session: String, id: String, query: JobQuery) {
        assert_eq!(session, target().session_id);
        assert_eq!(id, "job-1");
        check_job_query(query);
    }

    fn check_job_query(query: JobQuery) {
        assert_eq!(query.workspace, target().workspace);
        assert_eq!(query.agent.as_deref(), Some("reviewer"));
    }

    fn job(status: &str) -> Value {
        json!({
            "id": "job-1", "agent": "reviewer", "turn": 4, "tool_call_id": "call-1",
            "tool": "run_command", "status": status, "summary": "Run tests", "started_at": 6,
        })
    }

    #[derive(Deserialize)]
    struct JobQuery {
        requester: Option<kuku_client::StopRequester>,
        workspace: PathBuf,
        agent: Option<String>,
        before: Option<u64>,
    }

    let (client, _server) = start(
        Router::new()
            .route("/sessions/{id}/jobs", get(list))
            .route("/sessions/{id}/jobs/{job_id}", get(show).delete(cancel)),
    )
    .await;
    let target = Target {
        agent: "reviewer".into(),
        ..target()
    };
    let page = client
        .jobs(
            &target.workspace,
            &target.session_id,
            Some(&target.agent),
            None,
        )
        .await
        .unwrap();
    let older = client
        .jobs(
            &target.workspace,
            &target.session_id,
            None,
            page.next_before,
        )
        .await
        .unwrap();
    assert!(older.jobs.is_empty() && older.next_before.is_none());
    let jobs = page.jobs;
    assert_eq!(jobs.len(), 1);
    let listed = &jobs[0];
    assert_eq!(listed.status, JobStatus::Running);
    assert_eq!(*listed, client.job(&target, &listed.id).await.unwrap());
    let cancelled = client
        .cancel_job(&target, &listed.id, kuku_client::StopRequester::User)
        .await
        .unwrap();
    assert_eq!(cancelled.id, listed.id);
    assert_eq!(cancelled.status, JobStatus::Cancelled);
    assert_eq!(
        cancelled.result.unwrap().stop_source,
        Some(kuku_client::StopSource::User)
    );
}

#[test]
fn shared_protocol_fixture_decodes_history_receipts_observation_and_errors() {
    let fixture: Value = serde_json::from_str(PROTOCOL).unwrap();
    let receipt: Acknowledgement = serde_json::from_value(fixture["receipt"].clone()).unwrap();
    assert_eq!("send-example", receipt.receipt.command_id);
    assert_eq!(Some(InputStatus::Queued), receipt.status);
    let history: HistoryPage = serde_json::from_value(fixture["history"].clone()).unwrap();
    assert!(history.entries[0].is_user_input());
    assert_eq!(HistoryKind::ToolResult, history.entries[2].kind);
    assert_eq!("out-1", history.entries[2].details["output_id"]);
    let frames: Vec<Observation> = serde_json::from_value(fixture["observation"].clone()).unwrap();
    assert!(
        matches!(&frames[0], Observation::Live { agent, execution_id: 5, .. } if agent == "main")
    );
    assert!(
        matches!(&frames[1], Observation::Committed { id: 22, entry: Some(entry), .. } if entry.text.as_deref() == Some("I found the workspace."))
    );
    assert!(matches!(
        &frames[2],
        Observation::Committed {
            id: 24,
            kind,
            operation: Some(operation),
            turn: Some(1),
            entry: Some(summary),
            settlement: Some(settlement),
            state_changed: true,
            ..
        } if kind == "turn.completed" && operation == "turn_settled"
            && summary.id == 24 && summary.kind == HistoryKind::TurnSummary
            && summary.turn_summary.as_ref().unwrap().tool_calls == 1
            && settlement.turn == Some(1)
            && settlement.output.as_deref() == Some("I found the workspace.")
    ));
    assert!(matches!(frames[3], Observation::Lagged { skipped: 25 }));
    assert!(matches!(frames[4], Observation::Heartbeat));
    let error: ApiError = serde_json::from_value(fixture["error"].clone()).unwrap();
    assert_eq!("command_conflict", error.code);
}

#[test]
fn retry_history_and_snapshot_decode_phases_attempts_and_unknown_values() {
    let history: HistoryPage = serde_json::from_value(json!({
        "entries":[{
            "id":31,"agent":"main","turn":9,"type":"retry","text":null,
            "retry":{
                "source":"runtime.model_retry","phase":"waiting","attempt":2,
                "failed_attempt":1,"max_attempts":4,"failed_kind":"rate_limited",
                "request_id":"req-1","delay_ms":5000,"ts":"2025-01-01T00:00:00Z",
                "will_retry":true,"status":429
            }
        }],"rewind_groups":[],"next_before":null
    }))
    .unwrap();
    assert_eq!(HistoryKind::Retry, history.entries[0].kind);
    let retry: kuku_client::RetryMetadata =
        serde_json::from_value(history.entries[0].details["retry"].clone()).unwrap();
    assert_eq!(RetryPhase::Waiting, retry.phase);
    assert_eq!(Some(2), retry.attempt);
    assert_eq!(Some(1), retry.failed_attempt);
    assert_eq!(Some(4), retry.max_attempts);
    assert_eq!(Some(RetryFailureKind::RateLimited), retry.failed_kind);
    assert_eq!(Some("req-1"), retry.request_id.as_deref());
    assert_eq!(Some(429), retry.status);
    let stopped: AgentProgress = serde_json::from_value(json!({
        "phase":"retry_stopped",
        "retry":{
            "source":"runtime.model_retry","phase":"future_phase","attempt":3,
            "failed_kind":"future_failure","will_retry":false,
            "stop_reason":"future_policy"
        }
    }))
    .unwrap();
    assert!(matches!(stopped, AgentProgress::RetryStopped { retry }
        if retry.phase == RetryPhase::Unknown
            && retry.failed_kind == Some(RetryFailureKind::Unknown)
            && retry.stop_reason == Some(RetryStopReason::Unknown)
            && retry.will_retry == Some(false)));

    let undecided: AgentProgress = serde_json::from_value(json!({
        "phase":"retry_decision_unknown",
        "retry":{"source":"runtime.model_retry","phase":"future_phase","attempt":3}
    }))
    .unwrap();
    assert!(
        matches!(undecided, AgentProgress::RetryDecisionUnknown { retry }
        if retry.phase == RetryPhase::Unknown && retry.will_retry.is_none())
    );
}

#[test]
fn shared_protocol_preserves_the_command_id_for_each_queue_transition() {
    let fixture: Value = serde_json::from_str(PROTOCOL).unwrap();
    let action = Action::ReplaceQueued {
        input_command_id: "send-example".into(),
        text: "Inspect the two modified files".into(),
        image_markers: vec![],
    };
    assert_eq!(
        fixture["queued_replacement"],
        serde_json::to_value(&action).unwrap()
    );
    assert_eq!(
        action,
        serde_json::from_value(fixture["queued_replacement"].clone()).unwrap()
    );
    let frames: Vec<Observation> =
        serde_json::from_value(fixture["queue_observation"].clone()).unwrap();
    let delivery: Vec<_> = frames
        .into_iter()
        .map(|frame| match frame {
            Observation::Committed {
                delivery: Some(delivery),
                ..
            } => *delivery,
            other => panic!("unexpected queue observation: {other:?}"),
        })
        .collect();
    assert_eq!(
        vec![
            InputDelivery::Replaced {
                input_id: "send-example".into(),
                replacement_id: "edited-example".into()
            },
            InputDelivery::Withdrawn {
                input_id: "other-example".into()
            },
            InputDelivery::Accepted {
                receipt_ids: vec![25]
            },
        ],
        delivery
    );
}

#[test]
fn agent_titles_are_independent_of_configuration_and_tasks() {
    for title in [None, Some("发布前检查".to_owned())] {
        let create = Action::CreateAgent {
            config: Box::default(),
            title: title.clone(),
        };
        let wire = serde_json::to_value(&create).unwrap();
        assert_eq!("create_agent", wire["type"]);
        assert_eq!(title.is_some(), wire.get("title").is_some());
        assert_eq!(title.as_deref(), wire["title"].as_str());
        assert!(wire["config"].get("title").is_none());
        assert_eq!(create, serde_json::from_value(wire).unwrap());
    }
    let rename = Action::RenameAgent {
        title: "测试覆盖".into(),
    };
    assert_eq!(
        json!({"type":"rename_agent","title":"测试覆盖"}),
        serde_json::to_value(&rename).unwrap()
    );
    let summary: kuku_client::AgentSummary = serde_json::from_value(json!({
        "address":"reviewer","creation_event_id":2,"status":"running","pending_inputs":0,
        "title":"测试覆盖","model":"review-model",
        "assignment":{"sender":"main","request":"check-tests"},
        "assignment_task":"检查测试覆盖率","admitted_task":"关注边界用例"
    }))
    .unwrap();
    assert_eq!(Some("测试覆盖"), summary.title.as_deref());
    assert_eq!(Some("review-model"), summary.model.as_deref());
    assert_eq!(Some("检查测试覆盖率"), summary.assignment_task.as_deref());
    assert_eq!(Some("关注边界用例"), summary.admitted_task.as_deref());
}

#[test]
fn required_and_optional_questions_keep_their_original_turns_while_running() {
    let questions = json!([
        {"id":"old","agent":"reviewer","turn":2,"tool_call_id":"a","text":"Language?",
         "options":["English","Chinese"],"required":false},
        {"id":"new","agent":"reviewer","turn":9,"tool_call_id":"b","text":"Zone?",
         "options":["UTC"],"required":true}
    ]);
    let summary: kuku_client::AgentSummary = serde_json::from_value(json!({
        "address":"reviewer","creation_event_id":1,"status":"running","turn":9,
        "pending_inputs":0,"questions":questions
    }))
    .unwrap();
    assert_eq!(questions, serde_json::to_value(&summary.questions).unwrap());
    assert!(!summary.questions[0].required);
    assert!(summary.questions[1].required);
    let action = Action::ReplyQuestion {
        request_id: summary.questions[0].id.clone(),
        text: "Spanish".into(),
    };
    assert_eq!(
        json!({"type":"reply_question","request_id":"old","text":"Spanish"}),
        serde_json::to_value(action).unwrap()
    );
    let reply: kuku_client::HistoryEntry = serde_json::from_value(json!({
        "id":20,"type":"question_reply","agent":"reviewer","request_id":"old","turn":2,
        "question_text":"Language?","text":"Spanish","command_id":"answer"
    }))
    .unwrap();
    assert_eq!(HistoryKind::QuestionReply, reply.kind);
    assert_eq!(Some(summary.questions[0].turn), reply.turn);
    assert_eq!(summary.questions[0].id, reply.details["request_id"]);
    assert!(!reply.is_user_input());
}

#[test]
fn questions_and_reply_sources_require_an_explicit_boolean() {
    let mut question = json!({
        "id":"q","agent":"reviewer","turn":2,"tool_call_id":"a","text":"Language?",
        "options":["English","Chinese"]
    });
    let mut source = json!({
        "kind":"question_reply","identity":{"request":"q","turn":2,"question":"Language?"}
    });
    assert!(serde_json::from_value::<kuku_client::QuestionRequest>(question.clone()).is_err());
    assert!(serde_json::from_value::<kuku_client::InputSource>(source.clone()).is_err());
    question["required"] = json!("false");
    source["identity"]["required"] = json!("false");
    assert!(serde_json::from_value::<kuku_client::QuestionRequest>(question.clone()).is_err());
    assert!(serde_json::from_value::<kuku_client::InputSource>(source.clone()).is_err());
    for required in [false, true] {
        question["required"] = json!(required);
        source["identity"]["required"] = json!(required);
        let request: kuku_client::QuestionRequest =
            serde_json::from_value(question.clone()).unwrap();
        let reply: kuku_client::InputSource = serde_json::from_value(source.clone()).unwrap();
        assert_eq!(required, request.required);
        assert_eq!(source, serde_json::to_value(&reply).unwrap());
        assert!(!kuku_client::can_withdraw_input(&reply));
    }
}

#[test]
fn message_rewind_submits_only_the_event_and_optional_text_check() {
    let action = Action::RewindMessage {
        target_event_id: 41,
        text: Some("exact message text".into()),
    };
    let encoded = serde_json::to_value(&action).unwrap();
    assert_eq!(
        json!({"type":"rewind_message", "target_event_id":41, "text":"exact message text"}),
        encoded
    );
    assert_eq!(
        action,
        serde_json::from_value(encoded).expect("rewind action round-trips")
    );
}

#[tokio::test]
async fn recovering_on_another_client_preserves_only_the_saved_input_channel() {
    let router = Router::new()
        .route("/workspaces/resolve", get(|| async { Json(json!({"workspace":target().workspace})) }))
        .route("/sessions/{id}/receipts/{command_id}", get(|| async {
            Json(json!({"receipt":{"command_id":"answer","agent":"main","event_id":4},"replayed":false}))
        }))
        .route("/sessions/{id}/commands", post(|Query(query): Query<SubmitQuery>, Json(body): Json<Value>| async move {
            match body["command_id"].as_str().unwrap() {
                "answer" => {
                    assert!(query.replay_only);
                    assert_eq!(body["channel"], "kuku CLI");
                }
                "resend" => assert_eq!(body["channel"], "kuku CLI"),
                "edit" => assert_eq!(body["channel"], "kuku TUI"),
                "withdraw" => assert_eq!(body, json!({
                    "type":"withdraw", "input_command_id":"original", "command_id":"withdraw",
                    "workspace":target().workspace, "agent":"main"
                })),
                "unknown" | "advance" => assert!(body.get("channel").is_none()),
                id => panic!("unexpected command {id}"),
            }
            Json(json!({"receipt":{"command_id":body["command_id"],"agent":"main","event_id":4},"replayed":query.replay_only}))
        }));
    let (service, _server) = start(router).await;
    let directory = tempfile::tempdir().unwrap();
    let options = kuku_client::ConnectionOptions {
        workspace: Some(target().workspace),
        data_dir: Some(directory.path().to_owned()),
        remote: Some(service.endpoint().into()),
        token: Some("integration-fixture".into()),
        ..Default::default()
    };
    let mut command = Command {
        target: target(),
        command_id: "unknown".into(),
        recovery: None,
        action: Action::ReplyQuestion {
            request_id: "question".into(),
            text: "answer".into(),
        },
    };
    options
        .connect()
        .await
        .unwrap()
        .pending
        .save(&command)
        .unwrap();
    command.command_id = "answer".into();
    let cli = options
        .clone()
        .with_channel("kuku CLI")
        .connect()
        .await
        .unwrap();
    cli.pending.save(&command).unwrap();
    let withdrawal = Command {
        target: target(),
        command_id: "withdraw".into(),
        action: Action::Withdraw {
            input_command_id: "original".into(),
        },
        recovery: Some(DraftRecovery::Withdraw(kuku_client::MessageDraft {
            text: "private [Image #1]".into(),
            images: vec![kuku_client::ImageAttachment {
                marker: kuku_client::ImageMarker {
                    offset: 8,
                    label: "[Image #1]".into(),
                },
                data: "saved image bytes".into(),
                transparent: false,
                source_dir: None,
            }],
        })),
    };
    cli.pending.save(&withdrawal).unwrap();
    let tui = options.with_channel("kuku TUI").connect().await.unwrap();
    // The TUI's history path sends directly, then archives the input itself.
    assert!(
        tui.client
            .recover(&command)
            .await
            .unwrap()
            .unwrap()
            .replayed
    );
    assert!(
        tui.pending
            .reconcile(&tui.client, &command)
            .await
            .unwrap()
            .unwrap()
            .replayed
    );
    let recovered = tui.pending.list().unwrap();
    assert_eq!(recovered.len(), 2);
    assert!(recovered.contains(&withdrawal));
    for saved in recovered {
        tui.pending.submit_saved(&tui.client, &saved).await.unwrap();
    }
    command.command_id = "resend".into();
    cli.pending.save(&command).unwrap();
    tui.client.submit(&command).await.unwrap();
    tui.pending.remove(&command).unwrap();
    command.command_id = "edit".into();
    command.action = Action::ReplaceQueued {
        input_command_id: "original".into(),
        text: "edit".into(),
        image_markers: Vec::new(),
    };
    tui.pending.submit(&tui.client, &command).await.unwrap();
    command.command_id = "advance".into();
    command.action = Action::Advance;
    tui.client.submit(&command).await.unwrap();
}

#[tokio::test]
async fn standalone_pending_store_replays_its_own_channel_including_unknown() {
    let router = Router::new()
        .route("/sessions/{id}/receipts/{command_id}", get(|Path((_, id)): Path<(String, String)>| async move {
            Json(json!({"receipt":{"command_id":id,"agent":"main","event_id":4},"replayed":false}))
        }))
        .route("/sessions/{id}/commands", post(|Query(query): Query<SubmitQuery>, Json(body): Json<Value>| async move {
            if body["command_id"] == "named" {
                assert_eq!(body["channel"], "kuku CLI");
                if !query.replay_only {
                    return StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
            } else {
                assert!(body.get("channel").is_none());
            }
            Json(json!({"receipt":{"command_id":body["command_id"],"agent":"main","event_id":4},"replayed":query.replay_only})).into_response()
        }));
    let (service, _server) = start(router).await;
    let options = kuku_client::ConnectionOptions {
        remote: Some(service.endpoint().into()),
        token: Some("integration-fixture".into()),
        ..Default::default()
    };
    let cli = options
        .clone()
        .with_channel("kuku CLI")
        .client()
        .await
        .unwrap();
    let tui = options.with_channel("kuku TUI").client().await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pending");
    let store = PendingStore::open(&path).unwrap();
    let mut command = Command {
        target: target(),
        command_id: "unknown-submit".into(),
        recovery: None,
        action: Action::ReplyQuestion {
            request_id: "question".into(),
            text: "answer".into(),
        },
    };
    store.save(&command).unwrap();
    store.submit_saved(&tui, &command).await.unwrap();
    command.command_id = "unknown-replay".into();
    store.save(&command).unwrap();
    assert!(
        store
            .reconcile(&tui, &command)
            .await
            .unwrap()
            .unwrap()
            .replayed
    );
    command.command_id = "named".into();
    assert!(matches!(
        store.submit(&cli, &command).await,
        Err(kuku_client::Error::HttpStatus(503))
    ));
    drop(store);
    let reopened = PendingStore::open(&path).unwrap();
    assert!(
        reopened
            .reconcile(&tui, &command)
            .await
            .unwrap()
            .unwrap()
            .replayed
    );
    assert!(reopened.list().unwrap().is_empty());
}

#[tokio::test]
async fn changed_pending_intent_is_rejected_before_any_http_even_after_listing() {
    let requests = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route(
            "/workspaces/resolve",
            get(|| async { Json(json!({"workspace":target().workspace})) }),
        )
        .fallback(|State(requests): State<Arc<AtomicUsize>>| async move {
            requests.fetch_add(1, Ordering::SeqCst);
            StatusCode::BAD_REQUEST
        })
        .with_state(requests.clone());
    let (service, _server) = start(router).await;
    let directory = tempfile::tempdir().unwrap();
    let connection = kuku_client::ConnectionOptions {
        workspace: Some(target().workspace),
        data_dir: Some(directory.path().to_owned()),
        remote: Some(service.endpoint().into()),
        token: Some("integration-fixture".into()),
        channel: Some("kuku TUI".into()),
        ..Default::default()
    }
    .connect()
    .await
    .unwrap();
    let store = &connection.pending;
    let client = &connection.client;
    let original = Command {
        target: target(),
        command_id: "same-id".into(),
        recovery: None,
        action: Action::ReplyQuestion {
            request_id: "question".into(),
            text: "answer".into(),
        },
    };
    store.save(&original).unwrap();
    let mut changed = store.list().unwrap().pop().unwrap();
    changed.action = Action::ReplyQuestion {
        request_id: "question".into(),
        text: "different".into(),
    };
    for error in [
        store.submit_saved(client, &changed).await.unwrap_err(),
        store.reconcile(client, &changed).await.unwrap_err(),
        store.submit(client, &changed).await.unwrap_err(),
        client.submit(&changed).await.unwrap_err(),
        client.recover(&changed).await.unwrap_err(),
    ] {
        assert!(matches!(error, kuku_client::Error::PendingConflict(id) if id == "same-id"));
    }
    assert_eq!(
        store.list().unwrap().as_slice(),
        std::slice::from_ref(&original)
    );
    store.remove(&original).unwrap();
    assert!(
        matches!(store.submit_saved(client, &original).await, Err(kuku_client::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound)
    );
    assert_eq!(requests.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn missing_acknowledgement_reopens_exact_command_and_checks_receipt_before_replaying() {
    let calls = Arc::new(SubmitCalls::default());
    let router = Router::new()
        .route("/sessions/{id}/commands", post(submit))
        .route("/sessions/{id}/receipts/{command_id}", get(receipt))
        .with_state(calls.clone());
    let (client, _server) = start(router).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pending");
    let store = PendingStore::open(&path).unwrap();
    let command = Command {
        target: target(),
        command_id: "send-example".into(),
        recovery: None,
        action: Action::Send {
            text: "Inspect the workspace".into(),
            timing: Timing::Steer,
            values: Vec::new(),
            images: Vec::new(),
            bootstrap_skill: None,
            create: Some(Box::default()),
            config_patch: None,
            prompts_dir: None,
            original_message: None,
            create_agent_if_missing: false,
        },
    };
    assert!(store.submit(&client, &command).await.is_err());
    drop(store);

    let store = PendingStore::open(&path).unwrap();
    let records = store.list().unwrap();
    assert_eq!(vec![command.clone()], records);
    let acknowledgement = store
        .reconcile(&client, &records[0])
        .await
        .unwrap()
        .unwrap();
    assert!(acknowledgement.replayed);
    assert_eq!(4, acknowledgement.receipt.event_id);
    assert_eq!(1, calls.deliveries.load(Ordering::SeqCst));
    assert_eq!(1, calls.lookups.load(Ordering::SeqCst));
    assert!(store.list().unwrap().is_empty());

    let missing = Command {
        command_id: "receipt-absent".into(),
        ..command
    };
    store.save(&missing).unwrap();
    assert_eq!(None, store.reconcile(&client, &missing).await.unwrap());
    assert_eq!(1, calls.deliveries.load(Ordering::SeqCst));
    assert_eq!(vec![missing], store.list().unwrap());
}

#[test]
fn image_source_directory_is_optional_attachment_metadata_and_private_in_debug() {
    let mut wire = json!({
        "offset": 0, "label": "[Image #1]", "data": "aW1hZ2U=", "transparent": false
    });
    let mut image: kuku_client::ImageAttachment = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(image.source_dir, None);
    assert_eq!(serde_json::to_value(&image).unwrap(), wire);

    image.source_dir = Some("private/screens".into());
    wire["source_dir"] = json!("private/screens");
    assert_eq!(serde_json::to_value(&image).unwrap(), wire);
    assert!(!format!("{image:?}").contains("private/screens"));
    assert!(
        serde_json::to_value(&image.marker)
            .unwrap()
            .get("source_dir")
            .is_none()
    );
}

#[tokio::test]
async fn rejected_queued_replacement_remains_recoverable_after_reopening_the_store() {
    let router = Router::new().route(
        "/sessions/{id}/commands",
        post(|Json(request): Json<Value>| async move {
            assert!(request.get("recovery").is_none());
            assert!(!request.to_string().contains("saved image bytes"));
            assert_eq!(request["image_markers"][0]["label"], "[Image #1]");
            (
                StatusCode::CONFLICT,
                Json(json!({"ok":false,"code":"input_not_queued","message":"Input already admitted"})),
            )
        }),
    );
    let (client, _server) = start(router).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("pending");
    let store = PendingStore::open(&path).unwrap();
    let text = "Keep this edited text\nincluding the second line [Image #1]";
    let marker = kuku_client::ImageMarker {
        offset: text.find("[Image #1]").unwrap(),
        label: "[Image #1]".into(),
    };
    let command = Command {
        target: target(),
        command_id: "edit-example".into(),
        action: Action::ReplaceQueued {
            input_command_id: "original-example".into(),
            text: text.into(),
            image_markers: vec![marker.clone()],
        },
        recovery: Some(DraftRecovery::ReplaceImages(vec![
            kuku_client::ImageAttachment {
                marker,
                data: "saved image bytes".into(),
                transparent: false,
                source_dir: Some("screens".into()),
            },
        ])),
    };
    let error = store.submit(&client, &command).await.unwrap_err();
    assert_eq!(Some("input_not_queued"), error.code());
    assert!(error.definitively_rejected());
    drop(store);

    let restored = PendingStore::open(&path).unwrap();
    assert_eq!(vec![command.clone()], restored.list().unwrap());
    restored.remove(&command).unwrap();
    assert!(restored.list().unwrap().is_empty());
}

#[tokio::test]
async fn observation_reconnects_with_last_committed_id_and_deduplicates_scanned_frames() {
    let subscriptions = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route("/sessions/{id}/observe", get(observe))
        .with_state(subscriptions.clone());
    let (client, _server) = start(router).await;
    let target = target();
    let mut stream = client.subscribe(&target, 20);
    assert!(matches!(
        stream.next().await.unwrap(),
        Observation::Committed { id: 24, .. }
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Observation::Lagged { .. }
    ));
    assert!(matches!(
        stream.next().await.unwrap(),
        Observation::Committed { id: 30, .. }
    ));
    assert_eq!(30, stream.cursor());
    assert_eq!(&target, stream.target());
    assert_eq!(2, subscriptions.load(Ordering::SeqCst));
}

#[tokio::test]
async fn interactive_subscription_reports_connection_loss_before_resuming() {
    let router = Router::new()
        .route("/sessions/{id}/observe", get(observe))
        .with_state(Arc::new(AtomicUsize::new(0)));
    let (client, _server) = start(router).await;
    let mut stream = client.subscribe(&target(), 20);
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Connected
    ));
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Observation(Observation::Committed { id: 24, .. })
    ));
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Reconnecting(kuku_client::Error::ObservationEnded)
    ));
    assert_eq!(24, stream.cursor());
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Connected
    ));
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Observation(Observation::Lagged { skipped: 0 })
    ));
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Observation(Observation::Committed { id: 30, .. })
    ));
}

#[tokio::test]
async fn first_attachment_retry_reports_one_gap_before_idle_heartbeats() {
    async fn attach(State(attempts): State<Arc<AtomicUsize>>) -> Response {
        if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        (
            [(header::CONTENT_TYPE, "application/x-ndjson")],
            "{\"type\":\"heartbeat\"}\n",
        )
            .into_response()
    }

    let router = Router::new()
        .route("/sessions/{id}/observe", get(attach))
        .with_state(Arc::new(AtomicUsize::new(0)));
    let (client, _server) = start(router).await;
    let mut stream = client.subscribe_with_agent_activity(&target(), 20);
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Reconnecting(kuku_client::Error::HttpStatus(503))
    ));
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Connected
    ));
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Observation(Observation::Lagged { skipped: 0 })
    ));
    assert_eq!(stream.cursor(), 20);
    // Reading the heartbeat and EOF must not produce another gap.
    assert!(matches!(
        stream.next_update().await.unwrap(),
        SubscriptionUpdate::Reconnecting(kuku_client::Error::ObservationEnded)
    ));
}

#[tokio::test]
async fn authorization_error_does_not_report_a_transport_reconnect() {
    let router = Router::new().route(
        "/sessions/{id}/observe",
        get(|| async {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({"ok":false,"code":"unauthorized","message":"Sign in"})),
            )
        }),
    );
    let (client, _server) = start(router).await;
    let mut stream = client.subscribe(&target(), 20);
    assert!(matches!(
        stream.next_update().await,
        Err(kuku_client::Error::Service { status: 401, .. })
    ));
}

#[derive(Default)]
struct SubmitCalls {
    deliveries: AtomicUsize,
    lookups: AtomicUsize,
}

#[derive(Deserialize)]
struct SubmitQuery {
    #[serde(default)]
    replay_only: bool,
}

async fn submit(
    State(calls): State<Arc<SubmitCalls>>,
    Query(query): Query<SubmitQuery>,
    Json(data): Json<Value>,
) -> Response {
    let reference: Value = serde_json::from_str(PROTOCOL).unwrap();
    for key in ["workspace", "agent", "command_id", "type", "text", "timing"] {
        assert_eq!(reference["first_send"][key], data[key]);
    }
    assert!(data["create"].is_object());
    if query.replay_only {
        assert_eq!(1, calls.lookups.load(Ordering::SeqCst));
        let mut acknowledgement = reference["receipt"].clone();
        acknowledgement["replayed"] = json!(true);
        Json(acknowledgement).into_response()
    } else {
        calls.deliveries.fetch_add(1, Ordering::SeqCst);
        Response::new(Body::from_stream(tokio_stream::iter([Err::<
            BytesForTest,
            _,
        >(
            std::io::Error::other("lost acknowledgement"),
        )])))
    }
}

type BytesForTest = axum::body::Bytes;

async fn receipt(
    State(calls): State<Arc<SubmitCalls>>,
    Path((_, command_id)): Path<(String, String)>,
) -> impl IntoResponse {
    calls.lookups.fetch_add(1, Ordering::SeqCst);
    if command_id == "receipt-absent" {
        let problem = json!({"ok":false,"code":"receipt_not_found","message":"Command has no committed receipt"});
        return (StatusCode::NOT_FOUND, Json(problem));
    }
    let fixture: Value = serde_json::from_str(PROTOCOL).unwrap();
    (StatusCode::OK, Json(fixture["receipt"].clone()))
}

#[derive(Deserialize)]
struct ObserveQuery {
    after: u64,
    agent: String,
}

async fn observe(
    State(subscriptions): State<Arc<AtomicUsize>>,
    Query(query): Query<ObserveQuery>,
) -> impl IntoResponse {
    assert_eq!("main", query.agent);
    let next = subscriptions.fetch_add(1, Ordering::SeqCst);
    let duplicate = "{\"type\":\"committed\",\"id\":24,\"kind\":\"tool.result\"}\n";
    let text = if next == 0 {
        assert_eq!(20, query.after);
        format!("{duplicate}{{\"type\":\"live\"")
    } else {
        assert_eq!(24, query.after);
        let fixture: Value = serde_json::from_str(PROTOCOL).unwrap();
        let mut completed = fixture["observation"][2].clone();
        completed["id"] = json!(30);
        completed["entry"]["id"] = json!(30);
        format!("{duplicate}{completed}\n")
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        text,
    )
}

fn target() -> Target {
    Target {
        workspace: PathBuf::from("/work/kuku"),
        session_id: "session-1".into(),
        agent: "main".into(),
    }
}

struct Server(tokio::task::JoinHandle<()>);

impl Drop for Server {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn start(router: Router) -> (Client, Server) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (
        Client::remote(&endpoint, "integration-fixture").unwrap(),
        Server(server),
    )
}
