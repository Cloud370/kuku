mod common;
#[path = "session_jobs/control.rs"]
mod control;
#[path = "session_jobs/foreground.rs"]
mod foreground;

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::SESSION_EVENT_TIMEOUT as TEST_WAIT;
use httpmock::Mock;
use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use serde_json::{Value, json};
use tempfile::TempDir;

use kuku::event::{EventPayload, StoredEvent};
use kuku::execution::{CommandExecutionFacts, CommandTermination};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{
    AgentConfig, AgentStatus, Input, JobStatus, Observation, OutputRead, OutputStream,
    RuntimeLimits, Session, SessionObserver, SessionOptions, WorkspaceScriptFacts,
    WorkspaceScriptOperation,
};

const AGENT: &str = "main";
const CALL: &str = "run-fixture";
const FIRST_TASK: &str = "Run the gated verification fixture.";
const STEERING: &str = "Continue with my new request while the verification runs.";
const ACKNOWLEDGED: &str = "Acknowledged by the model fixture.";
const SHORT_FOREGROUND_MS: u64 = 1500;
const STDOUT: &str = "{\"checks\":2,\"fixture\":\"attempt\"}\n";
const STDERR: &str = concat!(
    "test tests::fixture ... FAILED\r\n",
    "test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"
);

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn commands_queued_past_the_admission_budget_do_not_become_jobs() {
    let server = MockServer::start_async().await;
    let capacity = kuku::WorkspaceExecutionHost::new(1, 1).unwrap();
    let mut holder = Fixture::new(&server, "/admission-holder", 20_000);
    holder.options.workspace_host = capacity.clone();
    let (_start, _end) = model_fixture(
        &server,
        "/admission-holder",
        "run_command",
        command_args(false),
    )
    .await;
    let holder_session = holder.open().await;
    submit(&holder_session);
    wait_until(|| holder.workspace.join("attempts.txt").is_file()).await;

    let mut queued = Fixture::new(&server, "/admission-queued", 20);
    queued.options.workspace_host = capacity;
    queued.options.limits.job_admission_timeout_ms = std::num::NonZeroU64::new(150).unwrap();
    let (request, reply) = model_fixture(
        &server,
        "/admission-queued",
        "run_command",
        command_args(false),
    )
    .await;
    let queued_session = queued.open().await;
    let mut observer = queued_session.observe(0);
    submit(&queued_session);
    let result = committed(&mut observer, |payload| {
        matches!(payload, EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == CALL)
    }).await;
    let EventPayload::ToolResult {
        status,
        summary,
        structured: Some(facts),
        ..
    } = result.payload
    else {
        panic!("missing command admission result");
    };
    assert_eq!("error", status);
    assert!(summary.contains("before execution started"), "{summary}");
    assert_eq!(true, facts["timed_out"]);
    assert!(
        queued_session
            .jobs(Some(AGENT), None)
            .unwrap()
            .jobs
            .is_empty()
    );
    assert!(!queued.workspace.join("attempts.txt").exists());
    wait_until(|| queued_session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    request.assert_hits_async(1).await;
    reply.assert_hits_async(1).await;
    queued_session.close().await.unwrap();
    holder.release();
    holder_session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn promoted_commands_and_scripts_expire_and_deliver_once_without_polling() {
    let server = MockServer::start_async().await;
    for (route, tool, mut args) in [
        ("/expires-command", "run_command", command_args(false)),
        ("/expires-script", "run_js", script_args(false)),
    ] {
        let mut fixture = Fixture::new(&server, route, 180);
        // The deadline includes admission. Other tests can occupy both shared
        // workers for longer than this job's entire lifetime.
        fixture.options.workspace_host = kuku::WorkspaceExecutionHost::new(1, 1).unwrap();
        args["timeout"] = json!(2);
        let (marker, partial) = if cfg!(windows) {
            (
                ">>attempts.txt echo started\r\n",
                "echo partial fixture output\r\n",
            )
        } else {
            (
                "printf '%s\\n' started >> attempts.txt\n",
                "printf '%s\\n' 'partial fixture output'\n",
            )
        };
        fs::write(
            fixture.workspace.join(GATE_FILE),
            GATE_SCRIPT.replacen(marker, &format!("{marker}{partial}"), 1),
        )
        .unwrap();
        let (request, reply) = model_fixture(&server, route, tool, args).await;
        let session = fixture.open().await;
        let mut observer = session.observe(0);
        submit(&session);
        let (_, running) = first_result(&mut observer).await;
        let id = job_id(&running);
        assert_eq!(running["timeout_ms"], 2000);
        assert!(running["blocks_next_step"] == true);
        let terminal = tokio::time::timeout(TEST_WAIT, session.wait_job(AGENT, id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(terminal.status, JobStatus::TimedOut, "{terminal:?}");
        let result = terminal.result.unwrap();
        assert_eq!(result.stop_source, Some(kuku::StopSource::Timeout));
        assert!(!result.cleanup_incomplete, "{result:?}");
        let facts = result.structured.unwrap();
        assert_eq!(true, facts["timed_out"]);
        if tool == "run_command" {
            assert_eq!("timed_out", facts["termination"]);
            let output = session
                .read_output(
                    terminal.output_id.as_deref().unwrap(),
                    &OutputRead::default(),
                )
                .unwrap();
            assert!(
                output
                    .segments
                    .iter()
                    .any(|part| part.text.contains("partial fixture output"))
            );
        }
        wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
        reply.assert_hits_async(1).await;
        request.assert_hits_async(1).await;
        let requests = wire_requests(route);
        assert_eq!(2, requests.len());
        assert_eq!(
            requests[1]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|message| {
                    message["role"] == "user"
                        && message["content"]
                            .as_str()
                            .is_some_and(|text| text.starts_with("<kuku_job_result id="))
                })
                .count(),
            1
        );
        assert_one_completion(&session, id);
        fixture.assert_launch_with_timeout((tool == "run_command").then_some(2));
        session.close().await.unwrap();
    }
}

#[cfg(windows)]
const GATE_FILE: &str = "fixture.cmd";
#[cfg(windows)]
const GATE_SCRIPT: &str = concat!(
    "@echo off\r\n",
    ">>attempts.txt echo started\r\n",
    "set /a ticks=0 >nul\r\n",
    ":wait\r\n",
    "if exist release.txt goto emit\r\n",
    "if %ticks% geq 30 exit /b 98\r\n",
    "set /a ticks+=1 >nul\r\n",
    "\"%SystemRoot%\\System32\\ping.exe\" -n 2 127.0.0.1 >nul 2>&1\r\n",
    "goto wait\r\n",
    ":emit\r\n",
    "type stdout.txt\r\n",
    "type stderr.txt 1>&2\r\n",
    ">completed.txt echo completed\r\n",
    "exit /b 7\r\n"
);

#[cfg(unix)]
const GATE_FILE: &str = "fixture.sh";
#[cfg(unix)]
const GATE_SCRIPT: &str = concat!(
    "printf '%s\\n' started >> attempts.txt\n",
    "ticks=0\n",
    "while [ ! -f release.txt ]; do\n",
    "  [ \"$ticks\" -lt 1500 ] || exit 98\n",
    "  ticks=$((ticks+1))\n",
    "  sleep 0.02\n",
    "done\n",
    "cat stdout.txt\n",
    "cat stderr.txt >&2\n",
    "printf '%s\\n' completed > completed.txt\n",
    "exit 7\n"
);

#[derive(Debug, Default)]
struct CommandAuthorizer(Mutex<Vec<ToolAuthorization>>);

impl ToolAuthorizer for CommandAuthorizer {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        if action.tool.name == "run_command" {
            self.0.lock().unwrap().push(action.clone());
        }
        Ok(AuthorizationDecision::Allow)
    }
}

struct Fixture {
    _temporary: TempDir,
    workspace: PathBuf,
    options: SessionOptions,
    authorizer: Arc<CommandAuthorizer>,
}

impl Fixture {
    fn new(server: &MockServer, route: &str, foreground_ms: u64) -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let workspace = temporary.path().join("workspace 字面");
        fs::create_dir(&workspace).unwrap();
        fs::write(workspace.join(GATE_FILE), GATE_SCRIPT).unwrap();
        fs::write(workspace.join("stdout.txt"), STDOUT).unwrap();
        fs::write(workspace.join("stderr.txt"), STDERR).unwrap();

        let mut config = common::test_config();
        config.providers.get_mut("openai").unwrap().base_url = server.url(route);
        let model_settings = common::set_test_model(&mut config, "openai", "session-jobs");
        model_settings.think = kuku::config::ThinkLevel::Off;
        model_settings.max_output_tokens = None;
        config.plugin.enabled = false;
        config.handoff.enabled = false;

        let mut options = SessionOptions::new(&workspace, temporary.path().join("data"), config);
        options.limits.job_foreground_wait_ms = foreground_ms;
        options.limits.max_requests_per_open = Some(6);
        options.limits.retry_transient_provider_errors = false;
        let authorizer = Arc::new(CommandAuthorizer::default());
        options.authorizer = authorizer.clone();
        Self {
            _temporary: temporary,
            workspace,
            options,
            authorizer,
        }
    }

    async fn open(&self) -> Session {
        let session = Session::open(self.options.clone()).await.unwrap();
        session
            .create_agent("create-main", AGENT, AgentConfig::default())
            .unwrap();
        session
    }

    fn release(&self) {
        fs::write(self.workspace.join("release.txt"), []).unwrap();
    }

    fn assert_launch(&self) {
        self.assert_launch_with_timeout(None);
    }

    fn assert_launch_with_timeout(&self, timeout: Option<u64>) {
        let attempts = fs::read_to_string(self.workspace.join("attempts.txt")).unwrap();
        assert_eq!(vec!["started"], attempts.lines().collect::<Vec<_>>());
        let recorded = self.authorizer.0.lock().unwrap();
        let [authorization] = recorded.as_slice() else {
            panic!("the process should be authorized once: {recorded:?}");
        };
        assert_eq!(AGENT, authorization.agent);
        assert_eq!(
            fs::canonicalize(&self.workspace).unwrap(),
            authorization.workspace
        );
        let expected = command_args(false);
        assert_eq!(expected["program"], authorization.args["program"]);
        assert_eq!(expected["args"], authorization.args["args"]);
        assert_eq!(
            timeout,
            authorization.args.get("timeout").and_then(Value::as_u64)
        );
    }
}

fn script_args(background: bool) -> Value {
    let command = command_args(false);
    let code = format!(
        r#"
const run = await tools.run_command({command});
const stdout_lines = [];
for await (const line of run.stdout.lines()) stdout_lines.push(line);
const stderr_lines = [];
for await (const line of run.stderr.lines()) stderr_lines.push(line);
return {{
    exit_code: run.exit_code,
    capture_complete: run.capture_complete,
    output_ref: run.output_ref,
    text: await run.stdout.text(),
    parsed: await run.stdout.json(),
    stdout_lines,
    stderr_lines,
}};"#
    );
    if background {
        json!({"code": code, "background": true})
    } else {
        json!({"code": code})
    }
}

fn command_args(background: bool) -> Value {
    let mut args = if cfg!(windows) {
        common::shell_args(GATE_FILE)
    } else {
        json!({"program":"sh","args":[GATE_FILE]})
    };
    if background {
        args["background"] = true.into();
    }
    args
}

fn first_request(body: &Value) -> bool {
    let messages = body["messages"].as_array().unwrap();
    !messages.iter().any(|message| message["role"] == "tool")
        && messages
            .iter()
            .rev()
            .find(|message| message["role"] == "user")
            .is_some_and(|message| message["content"].to_string().contains(FIRST_TASK))
}

fn wire_body(request: &HttpMockRequest) -> Value {
    serde_json::from_slice(request.body.as_deref().unwrap()).unwrap()
}

async fn model_fixture<'a>(
    server: &'a MockServer,
    route: &str,
    tool: &str,
    args: Value,
) -> (Mock<'a>, Mock<'a>) {
    model_fixture_with_delay(server, route, tool, args, Duration::ZERO).await
}

