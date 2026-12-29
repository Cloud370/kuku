use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use serde_json::json;
use tokio::time::Instant;

use crate::conversation::address::ConversationAddress;
use crate::event::{EventPayload, EventStore};
use crate::permission::DispatchAccess;
use crate::{Error, JobStatus, Session};

use crate::config::{
    Config, DiscoveryConfig, HandoffConfig, LogsConfig, PluginConfig, UpdateConfig,
};

use super::super::{AgentConfig, ScriptOwner, SessionOptions};
use super::{JobRequest, Record, timestamp};

fn allowed_call(agent: &str, turn: u64, id: &str, tool: &str) -> [EventPayload; 3] {
    let args = match tool {
        "wait_job" | "cancel_job" => json!({"job_id":"job-1"}),
        _ => json!({}),
    };
    let ts = timestamp().unwrap();
    [
        EventPayload::ToolCall {
            turn,
            ts: ts.clone(),
            conversation: agent.into(),
            tool_call_id: id.into(),
            request_id: "req_1".into(),
            index: 0,
            tool: tool.into(),
            args: args.clone(),
        },
        EventPayload::Unknown(json!({
            "kind":"runtime.tool_prepared", "ts":ts, "agent":agent,
            "turn":turn, "tool_call_id":id, "args":args,
        })),
        EventPayload::PermissionAllow {
            turn,
            ts,
            tool_call_id: id.into(),
            tool: tool.into(),
            source: "host".into(),
        },
    ]
}

fn dispatch_recorded_call(path: &Path, tool: &str, id: &str, turn: u64) -> EventStore {
    let mut store = EventStore::open(path).unwrap();
    for fact in allowed_call("main", turn, id, tool) {
        store.append(fact).unwrap();
    }
    store
        .append(EventPayload::Unknown(json!({
            "kind": "runtime.tool_dispatched", "ts": timestamp().unwrap(), "agent": "main",
            "turn": turn, "tool_call_id": id, "tool": tool,
        })))
        .unwrap();
    store
}

fn session_options(root: &Path) -> SessionOptions {
    let config = Config {
        models: BTreeMap::new(),
        providers: BTreeMap::new(),
        default_model: crate::config::ModelRef::default(),
        discovery: DiscoveryConfig::default(),
        handoff: HandoffConfig::default(),
        logs: LogsConfig::default(),
        plugin: PluginConfig::default(),
        update: UpdateConfig::default(),
    };
    SessionOptions::new(root, root.join("data"), config)
}

fn job_request(turn: u64, call: &str) -> JobRequest {
    JobRequest {
        agent: "main".into(),
        execution_id: turn,
        turn,
        tool_call_id: call.into(),
        tool: "run_command".into(),
        output_activity: Default::default(),
        output_id: Default::default(),
        command: None,
        summary: call.into(),
        started: Instant::now(),
        stop: Default::default(),
        lifetime_ms: 300_000,
        blocks_next_step: false,
    }
}

async fn active_script(root: &Path) -> (Session, ScriptOwner) {
    let session = Session::open(session_options(root)).await.unwrap();
    session
        .commit(
            &mut session.inner.state.lock().unwrap(),
            Record::AgentCreated {
                external_harness: false,
                task: None,
                title: None,
                command_id: "create".into(),
                fingerprint: String::new(),
                address: "main".into(),
                config: AgentConfig::default(),
            },
        )
        .unwrap();
    let execution_id = session
        .commit(
            &mut session.inner.state.lock().unwrap(),
            Record::ExecutionStarted {
                external_harness: false,
                address: "main".into(),
            },
        )
        .unwrap();
    {
        let mut state = session.inner.state.lock().unwrap();
        let agent = state.agent_mut("main").unwrap();
        agent.active_epoch = Some(execution_id);
        agent.snapshot.turn = Some(execution_id);
    }
    let owner = ScriptOwner {
        agent: ConversationAddress::MAIN,
        execution_id,
        turn: execution_id,
        tool_call_id: "script".into(),
        skill_names: Vec::new(),
        detached: Default::default(),
        steered: Default::default(),
        stop: Default::default(),
    };
    (session, owner)
}

