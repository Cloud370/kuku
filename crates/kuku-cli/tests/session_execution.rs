use std::path::Path;
use std::process::{Command, Output};

use httpmock::{Method, MockServer};
use kuku::session::{AgentStatus, Session};
use kuku_client::local::LocalService;
use serde_json::{Value, json};

#[path = "session_execution/cli_contract.rs"]
mod cli_contract;

fn tool_round(request: &httpmock::prelude::HttpMockRequest) -> usize {
    let body: Value =
        serde_json::from_slice(request.body.as_deref().unwrap_or_default()).unwrap_or(Value::Null);
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let has_results = |message: &Value| {
        message["role"] == "user"
            && message["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|block| block["type"] == "tool_result"))
    };
    let count = messages
        .iter()
        .filter(|message| has_results(message))
        .count();
    if count > 0 && !messages.last().is_some_and(has_results) {
        usize::MAX
    } else {
        count
    }
}

fn mock_round(server: &MockServer, round: usize, content: Value, stop_reason: &str) {
    mock_round_delayed(
        server,
        round,
        content,
        stop_reason,
        std::time::Duration::ZERO,
    );
}

fn mock_round_delayed(
    server: &MockServer,
    round: usize,
    content: Value,
    stop_reason: &str,
    delay: std::time::Duration,
) {
    mock_round_matching(server, round, None, content, stop_reason, delay);
}

fn mock_round_matching(
    server: &MockServer,
    round: usize,
    prompt: Option<&str>,
    content: Value,
    stop_reason: &str,
    delay: std::time::Duration,
) {
    let matcher: fn(&httpmock::prelude::HttpMockRequest) -> bool = match round {
        0 => |request| tool_round(request) == 0,
        1 => |request| tool_round(request) == 1,
        2 => |request| tool_round(request) == 2,
        3 => |request| tool_round(request) == 3,
        usize::MAX => |request| tool_round(request) == usize::MAX,
        _ => panic!("unsupported fixture round"),
    };
    server.mock(move |when, then| {
        let when = when
            .method(Method::POST)
            .path("/v1/messages")
            .matches(matcher);
        if let Some(prompt) = prompt {
            when.body_contains(prompt);
        }
        then.status(200)
            .delay(delay)
            .header("content-type", "text/event-stream")
            .body(kuku::test_support::anthropic_sse_response(json!({
                "id": format!("msg_{round}"), "type":"message", "role":"assistant",
                "content":content, "stop_reason":stop_reason,
                "usage":{"input_tokens":10,"output_tokens":5},
            })));
    });
}

fn config_file(home: &Path, primary: u16, secondary: u16) -> std::path::PathBuf {
    let path = home.join("config.toml");
    std::fs::write(
        &path,
        format!(
            r#"
default_model = {{ connection = "primary", model = "fixture-model" }}
[model.primary.fixture-model]
think = "off"
max_output_tokens = 512
[model.primary.reopened-exact-model]
think = "off"
max_output_tokens = 512
[model.secondary.fixture-model]
think = "off"
max_output_tokens = 512
[provider.primary]
format = "anthropic"
base_url = "http://127.0.0.1:{primary}"
api_key = "local-fixture"
profile = "compatible"
reasoning_efforts = ["none"]
[provider.secondary]
format = "anthropic"
base_url = "http://127.0.0.1:{secondary}"
api_key = "local-fixture"
profile = "compatible"
reasoning_efforts = ["none"]
"#
        ),
    )
    .unwrap();
    path
}

fn run_cli(workspace: &Path, home: &Path, config: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kuku-cli"));
    command
        .current_dir(workspace)
        .env("KUKU_HOME", home)
        .arg("run")
        .arg("--config")
        .arg(config);
    command
}

fn invoke(workspace: &Path, home: &Path, config: &Path, args: &[&str]) -> Output {
    let mut output = run_cli(workspace, home, config)
        .args(args)
        .output()
        .unwrap();
    if !output.status.success() {
        output.stderr.extend_from_slice(
            format!(
                "\nCLI invocation: {args:?}\nFixture sessions: {:?}\n",
                fixture_sessions(workspace, home)
            )
            .as_bytes(),
        );
    }
    output
}

fn fixture_sessions(workspace: &Path, home: &Path) -> kuku::Result<Value> {
    let sessions = kuku::session::list_sessions(home, Some(workspace))?;
    let mut records = Vec::new();
    for session in sessions.into_iter().take(4) {
        let path = kuku::session::session_events_path(home, workspace, &session.session_id)?;
        let events = kuku::event::EventStore::replay(&path)?;
        let tail: Vec<_> = events
            .iter()
            .rev()
            .take(8)
            .map(|event| {
                let operation = match &event.payload {
                    kuku::event::EventPayload::Unknown(value) => {
                        value["record"]["operation"].clone()
                    }
                    _ => Value::Null,
                };
                json!({"id":event.id,"kind":event.payload.kind_name(),"operation":operation})
            })
            .collect();
        let agents: Vec<_> = Session::read_agents(&path)?
            .into_iter()
            .map(|agent| json!({"agent":agent.address,"status":agent.status}))
            .collect();
        records.push(json!({"session":session.session_id,"agents":agents,"latest_events":tail}));
    }
    Ok(json!(records))
}

#[track_caller]
fn result(output: &Output) -> Value {
    result_with_code(output, 0)
}

#[track_caller]
fn result_with_code(output: &Output, code: i32) -> Value {
    assert_eq!(
        Some(code),
        output.status.code(),
        "CLI failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid result: {error}; {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn json_lines(output: &Output) -> Vec<Value> {
    output
        .stdout
        .strip_suffix(b"\n")
        .expect("stream must end with a line terminator")
        .split(|byte| *byte == b'\n')
        .map(|line| {
            serde_json::from_slice(line).unwrap_or_else(|error| {
                panic!("invalid JSON line {line:?}: {error}");
            })
        })
        .collect()
}

async fn wait_for_main(
    home: &Path,
    config: &Path,
    workspace: &Path,
    session_id: &str,
    ready: impl Fn(&kuku_client::Snapshot) -> bool,
) {
    let service = LocalService::resolve(home, Some(config)).unwrap();
    let client = kuku_client::Client::local(&service).await.unwrap();
    let target = kuku_client::Target {
        workspace: workspace.canonicalize().unwrap(),
        session_id: session_id.into(),
        agent: "main".into(),
    };
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !ready(&client.snapshot(&target).await.unwrap()) {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("server must reach the expected state after the CLI process exits");
}

async fn expect_main_output(
    home: &Path,
    config: &Path,
    workspace: &Path,
    session_id: &str,
    expected: &str,
) {
    wait_for_main(home, config, workspace, session_id, |snapshot| {
        if snapshot.agent.status == AgentStatus::Idle {
            assert_eq!(Some(expected), snapshot.agent.last_output.as_deref());
            return true;
        }
        // The worker's reply can already be durable while the host is
        // reserving capacity to resume its sender. No human input is due.
        if snapshot.agent.status == AgentStatus::Waiting {
            assert!(!snapshot.agent.pending_delegations.is_empty());
            assert!(snapshot.agent.pending_inputs > 0);
            assert!(snapshot.agent.permission.is_none());
            assert!(snapshot.agent.questions.is_empty());
        } else {
            assert_eq!(AgentStatus::Running, snapshot.agent.status);
        }
        false
    })
    .await;
}

async fn stop_managed(home: &Path) {
    let service = LocalService::resolve(home, None).unwrap();
    if let Some(connection) = service.status().await.unwrap() {
        let response = wreq::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{}/service/restart", connection.endpoint()))
            .bearer_auth(connection.token())
            .send()
            .await
            .unwrap();
        assert_eq!(wreq::StatusCode::ACCEPTED, response.status());
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), service.wait_for_exit())
        .await
        .expect("fixture should release its local service lease")
        .expect("fixture should inspect its local service lease");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_stream_json_emits_one_record_per_line_for_progress_completion_and_model_failure() {
    let primary = MockServer::start_async().await;
    let secondary = MockServer::start_async().await;
    mock_round(
        &primary,
        0,
        json!([{"type":"tool_use","id":"read","name":"read_file","input":{"path":"fixture.txt"}}]),
        "tool_use",
    );
    mock_round(
        &primary,
        1,
        json!([{"type":"text","text":"First line.\nSecond line."}]),
        "end_turn",
    );
    secondary.mock(|when, then| {
        when.method(Method::POST).path("/v1/messages");
        then.status(400)
            .header("content-type", "application/json")
            .json_body(json!({"type":"error","error":{"type":"invalid_request_error","message":"fixture model failure"}}));
    });
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("fixture.txt"), "fixture data\n").unwrap();
    let config = config_file(home.path(), primary.port(), secondary.port());
    let success = invoke(
        workspace.path(),
        home.path(),
        &config,
        &["--stream-json", "read fixture"],
    );
    let records = json_lines(&success);
    let session = records[0]["session_id"].as_str().unwrap();
    let failure = invoke(
        workspace.path(),
        home.path(),
        &config,
        &[
            "--session",
            session,
            "--connection",
            "secondary",
            "--model",
            "fixture-model",
            "--stream-json",
            "fail at the model",
        ],
    );
    stop_managed(home.path()).await;

    assert!(
        success.status.success(),
        "{}",
        String::from_utf8_lossy(&success.stderr)
    );
    assert_eq!("started", records[0]["event"]);
    let tools: Vec<_> = records
        .iter()
        .filter(|record| matches!(record["type"].as_str(), Some("tool_call" | "tool_result")))
        .collect();
    assert_eq!(2, tools.len(), "{records:?}");
    assert_eq!("tool_call", tools[0]["type"]);
    assert_eq!("fixture.txt", tools[0]["args"]["path"]);
    assert_eq!("tool_result", tools[1]["type"]);
    assert_eq!("file_content", tools[1]["structured"]["kind"]);
    assert_eq!("fixture data\n", tools[1]["structured"]["raw_text"]);
    let final_result = records.last().unwrap();
    assert_eq!("completed", final_result["event"]);
    assert_eq!("First line.\nSecond line.", final_result["response"]);

    assert_eq!(Some(1), failure.status.code());
    let failed_records = json_lines(&failure);
    assert_eq!("started", failed_records[0]["event"]);
    let final_result = failed_records.last().unwrap();
    assert_eq!("session", final_result["type"]);
    assert_eq!("failed", final_result["status"]);
    assert!(final_result["response"].is_null());
    assert!(
        final_result["error"]
            .as_str()
            .is_some_and(|error| error.contains("fixture model failure"))
    );
    assert!(String::from_utf8_lossy(&failure.stderr).contains("fixture model failure"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_persists_file_and_command_results_then_reopens_same_agent() {
    let mock = MockServer::start_async().await;
    mock_round(
        &mock,
        0,
        json!([{"type":"tool_use","id":"read","name":"read_file","input":{"path":"answer.txt"}}]),
        "tool_use",
    );
    mock_round(
        &mock,
        1,
        json!([{"type":"tool_use","id":"write","name":"write_file","input":{"path":"answer.txt","content":"after\n","brief":"update answer"}}]),
        "tool_use",
    );
    mock_round(
        &mock,
        2,
        json!([{"type":"tool_use","id":"verify","name":"run_command","input":{"program": "git", "args": ["diff", "--no-index", "--exit-code", "expected.txt", "answer.txt"],"title":"Verify actual file"}}]),
        "tool_use",
    );
    mock_round(
        &mock,
        3,
        json!([{"type":"text","text":"Verified on disk."}]),
        "end_turn",
    );
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("answer.txt"), "before\n").unwrap();
    std::fs::write(workspace.path().join("expected.txt"), "after\n").unwrap();
    let config = config_file(home.path(), mock.port(), mock.port());
    let output = invoke(
        workspace.path(),
        home.path(),
        &config,
        &[
            "--connection",
            "primary",
            "--model",
            "fixture-model",
            "--json",
            "fix answer and verify",
        ],
    );
    let value = result(&output);
    assert_eq!("completed", value["event"]);
    assert_eq!(
        "after\n",
        std::fs::read_to_string(workspace.path().join("answer.txt")).unwrap()
    );
    assert!(!workspace.path().join(".git").exists());
    let session_id = value["session_id"].as_str().unwrap();
    stop_managed(home.path()).await;
    let path =
        kuku::session::session_events_path(home.path(), workspace.path(), session_id).unwrap();
    let agents = Session::read_agents(&path).unwrap();
    assert_eq!(AgentStatus::Idle, agents[0].status);
    assert_eq!(Some("Verified on disk."), agents[0].last_output.as_deref());
    let events = kuku::event::EventStore::replay(&path).unwrap();
    assert!(events.iter().any(|event| matches!(&event.payload, kuku::event::EventPayload::ToolResult { tool_call_id, status, .. } if tool_call_id == "verify" && status == "ok")));
    let continued = mock.mock(|when, then| {
        when.method(Method::POST).path("/v1/messages").body_contains("Verified on disk.").body_contains("continue inspection").matches(|request| {
            let body: Value = serde_json::from_slice(request.body.as_deref().unwrap_or_default()).unwrap();
            body["model"] == "fixture-model"
        });
        then.status(200).body(kuku::test_support::anthropic_sse_response(json!({"id":"continue","type":"message","role":"assistant","content":[{"type":"text","text":"Same context."}],"stop_reason":"end_turn","usage":{"input_tokens":20,"output_tokens":4}})));
    });
    let next = result(&invoke(
        workspace.path(),
        home.path(),
        &config,
        &["--session", session_id, "--json", "continue inspection"],
    ));
    assert_eq!("Same context.", next["response"]);
    assert_eq!("primary", next["config"]["connection"]);
    assert_eq!("fixture-model", next["config"]["model"]);
    continued.assert_hits(1);
    let explicit_model = mock.mock(|when, then| {
        when.method(Method::POST).path("/v1/messages").body_contains("Same context.").body_contains("verify model selection").matches(|request| {
            let body: Value = serde_json::from_slice(request.body.as_deref().unwrap_or_default()).unwrap();
            body["model"] == "reopened-exact-model"
        });
        then.status(200).body(kuku::test_support::anthropic_sse_response(json!({"id":"explicit-model","type":"message","role":"assistant","content":[{"type":"text","text":"Explicit model."}],"stop_reason":"end_turn","usage":{"input_tokens":20,"output_tokens":4}})));
    });
    let overridden = result(&invoke(
        workspace.path(),
        home.path(),
        &config,
        &[
            "--session",
            session_id,
            "--connection",
            "primary",
            "--model",
            "reopened-exact-model",
            "--command-id",
            "configured-continuation",
            "--json",
            "verify model selection",
        ],
    ));
    assert_eq!("Explicit model.", overridden["response"]);
    assert_eq!("primary", overridden["config"]["connection"]);
    assert_eq!("reopened-exact-model", overridden["config"]["model"]);
    let replayed = result(&invoke(
        workspace.path(),
        home.path(),
        &config,
        &[
            "--session",
            session_id,
            "--connection",
            "primary",
            "--model",
            "reopened-exact-model",
            "--command-id",
            "configured-continuation",
            "--json",
            "verify model selection",
        ],
    ));
    assert_eq!("acknowledged", replayed["event"]);
    assert_eq!(true, replayed["replayed"]);
    assert_eq!(overridden["receipt"], replayed["receipt"]);
    assert!(replayed["response"].is_null());
    explicit_model.assert_hits(1);
    let show = Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
        .current_dir(workspace.path())
        .env("KUKU_HOME", home.path())
        .args(["show", session_id])
        .output()
        .unwrap();
    assert!(show.status.success());
    assert_eq!(
        "Explicit model.",
        String::from_utf8(show.stdout).unwrap().trim()
    );
    let events = Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
        .current_dir(workspace.path())
        .env("KUKU_HOME", home.path())
        .args([
            "events",
            session_id,
            "--limit",
            "1",
            "--agent",
            "unmatched",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(events.status.success());
    assert!(events.stdout.is_empty());
    assert!(String::from_utf8_lossy(&events.stderr).contains("next page: --before 1"));
    let listing = Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
        .current_dir(workspace.path())
        .env("KUKU_HOME", home.path())
        .args(["list", "--json"])
        .output()
        .unwrap();
    assert!(listing.status.success());
    let sessions: Vec<Value> = serde_json::from_slice(&listing.stdout).unwrap();
    assert!(
        sessions
            .iter()
            .any(|entry| entry["session_id"] == session_id)
    );

    stop_managed(home.path()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_selects_exact_connection_when_protocol_matches() {
    let primary = MockServer::start_async().await;
    let secondary = MockServer::start_async().await;
    mock_round(
        &secondary,
        0,
        json!([{"type":"text","text":"Secondary route."}]),
        "end_turn",
    );
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let config = config_file(home.path(), primary.port(), secondary.port());
    let output = result(&invoke(
        workspace.path(),
        home.path(),
        &config,
        &[
            "--connection",
            "secondary",
            "--model",
            "fixture-model",
            "--json",
            "choose named route",
        ],
    ));
    assert_eq!("Secondary route.", output["response"]);
    assert_eq!("secondary", output["config"]["connection"]);
    stop_managed(home.path()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_reopens_question_and_rejects_stale_answers_without_new_work() {
    let mock = MockServer::start_async().await;
    let question = mock.mock(|when, then| {
        when.method(Method::POST).path("/v1/messages").matches(|request| {
            tool_round(request) == 0
        });
        then.status(200).body(kuku::test_support::anthropic_sse_response(json!({
            "id":"ask","type":"message","role":"assistant","content":[{"type":"tool_use","id":"ask-color","name":"ask_user","input":{"question":"Which color?","options":["red","blue"],"required":true}}],
            "stop_reason":"tool_use","usage":{"input_tokens":5,"output_tokens":6}
        })));
    });
    mock_round(
        &mock,
        1,
        json!([{"type":"text","text":"Waiting for your choice."}]),
        "end_turn",
    );
    let independent = mock.mock(|when, then| {
        when.method(Method::POST).path("/v1/messages").body_contains("check the build")
            .matches(|request| !String::from_utf8_lossy(request.body.as_deref().unwrap_or_default()).contains("color=blue"));
        then.status(200).body(kuku::test_support::anthropic_sse_response(json!({
            "id":"independent","type":"message","role":"assistant","content":[{"type":"text","text":"Build 23."}],
            "stop_reason":"end_turn","usage":{"input_tokens":8,"output_tokens":4}
        })));
    });
    let answer = mock.mock(|when, then| {
        when.method(Method::POST).path("/v1/messages").body_contains("color=blue");
        then.status(200).body(kuku::test_support::anthropic_sse_response(json!({
            "id":"answer","type":"message","role":"assistant","content":[{"type":"text","text":"Blue recorded."}],
            "stop_reason":"end_turn","usage":{"input_tokens":8,"output_tokens":4}
        })));
    });
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let config = config_file(home.path(), mock.port(), mock.port());
    let waiting = result_with_code(
        &invoke(
            workspace.path(),
            home.path(),
            &config,
            &["--command-id", "color-input", "--json", "ask for a color"],
        ),
        3,
    );
    assert_eq!("waiting", waiting["event"]);
    let session_id = waiting["session_id"].as_str().unwrap();
    let request_id = waiting["questions"][0]["id"].as_str().unwrap();
    assert_eq!(
        waiting["questions"],
        json!([{
            "id":request_id, "agent":"main", "turn":waiting["turns"], "tool_call_id":"ask-color",
            "text":"Which color?", "options":["red","blue"], "required":true
        }])
    );
    let duplicate = result(&invoke(
        workspace.path(),
        home.path(),
        &config,
        &[
            "--session",
            session_id,
            "--command-id",
            "color-input",
            "--json",
            "ask for a color",
        ],
    ));
    assert_eq!("acknowledged", duplicate["status"]);
    assert_eq!(true, duplicate["replayed"]);
    assert_eq!(waiting["receipt"], duplicate["receipt"]);
    assert_eq!("accepted", duplicate["input_status"]);
    assert!(duplicate["questions"].is_null());

    let interrupted = result_with_code(
        &invoke(
            workspace.path(),
            home.path(),
            &config,
            &["--session", session_id, "--json", "check the build"],
        ),
        3,
    );
    assert_eq!(waiting["questions"], interrupted["questions"]);
    assert_eq!(waiting["turns"], interrupted["turns"]);
    assert!(interrupted["receipt"]["command_id"].is_string());
    independent.assert_hits(1);
    let reply = |command_id: &str| {
        Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
            .current_dir(workspace.path())
            .env("KUKU_HOME", home.path())
            .args(["reply", session_id, request_id, "--config"])
            .arg(&config)
            .args(["--answer", "color=blue", "--command-id", command_id])
            .output()
            .unwrap()
    };
    let first = result(&reply("reply-color"));
    assert_eq!("Blue recorded.", first["last_output"]);
    assert_eq!(waiting["turns"], first["turn"]);
    assert_eq!("idle", first["status"]);
    let retry = result(&reply("reply-color"));
    assert_eq!("acknowledged", retry["event"]);
    assert_eq!(first["usage"], retry["state"]["usage"]);
    assert!(!reply("stale-new-command").status.success());
    question.assert_hits(1);
    answer.assert_hits(1);
    stop_managed(home.path()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn optional_question_does_not_set_a_waiting_exit_status() {
    let mock = MockServer::start_async().await;
    mock_round(
        &mock,
        0,
        json!([{
            "type":"tool_use","id":"ask","name":"ask_user",
            "input":{"question":"Language next time?", "options":["en","fr"], "required":false}
        }]),
        "tool_use",
    );
    mock_round(
        &mock,
        1,
        json!([{"type":"text","text":"Build 132."}]),
        "end_turn",
    );
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let config = config_file(home.path(), mock.port(), mock.port());
    let output = invoke(
        workspace.path(),
        home.path(),
        &config,
        &["--stream-json", "report the build"],
    );
    assert!(output.status.success(), "{output:?}");
    let records = json_lines(&output);
    let delivered = records.last().unwrap();
    assert_eq!("completed", delivered["event"]);
    assert_eq!("Build 132.", delivered["response"]);
    let question = &delivered["questions"][0];
    assert_eq!(false, question["required"]);
    let result = records.iter().find(|r| r["type"] == "tool_result").unwrap();
    let receipt: Value = serde_json::from_str(result["output"].as_str().unwrap()).unwrap();
    assert_eq!(receipt["id"], question["id"]);
    assert_eq!(receipt["status"], "pending");
    assert_eq!(receipt["required"], false);
    let mut structured = question.clone();
    structured["status"] = json!("pending");
    assert_eq!(result["structured"], structured);
    stop_managed(home.path()).await;
}

fn mock_delegated_question(primary: &MockServer, secondary: &MockServer) {
    mock_round(
        primary,
        0,
        json!([{
            "type":"tool_use","id":"delegate-worker","name":"delegate",
            "input":{"name":"worker","connection":"secondary","model":"fixture-model","task":"confirm the color"}
        }]),
        "tool_use",
    );
    mock_round(
        primary,
        1,
        json!([{"type":"text","text":"Checking."}]),
        "end_turn",
    );
    mock_round(
        secondary,
        0,
        json!([{
            "type":"tool_use","id":"ask","name":"ask_user","input":{"question":"Which color?","options":["red","blue"],"required":true}
        }]),
        "tool_use",
    );
    mock_round(
        secondary,
        1,
        json!([{"type":"text","text":"Waiting for your choice."}]),
        "end_turn",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_reports_the_question_blocking_a_delegated_task() {
    let primary = MockServer::start_async().await;
    let secondary = MockServer::start_async().await;
    mock_delegated_question(&primary, &secondary);
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let config = config_file(home.path(), primary.port(), secondary.port());
    let waiting = result_with_code(
        &invoke(
            workspace.path(),
            home.path(),
            &config,
            &["--json", "delegate color selection"],
        ),
        3,
    );
    assert_eq!("waiting", waiting["event"]);
    assert_eq!("worker", waiting["questions"][0]["agent"]);
    assert_eq!(true, waiting["questions"][0]["required"]);
    assert_eq!("Which color?", waiting["questions"][0]["text"]);
    // Answer the worker directly. The original CLI has exited, so only the
    // runtime can resume the parent and finish the delegated task.
    mock_round(
        &secondary,
        usize::MAX,
        json!([{"type":"text","text":"Blue confirmed."}]),
        "end_turn",
    );
    mock_round(
        &primary,
        usize::MAX,
        json!([{"type":"text","text":"Color recorded."}]),
        "end_turn",
    );
    let id = waiting["session_id"].as_str().unwrap();
    let reply = result(
        &Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
            .current_dir(workspace.path())
            .env("KUKU_HOME", home.path())
            .args([
                "reply",
                id,
                waiting["questions"][0]["id"].as_str().unwrap(),
                "--config",
            ])
            .arg(&config)
            .args(["--agent", "worker", "--answer", "blue"])
            .output()
            .unwrap(),
    );
    assert_eq!("Blue confirmed.", reply["last_output"]);
    expect_main_output(
        home.path(),
        &config,
        workspace.path(),
        id,
        "Color recorded.",
    )
    .await;
    stop_managed(home.path()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_reports_a_queued_delegation_without_exposing_an_earlier_workers_question() {
    check_queued_delegation(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_reports_a_queued_delegation_when_a_later_result_arrives_first() {
    check_queued_delegation(true).await;
}

async fn check_queued_delegation(out_of_order: bool) {
    let primary = MockServer::start_async().await;
    let secondary = MockServer::start_async().await;
    let tasks = [
        ("caller", "main", "assign another task"),
        ("later", "caller", "queue behind the first caller"),
    ];
    let respond = |prompt: &str, round, block: Value| {
        let stop_reason = if block["type"] == "text" {
            "end_turn"
        } else {
            "tool_use"
        };
        mock_round_matching(
            &primary,
            round,
            Some(prompt),
            json!([block]),
            stop_reason,
            std::time::Duration::ZERO,
        );
    };
    for (_, target, prompt) in tasks {
        respond(
            prompt,
            0,
            json!({
                "type":"tool_use","id":"queue","name":"delegate",
                "input":{"to":target,"task":"review the plan"}
            }),
        );
    }
    if out_of_order {
        // Dispatch in separate Steps so the worker's request is always first.
        respond(
            "delegate color selection",
            1,
            json!({
                "type":"tool_use","id":"delegate-peer","name":"delegate",
                "input":{"name":"peer","task":"private peer task"}
            }),
        );
        respond(
            "private peer task",
            0,
            json!({"type":"text","text":"Private peer answer."}),
        );
        mock_round(
            &primary,
            2,
            json!([{"type":"text","text":"Checking both."}]),
            "end_turn",
        );
    }
    mock_delegated_question(&primary, &secondary);
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let config = config_file(home.path(), primary.port(), secondary.port());
    let previous = result_with_code(
        &invoke(
            workspace.path(),
            home.path(),
            &config,
            &["--json", "delegate color selection"],
        ),
        3,
    );
    assert_eq!("worker", previous["questions"][0]["agent"]);
    let id = previous["session_id"].as_str().unwrap();
    if out_of_order {
        wait_for_main(home.path(), &config, workspace.path(), id, |view| {
            let arrived = view.pending.iter().any(|entry| {
                matches!(&entry.input.source,
                kuku_client::InputSource::Result { agent, .. } if agent == "peer")
            });
            if arrived && view.agent.status == AgentStatus::Waiting {
                let awaited = view.agent.waiting_for_delegation.as_ref().unwrap();
                assert_eq!("worker", view.agent.pending_delegations[awaited]);
                assert_eq!(2, view.agent.pending_delegations.len());
                return true;
            }
            false
        })
        .await;
    }
    let reports = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let mut reports = Vec::new();
        for (sender, target, prompt) in tasks {
            let mut command =
                tokio::process::Command::from(run_cli(workspace.path(), home.path(), &config));
            let output = command
                .args(["--session", id, "--agent", sender, "--json", prompt])
                .kill_on_drop(true)
                .output()
                .await
                .unwrap();
            reports.push((target, output));
        }
        reports
    })
    .await;
    stop_managed(home.path()).await;
    for (target, output) in reports.expect("new callers must not wait for the earlier answer") {
        let waiting = result_with_code(&output, 3);
        assert_eq!("waiting", waiting["status"]);
        assert_eq!("accepted", waiting["input_status"]);
        assert!(
            waiting["waiting_reason"]
                .as_str()
                .unwrap()
                .contains(&format!("'{target}' is queued"))
        );
        assert_eq!(json!([]), waiting["questions"]);
        assert!(waiting["permission"].is_null());
        assert!(!waiting.to_string().contains("Which color?"));
        assert!(!waiting.to_string().contains("Private peer answer."));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_delegation_returns_the_answer_after_the_worker_result() {
    let primary = MockServer::start_async().await;
    let secondary = MockServer::start_async().await;
    primary.mock(|when, then| {
        when.method(Method::POST)
            .path("/v1/messages")
            .body_contains("Worker completed.");
        then.status(200)
            .header("content-type", "text/event-stream")
            .body(kuku::test_support::anthropic_sse_response(json!({
                "id":"msg_verified","type":"message","role":"assistant",
                "content":[{"type":"text","text":"Proof file confirmed."}],"stop_reason":"end_turn",
                "usage":{"input_tokens":10,"output_tokens":5}
            })));
    });
    mock_round(
        &primary,
        0,
        json!([
            {"type":"tool_use","id":"delegate-worker","name":"delegate","input":{"name":"worker","connection":"secondary","model":"fixture-model","task":"write delegated-proof.txt with delegated\n"}}
        ]),
        "tool_use",
    );
    mock_round(
        &primary,
        1,
        json!([{"type":"text","text":"Delegated."}]),
        "end_turn",
    );
    mock_round_delayed(
        &secondary,
        0,
        json!([
            {"type":"tool_use","id":"write-delegated","name":"write_file","input":{"path":"delegated-proof.txt","content":"delegated\n","brief":"write delegated proof"}}
        ]),
        "tool_use",
        std::time::Duration::from_millis(150),
    );
    mock_round(
        &secondary,
        1,
        json!([{"type":"text","text":"Worker completed."}]),
        "end_turn",
    );
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let config = config_file(home.path(), primary.port(), secondary.port());
    let completed = result(&invoke(
        workspace.path(),
        home.path(),
        &config,
        &["--json", "delegate file creation"],
    ));
    assert_eq!("Proof file confirmed.", completed["response"]);
    assert_eq!(
        "delegated\n",
        std::fs::read_to_string(workspace.path().join("delegated-proof.txt")).unwrap()
    );
    stop_managed(home.path()).await;
    let path = kuku::session::session_events_path(
        home.path(),
        workspace.path(),
        completed["session_id"].as_str().unwrap(),
    )
    .unwrap();
    let worker = Session::read_agents(&path)
        .unwrap()
        .into_iter()
        .find(|agent| agent.address == "worker")
        .unwrap();
    assert_eq!(AgentStatus::Idle, worker.status);
    assert_eq!(Some("Worker completed."), worker.last_output.as_deref());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_disconnect_keeps_server_work_running_and_replay_does_not_restart_it() {
    let mock = MockServer::start_async().await;
    let model = mock.mock(|when, then| {
        when.method(Method::POST).path("/v1/messages");
        then.status(200).delay(std::time::Duration::from_secs(3)).body(kuku::test_support::anthropic_sse_response(json!({
            "id":"detached","type":"message","role":"assistant","content":[{"type":"text","text":"Completed after disconnect."}],
            "stop_reason":"end_turn","usage":{"input_tokens":5,"output_tokens":6}
        })));
    });
    let workspace = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let config_path = config_file(home.path(), mock.port(), mock.port());
    let config = kuku::config::load_config(&config_path)
        .unwrap()
        .resolve()
        .unwrap();
    let mut options = kuku::SessionOptions::new(workspace.path(), home.path(), config);
    options.session_id = Some("retry-interrupted".into());
    let seed = Session::open(options.clone()).await.unwrap();
    seed.create_agent("create-main", "main", kuku::AgentConfig::default())
        .unwrap();
    seed.close().await.unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
        .current_dir(workspace.path())
        .env("KUKU_HOME", home.path())
        .args(["run", "--config"])
        .arg(&config_path)
        .args([
            "--session",
            "retry-interrupted",
            "--command-id",
            "interrupted-input",
            "--json",
            "original interrupted work",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while model.hits_async().await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("CLI should durably accept input before beginning its model request");
    child.kill().unwrap();
    child.wait().unwrap();
    let acknowledged = result(&invoke(
        workspace.path(),
        home.path(),
        &config_path,
        &[
            "--session",
            "retry-interrupted",
            "--command-id",
            "interrupted-input",
            "--json",
            "original interrupted work",
        ],
    ));
    assert_eq!("acknowledged", acknowledged["event"]);
    assert_eq!(true, acknowledged["replayed"]);
    expect_main_output(
        home.path(),
        &config_path,
        workspace.path(),
        "retry-interrupted",
        "Completed after disconnect.",
    )
    .await;
    model.assert_hits(1);
    let continued = result(&invoke(
        workspace.path(),
        home.path(),
        &config_path,
        &[
            "--session",
            "retry-interrupted",
            "--command-id",
            "authorized-continuation",
            "--json",
            "explicitly send a new input",
        ],
    ));
    assert_eq!("completed", continued["event"]);
    assert_eq!("idle", continued["agent_status"]);
    model.assert_hits(2);
    stop_managed(home.path()).await;
}

#[test]
fn remote_events_continue_across_filtered_pages_in_both_directions() {
    let server = MockServer::start();
    let workspace = tempfile::tempdir().unwrap();
    server.mock(|when, then| {
        when.method(Method::GET).path("/workspaces/resolve");
        then.json_body(json!({"workspace":workspace.path()}));
    });
    for (cursor, start) in [("after", "1"), ("before", "100")] {
        server.mock(|when, then| {
            when.method(Method::GET)
                .path("/sessions/a/events")
                .query_param("agent", "reviewer")
                .query_param(cursor, start);
            then.json_body(json!({"events":[],"next_after":49,"next_before":51}));
        });
        server.mock(|when, then| {
            when.method(Method::GET)
                .path("/sessions/a/events")
                .query_param("agent", "reviewer")
                .query_param(cursor, if cursor == "after" { "49" } else { "51" });
            then.json_body(
                json!({"next_after":50,"next_before":50,"events":[{"id":50,"payload":{
                    "ts":"2026-06-09T00:00:00Z","kind":"permission.allow","turn":10,
                    "tool_call_id":"change","tool":"write_file","source":"host"
                }}]}),
            );
        });
        let output = Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
            .env("KUKU_HOME", workspace.path())
            .arg("--workspace")
            .arg(workspace.path())
            .args([
                "--remote",
                &server.base_url(),
                "--token",
                "fixture",
                "events",
                "a",
                "--agent",
                "reviewer",
                "--json",
                "--limit",
                "1",
                &format!("--{cursor}"),
                start,
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(json_lines(&output)[0]["id"], 50);
    }
}

#[test]
fn events_inspect_a_copied_file_without_a_service() {
    let home = tempfile::tempdir().unwrap();
    let journal = home.path().join("copied-session");
    let rows = (1..=100)
        .map(|id| {
            let kind = if id % 2 == 0 {
                "runtime.match"
            } else {
                "runtime.no_match"
            };
            format!(
                "{}\n",
                json!({"id":id,"kind":kind,"text":format!("INPUT {id}")})
            )
        })
        .collect::<String>();
    std::fs::write(&journal, rows).unwrap();
    let inspect = |flags: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
            .current_dir(home.path())
            .arg("events")
            .arg("--file")
            .arg(&journal)
            .arg("--json")
            .args(flags)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let ids = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| {
                serde_json::from_str::<Value>(line).unwrap()["id"]
                    .as_u64()
                    .unwrap()
            })
            .collect::<Vec<_>>();
        (ids, String::from_utf8(output.stderr).unwrap())
    };
    assert_eq!(inspect(&["--limit", "2"]).0, [100, 99]);
    assert_eq!(
        inspect(&["--before", "100", "--kind", "runtime.match", "--limit", "2"]).0,
        [98, 96]
    );
    assert_eq!(inspect(&["--after", "97", "--limit", "2"]).0, [98, 99]);
    assert_eq!(inspect(&["--search", "input 11"]).0, [11]);
    let (ids, stderr) = inspect(&["--all", "--after", "97"]);
    assert_eq!(ids, [98, 99, 100]);
    assert!(stderr.is_empty());
    let input = json!({"id":1,"kind":"runtime.operation","record":{
        "operation":"input_delivered","input":{"target":"reviewer","command_id":"review"}
    }});
    let admission = json!({"id":2,"kind":"runtime.operation","record":{
        "operation":"inputs_accepted","address":"reviewer","receipt_ids":[1],"message_indices":[0]
    }});
    let deny = json!({"id":3,"ts":"2026-06-09T00:00:00Z","kind":"permission.deny",
        "turn":2,"tool_call_id":"change","tool":"write_file","reason":"rejected","source":"host"});
    std::fs::write(&journal, format!("{input}\n{admission}\n{deny}\n")).unwrap();
    for agent in ["main", "reviewer"] {
        let expected = if agent == "main" { vec![] } else { vec![3] };
        assert_eq!(inspect(&["--agent", agent, "--after", "2"]).0, expected);
        assert_eq!(
            inspect(&["--agent", agent, "--kind", "permission.deny"]).0,
            expected
        );
    }
    assert!(!home.path().join("copied-session.lock").exists());
}