async fn model_fixture_with_delay<'a>(
    server: &'a MockServer,
    route: &str,
    tool: &str,
    args: Value,
    continuation_delay: Duration,
) -> (Mock<'a>, Mock<'a>) {
    batch_fixture(
        server,
        route,
        &[tool_call(CALL, tool, args)],
        continuation_delay,
    )
    .await
}

fn tool_call(id: &str, tool: &str, args: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":tool,"arguments":args.to_string()}})
}

async fn batch_fixture<'a>(
    server: &'a MockServer,
    route: &str,
    calls: &[Value],
    continuation_delay: Duration,
) -> (Mock<'a>, Mock<'a>) {
    let path = format!("{route}/chat/completions");
    let first = common::openai_sse_response(json!({
        "choices":[{"message":{"tool_calls":calls},"finish_reason":"tool_calls"}],
        "usage":{"prompt_tokens":100,"completion_tokens":20}
    }));
    let continuation = common::openai_sse_response(json!({
        "choices":[{"message":{"content":ACKNOWLEDGED},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":100,"completion_tokens":8}
    }));
    let start = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(|request| first_request(&wire_body(request)))
                .matches(common::capture_http_request);
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(first);
        })
        .await;
    let finish = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(|request| !first_request(&wire_body(request)))
                .matches(common::capture_http_request);
            then.status(200)
                .delay(continuation_delay)
                .header("content-type", "text/event-stream")
                .body(continuation);
        })
        .await;
    (start, finish)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn closing_a_session_attributes_job_cancellation_to_shutdown() {
    let server = MockServer::start_async().await;
    let route = "/close-job";
    let fixture = Fixture::new(&server, route, SHORT_FOREGROUND_MS);
    let (_start, _end) = model_fixture(&server, route, "run_command", command_args(true)).await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let (_, receipt) = first_result(&mut observer).await;
    let id = job_id(&receipt);
    session.close().await.unwrap();
    let settled = Session::read_job(session.events_path(), AGENT, id).unwrap();
    assert_eq!(JobStatus::Cancelled, settled.status);
    let result = settled.result.unwrap();
    assert_eq!(result.stop_source, Some(kuku::StopSource::SessionClosed));
    assert!(!result.cleanup_incomplete);
    assert_one_completion(&session, id);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn interrupting_a_reply_does_not_cancel_its_independent_background_job() {
    let server = MockServer::start_async().await;
    let route = "/interrupt-detached-job";
    let fixture = Fixture::new(&server, route, SHORT_FOREGROUND_MS);
    let (_start, _end) = model_fixture_with_delay(
        &server,
        route,
        "run_js",
        script_args(true),
        Duration::from_secs(4),
    )
    .await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let (_, receipt) = first_result(&mut observer).await;
    let id = job_id(&receipt);
    assert_eq!(JobStatus::Running, session.job(AGENT, id).unwrap().status);
    let execution = session.agent(AGENT).unwrap().execution_id.unwrap();
    session
        .interrupt_execution("escape", AGENT, execution, kuku::StopRequester::User)
        .await
        .unwrap();
    assert_eq!(AgentStatus::Stopped, session.agent(AGENT).unwrap().status);
    assert_eq!(JobStatus::Running, session.job(AGENT, id).unwrap().status);
    fixture.release();
    let completed = session.wait_job(AGENT, id).await.unwrap();
    assert_eq!(JobStatus::Completed, completed.status);
    assert!(completed.result.unwrap().stop_source.is_none());
    assert_eq!(AgentStatus::Stopped, session.agent(AGENT).unwrap().status);
    assert_one_completion(&session, id);
    fixture.assert_launch();
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn compaction_carries_the_running_job_even_when_the_summary_omits_it() {
    const JOBS: &str = "Jobs running at the checkpoint";
    const FOLLOW_UP: &str = "Continue the remaining verification.";
    let server = MockServer::start_async().await;
    let route = "/compact-detached-job";
    let fixture = Fixture::new(&server, route, SHORT_FOREGROUND_MS);
    let (start, finish) = model_fixture(&server, route, "run_command", command_args(true)).await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let (_, receipt) = first_result(&mut observer).await;
    let id = job_id(&receipt);
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    for request in [start, finish] {
        request.assert_hits_async(1).await;
        request.delete_async().await;
    }
    let path = format!("{route}/chat/completions");
    let reply = |text| {
        common::openai_sse_response(json!({
            "id":"job-checkpoint", "model":"session-jobs",
            "choices":[{"message":{"content":text},"finish_reason":"stop"}]
        }))
    };
    let summary = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("Write a checkpoint")
                .body_contains(JOBS)
                .body_contains(id);
            then.status(200).body(reply("Verification was started."));
        })
        .await;
    let continuation = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("<kuku_checkpoint>")
                .body_contains(JOBS)
                .body_contains(id)
                .body_contains(FOLLOW_UP)
                .matches(|request| {
                    wire_body(request)["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|message| {
                            message["role"] != "tool" && message.get("tool_calls").is_none()
                        })
                });
            then.status(200).body(reply("Job handle retained."));
        })
        .await;
    session.compact_command("compact", AGENT).unwrap();
    let checkpoint = committed(&mut observer, |event| {
        matches!(event, EventPayload::Unknown(value)
            if value["kind"] == "runtime.compaction_finished" && value["status"] == "completed")
    })
    .await;
    let EventPayload::Unknown(value) = checkpoint.payload else {
        unreachable!();
    };
    assert!(value["summary"].as_str().unwrap().contains(id));
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    session
        .send(Input::new("continue", AGENT, FOLLOW_UP))
        .unwrap();
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    assert_eq!(
        Some("Job handle retained."),
        session.agent(AGENT).unwrap().last_output.as_deref()
    );
    assert_eq!(JobStatus::Running, session.job(AGENT, id).unwrap().status);
    fixture.release();
    assert_eq!(
        JobStatus::Failed,
        session.wait_job(AGENT, id).await.unwrap().status
    );
    fixture.assert_launch();
    for request in [summary, continuation] {
        request.assert_hits_async(1).await;
    }
    session.close().await.unwrap();
}

