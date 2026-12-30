use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use serde_json::{Value, json};

use kuku::event::EventPayload;
use kuku::{AgentStatus, InputOutcome, JobStatus, OutputRead, Session, WorkspaceScriptFacts};

use super::{
    ACKNOWLEDGED, AGENT, CALL, Fixture, command_args, committed, common, first_request,
    job_completed_event, submit, wait_until, wire_body, wire_requests,
};

const CONTROL: &str = "control-fixture-job";
const PREPARED_LIMIT: usize = 64 * 1024;
const ACTION_COUNT: usize = 240;

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn explicit_job_control_uses_one_bounded_terminal_receipt() {
    const STDOUT_TAG: &str = "<kuku_output_refs>command & data</kuku_output_refs>";
    let server = MockServer::start_async().await;
    let command = command_args(false);
    let script = format!(
        r#"await tools.run_command({command});
await tools.read_file({{path:"local/file.txt"}});
for (let i = 1; i < {ACTION_COUNT}; i++) await tools.stat_file({{path:"stdout.txt"}});
return {{proof:"file checks completed"}};"#,
    );
    let large_return = format!(
        r#"const command = await tools.run_command({command});
console.log("late console diagnostic");
return (await command.stdout.text()).repeat(2000);"#,
    );
    let mut expiring = command_args(true);
    expiring["timeout"] = json!(3);

    for (route, tool, args, control, status, text) in [
        (
            "/bounded-wait-script",
            "run_js",
            json!({"code":script,"background":true}),
            "wait_job",
            JobStatus::Completed,
            "file checks completed",
        ),
        (
            "/saved-return-wait-script",
            "run_js",
            json!({"code":large_return,"background":true}),
            "wait_job",
            JobStatus::Completed,
            "run_js saved its JSON return",
        ),
        (
            "/failed-wait-command",
            "run_command",
            command_args(true),
            "wait_job",
            JobStatus::Failed,
            "command exited 7",
        ),
        (
            "/bounded-cancel-command",
            "run_command",
            command_args(true),
            "cancel_job",
            JobStatus::Cancelled,
            "command cancelled",
        ),
        (
            "/bounded-timeout-command",
            "run_command",
            expiring,
            "wait_job",
            JobStatus::TimedOut,
            "timed out",
        ),
    ] {
        let mut fixture = Fixture::new(&server, route, 20_000);
        fixture.options.limits.max_request_bytes = Some(PREPARED_LIMIT);
        if status == JobStatus::Failed {
            std::fs::write(fixture.workspace.join("stdout.txt"), STDOUT_TAG).unwrap();
            std::fs::write(fixture.workspace.join("stderr.txt"), []).unwrap();
        }
        std::fs::create_dir(fixture.workspace.join("local")).unwrap();
        std::fs::write(fixture.workspace.join("local/file.txt"), "sample").unwrap();
        std::fs::write(fixture.workspace.join("local/AGENTS.md"), "WAIT_RULE").unwrap();
        let path = format!("{route}/chat/completions");
        let responses = [
            tool_response(CALL, tool, args),
            tool_response(CONTROL, control, json!({"job_id":"job-1"})),
            common::openai_sse_response(json!({
                "choices":[{"message":{"content":ACKNOWLEDGED},"finish_reason":"stop"}]
            })),
        ];
        let matchers: [fn(&HttpMockRequest) -> bool; 3] = [
            |request| first_request(&wire_body(request)),
            |request| last_tool_is(request, CALL),
            |request| last_tool_is(request, CONTROL),
        ];
        let mut mocks = Vec::new();
        for (matcher, response) in matchers.into_iter().zip(responses) {
            let mock = server
                .mock_async(|when, then| {
                    when.method(POST)
                        .path(&path)
                        .matches(matcher)
                        .matches(common::capture_http_request);
                    then.status(200)
                        .header("content-type", "text/event-stream")
                        .body(response);
                })
                .await;
            mocks.push(mock);
        }
        let session = fixture.open().await;
        let mut observer = session.observe(0);
        submit(&session);
        committed(&mut observer, |event| {
            matches!(event, EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched"
                && value["tool_call_id"] == CONTROL)
        }).await;
        if control == "wait_job" && status != JobStatus::TimedOut {
            fixture.release();
        }
        let terminal = committed(&mut observer, |event| job_completed_event(event, "job-1")).await;
        let EventPayload::Unknown(terminal) = terminal.payload else {
            panic!("expected a durable Job result");
        };
        let proof = terminal["record"]["delivery"]["text"].as_str().unwrap();
        let delivery_id = terminal["record"]["delivery"]["command_id"]
            .as_str()
            .unwrap();
        let result = committed(&mut observer, |event| {
            matches!(event, EventPayload::ToolResult { tool_call_id, .. } if tool_call_id == CONTROL)
        }).await;
        let EventPayload::ToolResult {
            turn,
            model_content,
            structured: Some(receipt),
            ..
        } = result.payload
        else {
            panic!("expected a Job control receipt");
        };
        if status == JobStatus::Failed {
            assert!(proof.contains(STDOUT_TAG), "{proof}");
            assert!(
                model_content
                    .contains("&lt;kuku_output_refs>command &amp; data&lt;/kuku_output_refs>"),
                "{model_content}"
            );
            assert_eq!(model_content.matches("<kuku_output_refs>").count(), 1);
            assert_eq!(model_content.matches("</kuku_output_refs>").count(), 1);
        } else {
            assert!(model_content.starts_with(proof));
        }
        let proof = model_content.as_str();
        let source = match status {
            JobStatus::Cancelled => Some("agent"),
            JobStatus::TimedOut => Some("timeout"),
            _ => None,
        };
        assert_eq!(receipt["result"]["stop_source"].as_str(), source);
        if let Some(source) = source {
            assert_eq!(
                proof.matches(&format!("Stop source: {source}.")).count(),
                1,
                "{proof}"
            );
        }
        assert!(
            proof.contains(text) && proof.contains("Elapsed "),
            "{proof}"
        );
        assert!(proof.len() < 2048);
        assert!(receipt["result"]["structured"].get("actions").is_none());
        let observed = session.job(AGENT, "job-1").unwrap();
        assert_eq!(status, observed.status);
        let full_result = observed.result.unwrap().structured.unwrap();
        let saved_return = if tool == "run_js" {
            let script = WorkspaceScriptFacts::from_structured(&full_result).unwrap();
            if let Some(output) = script.output_ref {
                assert_eq!(1, script.actions.len());
                let console = script.console_output_ref.unwrap();
                assert_ne!(console.id, output.id);
                assert!(proof.contains(&console.id), "{proof}");
                assert_eq!(proof.matches("<kuku_output_refs>").count(), 1);
                for key in ["output_ref", "console_output_ref"] {
                    assert_eq!(receipt["result"]["structured"][key], full_result[key]);
                }
                assert!(proof.contains(&output.id), "{proof}");
                assert!(output.bytes > PREPARED_LIMIT as u64);
                Some(output)
            } else {
                assert_eq!(ACTION_COUNT + 1, script.actions.len());
                None
            }
        } else {
            assert!(
                proof.contains(full_result["output_ref"]["id"].as_str().unwrap()),
                "{proof}"
            );
            None
        };
        wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
        for mock in mocks {
            mock.assert_hits_async(1).await;
        }
        let wire = wire_requests(route);
        assert_eq!(3, wire.len());
        assert!(!wire[1].to_string().contains("WAIT_RULE"));
        assert_eq!(
            usize::from(route == "/bounded-wait-script"),
            wire[2].to_string().matches("WAIT_RULE").count()
        );
        let messages = wire[2]["messages"].as_array().unwrap();
        assert_eq!(
            1,
            messages
                .iter()
                .filter(|msg| msg["content"].as_str() == Some(proof))
                .count()
        );
        assert!(!messages.iter().any(|msg| {
            msg["content"]
                .as_str()
                .is_some_and(|text| text.starts_with("<kuku_job_result id="))
        }));
        assert_eq!(0, session.agent(AGENT).unwrap().pending_inputs);
        let delivery = session.receipt(delivery_id).unwrap().unwrap();
        let outcome = InputOutcome::Completed {
            turn,
            output: Some(ACKNOWLEDGED.into()),
        };
        assert_eq!(outcome, session.input_outcome(&delivery).unwrap());
        session.close().await.unwrap();
        let mut options = fixture.options.clone();
        options.session_id = Some(session.id().into());
        let reopened = Session::open(options).await.unwrap();
        assert_eq!(0, reopened.agent(AGENT).unwrap().pending_inputs);
        assert_eq!(outcome, reopened.input_outcome(&delivery).unwrap());
        assert_eq!(status, reopened.job(AGENT, "job-1").unwrap().status);
        if status == JobStatus::Failed {
            let reference = &full_result["output_ref"];
            let raw = reopened
                .read_output(reference["id"].as_str().unwrap(), &OutputRead::default())
                .unwrap();
            assert_eq!(raw.total_bytes, STDOUT_TAG.len() as u64);
            let captured: Vec<_> = raw
                .segments
                .iter()
                .flat_map(|segment| segment.as_bytes())
                .copied()
                .collect();
            assert_eq!(captured, STDOUT_TAG.as_bytes());
            let (_, attachments) = proof.split_once("<kuku_output_refs>").unwrap();
            let references = attachments.strip_suffix("</kuku_output_refs>").unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(references).unwrap(),
                json!([reference])
            );
            reopened
                .send(kuku::Input::new("again", AGENT, "Review the result."))
                .unwrap();
            reopened.wait_for_agent(AGENT).await.unwrap();
            let replay = wire_requests(route);
            assert_eq!(replay.len(), 1);
            let messages = replay[0]["messages"].as_array().unwrap();
            let control = messages
                .iter()
                .find(|message| message["tool_call_id"] == CONTROL)
                .unwrap();
            assert_eq!(control["content"], proof);
        }
        if let Some(output) = saved_return {
            let last_byte = reopened
                .read_output(
                    &output.id,
                    &OutputRead {
                        offset: output.bytes - 1,
                        limit: 1,
                    },
                )
                .unwrap();
            assert!(last_byte.complete && !last_byte.capture_truncated && !last_byte.has_more);
            assert_eq!(output.bytes, last_byte.total_bytes);
            assert_eq!(b"\"", last_byte.segments[0].as_bytes());
        }
        reopened.close().await.unwrap();
    }
}