#[tokio::test]
async fn only_the_current_execution_or_its_running_job_owns_script_receipts() {
    use crate::tool::ToolResultEnvelope;
    use std::sync::atomic::Ordering;

    let dir = tempfile::tempdir().unwrap();
    let (session, owner) = active_script(dir.path()).await;
    let turn = owner.turn;
    let record = || {
        session.commit_script_action(&owner, EventPayload::Unknown(json!({
        "kind":"workspace.action", "ts":timestamp().unwrap(), "agent":"main", "turn":turn, "tool_call_id":"script",
        "action_id":"script/action_1", "tool":"write_file", "target":"file", "status":"ok", "facts":{}
    })))
    };
    let dispatch = || {
        session
            .mark_script_action_dispatched(&owner, DispatchAccess::Read, None)
            .unwrap()
    };
    let stale = || {
        let before = session.events(0, 128).unwrap();
        assert!(!dispatch());
        assert!(matches!(record(), Err(Error::ExecutionNotActive(id)) if id == owner.execution_id));
        assert_eq!(session.events(0, 128).unwrap(), before);
    };
    assert!(dispatch());
    for (execution, current_turn, epoch) in [
        (turn + 1, turn, Some(turn + 1)),
        (turn, turn + 1, Some(turn)),
        (turn, turn, None),
    ] {
        {
            let mut state = session.inner.state.lock().unwrap();
            let agent = state.agent_mut("main").unwrap();
            agent.snapshot.execution_id = Some(execution);
            agent.snapshot.turn = Some(current_turn);
            agent.active_epoch = epoch;
        }
        stale();
    }
    owner.detached.store(true, Ordering::Release);
    stale();
    {
        let mut state = session.inner.state.lock().unwrap();
        dispatch_recorded_call(session.events_path(), "run_js", "script", turn);
        let agent = state.agent_mut("main").unwrap();
        agent.active_epoch = Some(turn + 1);
        agent.snapshot.execution_id = Some(turn + 1);
        agent.snapshot.turn = Some(turn + 1);
        session
            .register_job(
                &mut state,
                &JobRequest {
                    tool: "run_js".into(),
                    stop: owner.stop.clone(),
                    ..job_request(turn, "script")
                },
            )
            .unwrap();
    }
    assert!(dispatch());
    owner.stop.set(crate::StopSource::User).unwrap();
    assert!(!dispatch());
    record().unwrap();
    session
        .finish_job(
            "main",
            "job-1",
            ToolResultEnvelope::cancelled("stopped"),
            1,
            &owner.stop,
        )
        .unwrap();
    stale();
    session.close().await.unwrap();
    stale();
}

#[tokio::test]
async fn queued_input_wins_at_script_dispatch_and_stays_latched_after_transfer() {
    use super::super::{Activation, Input};
    use std::sync::atomic::Ordering;

    let dir = tempfile::tempdir().unwrap();
    let (session, owner) = active_script(dir.path()).await;
    let mut input = Input::new("stop", "main", "stop writing");
    input.activation = Activation::Enqueue;
    session.send(input).unwrap();
    let dispatch = || {
        session
            .mark_script_action_dispatched(
                &owner,
                DispatchAccess::Write,
                Some(EventPayload::Unknown(json!({"kind":"test.dispatch"}))),
            )
            .unwrap()
    };
    assert!(!dispatch());
    assert!(owner.steered.load(Ordering::Acquire));
    assert_eq!(owner.stop.get(), Some(&crate::StopSource::NewInput));
    owner.detached.store(true, Ordering::Release);
    session.withdraw_input("withdraw", "main", "stop").unwrap();
    assert!(!dispatch());
    session.close().await.unwrap();
}

