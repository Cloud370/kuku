use super::*;
use kuku::{InputOutcome, Receipt};

async fn wait_for_input(session: &Session, receipt: &Receipt) -> InputOutcome {
    tokio::time::timeout(TEST_WAIT, session.wait_for_input(receipt))
        .await
        .unwrap()
        .unwrap()
}

#[derive(Debug)]
pub(super) struct DeferListing;

impl ToolAuthorizer for DeferListing {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(if action.tool.name == "list_models" {
            AuthorizationDecision::Defer
        } else {
            AuthorizationDecision::Allow
        })
    }
}

fn single_file_worker() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap()
}

#[test]
fn script_stop_source_survives_console_cleanup() {
    single_file_worker().block_on(async {
        let server = MockServer::start_async().await;
        let route = "/script-first";
        let mut fixture = Fixture::new(&server, route, 20);
        let host = kuku::WorkspaceExecutionHost::new(1, 1).unwrap();
        fixture.options.workspace_host = host.clone();
        fixture.options.limits.workspace_script.timeout_ms = 1000;
        let script = json!({"code": "console.log('ready'); await new Promise(resolve => setTimeout(resolve, 15000));"});
        let (_start, _end) = model_fixture(&server, route, "run_js", script).await;
        let session = fixture.open().await;
        let mut observer = session.observe(0);
        submit(&session);
        let (_, handle) = first_result(&mut observer).await;
        let id = job_id(&handle);
        wait_until(|| session.job(AGENT, id).unwrap().output_id.is_some()).await;
        assert_eq!(host.metrics().active_workers, 1);
        let (release, held) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || held.recv_timeout(TEST_WAIT));
        // The VM has expired, but its console capture cannot be finalized yet.
        wait_until(|| host.metrics().active_workers == 0).await;
        assert_eq!(session.job(AGENT, id).unwrap().status, JobStatus::Running);
        let (cancelled, ()) = tokio::join!(
            biased;
            session.cancel_job(AGENT, id, kuku::StopRequester::User),
            async { release.send(()).unwrap() },
        );
        blocker.await.unwrap().unwrap();
        let job = cancelled.unwrap();
        assert_eq!(job.status, JobStatus::TimedOut);
        let result = job.result.unwrap();
        assert_eq!(result.stop_source, Some(kuku::StopSource::Timeout));
        assert!(!result.cleanup_incomplete);
        assert!(assert_one_completion(&session, id).contains("Stop source: timeout."));
        session.wait_for_agent(AGENT).await.unwrap();
        session.close().await.unwrap();
    });
}

