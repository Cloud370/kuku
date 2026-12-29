use super::*;
use kuku::execution::{WorkspaceActionReceipt, WorkspaceActionState};
use kuku::permission::PermissionMode;

async fn propose_script(
    session: &Session,
    calls: &mut mpsc::UnboundedReceiver<Call>,
    code: &str,
) -> (Receipt, u64) {
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let receipt = session
        .send(Input::new("input", "main", "Run the script."))
        .unwrap();
    let (request, propose) = next(calls, "main").await;
    propose
        .send(Reply::Batch(vec![(
            "script",
            "run_js",
            json!({"code":code}),
        )]))
        .unwrap();
    (receipt, request.turn)
}

const WRITE_SCRIPT: &str = "return await tools.write_file({path:'result.txt',content:'saved'});";

#[tokio::test]
async fn script_recovery_keeps_the_user_stop_recorded_before_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    options.permission_mode = PermissionMode::Ask;
    options.limits.job_foreground_wait_ms = 60_000;
    let session = Session::open(options.clone()).await.unwrap();
    let (receipt, turn) = propose_script(&session, &mut calls, WRITE_SCRIPT).await;
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    let request = session.pending_approvals().pop().unwrap().request;
    assert_eq!(request.tool, "write_file");
    let execution = session.agent("main").unwrap().execution_id.unwrap();
    let stop = session
        .cancel_execution("stop", "main", execution, kuku::StopRequester::User)
        .await
        .unwrap();
    super::settlement::cut_before_settlement(session, turn, |event| event.id == stop.event_id)
        .await;

    let restored = Session::open(options).await.unwrap();
    assert!(restored.pending_approvals().is_empty());
    assert_eq!(
        restored.input_outcome(&receipt).unwrap(),
        InputOutcome::Stopped { turn }
    );
    let events = restored.events(0, 128).unwrap();
    let mut results = events.iter().filter_map(|event| match &event.payload {
        EventPayload::ToolResult {
            tool_call_id,
            status,
            structured: Some(facts),
            ..
        } if tool_call_id == "script" => {
            assert_eq!(status, "cancelled");
            Some(&facts["stop_source"])
        }
        _ => None,
    });
    assert_eq!(results.next().unwrap(), "user");
    assert!(results.next().is_none());
    assert!(calls.try_recv().is_err());
    assert!(!root.path().join("result.txt").try_exists().unwrap());
    restored.close().await.unwrap();
}