#[tokio::test]
async fn reopening_settles_only_the_interrupted_script_before_its_first_approval() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = session_options(dir.path());
    options.session_id = Some("script-recovery".into());
    let session = Session::open(options.clone()).await.unwrap();
    let path = session.events_path().to_owned();
    {
        let mut state = session.inner.state.lock().unwrap();
        session
            .commit(
                &mut state,
                Record::AgentCreated {
                    external_harness: false,
                    task: None,
                    title: None,
                    command_id: "fixture-agent".into(),
                    fingerprint: String::new(),
                    address: "main".into(),
                    config: AgentConfig::default(),
                },
            )
            .unwrap();
    }
    session.close().await.unwrap();
    drop(session);
    dispatch_recorded_call(&path, "run_js", "script", 3);
    dispatch_recorded_call(&path, "query_session", "sibling", 3);

    for _ in 0..2 {
        let reopened = Session::open(options.clone()).await.unwrap();
        let mut results = BTreeMap::new();
        EventStore::visit_after_path(&path, 0, |event| {
            if let EventPayload::ToolResult {
                tool_call_id,
                model_content,
                status,
                ..
            } = event.payload
            {
                assert_eq!("cancelled", status);
                assert!(results.insert(tool_call_id, model_content).is_none());
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(1, results.len());
        assert!(results["script"].contains("Restart the remaining script steps"));
        assert!(!results.contains_key("sibling"));
        assert!(reopened.pending_approvals().is_empty());
        reopened.close().await.unwrap();
        drop(reopened);
    }
}

#[tokio::test]
async fn interrupted_scripts_pair_interleaved_receipts_by_owner_turn_and_call() {
    let dir = tempfile::tempdir().unwrap();
    let (session, owner) = active_script(dir.path()).await;
    let mut options = session_options(dir.path());
    options.session_id = Some(session.id().into());
    let path = session.events_path().to_owned();
    let turn = owner.turn;
    let original = dir.path().canonicalize().unwrap().join("original");
    std::fs::create_dir_all(original.join("unknown")).unwrap();
    std::fs::write(original.join("unknown/file"), "exists").unwrap();

    for call in ["one", "two", "foreground"] {
        let mut facts = allowed_call("main", turn, call, "run_js");
        let EventPayload::Unknown(prepared) = &mut facts[1] else {
            unreachable!()
        };
        prepared["workspace"] = json!(original);
        let dispatched = EventPayload::Unknown(json!({
            "kind":"runtime.tool_dispatched", "ts":timestamp().unwrap(), "agent":"main",
            "turn":turn, "tool_call_id":call, "tool":"run_js",
        }));
        session
            .commit_tool_facts("main", turn, turn, facts.into_iter().chain([dispatched]))
            .unwrap();
        if call != "foreground" {
            let mut request = job_request(turn, call);
            request.tool = "run_js".into();
            session
                .register_job(&mut session.inner.state.lock().unwrap(), &request)
                .unwrap();
        }
    }
    drop(session);

    let mut store = EventStore::open(&path).unwrap();
    for (agent, at, call, ordinal, target, status) in [
        ("main", turn, "one", 1, "first/file", "dispatched"),
        ("main", turn, "two", 1, "second/file", "ok"),
        ("main", turn, "one", 2, "late/file", "ok"),
        ("main", turn, "foreground", 1, "third/file", "ok"),
        ("main", turn, "one", 1, "first/file", "ok"),
        ("main", turn, "one", 3, "unknown/file", "dispatched"),
        ("other", turn, "one", 3, "other/file", "ok"),
        ("main", turn + 1, "one", 3, "another/file", "ok"),
    ] {
        let facts = if status == "ok" {
            json!({"mutation":"file_write", "commit_state":"committed"})
        } else {
            json!({})
        };
        store
            .append(EventPayload::Unknown(json!({
                "kind":"workspace.action", "ts":timestamp().unwrap(), "agent":agent,
                "turn":at, "tool_call_id":call, "action_id":format!("{call}/action_{ordinal}"),
                "tool":"write_file", "target":target, "status":status, "facts":facts,
            })))
            .unwrap();
    }
    drop(store);
    let reopened = Session::open(options).await.unwrap();
    let workspace_hash = crate::execution::InstructionDirs::workspace_hash(&original);
    for (id, writes) in [
        ("job-1", json!(["first", "late"])),
        ("job-2", json!(["second"])),
    ] {
        let job = reopened.job("main", id).unwrap();
        assert_eq!(job.status, JobStatus::Interrupted);
        let result = job.result.unwrap().structured.unwrap();
        assert_eq!(result["instruction_dirs"]["workspace_hash"], workspace_hash);
        assert_eq!(result["instruction_dirs"]["writes"], writes);
        if id == "job-1" {
            assert_eq!(result["actions"][2]["status"], "unknown");
        }
    }
    let events = reopened.events(0, 128).unwrap();
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                structured: Some(result),
                ..
            } => Some((tool_call_id.as_str(), status.as_str(), result)),
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 3);
    let (call, status, result) = results[2];
    assert_eq!((call, status), ("foreground", "cancelled"));
    assert_eq!(result["instruction_dirs"]["writes"], json!(["third"]));
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn read_view_previews_only_job_controls_that_reopen_can_settle() {
    for (control, with_write, terminal, finished) in [
        ("wait_job", false, false, false),
        ("wait_job", true, false, false),
        ("wait_job", false, true, false),
        ("cancel_job", false, false, true),
        ("cancel_job", false, false, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (session, owner) = active_script(dir.path()).await;
        let mut options = session_options(dir.path());
        options.session_id = Some(session.id().into());
        let path = session.events_path().to_owned();
        let turn = owner.turn;
        session
            .commit_tool_facts(
                "main",
                turn,
                turn,
                [EventPayload::TurnStarted {
                    ts: timestamp().unwrap(),
                    conversation: "main".into(),
                    turn,
                }],
            )
            .unwrap();
        dispatch_recorded_call(&path, "run_command", "command", turn);
        session
            .register_job(
                &mut session.inner.state.lock().unwrap(),
                &job_request(turn, "command"),
            )
            .unwrap();
        let mut store = dispatch_recorded_call(&path, control, "control", turn);
        let preview = |blocked| {
            let head = EventStore::read_head(&path).unwrap();
            let view = Session::read_view(&path, "main").unwrap();
            assert_eq!(crate::AgentStatus::Interrupted, view.snapshot.status);
            assert_eq!(blocked, view.snapshot.resume_blocked, "{control}");
            assert_eq!(head, view.cursor);
            assert_eq!(head, EventStore::read_head(&path).unwrap());
        };
        if finished {
            session
                .finish_job(
                    "main",
                    "job-1",
                    crate::tool::ToolResultEnvelope::cancelled("stopped"),
                    1,
                    &Default::default(),
                )
                .unwrap();
        }
        if with_write {
            dispatch_recorded_call(&path, "write_file", "write", turn);
        }
        if terminal {
            // A terminal Turn retires the outstanding control from Job replay.
            store
                .append(EventPayload::TurnInterrupted {
                    ts: timestamp().unwrap(),
                    conversation: "main".into(),
                    turn,
                    reason: "interrupted".into(),
                    partial_reply: None,
                })
                .unwrap();
        }
        drop(store);
        drop(session);
        let blocked = with_write || terminal;
        preview(blocked);
        let reopened = Session::open(options).await.unwrap();
        assert_eq!(blocked, reopened.agent("main").unwrap().resume_blocked);
        if control == "cancel_job" && !finished {
            assert_eq!(
                reopened.agent("main").unwrap().job_needing_review(),
                Some("job-1")
            );
        }
        let events = reopened.events(0, 128).unwrap();
        let results: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    ..
                } if tool_call_id != "command" => Some((tool_call_id.as_str(), status.as_str())),
                _ => None,
            })
            .collect();
        if terminal {
            assert!(results.is_empty());
        } else {
            assert_eq!(results, [("control", "cancelled")]);
        }
        reopened.close().await.unwrap();
    }
}