fn last_tool_is(request: &HttpMockRequest, id: &str) -> bool {
    wire_body(request)["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message["role"] == "tool")
        .is_some_and(|message| message["tool_call_id"] == id)
}

fn tool_response(id: &str, tool: &str, args: Value) -> String {
    common::openai_sse_response(json!({
        "choices":[{"message":{"tool_calls":[{
            "id":id,"type":"function","function":{"name":tool,"arguments":args.to_string()}
        }]},"finish_reason":"tool_calls"}]
    }))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn job_notification_belongs_to_the_turn_that_consumed_it() {
    let server = MockServer::start_async().await;
    let route = "/later-job-control";
    let fixture = Fixture::new(&server, route, 20_000);
    let (_, answer) = super::model_fixture(&server, route, "run_command", command_args(true)).await;
    let session = fixture.open().await;
    submit(&session);
    let launched = session.wait_for_agent(AGENT).await.unwrap();
    assert_eq!(launched.status, AgentStatus::Idle);
    assert_eq!(
        session.job(AGENT, "job-1").unwrap().status,
        JobStatus::Running
    );
    answer.delete_async().await;

    let path = format!("{route}/chat/completions");
    let matchers: [fn(&HttpMockRequest) -> bool; 2] =
        [|r| !last_tool_is(r, CONTROL), |r| last_tool_is(r, CONTROL)];
    let responses = [
        tool_response(CONTROL, "cancel_job", json!({"job_id": "job-1"})),
        common::openai_sse_response(json!({
            "choices": [{"message": {"content": "Cancelled."}, "finish_reason": "stop"}]
        })),
    ];
    for (matcher, response) in matchers.into_iter().zip(responses) {
        server
            .mock_async(|when, then| {
                when.method(POST).path(&path).matches(matcher);
                then.status(200)
                    .header("content-type", "text/event-stream")
                    .body(response);
            })
            .await;
    }
    let task = session
        .send(kuku::Input::new("cancel", AGENT, "Cancel the job."))
        .unwrap();
    let outcome = tokio::time::timeout(super::TEST_WAIT, session.wait_for_input(&task))
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(&outcome, InputOutcome::Completed { turn, output }
        if Some(*turn) != launched.turn && output.as_deref() == Some("Cancelled.")));
    let notification = session.receipt("job-completion:job-1").unwrap().unwrap();
    assert_eq!(outcome, session.input_outcome(&notification).unwrap());
    session.close().await.unwrap();
    let mut options = fixture.options.clone();
    options.session_id = Some(session.id().into());
    let reopened = Session::open(options).await.unwrap();
    assert_eq!(outcome, reopened.input_outcome(&notification).unwrap());
    reopened.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn explicit_wait_yields_to_steering_before_the_job_is_released() {
    let server = MockServer::start_async().await;
    let route = "/steer-explicit-wait";
    let fixture = Fixture::new(&server, route, 20_000);
    let path = format!("{route}/chat/completions");
    for (matcher, response) in [
        (
            first as fn(&HttpMockRequest) -> bool,
            tool_response(CALL, "run_command", command_args(true)),
        ),
        (
            |r| last_tool_is(r, CALL),
            tool_response(CONTROL, "wait_job", json!({"job_id":"job-1"})),
        ),
        (
            |r| last_tool_is(r, CONTROL),
            tool_response("silent-rewait", "wait_job", json!({"job_id":"job-1"})),
        ),
        (
            |r| last_tool_is(r, "silent-rewait"),
            common::openai_sse_response(json!({
                "choices":[{"message":{"content":ACKNOWLEDGED},"finish_reason":"stop"}]
            })),
        ),
    ] {
        server
            .mock_async(|when, then| {
                when.method(POST)
                    .path(&path)
                    .matches(matcher)
                    .matches(common::capture_http_request);
                then.status(200)
                    .header("content-type", "text/event-stream")
                    .body(response);
            })
            .await;
    }
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    committed(&mut observer, |event| {
        matches!(event, EventPayload::Unknown(v)
        if v["kind"] == "runtime.tool_dispatched" && v["tool_call_id"] == CONTROL)
    })
    .await;
    session
        .send(kuku::Input::new("user-question", AGENT, super::STEERING))
        .unwrap();
    wait_until(|| session.agent(AGENT).unwrap().last_output.as_deref() == Some(ACKNOWLEDGED)).await;
    assert_eq!(
        JobStatus::Running,
        session.job(AGENT, "job-1").unwrap().status
    );
    let requests = wire_requests(route);
    let messages = requests.last().unwrap()["messages"].as_array().unwrap();
    assert!(
        messages
            .iter()
            .any(|m| m["content"].to_string().contains(super::STEERING))
    );
    let snapshot = messages
        .iter()
        .find(|m| m["tool_call_id"] == "silent-rewait")
        .unwrap();
    let status: Value = serde_json::from_str(snapshot["content"].as_str().unwrap()).unwrap();
    assert_eq!("wait_snapshot", status["kind"]);
    assert_eq!("job-1", status["target"]["job_id"]);
    let observed = messages
        .iter()
        .find(|m| m["tool_call_id"] == CONTROL)
        .unwrap();
    assert!(
        observed["content"]
            .as_str()
            .unwrap()
            .contains("wait_yielded")
    );
    fixture.release();
    committed(&mut observer, |event| job_completed_event(event, "job-1")).await;
    session.close().await.unwrap();
}

fn first(request: &HttpMockRequest) -> bool {
    first_request(&wire_body(request))
}

fn batch_response(calls: &[Value]) -> String {
    common::openai_sse_response(json!({
        "choices":[{"message":{"tool_calls":calls},"finish_reason":"tool_calls"}]
    }))
}

async fn mock_reply(
    server: &MockServer,
    route: &str,
    matcher: fn(&HttpMockRequest) -> bool,
    response: String,
) {
    let path = format!("{route}/chat/completions");
    server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .matches(matcher)
                .matches(common::capture_http_request);
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(response);
        })
        .await;
}