#[tokio::test]
async fn recovered_script_keeps_confirmed_effects_and_requires_verification_of_dispatched_writes() {
    use kuku::WorkspaceScriptActionStatus::{Ok as Confirmed, Unknown};

    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    options.permission_mode = PermissionMode::Full;
    options.limits.job_foreground_wait_ms = 60_000;
    options.config.handoff.enabled = true;
    let session = Session::open(options.clone()).await.unwrap();
    let code = format!(
        r#"await tools.save_value({{name:"note",value:"retained evidence"}});
await tools.write_file({{path:"confirmed.txt",content:"{}"}});
await tools.write_file({{path:"uncertain.txt",content:"second"}});"#,
        "first".repeat(512)
    );
    let (receipt, turn) = propose_script(&session, &mut calls, &code).await;
    let (_, finish) = next(&mut calls, "main").await;
    finish.send(Reply::Text("Done.")).unwrap();
    assert_eq!(wait(&session, &receipt).await, completed(turn, "Done."));
    let saved = session.named_value("main", "note").unwrap().reference;
    super::settlement::cut_before_settlement(session, turn, |event| {
        WorkspaceActionReceipt::from_event(event)
            .unwrap()
            .is_some_and(|receipt| {
                receipt.status == WorkspaceActionState::Dispatched
                    && receipt.target.as_deref() == Some("uncertain.txt")
            })
    })
    .await;

    // Both files exist on disk. Only one publication was acknowledged in the journal.
    let uncertain = root.path().join("uncertain.txt");
    assert_eq!(fs::read_to_string(&uncertain).unwrap(), "second");
    fs::write(&uncertain, "subsequent work").unwrap();
    let recovered = Session::open(options.clone()).await.unwrap();
    recovered.close().await.unwrap();
    drop(recovered);
    let resumed = Session::open(options).await.unwrap();
    assert!(calls.try_recv().is_err());
    let events = resumed.events(0, 128).unwrap();
    let results: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                structured: Some(facts),
                ..
            } if tool_call_id == "script" => {
                assert_eq!(status, "cancelled");
                assert_eq!(facts["stop_source"], "unknown");
                Some(kuku::WorkspaceScriptFacts::from_structured(facts).unwrap())
            }
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 1);
    let actions = &results[0].actions;
    assert_eq!(actions.len(), 3);
    assert_eq!(actions[0].status, Confirmed);
    assert_eq!(actions[0].result["reference"], json!(saved));
    assert_eq!(actions[1].status, Confirmed);
    assert_eq!(actions[1].result["path"], "confirmed.txt");
    assert_eq!(actions[1].result["commit_state"], "committed");
    assert_eq!(actions[2].id, "action_3");
    assert_eq!(actions[2].status, Unknown);
    assert_eq!(actions[2].result["path"], "uncertain.txt");
    assert!(actions[2].result.get("commit_state").is_none());

    resumed.advance("main").unwrap();
    let (request, finish) = next(&mut calls, "main").await;
    let content = request.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["tool_call_id"] == "script")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    for evidence in [
        "Verify host effects first",
        "confirmed.txt",
        "uncertain.txt",
        r#""status":"unknown""#,
        &saved.id,
    ] {
        assert!(content.contains(evidence), "{content}");
    }
    finish.send(Reply::Text("Checked.")).unwrap();
    timeout(WAIT, resumed.wait_for_agent("main"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fs::read_to_string(uncertain).unwrap(), "subsequent work");

    resumed.compact_command("compact", "main").unwrap();
    let (_, summarize) = next(&mut calls, "main").await;
    summarize.send(Reply::Text("Checked.")).unwrap();
    timeout(WAIT, resumed.wait_for_agent("main"))
        .await
        .unwrap()
        .unwrap();
    let history = resumed.events(0, 256).unwrap();
    let summary = history
        .iter()
        .find_map(|event| match &event.payload {
            EventPayload::Unknown(value) if value["kind"] == "runtime.compaction_finished" => {
                value["summary"].as_str()
            }
            _ => None,
        })
        .expect("completed checkpoint");
    assert!(
        summary.contains("confirmed.txt") && summary.contains(&saved.id),
        "{summary}"
    );
    assert!(!summary.contains("uncertain.txt"), "{summary}");
    resumed.close().await.unwrap();
}