#[tokio::test]
async fn reopening_settles_an_unconfirmed_job_once_without_dispatch() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = session_options(dir.path());
    options.session_id = Some("job-recovery".into());
    let session = Session::open(options.clone()).await.unwrap();
    let path = session.events_path().to_owned();
    {
        let mut state = session.inner.state.lock().unwrap();
        session
            .commit(
                &mut state,
                Record::AgentCreated {
                    external_harness: false,
                    task: None,
                    title: None,
                    command_id: "fixture-agent".into(),
                    fingerprint: String::new(),
                    address: "main".into(),
                    config: AgentConfig::default(),
                },
            )
            .unwrap();
        let mut store = dispatch_recorded_call(&path, "custom", "unrelated", 3);
        store
            .append(EventPayload::ToolResult {
                turn: 3,
                ts: timestamp().unwrap(),
                conversation: "main".into(),
                tool_call_id: "unrelated".into(),
                status: "ok".into(),
                summary: "unrelated output".into(),
                model_content: String::new(),
                truncated: false,
                structured: Some(json!({"kind": "job", "job_id": "job-42", "tool": "run_command"})),
            })
            .unwrap();
        dispatch_recorded_call(&path, "run_command", "fixture-command", 3);
        let receipt = session
            .register_job(
                &mut state,
                &JobRequest {
                    agent: "main".into(),
                    execution_id: 2,
                    turn: 3,
                    tool_call_id: "fixture-command".into(),
                    tool: "run_command".into(),
                    output_activity: Default::default(),
                    output_id: std::sync::Arc::new(std::sync::OnceLock::from("out_1".to_owned())),
                    command: None,
                    summary: "interrupted command".into(),
                    started: Instant::now(),
                    stop: Default::default(),

                    lifetime_ms: 300_000,
                    blocks_next_step: false,
                },
            )
            .unwrap();
        assert!(!receipt.model_content.contains("wait_job"));
    }
    assert!(session.job("main", "job-1").unwrap().output_id.is_some());
    let waiting = tokio::time::timeout(Duration::from_secs(1), session.wait_job("main", "job-1"));
    assert!(matches!(
        waiting.await.unwrap(),
        Err(Error::InterruptedOpenTool(_))
    ));
    session.close().await.unwrap();
    assert!(matches!(
        session.wait_job("main", "job-1").await,
        Err(Error::InterruptedOpenTool(_))
    ));
    let failure = "fixture settlement failure";
    session.inner.journal_failure.set(failure.into()).unwrap();
    assert!(matches!(
        session.wait_job("main", "job-1").await,
        Err(Error::InvalidEventStream(message)) if message == failure
    ));
    drop(session);

    // The service lost an in-flight cancel response before the Job settled.
    dispatch_recorded_call(&path, "cancel_job", "cancel-in-flight", 3);
    let offline = Session::read_job(&path, "main", "job-1").unwrap();
    assert_eq!(JobStatus::Interrupted, offline.status);
    assert_eq!(None, offline.finished_at);
    assert_eq!(None, offline.result);
    assert_eq!(None, offline.output_id);
    assert_eq!(None, offline.elapsed_ms);
    assert_eq!(
        vec![offline],
        Session::read_jobs(&path, Some("main"), None).unwrap().jobs
    );

    let session = Session::open(options.clone()).await.unwrap();
    let records = session.events(0, 128).unwrap();
    assert_eq!(
        1,
        records
            .iter()
            .filter(|event| matches!(
                &event.payload, EventPayload::ToolResult { tool_call_id, status, .. }
                    if tool_call_id == "cancel-in-flight" && status == "cancelled"
            ))
            .count()
    );
    assert_eq!(1, session.jobs(Some("main"), None).unwrap().jobs.len());
    let terminal = session.job("main", "job-1").unwrap();
    assert_eq!(JobStatus::Interrupted, terminal.status);
    assert_eq!(
        terminal.result.as_ref().unwrap().stop_source,
        Some(crate::StopSource::Unknown)
    );
    assert_eq!(None, terminal.elapsed_ms);
    assert!(terminal.result.as_ref().unwrap().cleanup_incomplete);
    let cursor = terminal.finished_at.unwrap();
    assert_eq!(1, session.agent("main").unwrap().pending_inputs);
    assert_eq!(
        crate::AgentStatus::Idle,
        session.agent("main").unwrap().status
    );
    assert!(session.inner.job_workers.lock().unwrap().is_empty());
    session.close().await.unwrap();
    assert_eq!(terminal, session.wait_job("main", "job-1").await.unwrap());

    let session = Session::open(options).await.unwrap();
    assert_eq!(
        Some(cursor),
        session.job("main", "job-1").unwrap().finished_at
    );
    assert_eq!(1, session.agent("main").unwrap().pending_inputs);
    assert!(session.inner.job_workers.lock().unwrap().is_empty());
    session.close().await.unwrap();
}