#[cfg(target_os = "linux")]
#[test]
fn command_stop_source_survives_output_cleanup_and_reopen() {
    single_file_worker().block_on(async {
        let server = MockServer::start_async().await;
        for (route, source, status) in [
            (
                "/process-first",
                kuku::StopSource::Timeout,
                JobStatus::TimedOut,
            ),
            ("/user-first", kuku::StopSource::User, JobStatus::Cancelled),
        ] {
            let timeout_first = source == kuku::StopSource::Timeout;
            let mut fixture = Fixture::new(&server, route, 20);
            fixture.options.workspace_host = kuku::WorkspaceExecutionHost::new(1, 1).unwrap();
            fixture.options.limits.max_command_seconds = std::num::NonZeroU32::new(1);
            if !timeout_first {
                fixture.options.limits.max_job_seconds = std::num::NonZeroU32::new(1).unwrap();
            }
            fs::write(
                fixture.workspace.join(GATE_FILE),
                "echo $$ > pid\nexec sleep 15\n",
            )
            .unwrap();
            let (_start, _end) =
                model_fixture(&server, route, "run_command", command_args(false)).await;
            let session = fixture.open().await;
            let mut observer = session.observe(0);
            submit(&session);
            let (_, handle) = first_result(&mut observer).await;
            let id = job_id(&handle);
            let pid_path = fixture.workspace.join("pid");
            wait_until(|| fs::read_to_string(&pid_path).is_ok_and(|pid| pid.ends_with('\n'))).await;
            let pid = fs::read_to_string(pid_path).unwrap();
            let process = PathBuf::from("/proc").join(pid.trim());
            assert!(process.exists());

            // Hold the sole file worker through finalization. The reaped
            // leader and the still-running Job prove which phase we are in.
            let (release, held) = std::sync::mpsc::channel();
            let blocker = tokio::task::spawn_blocking(move || held.recv_timeout(TEST_WAIT));
            if timeout_first {
                wait_until(|| !process.exists()).await;
            }
            let (cancelled, ()) = tokio::join!(
                biased;
                session.cancel_job(AGENT, id, kuku::StopRequester::User),
                async {
                    if !timeout_first {
                        wait_until(|| !process.exists()).await;
                        // Let the Job deadline pass while the earlier user
                        // cancellation is still waiting for output cleanup.
                        tokio::time::sleep(Duration::from_millis(1100)).await;
                    }
                    assert_eq!(session.job(AGENT, id).unwrap().status, JobStatus::Running);
                    release.send(()).unwrap();
                }
            );
            blocker.await.unwrap().unwrap();
            let job = cancelled.unwrap();
            assert_eq!(job.status, status);
            let result = job.result.unwrap();
            assert_eq!(result.stop_source, Some(source));
            assert!(!result.cleanup_incomplete);
            let delivery = assert_one_completion(&session, id);
            assert!(
                delivery.contains(&format!("Stop source: {}.", source.as_str())),
                "{delivery}"
            );
            let facts = result.structured.as_ref().unwrap();
            assert_eq!(facts["timed_out"], timeout_first);
            assert_eq!(facts["cancelled"], !timeout_first);
            session.wait_for_agent(AGENT).await.unwrap();
            session.close().await.unwrap();
            fixture.options.session_id = Some(session.id().into());
            let reopened = Session::open(fixture.options).await.unwrap();
            let replayed = reopened.job(AGENT, id).unwrap();
            assert_eq!(replayed.status, status);
            assert_eq!(replayed.result, Some(result));
            reopened.close().await.unwrap();
        }
    });
}