#[tokio::test]
async fn recovered_script_keeps_the_timed_out_command_and_its_capture() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    options.permission_mode = PermissionMode::Full;
    options.limits.job_foreground_wait_ms = 60_000;
    let session = Session::open(options.clone()).await.unwrap();
    let mut command = common::shell_args(if cfg!(windows) {
        "echo captured& powershell -NoProfile -NonInteractive -Command Start-Sleep -Seconds 10"
    } else {
        "printf captured; exec sleep 10"
    });
    command["timeout"] = json!(1);
    let code = format!("await tools.run_command({command});");
    let (receipt, turn) = propose_script(&session, &mut calls, &code).await;
    let evidence = |request: &ModelRequest| {
        let content = request.body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["tool_call_id"] == "script")
            .unwrap()["content"]
            .as_str()
            .unwrap();
        content
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|row| row["tool"] == "run_command")
            .unwrap_or_else(|| panic!("missing command evidence in {content}"))
    };
    let (request, finish) = next(&mut calls, "main").await;
    let live = evidence(&request);
    assert_eq!(live["termination"], "timed_out");
    assert_eq!(live["program"], command["program"]);
    finish.send(Reply::Text("Done.")).unwrap();
    assert_eq!(wait(&session, &receipt).await, completed(turn, "Done."));
    super::settlement::cut_before_settlement(session, turn, |event| {
        let Some(action) = WorkspaceActionReceipt::from_event(event).unwrap() else {
            return false;
        };
        if action.facts.termination != Some(kuku::execution::CommandTermination::TimedOut) {
            return false;
        }
        assert_eq!(action.facts.started, Some(true));
        assert_eq!(action.facts.program.as_deref(), command["program"].as_str());
        assert_eq!(json!(action.facts.signal), live["signal"]);
        assert_eq!(json!(action.facts.output_ref), live["output_ref"]);
        let EventPayload::Unknown(value) = &event.payload else {
            unreachable!()
        };
        assert!(value["facts"].get("invocation").is_none());
        assert!(value["facts"].get("args").is_none());
        true
    })
    .await;

    let resumed = Session::open(options).await.unwrap();
    assert!(calls.try_recv().is_err());
    resumed.advance("main").unwrap();
    let (request, finish) = next(&mut calls, "main").await;
    assert_eq!(evidence(&request), live);
    let id = live["output_ref"]["id"].as_str().unwrap();
    let output = resumed
        .read_agent_output("main", id, &kuku::OutputRead::default())
        .unwrap();
    assert!(output.segments[0].text.starts_with("captured"));
    finish.send(Reply::Text("Checked.")).unwrap();
    timeout(WAIT, resumed.wait_for_agent("main"))
        .await
        .unwrap()
        .unwrap();
    resumed.close().await.unwrap();
}

#[tokio::test]
async fn script_recovery_never_settles_another_call_in_the_batch() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    options.permission_mode = PermissionMode::Ask;
    options.limits.job_foreground_wait_ms = 60_000;
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec!["run_js".into(), "write_file".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let receipt = session
        .send(Input::new("input", "main", "Run the batch."))
        .unwrap();
    let (request, propose) = next(&mut calls, "main").await;
    let turn = request.turn;
    propose
        .send(Reply::Batch(vec![
            ("script", "run_js", json!({"code":"return 'done';"})),
            (
                "write",
                "write_file",
                json!({"path":"first.txt","content":"first"}),
            ),
            (
                "later",
                "write_file",
                json!({"path":"later.txt","content":"later"}),
            ),
        ]))
        .unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    let approval = session.agent("main").unwrap().permission.unwrap();
    assert_eq!(approval.tool_call_id, "write");
    session
        .reply_permission("allow", "main", &approval.id, true)
        .unwrap();
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    assert_eq!(
        session
            .agent("main")
            .unwrap()
            .permission
            .unwrap()
            .tool_call_id,
        "later"
    );
    assert_eq!(
        fs::read_to_string(root.path().join("first.txt")).unwrap(),
        "first"
    );
    let session_id = session.id().to_owned();
    let events = session.events(0, 128).unwrap();
    let journal = fs::read(session.events_path()).unwrap();
    session.close().await.unwrap();
    drop(session);

    // Crash at each dispatch barrier. Only the script VM can be settled by
    // script recovery. A dispatched write without a result must block advance.
    for (boundary, script_status) in [("script", "cancelled"), ("write", "ok")] {
        let end = events
            .iter()
            .position(|event| {
                matches!(&event.payload,
                    EventPayload::Unknown(data) if data["kind"] == "runtime.tool_dispatched"
                        && data["tool_call_id"] == boundary
                )
            })
            .unwrap();
        let length: usize = journal
            .split_inclusive(|&byte| byte == b'\n')
            .take(end + 1)
            .map(<[u8]>::len)
            .sum();
        let destination = tempfile::tempdir().unwrap();
        options.data_dir = destination.path().to_owned();
        let path = kuku::session::session_events_path(&options.data_dir, root.path(), &session_id)
            .unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &journal[..length]).unwrap();
        assert_eq!(EventStore::read_head(&path).unwrap(), events[end].id);
        let blocked = boundary == "write";
        for attempt in 0..2 {
            assert_eq!(
                Session::read_view(&path, "main")
                    .unwrap()
                    .snapshot
                    .resume_blocked,
                blocked
            );
            let restored = Session::open(options.clone()).await.unwrap();
            let snapshot = restored.agent("main").unwrap();
            assert_eq!(snapshot.status, AgentStatus::Interrupted);
            assert_eq!(snapshot.resume_blocked, blocked);
            if blocked {
                assert!(matches!(restored.advance_command("retry", "main"),
                    Err(kuku::Error::InterruptedOpenTool(reason)) if reason.contains("write_file (write)")));
                assert!(restored.receipt("retry").unwrap().is_none());
            } else if attempt == 1 {
                restored.advance("main").unwrap();
                assert_eq!(
                    wait(&restored, &receipt).await,
                    InputOutcome::Waiting { turn }
                );
                assert_eq!(
                    restored
                        .agent("main")
                        .unwrap()
                        .permission
                        .unwrap()
                        .tool_call_id,
                    "write"
                );
            }
            let history = restored.events(0, 128).unwrap();
            let results: Vec<_> = history
                .iter()
                .filter_map(|event| match &event.payload {
                    EventPayload::ToolResult {
                        tool_call_id,
                        status,
                        ..
                    } => Some((tool_call_id.as_str(), status.as_str())),
                    _ => None,
                })
                .collect();
            assert_eq!(results, [("script", script_status)]);
            assert!(
                !history[end + 1..]
                    .iter()
                    .any(|event| event.payload.kind_name() == "runtime.tool_dispatched")
            );
            assert!(calls.try_recv().is_err());
            assert!(!root.path().join("later.txt").try_exists().unwrap());
            restored.close().await.unwrap();
        }
    }
}