#[tokio::test]
async fn cancelling_an_agent_reports_only_the_jobs_it_stopped_and_keeps_their_receipts() {
    use std::sync::Arc;
    use tokio::sync::Notify;

    let dir = tempfile::tempdir().unwrap();
    let (session, owner) = active_script(dir.path()).await;
    for (call, incomplete) in [("clean", false), ("uncertain", true)] {
        dispatch_recorded_call(session.events_path(), "run_command", call, owner.turn);
        let cancel = Arc::new(Notify::new());
        session
            .detach_job(
                job_request(owner.turn, call),
                cancel.clone(),
                &[],
                |_| async move {
                    cancel.notified().await;
                    if incomplete {
                        super::unconfirmed_result("fixture pipe still open".into())
                    } else {
                        crate::tool::ToolResultEnvelope::cancelled("stopped")
                    }
                },
            )
            .unwrap();
    }
    // This Job has already finished. Its older review must not mask job-2.
    dispatch_recorded_call(session.events_path(), "run_command", "prior", owner.turn);
    session
        .detach_job(
            job_request(owner.turn, "prior"),
            Default::default(),
            &[],
            |_| async { super::unconfirmed_result("previous cleanup".into()) },
        )
        .unwrap();
    session.wait_job("main", "job-3").await.unwrap();
    assert_eq!(
        session.agent("main").unwrap().job_needing_review(),
        Some("job-3")
    );

    let stopped = tokio::time::timeout(Duration::from_secs(5), session.cancel("main"))
        .await
        .unwrap();
    assert!(
        matches!(&stopped, Err(Error::JobCleanupReviewRequired(id)) if id == "job-2"),
        "{stopped:?}"
    );
    assert_eq!(
        session.job("main", "job-1").unwrap().status,
        JobStatus::Cancelled
    );
    let job = session.job("main", "job-2").unwrap();
    assert_eq!(job.status, JobStatus::Interrupted);
    let result = job.result.as_ref().unwrap();
    assert!(result.cleanup_incomplete);
    assert_eq!(result.stop_source, Some(crate::StopSource::Host));

    // A later stop owns no finished Jobs. Both reviews must remain pending.
    session.cancel("main").await.unwrap();
    assert_eq!(
        session.agent("main").unwrap().job_cleanup_reviews,
        ["job-3", "job-2"]
    );
    session.close().await.unwrap();
    assert_eq!(
        Session::read_job(session.events_path(), "main", "job-2").unwrap(),
        job
    );
}