#[tokio::test]
async fn a_background_completion_does_not_promote_or_cancel_an_unrelated_script() {
    let server = MockServer::start_async().await;
    let route = "/background-during-script";
    let fixture = Fixture::new(&server, route, 20_000);
    let second = format!("foreground-{GATE_FILE}");
    fs::write(
        fixture.workspace.join(&second),
        GATE_SCRIPT
            .replace("attempts.txt", "foreground.txt")
            .replace("release.txt", "resume.txt"),
    )
    .unwrap();
    let mut script = script_args(false);
    script["code"] = json!(script["code"].as_str().unwrap().replace(GATE_FILE, &second));
    let calls = [
        tool_call("detached", "run_command", command_args(true)),
        tool_call(CALL, "run_js", script),
    ];
    let (_start, finish) = batch_fixture(&server, route, &calls, Duration::ZERO).await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    wait_until(|| fixture.workspace.join("foreground.txt").is_file()).await;
    fixture.release();
    wait_until(|| session.agent(AGENT).unwrap().pending_inputs == 1).await;
    fs::write(fixture.workspace.join("resume.txt"), []).unwrap();
    let (_, result) = first_result(&mut observer).await;
    assert_eq!(result["kind"], "workspace_script_result", "{result}");
    assert_eq!(result["value"]["parsed"]["checks"], 2);
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    assert_eq!(session.jobs(Some(AGENT), None).unwrap().jobs.len(), 1);
    finish.assert_hits_async(1).await;
    let requests = wire_requests(route);
    assert_eq!(
        requests[1]["messages"]
            .to_string()
            .matches("Job job-1 ")
            .count(),
        1
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn resuming_an_independent_approval_preserves_the_foreground_workspace_wait() {
    let server = MockServer::start_async().await;
    let route = "/job-resume-approval";
    let mut fixture = Fixture::new(&server, route, 80);
    fixture.options.authorizer = Arc::new(DeferListing);
    let calls = [
        tool_call(CALL, "run_command", command_args(false)),
        tool_call("approval", "list_models", json!({})),
        tool_call(
            "write",
            "write_file",
            json!({"path":"after.txt","content":"after"}),
        ),
        tool_call("independent", "list_jobs", json!({})),
    ];
    let (_start, reply) = batch_fixture(&server, route, &calls, Duration::ZERO).await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    let input = session
        .send(Input::new("input", AGENT, FIRST_TASK))
        .unwrap();
    let (_, handle) = first_result(&mut observer).await;
    let job = job_id(&handle);
    let turn = session.job(AGENT, job).unwrap().turn;
    assert_eq!(
        wait_for_input(&session, &input).await,
        InputOutcome::Waiting { turn }
    );
    let approval = session.pending_approvals().pop().unwrap().request;
    assert_eq!(approval.tool_call_id, "approval");
    session
        .reply_permission("approve", AGENT, &approval.id, true)
        .unwrap();
    finish_foreground_batch(&fixture, &session, &mut observer, &input, job, &calls).await;
    reply.assert_hits_async(1).await;
    session.close().await.unwrap();
}

#[tokio::test]
async fn question_reply_yields_explicit_wait_but_preserves_the_foreground_workspace_wait() {
    let server = MockServer::start_async().await;
    for (route, required) in [
        ("/job-required-question", true),
        ("/job-optional-question", false),
    ] {
        let mut fixture = Fixture::new(&server, route, 80);
        // The first slot must transfer to job-1 before wait_job can start.
        fixture.options.limits.max_tools_per_agent = 1;
        let calls = [
            tool_call(
                "question",
                "ask_user",
                json!({
                    "question":"Which report?", "options":["first","second"], "required":required
                }),
            ),
            tool_call(CALL, "run_command", command_args(false)),
            tool_call(
                "write",
                "write_file",
                json!({"path":"after.txt","content":"after"}),
            ),
            tool_call("wait", "wait_job", json!({"job_id":"job-1"})),
            tool_call("independent", "list_jobs", json!({})),
        ];
        let (_start, reply) = batch_fixture(&server, route, &calls, Duration::ZERO).await;
        let session = fixture.open().await;
        let mut observer = session.observe(0);
        let input = session
            .send(Input::new("input", AGENT, FIRST_TASK))
            .unwrap();
        let (_, handle) = first_result(&mut observer).await;
        let job = job_id(&handle);
        assert_eq!(job, "job-1");
        committed(&mut observer, |event| {
            matches!(event, EventPayload::Unknown(data)
                if data["kind"] == "runtime.tool_dispatched" && data["tool_call_id"] == "wait")
        })
        .await;
        let question = session.agent(AGENT).unwrap().questions.pop().unwrap();
        session
            .reply_question("answer", AGENT, &question.id, "second")
            .unwrap();
        let yielded = committed(&mut observer, |event| {
            matches!(event, EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == "wait")
        }).await;
        assert!(
            matches!(&yielded.payload, EventPayload::ToolResult { structured: Some(data), .. }
            if data["kind"] == "wait_yielded" && data["incoming_source"]["kind"] == "question_reply"
                && data["incoming_source"]["identity"]["required"] == required
                && data["target"]["status"] == "running"),
            "{yielded:?}"
        );
        finish_foreground_batch(&fixture, &session, &mut observer, &input, job, &calls).await;
        reply.assert_hits_async(1).await;
        session.close().await.unwrap();
    }
}

async fn finish_foreground_batch(
    fixture: &Fixture,
    session: &Session,
    observer: &mut SessionObserver,
    input: &Receipt,
    job: &str,
    calls: &[Value],
) {
    // Reaching the later independent call proves the worker has considered
    // the write while the command is still held at the fixture gate.
    let independent = committed(observer, |event| {
        matches!(event, EventPayload::ToolResult { tool_call_id, status, .. }
            if tool_call_id == "independent" && status == "ok")
    })
    .await;
    let running = session.job(AGENT, job).unwrap();
    assert_eq!(running.status, JobStatus::Running);
    fixture.release();
    assert_eq!(
        wait_for_input(session, input).await,
        InputOutcome::Completed {
            turn: running.turn,
            output: Some(ACKNOWLEDGED.into())
        }
    );
    let finished = session.job(AGENT, job).unwrap().finished_at.unwrap();
    let events = session.events(0, 128).unwrap();
    for call in calls {
        let id = call["id"].as_str().unwrap();
        let results = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    ..
                } if tool_call_id == id => Some(status.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(results, ["ok"], "{id}");
    }
    let prepared = events
        .iter()
        .find(|event| {
            matches!(&event.payload, EventPayload::Unknown(data)
            if data["kind"] == "runtime.tool_prepared" && data["tool_call_id"] == "write")
        })
        .unwrap();
    assert!(independent.id < finished && finished < prepared.id);
    assert_eq!(
        fs::read_to_string(fixture.workspace.join("after.txt")).unwrap(),
        "after"
    );
    assert_one_completion(session, job);
}

#[tokio::test]
async fn only_a_script_still_blocking_the_turn_reports_a_waiting_input() {
    let server = MockServer::start_async().await;
    for (route, background, steer) in [
        ("/script-approval-foreground", false, false),
        ("/script-approval-background", true, false),
        ("/script-approval-steered", false, true),
    ] {
        let mut fixture = Fixture::new(&server, route, 80);
        fixture.options.authorizer = Arc::new(DeferredWrite);
        let command = command_args(false);
        let code = format!(
            r#"await tools.run_command({command});
return (await tools.write_file({{path:"guarded.txt",content:"saved"}})).bytes_written;"#
        );
        // Keep the same Turn open after it leaves the Job behind.
        let blocked = !background && !steer;
        let (_start, _reply) = model_fixture_with_delay(
            &server,
            route,
            "run_js",
            json!({"code":code,"background":background}),
            if blocked { Duration::ZERO } else { TEST_WAIT },
        )
        .await;
        let session = fixture.open().await;
        let mut observer = session.observe(0);
        let input = session
            .send(Input::new("input", AGENT, FIRST_TASK))
            .unwrap();
        let (_, handle) = first_result(&mut observer).await;
        let job = job_id(&handle);
        let turn = session.job(AGENT, job).unwrap().turn;
        if steer {
            session.send(Input::new("steer", AGENT, STEERING)).unwrap();
            committed(
                &mut observer,
                |event| matches!(event, EventPayload::MessageUser { text, .. } if text == STEERING),
            )
            .await;
        }
        fixture.release();
        committed(&mut observer, |event| {
            matches!(event, EventPayload::Unknown(data) if data["kind"] == "runtime.operation"
                && data["record"]["operation"] == "script_permission_waiting")
        })
        .await;
        let pending = session.pending_approvals().pop().unwrap();
        assert_eq!(pending.kind, kuku::ApprovalKind::Script);
        assert_eq!(pending.job_id.as_deref(), Some(job));
        assert_eq!(pending.blocks_turn, blocked);
        if blocked {
            assert!(matches!(
                session.foreground_wait(AGENT).unwrap(),
                Some(kuku::ForegroundWait::Permission(approval)) if *approval == pending
            ));
        }
        let approval = pending.request;
        assert_eq!(approval.tool_call_id, CALL);
        assert_eq!(approval.tool, "write_file");
        let outcome = session.input_outcome(&input).unwrap();
        if blocked {
            assert_eq!(outcome, InputOutcome::Waiting { turn });
            assert_eq!(wait_for_input(&session, &input).await, outcome);
        } else {
            assert_eq!(outcome, InputOutcome::Accepted { turn });
        }
        session
            .reply_permission("approve", AGENT, &approval.id, true)
            .unwrap();
        let result = tokio::time::timeout(TEST_WAIT, session.wait_job(AGENT, job))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.status, JobStatus::Completed);
        assert_eq!(
            fs::read_to_string(fixture.workspace.join("guarded.txt")).unwrap(),
            "saved"
        );
        if blocked {
            assert_eq!(
                wait_for_input(&session, &input).await,
                InputOutcome::Completed {
                    turn,
                    output: Some(ACKNOWLEDGED.into())
                }
            );
        }
        session.close().await.unwrap();
    }
}