#[tokio::test]
async fn resumed_feedback_covers_all_silent_waits_in_only_the_first_wait_batch() {
    check_resumed_feedback("/resumed-parallel-waits", false).await;
}

#[tokio::test]
async fn approvals_before_and_between_waits_preserve_only_the_first_feedback_batch() {
    check_resumed_feedback("/resumed-waits-with-approvals", true).await;
}

async fn reply_to_listing(session: &Session, call: &str, allow: bool) {
    wait_until(|| !session.pending_approvals().is_empty()).await;
    let approval = session.pending_approvals().pop().unwrap();
    assert!(approval.blocks_turn);
    assert_eq!(approval.request.tool_call_id, call);
    session
        .reply_permission(&format!("reply-{call}"), AGENT, &approval.request.id, allow)
        .unwrap();
}

async fn check_resumed_feedback(route: &str, approvals: bool) {
    let server = MockServer::start_async().await;
    let mut fixture = Fixture::new(&server, route, 20_000);
    let calls = [
        super::tool_call("start-a", "run_command", command_args(true)),
        super::tool_call("start-b", "run_command", command_args(true)),
        super::tool_call(
            "ask",
            "ask_user",
            json!({"question":"Which report?", "options":["first","second"], "required":true}),
        ),
    ];
    let mut waits = vec![
        super::tool_call("wait-a", "wait_job", json!({"job_id":"job-1"})),
        super::tool_call("wait-b", "wait_job", json!({"job_id":"job-2"})),
    ];
    if approvals {
        fixture.options.authorizer = std::sync::Arc::new(super::foreground::DeferListing);
        waits.insert(0, super::tool_call("before", "list_models", json!({})));
        waits.insert(2, super::tool_call("between", "list_models", json!({})));
    }
    let answer = common::openai_sse_response(json!({
        "choices":[{"message":{"content":ACKNOWLEDGED},"finish_reason":"stop"}]
    }));
    for (matcher, response) in [
        (
            first as fn(&HttpMockRequest) -> bool,
            batch_response(&calls),
        ),
        (
            |r| {
                !first(r)
                    && !wire_body(r)["messages"]
                        .to_string()
                        .contains(super::STEERING)
            },
            answer.clone(),
        ),
        (
            |r| {
                let messages = wire_body(r)["messages"].to_string();
                messages.contains(super::STEERING) && !messages.contains("wait-a")
            },
            batch_response(&waits),
        ),
        (
            |r| last_tool_is(r, "wait-a") || last_tool_is(r, "wait-b"),
            tool_response("later-wait", "wait_job", json!({"job_id":"job-1"})),
        ),
        (|r| last_tool_is(r, "later-wait"), answer),
    ] {
        mock_reply(&server, route, matcher, response).await;
    }
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Waiting).await;
    let question = session.agent(AGENT).unwrap().questions.pop().unwrap();
    // On this single-threaded runtime both inputs arrive before the resumed worker runs.
    session
        .reply_question("answer", AGENT, &question.id, "second")
        .unwrap();
    session
        .send(kuku::Input::new("progress", AGENT, super::STEERING))
        .unwrap();
    if approvals {
        // The first pause precedes any wait. At the second pause the first
        // wait has consumed the feedback and handed it to its siblings.
        reply_to_listing(&session, "before", true).await;
        reply_to_listing(&session, "between", false).await;
    }
    committed(&mut observer, |event| {
        matches!(event, EventPayload::Unknown(v)
        if v["kind"] == "runtime.tool_dispatched" && v["tool_call_id"] == "later-wait")
    })
    .await;
    assert_eq!(session.agent(AGENT).unwrap().running_jobs, 2);
    session
        .send(kuku::Input::new("again", AGENT, "Report now"))
        .unwrap();
    wait_until(|| session.agent(AGENT).unwrap().status == AgentStatus::Idle).await;
    let requests = wire_requests(route);
    let messages = requests.last().unwrap()["messages"].as_array().unwrap();
    for (call, kind, job) in [
        ("wait-a", "wait_snapshot", "job-1"),
        ("wait-b", "wait_snapshot", "job-2"),
        ("later-wait", "wait_yielded", "job-1"),
    ] {
        let receipt = messages.iter().find(|m| m["tool_call_id"] == call).unwrap();
        let facts: Value = serde_json::from_str(receipt["content"].as_str().unwrap()).unwrap();
        assert_eq!(facts["kind"], kind);
        assert_eq!(facts["target"]["job_id"], job);
        assert_eq!(facts["target"]["status"], "running");
    }
    assert_eq!(
        requests.last().unwrap()["messages"]
            .to_string()
            .matches(super::STEERING)
            .count(),
        1
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_sibling_wait_observes_a_completion_even_after_its_receipt_was_consumed() {
    check_sibling_completion("/sibling-consumed-completion", false).await;
}

#[tokio::test]
async fn a_sibling_wait_observes_a_consumed_completion_across_approval() {
    check_sibling_completion("/sibling-completion-before-approval", true).await;
}

async fn check_sibling_completion(route: &str, approval: bool) {
    let server = MockServer::start_async().await;
    let mut fixture = Fixture::new(&server, route, 20_000);
    // The third control cannot start until one of the first two consumes job-1.
    fixture.options.limits.max_tools_per_agent = 2;
    let starts =
        ["start-a", "start-b"].map(|id| super::tool_call(id, "run_command", command_args(true)));
    let mut controls = vec![
        super::tool_call("wait-a", "wait_job", json!({"job_id":"job-1"})),
        super::tool_call("cancel-a", "cancel_job", json!({"job_id":"job-1"})),
        super::tool_call("wait-b", "wait_job", json!({"job_id":"job-2"})),
    ];
    if approval {
        fixture.options.authorizer = std::sync::Arc::new(super::foreground::DeferListing);
        controls.insert(
            2,
            super::tool_call("after-cancel", "list_models", json!({})),
        );
    }
    mock_reply(&server, route, first, batch_response(&starts)).await;
    mock_reply(
        &server,
        route,
        |r| last_tool_is(r, "start-b"),
        batch_response(&controls),
    )
    .await;
    mock_reply(
        &server,
        route,
        |r| {
            wire_body(r)["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["tool_call_id"] == "wait-b")
        },
        common::openai_sse_response(json!({
            "choices":[{"message":{"content":ACKNOWLEDGED},"finish_reason":"stop"}]
        })),
    )
    .await;
    let session = fixture.open().await;
    submit(&session);
    if approval {
        reply_to_listing(&session, "after-cancel", true).await;
    }
    wait_until(|| session.agent(AGENT).unwrap().last_output.as_deref() == Some(ACKNOWLEDGED)).await;
    let agent = session.agent(AGENT).unwrap();
    assert_eq!(agent.pending_inputs, 0);
    assert_eq!(
        session.job(AGENT, "job-1").unwrap().status,
        JobStatus::Cancelled
    );
    assert_eq!(
        session.job(AGENT, "job-2").unwrap().status,
        JobStatus::Running
    );
    let requests = wire_requests(route);
    let messages = requests.last().unwrap()["messages"].as_array().unwrap();
    let receipt = messages
        .iter()
        .find(|m| m["tool_call_id"] == "wait-b")
        .unwrap();
    let facts: Value = serde_json::from_str(receipt["content"].as_str().unwrap()).unwrap();
    assert_eq!(facts["kind"], "wait_yielded");
    assert_eq!(
        facts["incoming_source"],
        json!({"kind":"job","identity":"job-1"})
    );
    assert!(
        !messages
            .iter()
            .any(|m| m["role"] == "user" && m["content"].to_string().contains("Job job-1 "))
    );
    session.close().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn another_job_settling_yields_the_wait_without_acknowledging_its_target() {
    let server = MockServer::start_async().await;
    let route = "/second-job-wakes-wait";
    let fixture = Fixture::new(&server, route, 20_000);
    let other = format!("other-{}", super::GATE_FILE);
    std::fs::write(
        fixture.workspace.join(&other),
        super::GATE_SCRIPT.replace("release.txt", "other-release.txt"),
    )
    .unwrap();
    let first_args = command_args(true);
    let second_args: Value =
        serde_json::from_str(&first_args.to_string().replace(super::GATE_FILE, &other)).unwrap();
    let calls: Vec<_> = [(CALL, first_args),("other", second_args)].into_iter().map(|(id,args)| json!({
        "id":id,"type":"function","function":{"name":"run_command","arguments":args.to_string()}
    })).collect();
    let first_reply = common::openai_sse_response(
        json!({"choices":[{"message":{"tool_calls":calls},"finish_reason":"tool_calls"}]}),
    );
    let path = format!("{route}/chat/completions");
    for (matcher, response) in [
        (first as fn(&HttpMockRequest) -> bool, first_reply),
        (
            |r| last_tool_is(r, "other"),
            tool_response(CONTROL, "wait_job", json!({"job_id":"job-1"})),
        ),
        (
            |r| last_tool_is(r, CONTROL),
            common::openai_sse_response(
                json!({"choices":[{"message":{"content":ACKNOWLEDGED},"finish_reason":"stop"}]}),
            ),
        ),
    ] {
        server
            .mock_async(|when, then| {
                when.method(POST)
                    .path(&path)
                    .matches(matcher)
                    .matches(common::capture_http_request);
                then.status(200)
                    .header("content-type", "text/event-stream")
                    .body(response);
            })
            .await;
    }
    let session = fixture.open().await;
    let mut observer = session.observe(0);
    submit(&session);
    committed(&mut observer, |event| {
        matches!(event, EventPayload::Unknown(v)
        if v["kind"]=="runtime.tool_dispatched" && v["tool_call_id"]==CONTROL)
    })
    .await;
    std::fs::write(fixture.workspace.join("other-release.txt"), []).unwrap();
    wait_until(|| session.agent(AGENT).unwrap().last_output.as_deref() == Some(ACKNOWLEDGED)).await;
    assert_eq!(
        JobStatus::Running,
        session.job(AGENT, "job-1").unwrap().status
    );
    let requests = wire_requests(route);
    let msgs = requests.last().unwrap()["messages"].as_array().unwrap();
    let receipt = msgs.iter().find(|m| m["tool_call_id"] == CONTROL).unwrap()["content"]
        .as_str()
        .unwrap();
    let facts: Value = serde_json::from_str(receipt).unwrap();
    assert_eq!(
        json!({"kind":"job","identity":"job-2"}),
        facts["incoming_source"]
    );
    assert_eq!("job-1", facts["target"]["job_id"]);
    assert_eq!(
        1,
        msgs.iter()
            .filter(|m| m["content"]
                .as_str()
                .is_some_and(|s| s.starts_with("<kuku_job_result id=")))
            .count()
    );
    fixture.release();
    committed(&mut observer, |e| job_completed_event(e, "job-1")).await;
    session.close().await.unwrap();
}