async fn committed(
    observer: &mut SessionObserver,
    mut predicate: impl FnMut(&EventPayload) -> bool,
) -> StoredEvent {
    let mut last_event = None;
    tokio::time::timeout(TEST_WAIT, async {
        loop {
            let update = observer.next().await.unwrap().expect("SDK observer closed");
            if let Observation::Committed(event) = update {
                last_event = Some((event.id, event.payload.kind_name().to_owned()));
                if predicate(&event.payload) {
                    return *event;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("Session result timed out after {TEST_WAIT:?}, last event: {last_event:?}")
    })
}

async fn wait_until(mut predicate: impl FnMut() -> bool) {
    tokio::time::timeout(TEST_WAIT, async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the fixture condition was not met");
}

async fn first_result(observer: &mut SessionObserver) -> (u64, Value) {
    let event = committed(observer, |payload| {
        matches!(
            payload, EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == CALL
        )
    })
    .await;
    let EventPayload::ToolResult {
        status, structured, ..
    } = event.payload
    else {
        unreachable!();
    };
    assert_eq!("ok", status, "{structured:?}");
    (
        event.id,
        structured.expect("tool result has public structured facts"),
    )
}

fn reported_exit(command: &CommandExecutionFacts) {
    assert_eq!(Some(7), command.exit_code);
    assert_eq!(CommandTermination::Exited, command.termination);
    assert!(command.started && command.capture_complete && !command.cleanup_incomplete);
    let [tests] = command.reported_tests.as_slice() else {
        panic!("missing native runner summary: {command:?}");
    };
    assert_eq!(
        (1, 1, Some("tests::fixture")),
        (tests.passed, tests.failed, tests.first_failure.as_deref())
    );
}

fn assert_script_output(session: &Session, structured: &Value) -> CommandExecutionFacts {
    let script = WorkspaceScriptFacts::from_structured(structured).unwrap();
    assert!(
        !script.timed_out && !script.cleanup_incomplete,
        "{script:?}"
    );
    let commands: Vec<_> = script
        .actions
        .iter()
        .filter(|action| action.tool == WorkspaceScriptOperation::RunCommand)
        .collect();
    assert_eq!(1, commands.len(), "{script:?}");
    let command = CommandExecutionFacts::from_structured(&commands[0].result).unwrap();
    reported_exit(&command);
    assert_eq!(
        json!({"exit_code":7,"capture_complete":true,"output_ref":command.output_ref,
            "text":STDOUT,"parsed":{"checks":2,"fixture":"attempt"},
            "stdout_lines":[STDOUT.trim_end()],"stderr_lines":STDERR.lines().collect::<Vec<_>>()}),
        script.value
    );
    let page = session
        .read_agent_output(AGENT, &command.output_ref.id, &OutputRead::default())
        .unwrap();
    assert!(page.complete && !page.has_more && !page.capture_truncated);
    let captured = |stream| {
        page.segments
            .iter()
            .filter(|segment| segment.stream == stream)
            .flat_map(|segment| segment.as_bytes())
            .copied()
            .collect::<Vec<_>>()
    };
    assert_eq!(STDOUT.as_bytes(), captured(OutputStream::Stdout));
    assert_eq!(STDERR.as_bytes(), captured(OutputStream::Stderr));
    command
}

fn assert_one_capture(session: &Session) {
    let outputs = session.events_path().parent().unwrap().join("outputs");
    let count = fs::read_dir(outputs)
        .unwrap()
        .filter(|file| {
            file.as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|ext| ext == "output")
        })
        .count();
    assert_eq!(1, count);
}

fn job_id(result: &Value) -> &str {
    assert_eq!("job", result["kind"], "{result}");
    result["job_id"]
        .as_str()
        .expect("job tool result must expose its identity")
}

fn job_completed_event(payload: &EventPayload, job_id: &str) -> bool {
    matches!(payload, EventPayload::Unknown(value) if value["kind"] == "runtime.operation"
        && value["record"]["operation"] == "job_finished" && value["record"]["job_id"] == job_id)
}

fn assert_one_completion(session: &Session, job_id: &str) -> String {
    let events = session.events(0, 512).unwrap();
    let matches: Vec<_> = events
        .iter()
        .filter(|event| job_completed_event(&event.payload, job_id))
        .collect();
    assert_eq!(1, matches.len());
    let EventPayload::Unknown(value) = &matches[0].payload else {
        unreachable!();
    };
    assert_eq!(AGENT, value["record"]["delivery"]["target"]);
    assert_eq!(job_id, value["record"]["delivery"]["correlation"]);
    assert_eq!(1, events.iter().filter(|event| matches!(
        &event.payload, EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == CALL
    )).count());
    value["record"]["delivery"]["text"].as_str().unwrap().into()
}

fn submit(session: &Session) {
    session
        .send(Input::new("fixture-input", AGENT, FIRST_TASK))
        .unwrap();
}

fn wire_requests(route: &str) -> Vec<Value> {
    common::take_http_requests(&format!("{route}/chat/completions"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn failed_script_reports_its_source_and_console_handle_without_inlining_logs() {
    let server = MockServer::start_async().await;
    let route = "/failed-script-console";
    let fixture = Fixture::new(&server, route, 10_000);
    let code = "console.log('private log');\nconst file = await tools.read_file({path:'stderr.txt'});\nreturn file.json();";
    let (_start, finish) = model_fixture(&server, route, "run_js", json!({"code":code})).await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let result = committed(&mut observer, |event| {
        matches!(event, EventPayload::ToolResult { .. })
    })
    .await;
    let EventPayload::ToolResult {
        status, structured, ..
    } = result.payload
    else {
        unreachable!()
    };
    assert_eq!(status, "error");
    let facts = structured.unwrap();
    let id = facts["console_output_ref"]["id"].as_str().unwrap();
    let output = session.read_output(id, &OutputRead::default()).unwrap();
    assert!(output.segments[0].text.contains("private log"));
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    session.close().await.unwrap();
    finish.assert_hits_async(1).await;
    let requests = wire_requests(route);
    let response = &requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "tool")
        .unwrap()["content"];
    let text = response.as_str().unwrap();
    assert!(
        text.contains("Invalid JSON in stderr.txt") && text.contains("line 3"),
        "{text}"
    );
    assert!(text.contains("read_output") && text.contains(id), "{text}");
    assert!(!text.contains("private log"), "{text}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn queued_jobs_peers_and_user_reach_the_model_in_one_request() {
    let server = MockServer::start_async().await;
    let route = "/queued-feedback";
    let mut fixture = Fixture::new(&server, route, 20_000);
    fixture.options.background_activation = kuku::Activation::Enqueue;
    let calls = ["gated-a", "gated-b"].map(|id| tool_call(id, "run_command", command_args(true)));
    let (_start, finish) = batch_fixture(&server, route, &calls, Duration::ZERO).await;
    let session = fixture.open().await;
    submit(&session);
    wait_until(|| {
        let agent = session.agent(AGENT).unwrap();
        agent.usage.model_requests == 2 && agent.status == AgentStatus::Idle
    })
    .await;
    fixture.release();
    wait_until(|| session.agent(AGENT).unwrap().pending_inputs == 2).await;
    for peer in ["alice", "bob"] {
        session
            .send(Input {
                source: kuku::InputSource::Agent(peer.into()),
                activation: kuku::Activation::Enqueue,
                ..Input::new(peer, AGENT, format!("ready from {peer}"))
            })
            .unwrap();
    }
    session
        .send(Input::new("user", AGENT, "Review all together"))
        .unwrap();
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    let agent = session.agent(AGENT).unwrap();
    assert_eq!(agent.pending_inputs, 0);
    assert_eq!(agent.usage.model_requests, 3);
    session.close().await.unwrap();
    finish.assert_hits_async(2).await;
    let requests = wire_requests(route);
    let before = requests[1]["messages"].as_array().unwrap();
    let after = requests[2]["messages"].as_array().unwrap();
    assert!(after.starts_with(before));
    let added = json!(&after[before.len()..]).to_string();
    for marker in [
        "Job job-1 ",
        "Job job-2 ",
        "ready from alice",
        "ready from bob",
        "Review all together",
    ] {
        assert_eq!(added.matches(marker).count(), 1, "{marker} in {added}");
    }
    assert!(added.find("ready from alice") < added.find("ready from bob"));
    assert!(added.find("ready from bob") < added.find("Review all together"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn background_script_rules_arrive_with_the_job_once_even_on_partial_failure() {
    let server = MockServer::start_async().await;
    let route = "/delivered-script-rule";
    let fixture = Fixture::new(&server, route, 20_000);
    fs::create_dir(fixture.workspace.join("docs")).unwrap();
    fs::write(fixture.workspace.join("docs/AGENTS.md"), "AFTER_JOB_RULE").unwrap();
    let command = command_args(false);
    let code = format!(
        r#"
        await tools.run_command({command});
        await tools.write_file({{path:"docs/work", content:"written"}});
        throw new Error("late error");
    "#
    );
    let (_start, finish) = model_fixture(
        &server,
        route,
        "run_js",
        json!({"code":code,"background":true}),
    )
    .await;
    let session = fixture.open().await;
    submit(&session);
    wait_until(|| {
        let agent = session.agent(AGENT).unwrap();
        agent.usage.model_requests == 2 && agent.status == AgentStatus::Idle
    })
    .await;
    fixture.release();
    wait_until(|| {
        let agent = session.agent(AGENT).unwrap();
        agent.usage.model_requests == 3 && agent.status == AgentStatus::Idle
    })
    .await;
    assert_eq!(
        "written",
        fs::read_to_string(fixture.workspace.join("docs/work")).unwrap()
    );
    session.close().await.unwrap();
    finish.assert_hits_async(2).await;
    let wire = wire_requests(route);
    assert_eq!(wire.len(), 3);
    let previous = wire[1]["messages"].as_array().unwrap();
    assert!(!wire[1].to_string().contains("AFTER_JOB_RULE"));
    let current = wire[2]["messages"].as_array().unwrap();
    assert!(current.starts_with(previous));
    let suffix = json!(&current[previous.len()..]).to_string();
    assert!(suffix.contains("<kuku_job_result"));
    assert_eq!(suffix.matches("AFTER_JOB_RULE").count(), 1);
    assert!(suffix.contains("Review the changes"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn deep_script_return_survives_job_promotion_and_reopen() {
    let server = MockServer::start_async().await;
    let route = "/deep-script-return";
    let fixture = Fixture::new(&server, route, 80);
    let command = command_args(false);
    let code = format!(
        "await tools.run_command({command}); let v = 1; for (let i = 0; i < 125; i++) v = [v]; return v;"
    );
    let (_start, _end) = model_fixture(&server, route, "run_js", json!({"code":code})).await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let (_, receipt) = first_result(&mut observer).await;
    let id = job_id(&receipt);
    fixture.release();
    let job = tokio::time::timeout(TEST_WAIT, session.wait_job(AGENT, id))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job.status, JobStatus::Completed);
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    let mut options = fixture.options.clone();
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    let reopened = Session::open(options).await.unwrap();
    let job = reopened.job(AGENT, id).unwrap();
    assert_eq!(job.status, JobStatus::Completed);
    let facts =
        WorkspaceScriptFacts::from_structured(&job.result.unwrap().structured.unwrap()).unwrap();
    assert!(facts.value.is_null());
    assert_eq!(facts.actions.len(), 1);
    let output = facts.output_ref.unwrap();
    assert!(assert_one_completion(&reopened, id).contains(&output.id));
    let page = reopened
        .read_agent_output(AGENT, &output.id, &OutputRead::default())
        .unwrap();
    let text: String = page
        .segments
        .iter()
        .map(|part| part.text.as_str())
        .collect();
    assert_eq!(text, format!("{}1{}", "[".repeat(125), "]".repeat(125)));
    fixture.assert_launch();
    reopened.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn same_script_keeps_one_command_capture_across_foreground_and_automatic_job() {
    assert_eq!(10_000, RuntimeLimits::default().job_foreground_wait_ms);
    let server = MockServer::start_async().await;
    let script = script_args(false);
    let fast = Fixture::new(&server, "/job-fast", 10_000);
    fast.release();
    let (fast_start, fast_end) =
        model_fixture(&server, "/job-fast", "run_js", script.clone()).await;
    let fast_session = fast.open().await;
    let mut fast_observer = fast_session.observe(0);
    submit(&fast_session);
    let (_, outcome) = first_result(&mut fast_observer).await;
    let fast_command = assert_script_output(&fast_session, &outcome);
    fast.assert_launch();
    assert_one_capture(&fast_session);
    assert!(
        fast_session
            .jobs(Some(AGENT), None)
            .unwrap()
            .jobs
            .is_empty()
    );
    wait_until(|| fast_session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    fast_session.close().await.unwrap();
    fast_start.assert_hits_async(1).await;
    fast_end.assert_hits_async(1).await;
    let requests = wire_requests("/job-fast");
    check_first_request(requests.iter().find(|body| first_request(body)).unwrap());

    let mut slow = Fixture::new(&server, "/job-slow", SHORT_FOREGROUND_MS);
    // Only this case needs to prove that host waits can outlive the JS budget.
    slow.options.limits.workspace_script.timeout_ms = SHORT_FOREGROUND_MS - 500;
    let (slow_start, slow_end) = model_fixture(&server, "/job-slow", "run_js", script).await;
    let slow_session = slow.open().await;
    let mut observer = slow_session.observe(0);
    submit(&slow_session);
    let (start_cursor, receipt) = first_result(&mut observer).await;
    let id = job_id(&receipt);
    assert_eq!(true, receipt["blocks_next_step"]);
    let started = slow_session.job(AGENT, id).unwrap();
    assert_eq!(JobStatus::Running, started.status);
    assert_eq!(1, slow_session.agent(AGENT).unwrap().running_jobs);
    assert_eq!(start_cursor, started.started_at);
    assert_eq!(CALL, started.tool_call_id);
    assert!(started.result.is_none() && !slow.workspace.join("completed.txt").exists());
    assert_eq!(id, slow_session.jobs(Some(AGENT), None).unwrap().jobs[0].id);
    wait_until(|| slow.workspace.join("attempts.txt").is_file()).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    slow_start.assert_hits_async(1).await;
    slow_end.assert_hits_async(0).await;

    slow_session
        .send(Input::new("steering", AGENT, STEERING))
        .unwrap();
    wait_until(|| slow_session.agent(AGENT).unwrap().last_output.as_deref() == Some(ACKNOWLEDGED))
        .await;
    assert_eq!(
        JobStatus::Running,
        slow_session.job(AGENT, id).unwrap().status
    );
    slow_end.assert_hits_async(1).await;
    assert!(
        wire_requests("/job-slow")
            .iter()
            .any(|body| body["messages"].to_string().contains(STEERING))
    );

    slow.release();
    let completion = committed(&mut observer, |event| job_completed_event(event, id)).await;
    let completed = slow_session.job(AGENT, id).unwrap();
    assert_eq!(JobStatus::Completed, completed.status);
    assert_eq!(Some(completion.id), completed.finished_at);
    let result = completed.result.unwrap();
    let command = assert_script_output(&slow_session, result.structured.as_ref().unwrap());
    assert_eq!(fast_command.summary_lines, command.summary_lines);
    assert_eq!(fast_command.reported_tests, command.reported_tests);
    slow.assert_launch();
    assert_one_capture(&slow_session);
    assert_one_completion(&slow_session, id);
    wait_until(|| {
        let agent = slow_session.agent(AGENT).unwrap();
        agent.usage.model_requests == 3 && agent.status == AgentStatus::Idle
    })
    .await;
    slow_end.assert_hits_async(2).await;
    let delivered = wire_requests("/job-slow");
    let wake = delivered
        .iter()
        .find_map(|body| {
            body["messages"].as_array()?.iter().find_map(|message| {
                message["content"]
                    .as_str()
                    .filter(|text| text.starts_with("<kuku_job_result id="))
            })
        })
        .expect("the Job result should reach the model as marked feedback");
    assert!(wake.ends_with("</kuku_job_result>"));
    assert!(wake.contains(&format!("Job {id} (run_js): Completed.")));
    let agent = slow_session.agent(AGENT).unwrap();
    assert_eq!(0, agent.running_jobs);
    assert_eq!(Some(STEERING), agent.admitted_task.as_deref());
    let job_input = slow_session.events(0, 512).unwrap().into_iter().find(|event| matches!(
        &event.payload, EventPayload::MessageUser { source: kuku::InputSource::Job(job), text, .. } if job == id && text.starts_with(&format!("Job {id} ("))
    )).expect("the durable event should identify the Job delivery");
    assert!(
        slow_session
            .rewind_message("rewind-job", AGENT, job_input.id, wake, false)
            .is_err()
    );
    assert_eq!(
        1,
        delivered
            .iter()
            .filter(|body| body["messages"]
                .to_string()
                .contains(&format!("Job {id} (")))
            .count()
    );
    slow_session.close().await.unwrap();
}

#[tokio::test]
async fn failed_job_delivery_keeps_the_retained_output_id_when_truncated() {
    let server = MockServer::start_async().await;
    let mut fixture = Fixture::new(&server, "/job-output", SHORT_FOREGROUND_MS);
    fixture.options.limits.max_preview_bytes = 1024;
    let stdout = "x".repeat(1_000);
    fs::write(fixture.workspace.join("stdout.txt"), &stdout).unwrap();
    fs::write(fixture.workspace.join("stderr.txt"), "").unwrap();
    let args = command_args(true);
    let (start, _finish) = model_fixture(&server, "/job-output", "run_command", args).await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let (_, receipt) = first_result(&mut observer).await;
    let id = job_id(&receipt);
    fixture.release();
    let job = session.wait_job(AGENT, id).await.unwrap();
    assert_eq!(JobStatus::Failed, job.status);
    let output_id = job.output_id.unwrap();
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    start.assert_hits_async(1).await;
    let wire = wire_requests("/job-output");
    let delivery = wire
        .iter()
        .flat_map(|body| body["messages"].as_array().unwrap())
        .filter_map(|message| message["content"].as_str())
        .find(|text| text.starts_with("<kuku_job_result id="))
        .expect("model should receive the Job delivery");
    assert!(delivery.contains("Job preview truncated."));
    let (_, refs) = delivery.split_once("<kuku_output_refs>").unwrap();
    let (refs, _) = refs.split_once("</kuku_output_refs>").unwrap();
    let refs: Vec<kuku::OutputReference> = serde_json::from_str(refs).unwrap();
    assert_eq!(
        refs,
        vec![kuku::OutputReference {
            id: output_id,
            offset: 0,
            bytes: stdout.len() as u64,
        }]
    );
    assert!(delivery.contains(&format!("Job {id} (run_command): Failed. command exited 7")));
    assert_eq!(1, delivery.matches("command exited 7").count());
    session.close().await.unwrap();
}

#[tokio::test]
async fn fast_background_failure_returns_the_command_result_directly() {
    let server = MockServer::start_async().await;
    let route = "/job-fast-failure";
    let fixture = Fixture::new(&server, route, SHORT_FOREGROUND_MS);
    fixture.release();
    let (start, finish) = model_fixture(&server, route, "run_command", command_args(true)).await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let (_, result) = first_result(&mut observer).await;
    reported_exit(&CommandExecutionFacts::from_structured(&result).unwrap());
    assert!(session.jobs(Some(AGENT), None).unwrap().jobs.is_empty());
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    assert_eq!(2, wire_requests(route).len());
    start.assert_hits_async(1).await;
    finish.assert_hits_async(1).await;
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn host_process_deadline_applies_to_direct_and_script_commands() {
    let server = MockServer::start_async().await;
    for (route, tool, args) in [
        ("/deadline-command", "run_command", command_args(false)),
        ("/deadline-script", "run_js", script_args(false)),
    ] {
        let mut fixture = Fixture::new(&server, route, 20_000);
        fixture.options.limits.max_command_seconds = std::num::NonZeroU32::new(1);
        let (model_start, model_end) = model_fixture(&server, route, tool, args).await;
        let session = fixture.open().await;
        let mut observer = session.observe(0);
        submit(&session);
        let event = committed(&mut observer, |payload| {
            matches!(payload, EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == CALL)
        })
        .await;
        let EventPayload::ToolResult {
            structured: Some(facts),
            ..
        } = event.payload
        else {
            panic!("expected structured deadline outcome");
        };
        let script;
        let command = if tool == "run_js" {
            script = WorkspaceScriptFacts::from_structured(&facts).unwrap();
            let [action] = script.actions.as_slice() else {
                panic!("expected one process, got {:?}", script.actions);
            };
            &action.result
        } else {
            &facts
        };
        let command = CommandExecutionFacts::from_structured(command).unwrap();
        assert_eq!(CommandTermination::TimedOut, command.termination);
        assert!(command.started && !command.cleanup_incomplete);
        assert!(session.jobs(Some(AGENT), None).unwrap().jobs.is_empty());
        fixture.assert_launch();
        assert!(!fixture.workspace.join("completed.txt").exists());
        wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
        model_start.assert_hits_async(1).await;
        model_end.assert_hits_async(1).await;
        session.close().await.unwrap();
        wire_requests(route);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn explicit_background_returns_before_foreground_deadline_and_can_be_cancelled() {
    let server = MockServer::start_async().await;
    let title = "Check fixture in background";
    for (route, tool, mut args) in [
        ("/explicit-command", "run_command", command_args(true)),
        ("/explicit-script", "run_js", script_args(true)),
    ] {
        args["title"] = json!(title);
        let foreground_ms = 20_000;
        let fixture = Fixture::new(&server, route, foreground_ms);
        let (model_start, model_end) = model_fixture(&server, route, tool, args).await;
        let session = fixture.open().await;
        let mut observer = session.observe(0);
        submit(&session);
        let (start_cursor, receipt) = first_result(&mut observer).await;
        let id = job_id(&receipt);
        let promoted_ms = receipt["elapsed_ms"].as_u64().unwrap();
        assert!(promoted_ms < foreground_ms, "{receipt}");
        assert_eq!("cancel", receipt["on_session_close"]);
        assert!(receipt.get("guidance").is_none());
        let job = session.job(AGENT, id).unwrap();
        assert_eq!(JobStatus::Running, job.status);
        assert_eq!(start_cursor, job.started_at);
        assert_eq!(tool, job.tool);
        assert_eq!(title, job.title);
        let original = job.command.clone();
        assert_eq!(tool == "run_command", original.is_some());
        assert_eq!(format!("{id} running: {title}"), job.summary);
        let running_ms = job.elapsed_ms.unwrap();
        assert!(running_ms >= 1_000);
        wait_until(|| fixture.workspace.join("attempts.txt").is_file()).await;
        wait_until(|| session.agent(AGENT).unwrap().last_output.as_deref() == Some(ACKNOWLEDGED))
            .await;
        model_start.assert_hits_async(1).await;
        model_end.assert_hits_async(1).await;

        let cancelled = session
            .cancel_job(AGENT, id, kuku::StopRequester::User)
            .await
            .unwrap();
        assert_eq!(JobStatus::Cancelled, cancelled.status);
        assert_eq!(title, cancelled.title);
        let cancelled_ms = cancelled.elapsed_ms.unwrap();
        assert!(cancelled_ms >= running_ms);
        let result = cancelled.result.unwrap();
        assert_eq!(result.stop_source, Some(kuku::StopSource::User));
        assert!(!result.cleanup_incomplete);
        if tool == "run_command" {
            let command =
                CommandExecutionFacts::from_structured(result.structured.as_ref().unwrap())
                    .unwrap();
            assert_eq!(CommandTermination::Cancelled, command.termination);
            assert_eq!(
                job.output_id.as_deref(),
                Some(command.output_ref.id.as_str())
            );
        }
        let completion = committed(&mut observer, |event| job_completed_event(event, id)).await;
        assert_eq!(Some(completion.id), cancelled.finished_at);
        assert!(
            matches!(completion.payload, EventPayload::Unknown(v) if v["record"]["delivery"]["text"].as_str().unwrap().contains("Stop source: user."))
        );
        assert_eq!(JobStatus::Cancelled, session.job(AGENT, id).unwrap().status);
        fixture.release();
        fixture.assert_launch();
        session.close().await.unwrap();
        assert!(!fixture.workspace.join("completed.txt").exists());
        assert_one_completion(&session, id);

        let mut options = fixture.options.clone();
        options.session_id = Some(session.id().into());
        let reopened = Session::open(options).await.unwrap();
        let job = reopened.job(AGENT, id).unwrap();
        assert_eq!(JobStatus::Cancelled, job.status);
        assert_eq!(
            Some(kuku::StopSource::User),
            job.result.as_ref().unwrap().stop_source
        );
        assert_eq!(title, job.title);
        assert_eq!(original, job.command);
        assert_eq!(Some(cancelled_ms), job.elapsed_ms);
        assert_one_completion(&reopened, id);
        reopened.close().await.unwrap();
        let requests = wire_requests(route);
        let continuation = requests.iter().find(|body| !first_request(body)).unwrap();
        let tool_result = continuation["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "tool" && message["tool_call_id"] == CALL)
            .expect("model continuation carries the running Job receipt");
        let facts: Value = serde_json::from_str(tool_result["content"].as_str().unwrap()).unwrap();
        assert_eq!(id, facts["job_id"]);
        assert_eq!("cancel", facts["on_session_close"]);
        assert_eq!(facts["completion_delivery"], "automatic");
        assert!(facts.get("command").is_none());
        assert!(facts.get("wait_tool").is_none());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn detached_script_keeps_its_original_output_during_zero_retention_collection() {
    use kuku::NamedValueSource;

    let server = MockServer::start_async().await;
    let route = "/job-retention";
    let mut fixture = Fixture::new(&server, route, 20_000);
    fixture.options.limits.output_retention_secs = 0;
    let stdout = "captured original output\n".repeat(256);
    fs::write(fixture.workspace.join("stdout.txt"), &stdout).unwrap();
    let command = command_args(false);
    let code = format!(
        r#"
const source = await tools.read_output({{name:"baseline"}});
const command = await tools.run_command({command});
const draft = await tools.create_output({{}});
await tools.append_output({{id:draft.id, text:"independent derived output"}});
const derived = await tools.finish_output({{id:draft.id}});
const text = await command.stdout.text();
const tail = (await source.text()).slice(-8);
return {{tail, length:text.length, original:command.output_ref, derived:derived.output_ref}};"#
    );
    let (first, continuation) = model_fixture(
        &server,
        route,
        "run_js",
        json!({"code":code,"background":true}),
    )
    .await;
    let session = fixture.open().await;
    // The reader only has the first page when the gated command starts.
    let baseline = session
        .save_named_value(
            AGENT,
            "baseline",
            NamedValueSource::Text(format!("{}lastpage", "x".repeat(96 * 1024))),
            false,
        )
        .await
        .unwrap();
    let mut observer = session.observe(0);
    submit(&session);
    let (_, published) = first_result(&mut observer).await;
    let id = job_id(&published);
    wait_until(|| {
        session.agent(AGENT).unwrap().status == AgentStatus::Idle
            && fixture.workspace.join("attempts.txt").is_file()
    })
    .await;
    assert_eq!(JobStatus::Running, session.job(AGENT, id).unwrap().status);
    // Remove the name's protection. The script's create_output will collect expired IDs.
    session
        .save_named_value(
            AGENT,
            "baseline",
            NamedValueSource::Text("replacement".into()),
            true,
        )
        .await
        .unwrap();
    fixture.release();
    committed(&mut observer, |event| job_completed_event(event, id)).await;
    let completed = session.job(AGENT, id).unwrap();
    assert_eq!(JobStatus::Completed, completed.status, "{completed:?}");
    let result = completed.result.unwrap();
    let facts = WorkspaceScriptFacts::from_structured(result.structured.as_ref().unwrap()).unwrap();
    assert_eq!("lastpage", facts.value["tail"]);
    assert_eq!(
        stdout.len(),
        facts.value["length"].as_u64().unwrap() as usize
    );
    let original = facts.value["original"]["id"].as_str().unwrap();
    let derived = facts.value["derived"]["id"].as_str().unwrap();
    assert_ne!(original, derived);
    let verified = session
        .read_agent_output(
            AGENT,
            original,
            &OutputRead {
                limit: stdout.len() + STDERR.len(),
                ..Default::default()
            },
        )
        .unwrap();
    let retained_stdout: Vec<_> = verified
        .segments
        .iter()
        .filter(|entry| entry.stream == OutputStream::Stdout)
        .flat_map(|entry| entry.as_bytes())
        .copied()
        .collect();
    assert_eq!(stdout.as_bytes(), retained_stdout);
    assert!(
        facts
            .actions
            .iter()
            .any(|action| action.tool == WorkspaceScriptOperation::ReadOutput
                && action.result["output_id"] == original)
    );
    fixture.assert_launch();
    assert_one_completion(&session, id);
    wait_until(|| {
        let state = session.agent(AGENT).unwrap();
        state.status == AgentStatus::Idle && state.usage.model_requests == 3
    })
    .await;
    first.assert_hits_async(1).await;
    continuation.assert_hits_async(2).await;
    session
        .save_named_value(
            AGENT,
            "baseline",
            NamedValueSource::Text("after job".into()),
            true,
        )
        .await
        .unwrap();
    assert!(matches!(
        session.read_agent_output(AGENT, &baseline.reference.id, &OutputRead::default()),
        Err(kuku::Error::OutputUnavailable(_))
    ));
    session.close().await.unwrap();
    wire_requests(route);
}

#[derive(Debug)]
struct OutputApproval;

impl ToolAuthorizer for OutputApproval {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(match action.tool.name.as_str() {
            "save_value" | "write_file" => AuthorizationDecision::Defer,
            "read_output" => AuthorizationDecision::Deny,
            _ => AuthorizationDecision::Allow,
        })
    }
}

#[tokio::test]
async fn detached_save_holds_the_selected_output_through_approval_and_binding() {
    use kuku::NamedValueSource;

    let server = MockServer::start_async().await;
    let route = "/job-save-approval";
    let mut fixture = Fixture::new(&server, route, 20_000);
    fixture.options.limits.output_retention_secs = 0;
    fixture.options.authorizer = Arc::new(OutputApproval);
    let session = fixture.open().await;
    let baseline = session
        .save_named_value(
            AGENT,
            "baseline",
            NamedValueSource::Text("old".into()),
            false,
        )
        .await
        .unwrap();
    // No earlier read in this script can keep the source alive.
    let code = format!(
        r#"await tools.save_value({{name:"snapshot",output_id:"{}"}});"#,
        baseline.reference.id
    );
    let (_start, _finish) = model_fixture(
        &server,
        route,
        "run_js",
        json!({"code":code,"background":true}),
    )
    .await;
    submit(&session);
    wait_until(|| {
        session.agent(AGENT).unwrap().status == AgentStatus::Idle
            && !session.pending_approvals().is_empty()
    })
    .await;
    let approval = session.pending_approvals().pop().unwrap();
    assert_eq!("save_value", approval.request.tool);
    let id = approval.job_id.unwrap();
    // Release the old binding, then trigger another collection before approval.
    for text in ["replacement", "collect"] {
        session
            .save_named_value(AGENT, "baseline", NamedValueSource::Text(text.into()), true)
            .await
            .unwrap();
    }
    session
        .reply_permission("approve", AGENT, &approval.request.id, true)
        .unwrap();
    let job = session.wait_job(AGENT, &id).await.unwrap();
    assert_eq!(JobStatus::Completed, job.status, "{job:?}");
    assert_eq!(
        baseline.reference,
        session.named_value(AGENT, "snapshot").unwrap().reference
    );
    session.close().await.unwrap();
    wire_requests(route);
}

#[tokio::test]
async fn denied_and_failed_lookups_release_quota_while_the_script_is_still_running() {
    use kuku::{NamedValueSource, WorkspaceScriptActionStatus};

    let server = MockServer::start_async().await;
    let route = "/job-lookup-release";
    let mut fixture = Fixture::new(&server, route, 20_000);
    fixture.options.limits.output_retention_secs = 0;
    fixture.options.limits.max_retained_output_bytes = 16 * 1024;
    fixture.options.authorizer = Arc::new(OutputApproval);
    let code = r#"
        try { await tools.read_output({name:"baseline"}); } catch {}
        try { await tools.search_output({name:"baseline",text:"x"}); } catch {}
        await tools.write_file({path:"guarded.txt",content:"done"});
    "#;
    let (_start, _finish) = model_fixture(
        &server,
        route,
        "run_js",
        json!({"code":code,"background":true}),
    )
    .await;
    let session = fixture.open().await;
    let baseline = session
        .save_named_value(
            AGENT,
            "baseline",
            NamedValueSource::Text("x".repeat(6000)),
            false,
        )
        .await
        .unwrap();
    // Keep the output registered and selectable, but fail the authorized file open.
    let path = session
        .events_path()
        .parent()
        .unwrap()
        .join("outputs")
        .join(format!("{}.output", baseline.reference.id));
    let hidden = path.with_extension("hidden");
    fs::rename(&path, &hidden).unwrap();
    submit(&session);
    wait_until(|| {
        session.agent(AGENT).unwrap().status == AgentStatus::Idle
            && !session.pending_approvals().is_empty()
    })
    .await;
    let approval = session.pending_approvals().pop().unwrap();
    assert_eq!("write_file", approval.request.tool);
    let id = approval.job_id.unwrap();
    fs::rename(hidden, path).unwrap();
    // The third allocation fits only if the old 6000-byte value can be collected.
    for name in ["baseline", "next"] {
        session
            .save_named_value(AGENT, name, NamedValueSource::Text("r".into()), true)
            .await
            .unwrap();
    }
    assert!(matches!(
        session.read_agent_output(AGENT, &baseline.reference.id, &OutputRead::default()),
        Err(kuku::Error::OutputUnavailable(_))
    ));
    session
        .reply_permission("approve", AGENT, &approval.request.id, true)
        .unwrap();
    let job = session.wait_job(AGENT, &id).await.unwrap();
    assert_eq!(JobStatus::Completed, job.status, "{job:?}");
    let data = job.result.unwrap().structured.unwrap();
    let facts = WorkspaceScriptFacts::from_structured(&data).unwrap();
    assert_eq!(
        WorkspaceScriptActionStatus::Blocked,
        facts.actions[0].status
    );
    assert_eq!(WorkspaceScriptActionStatus::Error, facts.actions[1].status);
    session.close().await.unwrap();
    wire_requests(route);
}

fn check_first_request(body: &Value) {
    let tools = body["tools"].as_array().unwrap();
    let tool = |name| {
        &tools
            .iter()
            .find(|entry| entry["function"]["name"] == name)
            .unwrap_or_else(|| panic!("first request is missing {name}"))["function"]
    };
    let command = tool("run_command");
    assert!(
        command["description"]
            .as_str()
            .unwrap()
            .contains("The default deadline is 300 seconds including admission.")
    );
    assert_eq!(
        "boolean",
        command["parameters"]["properties"]["background"]["type"]
    );
    assert_eq!(".", command["parameters"]["properties"]["cwd"]["default"]);
    assert_eq!(
        json!([]),
        command["parameters"]["properties"]["args"]["default"]
    );
    assert_eq!(json!(["program"]), command["parameters"]["required"]);
    let fields = command["parameters"]["properties"].as_object().unwrap();
    assert!(fields.keys().map(String::as_str).eq([
        "args",
        "background",
        "cwd",
        "program",
        "timeout",
        "title"
    ]));
    let script = tool("run_js");
    assert_eq!(
        "boolean",
        script["parameters"]["properties"]["background"]["type"]
    );
    assert_eq!(json!(["code"]), script["parameters"]["required"]);
    assert_eq!(
        "string",
        script["parameters"]["properties"]["title"]["type"]
    );
    for name in ["list_jobs", "wait_job", "cancel_job"] {
        assert_eq!("object", tool(name)["parameters"]["type"]);
    }
    let description = script["description"].as_str().unwrap();
    for contract in [
        "If a single action has a matching direct tool",
        "tools.run_command(",
        "Set background:true on the outer run_js call",
        "Set title on the outer run_js call",
        "Set timeout in seconds within the host limit",
        "exit_code",
        "stdout",
        "stderr",
        "duration_ms",
        "capture_complete",
        "output_ref",
        "await r.stdout.text()",
        ".json()",
        ".lines()",
        "out.chunks()",
        "out.line_records(",
        "return fields directly",
        "throw an Error",
        "expected_version:undefined",
    ] {
        assert!(
            description.contains(contract),
            "first model request does not declare {contract}"
        );
    }
    assert!(!description.contains("Command example:"));
    assert!(!description.contains("Read example:"));
    for (name, arguments, fields) in [
        (
            "find_files",
            &["pattern", "max_depth"][..],
            &["paths", "next_after"][..],
        ),
        (
            "read_file",
            &["path", "start_line", "limit"],
            &["raw_text", "content_hash"],
        ),
        (
            "search_text",
            &["pattern", "view"],
            &["matches", "next_offset"],
        ),
        (
            "edit_file",
            &["old_text", "new_text"],
            &["replacement_count"],
        ),
        (
            "write_file",
            &["path", "content"],
            &["content_hash_after", "bytes_written"],
        ),
        ("stat_file", &["path", "version"], &["exists", "entry_kind"]),
        ("remove_file", &["path"], &["bytes_removed"]),
        (
            "read_output",
            &["id", "name", "offset"],
            &["segments", "next_offset"],
        ),
        (
            "save_value",
            &["name", "output_id", "value"],
            &["reference"],
        ),
        ("list_values", &["prefix", "after"], &["values"]),
        ("create_output", &[], &["id"]),
        ("append_output", &["id", "text"], &["submitted_bytes"]),
        (
            "finish_output",
            &["id"],
            &["output_ref", "capture_complete"],
        ),
    ] {
        assert_script_signature(description, name, arguments, fields);
    }
    assert!(body.get("max_tokens").is_none() && body.get("max_completion_tokens").is_none());
}

fn assert_script_signature(description: &str, name: &str, arguments: &[&str], fields: &[&str]) {
    let signature = format!("{name}(");
    let advertised = description.split(&signature).skip(1).any(|method| {
        let Some((actual_arguments, explanation)) = method.split_once(')') else {
            return false;
        };
        let result = explanation.split(". ").next().unwrap_or(explanation);
        arguments.iter().all(|name| actual_arguments.contains(name))
            && fields.iter().all(|name| result.contains(name))
    });
    assert!(
        advertised,
        "first model request lacks {name} arguments {arguments:?} and result {fields:?}"
    );
}

#[derive(Debug)]
struct DeferredWrite;

impl ToolAuthorizer for DeferredWrite {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(
            if action.tool.name == "write_file" && action.args["path"] == "guarded.txt" {
                AuthorizationDecision::Defer
            } else {
                AuthorizationDecision::Allow
            },
        )
    }
}

#[cfg(unix)]
#[tokio::test]
async fn failed_capture_keeps_command_exit_in_job_delivery_and_interrupted_replay() {
    check_failed_capture_delivery("/job-capture-failure", None, false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn short_job_preview_preserves_command_exit_after_capture_failure_and_restart() {
    check_failed_capture_delivery("/job-capture-short", Some(256), false).await;
}

#[cfg(unix)]
#[tokio::test]
async fn short_job_preview_keeps_prior_command_when_a_later_capture_fails() {
    check_failed_capture_delivery("/job-capture-prior", Some(416), true).await;
}

#[cfg(unix)]
async fn check_failed_capture_delivery(route: &str, budget: Option<usize>, prior_command: bool) {
    let server = MockServer::start_async().await;
    let mut fixture = Fixture::new(&server, route, 20_000);
    if let Some(limit) = budget {
        fixture.options.limits.max_input_bytes = limit;
    }
    fs::write(
        fixture.workspace.join(GATE_FILE),
        GATE_SCRIPT.replace("exit 7", "exit 0"),
    )
    .unwrap();
    let prior = if prior_command {
        r#"await tools.run_command({program:"sh",args:["-c","printf x >> sentinel"]});"#
    } else {
        ""
    };
    let code = format!("{prior}await tools.run_command({});", command_args(false));
    let (_start, _finish) = model_fixture(
        &server,
        route,
        "run_js",
        json!({"code":code, "background":true}),
    )
    .await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let (_, published) = first_result(&mut observer).await;
    let id = job_id(&published);
    wait_until(|| {
        session.agent(AGENT).unwrap().status == AgentStatus::Idle
            && fixture.workspace.join("attempts.txt").is_file()
    })
    .await;
    // Keep the open file writable but make the final directory sync fail after exit.
    let dir = session.events_path().parent().unwrap();
    fs::rename(dir.join("outputs"), dir.join("retired")).unwrap();
    fixture.release();
    let finished = committed(&mut observer, |event| job_completed_event(event, id)).await;
    let check = |session: &Session, status| {
        let job = session.job(AGENT, id).unwrap();
        assert_eq!(job.status, status);
        let result = job.result.unwrap();
        assert!(result.output_persistence_failed);
        let facts =
            WorkspaceScriptFacts::from_structured(result.structured.as_ref().unwrap()).unwrap();
        assert_eq!(facts.actions.len(), 1 + usize::from(prior_command));
        let delivery = assert_one_completion(session, id);
        if let Some(limit) = budget {
            assert!(result.truncated);
            assert!(delivery.len() <= limit, "{delivery}");
            assert!(delivery.contains("Job preview truncated."), "{delivery}");
            if status == JobStatus::Interrupted {
                assert!(delivery.contains("Cleanup unconfirmed."), "{delivery}");
            }
        }
        let rows: Vec<Value> = delivery
            .lines()
            .filter(|line| line.starts_with('{'))
            .map(|line| serde_json::from_str(line).expect("whole command receipt"))
            .collect();
        assert_eq!(rows.len(), facts.actions.len(), "{delivery}");
        if prior_command {
            assert_eq!(
                rows[0],
                json!({"action":"action_1","tool":"run_command","program":"sh",
                    "termination":"exited","exit_code":0})
            );
        }
        let action = facts.actions.last().unwrap();
        let row = rows.last().unwrap();
        assert_eq!(
            if prior_command {
                "action_2"
            } else {
                "action_1"
            },
            row["action"]
        );
        assert_eq!("run_command", row["tool"]);
        for evidence in [&action.result, row] {
            assert_eq!("sh", evidence["program"]);
            assert_eq!(true, evidence["started"]);
            assert_eq!("exited", evidence["termination"]);
            assert_eq!(0, evidence["exit_code"]);
            assert_eq!(true, evidence["output_persistence_failed"]);
            assert!(evidence.get("output_ref").is_none());
        }
    };
    check(&session, JobStatus::Failed);
    // Simulate interruption between the durable workspace.action and Job settlement.
    let destination = tempfile::tempdir().unwrap();
    let mut options = fixture.options.clone();
    options.data_dir = destination.path().to_owned();
    options.session_id = Some(session.id().to_owned());
    let journal =
        kuku::session::session_events_path(&options.data_dir, &fixture.workspace, session.id())
            .unwrap();
    let mut writer = kuku::event::EventStore::open(journal).unwrap();
    for event in session
        .events(0, 256)
        .unwrap()
        .into_iter()
        .take_while(|event| event.id < finished.id)
    {
        assert_eq!(event.id, writer.append(event.payload).unwrap().id);
    }
    drop(writer);
    session.close().await.unwrap();
    let restored = Session::open(options).await.unwrap();
    check(&restored, JobStatus::Interrupted);
    restored.close().await.unwrap();
    if prior_command {
        assert_eq!(
            fs::read_to_string(fixture.workspace.join("sentinel")).unwrap(),
            "x"
        );
        assert_eq!(
            fs::read_to_string(fixture.workspace.join("attempts.txt")).unwrap(),
            "started\n"
        );
        assert_eq!(fixture.authorizer.0.lock().unwrap().len(), 2);
    } else {
        fixture.assert_launch();
    }
    wire_requests(route);
}

#[tokio::test]
async fn interrupted_script_job_keeps_command_evidence_without_file_writes() {
    let server = MockServer::start_async().await;
    let route = "/interrupted-script-command";
    let mut fixture = Fixture::new(&server, route, 20_000);
    fixture.options.authorizer = Arc::new(DeferredWrite);
    let command = command_args(false);
    let code = format!(
        r#"await tools.run_command({command});
        await tools.write_file({{path:"guarded.txt",content:"pending"}});"#
    );
    let (_start, _finish) = model_fixture(
        &server,
        route,
        "run_js",
        json!({"code":code,"background":true}),
    )
    .await;
    let session = fixture.open().await;
    submit(&session);
    wait_until(|| {
        let agent = session.agent(AGENT).unwrap();
        agent.usage.model_requests == 2 && agent.status == AgentStatus::Idle
    })
    .await;
    fixture.release();
    wait_until(|| !session.pending_approvals().is_empty()).await;
    let id = session.pending_approvals().pop().unwrap().job_id.unwrap();

    // Reopen just the journal as it stood before the approval or Job could settle.
    let destination = tempfile::tempdir().unwrap();
    let mut options = fixture.options.clone();
    options.data_dir = destination.path().to_owned();
    options.session_id = Some(session.id().to_owned());
    let journal =
        kuku::session::session_events_path(&options.data_dir, &fixture.workspace, session.id())
            .unwrap();
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    fs::copy(session.events_path(), &journal).unwrap();
    session.close().await.unwrap();

    let restored = Session::open(options).await.unwrap();
    let job = restored.job(AGENT, &id).unwrap();
    assert_eq!(job.status, JobStatus::Interrupted);
    let result = job.result.unwrap();
    assert_eq!(result.stop_source, Some(kuku::StopSource::Unknown));
    assert!(result.cleanup_incomplete);
    let facts = result.structured.unwrap();
    assert!(facts.get("instruction_dirs").is_none());
    let script = WorkspaceScriptFacts::from_structured(&facts).unwrap();
    assert!(script.cleanup_incomplete);
    let [action] = script.actions.as_slice() else {
        panic!("expected one command receipt: {script:?}");
    };
    assert_eq!(action.tool, WorkspaceScriptOperation::RunCommand);
    assert_eq!(action.result["exit_code"], 7);
    assert!(action.result["output_ref"]["id"].is_string());
    assert_eq!(
        restored.agent(AGENT).unwrap().job_needing_review(),
        Some(id.as_str())
    );
    let delivery = assert_one_completion(&restored, &id);
    let row: Value = delivery
        .lines()
        .find_map(|line| serde_json::from_str(line).ok())
        .expect("the interrupted Job should report its observed command");
    assert_eq!(row["action"], "action_1");
    assert_eq!(row["exit_code"], 7);
    assert_eq!(row["output_ref"], action.result["output_ref"]);
    assert!(!delivery.contains("read_output("));
    restored.review_job_cleanup("review", AGENT, &id).unwrap();
    wait_until(|| {
        let agent = restored.agent(AGENT).unwrap();
        agent.usage.model_requests == 3 && agent.status == AgentStatus::Idle
    })
    .await;
    let wire = wire_requests(route);
    assert_eq!(wire.len(), 3);
    let messages = wire[2]["messages"].as_array().unwrap();
    let delivered = messages
        .iter()
        .filter_map(|message| message["content"].as_str())
        .filter(|text| text.starts_with("<kuku_job_result id="))
        .collect::<Vec<_>>();
    assert_eq!(delivered.len(), 1);
    assert!(delivered[0].contains(&delivery));
    assert!(!fixture.workspace.join("guarded.txt").exists());
    restored.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn interrupted_script_job_delivers_confirmed_write_rules_once_after_cleanup_review() {
    let server = MockServer::start_async().await;
    let route = "/interrupted-script-rules";
    let mut fixture = Fixture::new(&server, route, 20_000);
    fixture.options.authorizer = Arc::new(DeferredWrite);
    for (dir, rule) in [
        ("before", "PRE_JOB_WRITE_RULE"),
        ("after", "POST_JOB_WRITE_RULE"),
        ("read", "UNRECORDED_READ_RULE"),
        ("later", "NOT_DISPATCHED_RULE"),
    ] {
        fs::create_dir(fixture.workspace.join(dir)).unwrap();
        fs::write(fixture.workspace.join(dir).join("AGENTS.md"), rule).unwrap();
    }
    fs::write(fixture.workspace.join("read/input"), "text").unwrap();
    let command = command_args(false);
    let code = format!(
        r#"
        await tools.read_file({{path:"read/input"}});
        await tools.write_file({{path:"before/file", content:"one"}});
        await tools.run_command({command});
        await tools.write_file({{path:"after/file", content:"two"}});
        await tools.write_file({{path:"guarded.txt", content:"pending"}});
        await tools.write_file({{path:"later/file", content:"never"}});
    "#
    );
    let (start, finish) = model_fixture(
        &server,
        route,
        "run_js",
        json!({"code":code, "background":true}),
    )
    .await;
    let session = fixture.open().await;
    submit(&session);
    wait_until(|| {
        let agent = session.agent(AGENT).unwrap();
        agent.usage.model_requests == 2 && agent.status == AgentStatus::Idle
    })
    .await;
    fixture.release();
    wait_until(|| !session.pending_approvals().is_empty()).await;
    let pending = session.pending_approvals().pop().unwrap();
    let id = pending.job_id.unwrap();
    assert!(!pending.blocks_turn);

    // Only the journal travels to the new Session directory. The original
    // worker cannot append its cleanup or final result to this copy.
    let destination = tempfile::tempdir().unwrap();
    let mut options = fixture.options.clone();
    options.data_dir = destination.path().to_owned();
    options.session_id = Some(session.id().to_owned());
    let journal =
        kuku::session::session_events_path(&options.data_dir, &fixture.workspace, session.id())
            .unwrap();
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    fs::copy(session.events_path(), &journal).unwrap();
    session.close().await.unwrap();
    drop(session);
    fs::remove_file(fixture.workspace.join("before/file")).unwrap();

    let restored = Session::open(options.clone()).await.unwrap();
    let job = restored.job(AGENT, &id).unwrap();
    assert_eq!(job.status, JobStatus::Interrupted);
    let result = job.result.unwrap();
    assert_eq!(result.stop_source, Some(kuku::StopSource::Unknown));
    assert!(result.cleanup_incomplete);
    let facts = result.structured.unwrap();
    assert!(
        WorkspaceScriptFacts::from_structured(&facts)
            .unwrap()
            .cleanup_incomplete
    );
    assert_eq!(
        facts["instruction_dirs"]["writes"],
        json!(["before", "after"])
    );
    assert_eq!(facts["instruction_dirs"]["reads"], json!([]));
    assert_eq!(
        restored.agent(AGENT).unwrap().job_needing_review(),
        Some(id.as_str())
    );
    assert!(restored.pending_approvals().is_empty());
    assert!(matches!(
        restored.reply_permission("stale", AGENT, &pending.request.id, true),
        Err(kuku::Error::PermissionRequestNotPending(_))
    ));
    assert_one_completion(&restored, &id);
    restored.review_job_cleanup("review", AGENT, &id).unwrap();
    wait_until(|| {
        let agent = restored.agent(AGENT).unwrap();
        agent.usage.model_requests == 3 && agent.status == AgentStatus::Idle
    })
    .await;
    restored.close().await.unwrap();
    drop(restored);
    let reopened = Session::open(options).await.unwrap();
    assert_eq!(
        reopened.job(AGENT, &id).unwrap().finished_at,
        job.finished_at
    );
    assert_eq!(reopened.agent(AGENT).unwrap().pending_inputs, 0);
    assert_one_completion(&reopened, &id);
    reopened.close().await.unwrap();
    assert!(!fixture.workspace.join("before/file").exists());
    assert!(!fixture.workspace.join("guarded.txt").exists());
    assert!(!fixture.workspace.join("later/file").exists());
    start.assert_hits_async(1).await;
    finish.assert_hits_async(2).await;
    let wire = wire_requests(route);
    assert_eq!(wire.len(), 3);
    let previous = wire[1]["messages"].as_array().unwrap();
    let current = wire[2]["messages"].as_array().unwrap();
    assert!(current.starts_with(previous));
    let suffix = json!(&current[previous.len()..]).to_string();
    assert!(suffix.contains("<kuku_job_result"));
    for rule in ["PRE_JOB_WRITE_RULE", "POST_JOB_WRITE_RULE"] {
        assert_eq!(suffix.matches(rule).count(), 1, "{rule}");
    }
    assert!(!suffix.contains("UNRECORDED_READ_RULE"));
    assert!(!suffix.contains("NOT_DISPATCHED_RULE"));
}

#[tokio::test]
async fn detached_script_waits_for_approval_and_continues_its_remaining_writes() {
    check_detached_script_approval(false).await;
}

#[tokio::test]
async fn cancellation_closes_a_detached_scripts_approval_before_worker_cleanup() {
    check_detached_script_approval(true).await;
}

async fn check_detached_script_approval(cancel: bool) {
    let server = MockServer::start_async().await;
    let route = if cancel {
        "/job-deferred-cancel"
    } else {
        "/job-deferred-write"
    };
    let mut fixture = Fixture::new(&server, route, 20_000);
    fixture.options.authorizer = Arc::new(DeferredWrite);
    let command = command_args(false);
    let code = format!(
        r#"
await tools.write_file({{path:"prior.txt",content:"completed"}});
await tools.run_command({command});
await tools.write_file({{path:"guarded.txt",content:"needs approval"}});
await tools.write_file({{path:"later.txt",content:"resumed"}});
"#
    );
    let (start, _finish) = model_fixture(
        &server,
        route,
        "run_js",
        json!({"code": code, "background": true}),
    )
    .await;
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    let (_, receipt) = first_result(&mut observer).await;
    let id = job_id(&receipt);
    fixture.release();
    let request = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(approval) = session.pending_approvals().pop() {
                assert_eq!(approval.job_id.as_deref(), Some(id));
                assert!(!approval.blocks_turn);
                break approval.request;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("background script reached the guarded action");
    assert_eq!("write_file", request.tool);
    assert_eq!("run_js", session.job(AGENT, id).unwrap().tool);
    assert_eq!(
        "completed",
        fs::read_to_string(fixture.workspace.join("prior.txt")).unwrap()
    );
    assert!(!fixture.workspace.join("guarded.txt").exists());
    assert!(!fixture.workspace.join("later.txt").exists());
    if cancel {
        let mut stop = std::pin::pin!(session.cancel_job(AGENT, id, kuku::StopRequester::User));
        std::future::poll_fn(|context| {
            assert!(stop.as_mut().poll(context).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        assert!(matches!(
            session.reply_permission("allow", AGENT, &request.id, true),
            Err(kuku::Error::PermissionRequestNotPending(_))
        ));
        assert_eq!(JobStatus::Cancelled, stop.await.unwrap().status);
        assert!(!fixture.workspace.join("guarded.txt").exists());
        assert!(!fixture.workspace.join("later.txt").exists());
        assert!(session.pending_approvals().is_empty());
        session.close().await.unwrap();
        return;
    }
    session
        .reply_permission("allow", AGENT, &request.id, true)
        .unwrap();
    let job = session.wait_job(AGENT, id).await.unwrap();
    assert_eq!(JobStatus::Completed, job.status);
    let result = job.result.unwrap();
    assert_eq!("ok", result.status);
    let facts = WorkspaceScriptFacts::from_structured(&result.structured.unwrap()).unwrap();
    assert_eq!(WorkspaceScriptOperation::WriteFile, facts.actions[0].tool);
    assert_eq!(
        "needs approval",
        fs::read_to_string(fixture.workspace.join("guarded.txt")).unwrap()
    );
    assert_eq!(
        "resumed",
        fs::read_to_string(fixture.workspace.join("later.txt")).unwrap()
    );
    assert!(session.pending_approvals().is_empty());
    let delivery = assert_one_completion(&session, id);
    assert!(delivery.contains("Completed"), "{delivery}");
    session.close().await.unwrap();
    start.assert_hits_async(1).await;
    wire_requests(route);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn steering_during_the_foreground_window_returns_the_running_command_or_script() {
    let server = MockServer::start_async().await;
    let command = command_args(false);
    let code = format!(
        r#"await tools.run_command({command}); return await tools.stat_file({{path:"stdout.txt"}});"#
    );
    for (route, tool, args) in [
        ("/early-steer-command", "run_command", command_args(false)),
        ("/early-steer-script", "run_js", json!({"code": code})),
    ] {
        let fixture = Fixture::new(&server, route, 60_000);
        let (_start, reply) = model_fixture(&server, route, tool, args).await;
        let session = fixture.open().await;
        submit(&session);
        wait_until(|| fixture.workspace.join("attempts.txt").is_file()).await;
        session
            .send(Input::new("steering", AGENT, STEERING))
            .unwrap();
        wait_until(|| session.agent(AGENT).unwrap().last_output.as_deref() == Some(ACKNOWLEDGED))
            .await;
        reply.assert_hits_async(1).await;
        assert_eq!(
            JobStatus::Running,
            session.job(AGENT, "job-1").unwrap().status
        );
        let requests = wire_requests(route);
        let messages = &requests[1]["messages"];
        assert!(messages.to_string().contains("latest_user_input_age_ms"));
        assert!(messages.to_string().contains(STEERING));
        fixture.release();
        let completed = session.wait_job(AGENT, "job-1").await.unwrap();
        let result = completed.result.unwrap();
        if tool == "run_js" {
            assert_eq!(completed.status, JobStatus::Cancelled, "{result:?}");
            assert_eq!(result.stop_source, Some(kuku::StopSource::NewInput));
        } else {
            assert_eq!(result.stop_source, None);
        }
        fixture.assert_launch();
        session.close().await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn script_console_can_be_read_incrementally_across_job_promotion_and_reopen() {
    let server = MockServer::start_async().await;
    for (route, late) in [("/job-console", false), ("/late-console", true)] {
        let fixture = Fixture::new(&server, route, 80);
        let command = command_args(false);
        let before = if late {
            let warmup = format!("warmup-{GATE_FILE}");
            fs::write(
                fixture.workspace.join(&warmup),
                GATE_SCRIPT.replace("release.txt", "warmup.txt"),
            )
            .unwrap();
            format!(
                "await tools.run_command({});",
                command.to_string().replace(GATE_FILE, &warmup)
            )
        } else {
            String::new()
        };
        let code = format!(
            r#"{before}console.log("phase one"); await tools.run_command({command});
console.log("phase two"); return {{count:2,output_ref:{{id:"invented",offset:0,bytes:7}}}};"#
        );
        let (_start, _finish) = model_fixture(&server, route, "run_js", json!({"code":code})).await;
        let session = fixture.open().await;
        let mut observer = session.observe(0);
        submit(&session);
        let (_, receipt) = first_result(&mut observer).await;
        let job = job_id(&receipt);
        if late {
            assert!(session.job(AGENT, job).unwrap().output_id.is_none());
            fs::write(fixture.workspace.join("warmup.txt"), []).unwrap();
        }
        wait_until(|| session.job(AGENT, job).unwrap().output_id.is_some()).await;
        let id = session.job(AGENT, job).unwrap().output_id.unwrap();
        let part = session.read_output(&id, &OutputRead::default()).unwrap();
        assert!(!part.complete);
        assert_eq!("phase one", part.segments[0].text);
        fixture.release();
        let terminal = session.wait_job(AGENT, job).await.unwrap();
        let facts =
            WorkspaceScriptFacts::from_structured(&terminal.result.unwrap().structured.unwrap())
                .unwrap();
        assert_eq!(2, facts.value["count"]);
        let console = facts.console_output_ref.unwrap();
        assert_eq!(id, console.id);
        let message = committed(&mut observer, |payload| matches!(
            payload,
            EventPayload::MessageUser { source: kuku::InputSource::Job(source), .. } if source == job
        )).await;
        let EventPayload::MessageUser { delivery, .. } = message.payload else {
            unreachable!()
        };
        assert_eq!(delivery.values, [console]);
        let mut options = fixture.options.clone();
        options.session_id = Some(session.id().into());
        session.close().await.unwrap();
        let reopened = Session::open(options).await.unwrap();
        assert_eq!(
            Some(id.as_str()),
            reopened.job(AGENT, job).unwrap().output_id.as_deref()
        );
        let rest = reopened
            .read_output(
                &id,
                &OutputRead {
                    offset: part.next_offset,
                    ..OutputRead::default()
                },
            )
            .unwrap();
        assert!(rest.complete);
        assert_eq!("\nphase two", rest.segments[0].text);
        reopened.close().await.unwrap();
    }
}