#[tokio::test]
async fn unconfirmed_job_is_local_to_its_owner_and_review_survives_reopen() {
    use crate::tool::ToolResultEnvelope;
    use crate::{Activation, Input, InputStatus};

    let dir = tempfile::tempdir().unwrap();
    let mut options = session_options(dir.path());
    options.session_id = Some("isolated-job-error".into());
    let session = Session::open(options.clone()).await.unwrap();
    let path = session.events_path().to_owned();
    let (main_execution, other_execution) = {
        let mut state = session.inner.state.lock().unwrap();
        let mut executions = Vec::new();
        for address in ["main", "other"] {
            session
                .commit(
                    &mut state,
                    Record::AgentCreated {
                        external_harness: false,
                        task: None,
                        title: None,
                        command_id: format!("create-{address}"),
                        fingerprint: String::new(),
                        address: address.into(),
                        config: AgentConfig::default(),
                    },
                )
                .unwrap();
            let execution = session
                .commit(
                    &mut state,
                    Record::ExecutionStarted {
                        external_harness: false,
                        address: address.into(),
                    },
                )
                .unwrap();
            let agent = state.agent_mut(address).unwrap();
            agent.active_epoch = Some(execution);
            agent.snapshot.turn = Some(execution);
            executions.push(execution);
        }
        let main_execution = executions[0];
        dispatch_recorded_call(&path, "run_command", "a", main_execution);
        session
            .register_job(&mut state, &job_request(main_execution, "a"))
            .unwrap();
        dispatch_recorded_call(&path, "run_command", "b", main_execution);
        (executions[0], executions[1])
    };

    let (settle_b, outcome_b) = tokio::sync::oneshot::channel();
    session
        .detach_job(
            job_request(main_execution, "b"),
            Default::default(),
            &[],
            |_| async { outcome_b.await.unwrap() },
        )
        .unwrap();

    session
        .finish_job(
            "main",
            "job-1",
            super::unconfirmed_result("fixture pipe still open".into()),
            1000,
            &Default::default(),
        )
        .unwrap();
    let a = session
        .cancel_job("main", "job-1", crate::StopRequester::User)
        .await
        .unwrap();
    assert_eq!(JobStatus::Interrupted, a.status);
    assert_eq!(
        a,
        session
            .cancel_job("main", "job-1", crate::StopRequester::User)
            .await
            .unwrap()
    );

    let b = {
        let wait = session.wait_job("main", "job-2");
        tokio::pin!(wait);
        tokio::select! {
            biased;
            result = &mut wait => panic!("Job B responded to Job A's error: {result:?}"),
            _ = tokio::task::yield_now() => {}
        }
        let output_failure = ToolResultEnvelope::output_failure(
            "fixture output write failed",
            "fixture output write failed",
            "error",
            false,
        );
        settle_b.send(output_failure).unwrap();
        tokio::time::timeout(Duration::from_secs(1), wait)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(JobStatus::Failed, b.status);
    let facts = b.result.unwrap();
    assert!(facts.output_persistence_failed && !facts.cleanup_incomplete);
    assert!(session.ensure_journal_healthy().is_ok());

    let input = Input {
        activation: Activation::Enqueue,
        ..Input::new("followup", "main", "continue when reviewed")
    };
    let receipt = session.send(input).unwrap();
    assert_eq!(
        Some("job-1"),
        session.agent("main").unwrap().job_needing_review()
    );
    assert_eq!(None, session.agent("other").unwrap().job_needing_review());
    assert!(matches!(
        session.mark_tool_dispatch("main", main_execution, main_execution, "blocked", "write_file", DispatchAccess::Write),
        Err(Error::JobCleanupReviewRequired(job)) if job == "job-1"
    ));
    for (agent, execution, id, tool, access) in [
        (
            "main",
            main_execution,
            "read",
            "read_file",
            DispatchAccess::Read,
        ),
        (
            "other",
            other_execution,
            "other-write",
            "write_file",
            DispatchAccess::Write,
        ),
    ] {
        session
            .commit_tool_facts(
                agent,
                execution,
                execution,
                allowed_call(agent, execution, id, tool),
            )
            .unwrap();
        assert!(
            session
                .mark_tool_dispatch(agent, execution, execution, id, tool, access)
                .unwrap()
        );
    }

    session.close().await.unwrap();
    drop(session);
    let session = Session::open(options.clone()).await.unwrap();
    assert_eq!(
        Some("job-1"),
        session.agent("main").unwrap().job_needing_review()
    );
    assert_eq!(a, session.wait_job("main", "job-1").await.unwrap());
    assert_eq!(Some(receipt), session.receipt("followup").unwrap());
    assert_eq!(
        InputStatus::Queued,
        session.input_status("main", "followup").unwrap()
    );
    assert!(matches!(
        session.advance_command("plain-advance", "main"),
        Err(Error::JobCleanupReviewRequired(job)) if job == "job-1"
    ));
    assert!(
        session
            .review_job_cleanup("wrong-job", "main", "job-2")
            .is_err()
    );
    let reviewed = session
        .review_job_cleanup("review", "main", "job-1")
        .unwrap();
    assert_eq!(
        reviewed,
        session
            .review_job_cleanup("review", "main", "job-1")
            .unwrap()
    );
    assert_eq!(None, session.agent("main").unwrap().job_needing_review());
    assert_eq!(a, session.wait_job("main", "job-1").await.unwrap());
    let pending = session.pending_inputs("main").unwrap();
    assert_eq!(3, pending.len());
    session.close().await.unwrap();
    drop(session);
    let reopened = Session::open(options).await.unwrap();
    assert_eq!(None, reopened.agent("main").unwrap().job_needing_review());
    assert_eq!(
        pending.len(),
        reopened.pending_inputs("main").unwrap().len()
    );
    reopened.close().await.unwrap();
}

#[test]
fn host_job_pages_merge_owners_without_broadening_agent_reads() {
    let mut index = super::JobIndex::default();
    for seq in 1..=70_u64 {
        let agent = if seq % 2 == 0 { "review" } else { "main" };
        let running = seq <= 2;
        let jobs = index.agents.entry(agent.into()).or_default();
        if running {
            jobs.running.insert(seq);
        }
        jobs.jobs.insert(
            seq,
            serde_json::from_value(json!({
                "id":format!("job-{seq}"),"agent":agent,"turn":seq,"tool_call_id":"call",
                "tool":"run_command","title":"same command","summary":"sample",
                "started_at":seq*3,"finished_at":(!running).then_some(seq*3+1),
                "status":if running {"running"} else {"completed"}
            }))
            .unwrap(),
        );
    }
    let first = index.summaries(None, None);
    assert_eq!(first.jobs.len(), 66);
    assert_eq!(first.jobs[0].id, "job-2");
    assert_eq!(first.jobs[1].id, "job-1");
    assert_eq!(first.jobs[2].id, "job-70");
    let rest = index.summaries(None, first.next_before);
    assert_eq!(
        rest.jobs
            .iter()
            .map(|job| job.id.as_str())
            .collect::<Vec<_>>(),
        ["job-6", "job-5", "job-4", "job-3"]
    );
    assert!(rest.next_before.is_none());
    let scoped = index.summaries(Some("review"), None);
    assert_eq!(scoped.jobs.len(), 35);
    assert!(scoped.jobs.iter().all(|job| job.agent == "review"));
    assert!(matches!(
        index.get("review", "job-1"),
        Err(Error::JobNotFound { .. })
    ));
}