#[derive(Debug)]
struct SwitchMode {
    on_check: usize,
    checks: AtomicUsize,
    session: Mutex<Option<Session>>,
    mode: PermissionMode,
}

impl ToolAuthorizer for SwitchMode {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        if action.tool.name == "write_file"
            && self.checks.fetch_add(1, Ordering::SeqCst) == self.on_check
        {
            // Change the mode inside the host callback, after the initial policy read.
            self.session
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .set_permission_mode(self.mode);
        }
        Ok(AuthorizationDecision::Allow)
    }
}

#[tokio::test]
async fn script_dispatch_checks_current_mode_and_requires_an_actual_approval() {
    use PermissionMode::{Ask, Full, ReadOnly};
    for (initial, changed, allowed) in
        [(Full, Ask, false), (Ask, ReadOnly, false), (Ask, Ask, true)]
    {
        let root = tempfile::tempdir().unwrap();
        let (mut options, mut calls) = options(&root);
        let gate = Arc::new(SwitchMode {
            on_check: usize::from(initial == Ask),
            checks: AtomicUsize::new(0),
            session: Mutex::new(None),
            mode: changed,
        });
        options.authorizer = gate.clone();
        options.permission_mode = initial;
        options.limits.job_foreground_wait_ms = 60_000;
        let session = Session::open(options).await.unwrap();
        *gate.session.lock().unwrap() = Some(session.clone());
        let (receipt, turn) = propose_script(&session, &mut calls, WRITE_SCRIPT).await;
        if initial == Ask {
            assert_eq!(
                wait(&session, &receipt).await,
                InputOutcome::Waiting { turn }
            );
            let request = session.pending_approvals().pop().unwrap().request;
            session
                .reply_permission("approve", "main", &request.id, true)
                .unwrap();
        }
        let (_, finish) = next(&mut calls, "main").await;
        finish.send(Reply::Text("Done.")).unwrap();
        assert_eq!(wait(&session, &receipt).await, completed(turn, "Done."));
        assert_eq!(gate.checks.load(Ordering::SeqCst), gate.on_check + 1);
        assert_eq!(
            root.path().join("result.txt").try_exists().unwrap(),
            allowed
        );
        let states: Vec<_> = session
            .events(0, 128)
            .unwrap()
            .iter()
            .filter_map(|event| WorkspaceActionReceipt::from_event(event).unwrap())
            .map(|receipt| receipt.status)
            .collect();
        if allowed {
            assert_eq!(
                states,
                [WorkspaceActionState::Dispatched, WorkspaceActionState::Ok]
            );
        } else {
            assert_eq!(states, [WorkspaceActionState::Blocked]);
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn steering_expires_a_foreground_script_approval_without_waiting_for_a_reply() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    options.permission_mode = PermissionMode::Ask;
    options.limits.job_foreground_wait_ms = 60_000;
    let session = Session::open(options).await.unwrap();
    let (receipt, turn) = propose_script(&session, &mut calls, WRITE_SCRIPT).await;
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    let request = session.pending_approvals().pop().unwrap().request;
    session
        .send(Input::new("steer", "main", "Stop writing."))
        .unwrap();
    assert!(matches!(
        session.reply_permission("late", "main", &request.id, true),
        Err(kuku::Error::PermissionRequestNotPending(_))
    ));
    let (_, finish) = next(&mut calls, "main").await;
    for (agent, job) in session.running_jobs() {
        timeout(WAIT, session.wait_job(&agent, &job))
            .await
            .unwrap()
            .unwrap();
    }
    assert!(session.pending_approvals().is_empty());
    assert!(session.receipt("late").unwrap().is_none());
    assert!(!root.path().join("result.txt").try_exists().unwrap());
    finish.send(Reply::Text("Stopped.")).unwrap();
    session.close().await.unwrap();
}

#[tokio::test]
async fn malformed_output_id_cannot_break_recovery_of_a_waiting_script() {
    let root = tempfile::tempdir().unwrap();
    let (mut options, mut calls) = options(&root);
    options.permission_mode = PermissionMode::Ask;
    options.limits.job_foreground_wait_ms = 60_000;
    let session = Session::open(options.clone()).await.unwrap();
    let code = format!(
        r#"const [bad] = await Promise.allSettled([tools.append_output({{id:42,text:"bad"}})]);
if (bad.reason?.status !== "error") throw new Error("expected an invalid output ID");
{WRITE_SCRIPT}"#
    );
    let (receipt, turn) = propose_script(&session, &mut calls, &code).await;
    assert_eq!(
        wait(&session, &receipt).await,
        InputOutcome::Waiting { turn }
    );
    let request = session.pending_approvals().pop().unwrap().request;
    assert_eq!(request.tool, "write_file");
    let destination = tempfile::tempdir().unwrap();
    options.data_dir = destination.path().to_owned();
    let journal =
        kuku::session::session_events_path(&options.data_dir, root.path(), session.id()).unwrap();
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    fs::copy(session.events_path(), &journal).unwrap();
    session.close().await.unwrap();
    drop(session);

    for _ in 0..2 {
        let restored = Session::open(options.clone()).await.unwrap();
        assert!(restored.pending_approvals().is_empty());
        assert!(matches!(
            restored.reply_permission("late", "main", &request.id, true),
            Err(kuku::Error::PermissionRequestNotPending(_))
        ));
        let events = restored.events(0, 128).unwrap();
        assert!(
            events
                .iter()
                .all(|event| WorkspaceActionReceipt::from_event(event).unwrap().is_none())
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(&event.payload,
                    EventPayload::ToolResult { tool_call_id, status, .. }
                        if tool_call_id == "script" && status == "cancelled"
                ))
                .count(),
            1
        );
        assert!(calls.try_recv().is_err());
        assert!(!root.path().join("result.txt").try_exists().unwrap());
        restored.close().await.unwrap();
    }
}
