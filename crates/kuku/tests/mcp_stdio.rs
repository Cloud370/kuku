//! Exercise the public Session entry point against a local, strict stdio server.

mod common;

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::{sleep, timeout};

use kuku::event::{EventPayload, ModelStopReason};
use kuku::mcp::StdioServer;
use kuku::permission::PermissionMode;
use kuku::{
    AdapterFuture, AgentConfig, AgentStatus, Input, InputOutcome, ModelAdapter, ModelEvent,
    ModelRequest, ModelStream, Session, SessionOptions, ToolAccess,
};

const TOOL: &str = "mcp__repo__Second.echo";
const SECRET: &str = "test argv & secret";

fn server(root: &Path, mode: &str) -> StdioServer {
    named_server(root, "repo", mode)
}

fn named_server(root: &Path, key: &str, mode: &str) -> StdioServer {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/mcp_stdio/server.py");
    let python = if cfg!(windows) { "python" } else { "python3" };
    StdioServer::new(
        key,
        "team-a",
        python,
        ["-I", "-u", script, mode, SECRET],
        root,
    )
    .env("MCP_FIXTURE", "test-env-secret")
}

async fn marker(root: &Path, name: &str) {
    let path = root.join(name);
    timeout(common::SESSION_EVENT_TIMEOUT, async {
        while !path.exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing fixture marker {name}"));
}

#[tokio::test]
async fn discovery_binds_the_launch_target_and_rejects_incomplete_catalogs() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let tools = server(root, "normal").connect().await.unwrap();
    let specs = tools.tools();
    assert_eq!(specs.len(), 2);
    assert_eq!(specs[0].name, "mcp__repo__first");
    let spec = &specs[1];
    assert_eq!(spec.name, TOOL);
    assert!(spec.deferred && spec.scriptable);
    assert_eq!(spec.access, ToolAccess::Execute);
    assert_eq!(spec.input_schema["required"], json!(["operation"]));
    let binding = spec.binding.as_ref().unwrap();
    assert_eq!(binding.server, "repo");
    assert_eq!(binding.tool, "Second.echo");
    assert!(binding.scope.starts_with("team-a#"));
    let exposed = format!("{tools:?} {}", serde_json::to_string(&spec).unwrap());
    for secret in [SECRET, "test-env-secret", "server.py"] {
        assert!(!exposed.contains(secret));
    }
    drop(tools);
    marker(root, "closed").await;

    for mode in ["normal", "alternate"] {
        fs::remove_file(root.join("closed")).unwrap();
        let tools = server(root, mode).connect().await.unwrap();
        assert_eq!(mode == "normal", spec.binding == tools.tools()[1].binding);
        drop(tools);
        marker(root, "closed").await;
    }
    for (mode, reason) in [
        ("version", "2025-11-25"),
        ("cycle", "cursor"),
        ("duplicate", "duplicate"),
        ("oversized", "oversized"),
    ] {
        let error = server(root, mode).connect().await.unwrap_err().to_string();
        assert!(error.contains(reason), "{mode}: {error}");
        assert!(!error.contains(SECRET));
    }
    assert!(!root.join("calls").exists());
}

#[tokio::test]
async fn idle_pings_do_not_exhaust_the_in_flight_reply_limit() {
    let root = tempfile::tempdir().unwrap();
    let tools = server(root.path(), "idle").connect().await.unwrap();
    marker(root.path(), "alive").await;
    assert_eq!(tools.tools().len(), 2);
    drop(tools);
    marker(root.path(), "closed").await;
}

#[tokio::test]
async fn an_exited_server_retires_its_catalog_even_when_a_descendant_holds_stdout() {
    for mode in ["idle-exit", "refresh-exit"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let tools = server(root, mode).connect().await.unwrap();
        assert_eq!(tools.tools().len(), 2);
        fs::write(root.join("exit"), "").unwrap();
        marker(root, "exiting").await;
        timeout(Duration::from_secs(5), async {
            while !tools.tools().is_empty() {
                sleep(Duration::from_millis(10)).await;
            }
            #[cfg(target_os = "linux")]
            {
                let pids = fs::read_to_string(root.join("pids")).unwrap();
                let (leader, child) = pids.split_once(' ').unwrap();
                while Path::new(&format!("/proc/{leader}")).exists()
                    || fs::read_to_string(format!("/proc/{child}/stat"))
                        .is_ok_and(|stat| !stat.contains(") Z "))
                {
                    sleep(Duration::from_millis(10)).await;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{mode} did not retire and clean up the server"));
        assert!(!root.join("calls").exists());
    }
}

#[derive(Debug)]
struct Model(Vec<(&'static str, &'static str, Value)>);

impl ModelAdapter for Model {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let mut events = vec![ModelEvent::StreamStart {
                request_id: request.request_id,
            }];
            let reason = if self.0.is_empty()
                || request.body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|m| m["role"] == "tool")
            {
                events.push(ModelEvent::TextDelta {
                    text: "done".into(),
                });
                ModelStopReason::EndTurn
            } else {
                for (index, (id, name, arguments)) in (0..).zip(&self.0) {
                    events.extend([
                        ModelEvent::ToolCallStart {
                            index,
                            id: (*id).into(),
                            name: (*name).into(),
                        },
                        ModelEvent::ToolCallArgDelta {
                            index,
                            // A string supplies the original wire JSON, before
                            // Value can round an out-of-range integer.
                            fragment: match arguments {
                                Value::String(raw) => raw.clone(),
                                value => value.to_string(),
                            },
                        },
                        ModelEvent::ToolCallStop { index },
                    ]);
                }
                ModelStopReason::ToolUse
            };
            events.extend([ModelEvent::StopReason { reason }, ModelEvent::StreamEnd]);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

async fn start(root: &Path, server: StdioServer, operations: &'static [&'static str]) -> Session {
    let calls = operations
        .iter()
        .map(|&op| {
            (
                op,
                "call_tool",
                json!({"name":TOOL, "arguments":{"operation":op}}),
            )
        })
        .collect();
    start_model(root, server, Model(calls), &[TOOL]).await
}

fn model_options(root: &Path, model: Model) -> SessionOptions {
    let mut config = common::test_config();
    common::set_test_model(&mut config, "openai", "fixture").think = kuku::config::ThinkLevel::Off;
    let mut options = SessionOptions::new(root, root.join("data"), config);
    options.model_adapter = Some(Arc::new(model));
    options
}

async fn options(root: &Path, server: StdioServer, model: Model) -> SessionOptions {
    let mut options = model_options(root, model);
    options.mcp_servers.push(server.connect().await.unwrap());
    options
}

async fn start_model(root: &Path, server: StdioServer, model: Model, tools: &[&str]) -> Session {
    start_options(options(root, server, model).await, tools).await
}

async fn start_options(mut options: SessionOptions, tools: &[&str]) -> Session {
    options.limits.max_requests_per_open = Some(2);
    let session = Session::open(options).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(tools.iter().map(|&name| name.to_owned()).collect()),
                no_skills: true,
                no_agents: true,
                ..Default::default()
            },
        )
        .unwrap();
    session
        .send(Input::new("input", "main", "run the tools"))
        .unwrap();
    session
}

fn result(session: &Session, id: &str, expected: &str) -> (String, Value) {
    let mut results = session
        .events(0, 256)
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::ToolResult {
                tool_call_id,
                status,
                model_content,
                structured,
                ..
            } if tool_call_id == id => {
                assert_eq!(status, expected, "{id}: {model_content}");
                Some((model_content, structured.unwrap()))
            }
            _ => None,
        });
    let result = results
        .next()
        .unwrap_or_else(|| panic!("missing result for {id}"));
    assert!(results.next().is_none());
    result
}

fn retained(session: &Session, reference: &Value) -> String {
    let reference: kuku::OutputReference = serde_json::from_value(reference.clone()).unwrap();
    let chunk = session
        .read_agent_output(
            "main",
            &reference.id,
            &kuku::OutputRead {
                offset: reference.offset,
                limit: reference.bytes.try_into().unwrap(),
            },
        )
        .unwrap();
    assert_eq!(chunk.next_offset, reference.offset + reference.bytes);
    chunk
        .segments
        .iter()
        .map(|part| part.text.as_str())
        .collect()
}

#[test]
fn multi_frame_results_finish_and_close_with_a_single_blocking_thread() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let code = r#"
            const reply = await tools['mcp__repo__Second.echo']({operation:"multi-frame"});
            return [reply.capture_complete, "data" in reply, reply.output_ref];
        "#;
        let model = Model(vec![
            (
                "direct",
                "call_tool",
                json!({"name":TOOL,"arguments":{"operation":"multi-frame"}}),
            ),
            ("script", "run_js", json!({"code":code})),
        ]);
        let mut options = options(root, server(root, "normal"), model).await;
        options.limits.workspace_script.host_bytes = 8192;
        let session = start_options(options, &[TOOL, "run_js", "read_output"]).await;
        let done = timeout(Duration::from_secs(10), session.wait_for_agent("main"))
            .await
            .expect("MCP output blocked the only file I/O worker")
            .unwrap();
        assert_eq!(done.status, AgentStatus::Idle);
        let (_, direct) = result(&session, "direct", "ok");
        let (_, script) = result(&session, "script", "ok");
        let payload = json!({"payload":"x".repeat(40000)}).to_string();
        assert_eq!(direct["capture_complete"], true);
        assert_eq!(retained(&session, &direct["output_ref"]), payload);
        let receipt = &script["actions"][0]["result"];
        assert_eq!(receipt["capture_complete"], true);
        assert_eq!(script["value"], json!([true, false, receipt["output_ref"]]));
        assert_eq!(retained(&session, &receipt["output_ref"]), payload);
        timeout(Duration::from_secs(5), session.close())
            .await
            .unwrap()
            .unwrap();
        drop(session);
        marker(root, "closed").await;
    });
}

#[tokio::test]
async fn non_text_blocks_do_not_hide_structured_results() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let model = Model(vec![
        (
            "direct",
            "call_tool",
            json!({"name":TOOL,"arguments":{"operation":"resource"}}),
        ),
        (
            "script",
            "run_js",
            json!({"code":r#"
            return (await tools["mcp__repo__Second.echo"]({operation:"resource"})).data;
        "#}),
        ),
    ]);
    let session = start_model(root, server(root, "normal"), model, &[TOOL, "run_js"]).await;
    session.wait_for_agent("main").await.unwrap();
    let (content, facts) = result(&session, "direct", "ok");
    assert_eq!(facts["capture_complete"], true);
    assert_eq!(facts["data"], json!({"ticket":42}));
    assert_eq!(result(&session, "script", "ok").1["value"], facts["data"]);
    let saved = retained(&session, &facts["output_ref"]);
    assert!(content.starts_with(&saved));
    assert!(saved.contains("non-text content omitted"));
    assert!(saved.contains(r#"{"ticket":42}"#), "{saved}");
    session.close().await.unwrap();
}

fn raw_echo_arguments(input: &str) -> String {
    format!(r#"{{"name":"{TOOL}","arguments":{{"operation":"argument-echo","input":{input}}}}}"#)
}

const LONG_ID: &str = "123456789012345678901234567890";
const VALID_INPUT: &str = concat!(
    r#"{"ids":[-9223372036854775808,18446744073709551615],"#,
    r#""quoted":"123456789012345678901234567890","fraction":0.125,"#,
    r#""scale":100000000000000000000000000000e-30}"#,
);

#[tokio::test]
async fn integer_arguments_preserve_boundaries_and_allow_strings_and_floats() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let model = Model(vec![(
        "probe",
        "call_tool",
        raw_echo_arguments(VALID_INPUT).into(),
    )]);
    let session = start_model(root, server(root, "normal"), model, &[TOOL]).await;
    assert_preserved_integer_arguments(&session).await;
    session.close().await.unwrap();
}

async fn assert_preserved_integer_arguments(session: &Session) {
    let done = session.wait_for_agent("main").await.unwrap();
    assert_eq!(done.status, AgentStatus::Idle, "{:?}", done.last_error);
    let (_, facts) = result(session, "probe", "ok");
    let received = &facts["data"]["input"];
    assert_eq!(received["ids"], json!([i64::MIN, u64::MAX]));
    assert_eq!(received["quoted"], LONG_ID);
    assert_eq!(received["fraction"], 0.125);
    assert!((received["scale"].as_f64().unwrap() - 0.1).abs() < f64::EPSILON);
}

#[tokio::test]
async fn out_of_range_integer_arguments_regenerate_without_dispatching_the_batch() {
    for digits in [LONG_ID, "18446744073709551616", "-9223372036854775809"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let model = Model(vec![
            (
                "sibling",
                "call_tool",
                json!({"name":TOOL,"arguments":{"operation":"echo"}}),
            ),
            ("probe", "call_tool", raw_echo_arguments(digits).into()),
        ]);
        let session = start_model(root, server(root, "normal"), model, &[TOOL]).await;
        assert_rejected_integer_batch(&session, root, digits).await;
        session.close().await.unwrap();
    }
}

async fn assert_rejected_integer_batch(session: &Session, root: &Path, digits: &str) {
    let done = session.wait_for_agent("main").await.unwrap();
    assert_eq!(done.status, AgentStatus::Interrupted);
    assert_eq!(done.usage.model_requests, 2);
    let error = done.last_error.unwrap();
    assert!(
        error.contains("integer") && error.contains("quote the original digits"),
        "{error}"
    );
    assert!(!error.contains(digits));
    let mut rejected = 0;
    let mut retries = 0;
    for event in session.events(0, 128).unwrap() {
        match event.payload {
            EventPayload::Unknown(v) if v["kind"] == "runtime.tool_arguments_rejected" => {
                rejected += 1;
                assert_eq!(v["tool_index"], 1);
                assert_eq!(v["problem"]["reason"], "integer_out_of_range");
                assert!(!v.to_string().contains(digits));
            }
            EventPayload::Unknown(v) if v["recovery"] == "regenerate_tool_arguments" => {
                retries += 1
            }
            EventPayload::ToolCall { .. } => panic!("the rejected batch was admitted"),
            _ => {}
        }
    }
    assert_eq!((rejected, retries), (2, 1));
    assert!(!root.join("calls").exists());
}

#[cfg(feature = "test_support")]
fn anthropic_tool_batch(raw: &str, inline: bool) -> String {
    let mut sse =
        String::from("data: {\"type\":\"message_start\",\"message\":{\"id\":\"batch\"}}\n\n");
    let sibling = json!({"name":TOOL,"arguments":{"operation":"echo"}}).to_string();
    for (index, (id, args)) in [("sibling", sibling.as_str()), ("probe", raw)]
        .into_iter()
        .enumerate()
    {
        // Insert the literal directly so no Value conversion happens in the fixture.
        let input = if inline { args } else { "{}" };
        sse += &format!(
            "event: content_block_start\ndata: {{\"index\":{index},\"content_block\":{{\"type\":\"tool_use\",\"id\":\"{id}\",\"name\":\"call_tool\",\"input\":{input}}}}}\n\n"
        );
        if !inline {
            let delta =
                json!({"index":index,"delta":{"type":"input_json_delta","partial_json":args}});
            sse += &format!("event: content_block_delta\ndata: {delta}\n\n");
        }
        sse += &format!("event: content_block_stop\ndata: {{\"index\":{index}}}\n\n");
    }
    sse + "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"tool_use\"}}\n\nevent: message_stop\ndata: {}\n\n"
}

#[cfg(feature = "test_support")]
#[tokio::test]
async fn anthropic_initial_and_streamed_arguments_share_integer_validation_before_mcp_dispatch() {
    use httpmock::prelude::{MockServer, POST};

    let provider = MockServer::start_async().await;
    let mut config = common::test_config();
    config.providers.get_mut("anthropic").unwrap().base_url = provider.base_url();
    let _done = provider
        .mock_async(|when, then| {
            when.method(POST)
                .path("/v1/messages")
                .body_contains(r#""tool_use_id":"probe""#);
            then.status(200).body(common::anthropic_sse_response(json!({
                "content":[{"type":"text","text":"done"}]
            })));
        })
        .await;
    for inline in [false, true] {
        for input in [LONG_ID, VALID_INPUT] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let batch = anthropic_tool_batch(&raw_echo_arguments(input), inline);
            let reply = provider
                .mock_async(|when, then| {
                    when.method(POST).path("/v1/messages");
                    then.status(200).body(batch);
                })
                .await;
            let mut options = SessionOptions::new(root, root.join("data"), config.clone());
            options
                .mcp_servers
                .push(server(root, "normal").connect().await.unwrap());
            let session = start_options(options, &[TOOL]).await;
            if input == VALID_INPUT {
                assert_preserved_integer_arguments(&session).await;
            } else {
                assert_rejected_integer_batch(&session, root, input).await;
            }
            session.close().await.unwrap();
            reply.delete_async().await;
        }
    }
}

#[tokio::test]
async fn integer_results_keep_exact_digits_or_fail_explicitly_in_both_views() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut calls = ["safe", "limits", "overflow", "underflow", "long"]
        .map(|op| {
            (
                op,
                "call_tool",
                json!({"name":TOOL,"arguments":{"operation":op}}),
            )
        })
        .to_vec();
    calls.push(("script", "run_js", json!({"code":r#"
        const call = tools["mcp__repo__Second.echo"];
        const safe = await call({operation:"safe"});
        const max = await call({operation:"limits"});
        const saved = await (await tools.read_output({id:max.output_ref.id})).text();
        const errors = [];
        for (const operation of ["overflow", "underflow", "long"]) {
            const bad = await call({operation}).catch(error => error);
            errors.push([bad.status, bad.message?.includes("integer")]);
        }
        return [safe.data.id, safe.data.quoted, "data" in max, max.hint.includes("safe integer"), saved, errors];
    "#})));
    let session = start_model(
        root,
        server(root, "normal"),
        Model(calls),
        &[TOOL, "run_js", "read_output"],
    )
    .await;
    session.wait_for_agent("main").await.unwrap();
    let safe = 9_007_199_254_740_991_u64;
    let quoted = r#""123456789012345678901234567890""#;
    let (_, facts) = result(&session, "safe", "ok");
    assert_eq!(facts["data"]["id"], safe);
    assert_eq!(facts["data"]["quoted"], quoted);
    let limits = json!({"ids":[i64::MIN, u64::MAX]});
    let (content, facts) = result(&session, "limits", "ok");
    assert_eq!(facts["data"], limits);
    assert_eq!(facts["capture_complete"], true);
    assert!(content.starts_with(&limits.to_string()));
    assert_eq!(retained(&session, &facts["output_ref"]), limits.to_string());
    for op in ["overflow", "underflow", "long"] {
        let (content, facts) = result(&session, op, "error");
        assert!(content.contains("integer"), "{content}");
        assert!(facts["data"].is_null());
    }
    assert_eq!(
        result(&session, "script", "ok").1["value"],
        json!([
            safe,
            quoted,
            false,
            true,
            limits.to_string(),
            [["error", true], ["error", true], ["error", true]]
        ])
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn session_preserves_text_structured_content_and_remote_errors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let operations: &[&str] = &[
        "echo",
        "tool-error",
        "rpc-error",
        "structured",
        "structured-large",
    ];
    let session = start(root, server(root, "normal"), operations).await;
    assert_eq!(
        session.wait_for_agent("main").await.unwrap().status,
        AgentStatus::Idle
    );
    for (op, status) in [
        ("echo", "ok"),
        ("tool-error", "error"),
        ("structured", "ok"),
    ] {
        let (content, facts) = result(&session, op, status);
        assert_eq!(facts["binding"]["tool"], "Second.echo");
        assert_eq!(facts["data"], json!({"operation":op}));
        if op == "structured" {
            let json = r#"{"operation":"structured"}"#;
            assert!(content.starts_with(json));
            assert_eq!(facts["output_ref"]["bytes"], json.len());
        } else {
            let original = if status == "error" {
                content
                    .strip_prefix("Host tool status=error. Verify effects before retrying.\n")
                    .expect("the model sees the host failure before the original MCP text")
            } else {
                content.as_str()
            };
            assert!(original.starts_with("first line\nsecond line"));
        }
    }
    let (content, facts) = result(&session, "structured-large", "ok");
    let payload = json!({"payload":"x".repeat(6000)}).to_string();
    assert!(content.starts_with(&payload));
    assert_eq!(facts["output_ref"]["offset"], 0);
    assert_eq!(facts["output_ref"]["bytes"], payload.len());
    assert_eq!(facts["capture_complete"], true);
    assert!(facts["data"].is_null());
    assert!(result(&session, "rpc-error", "error").0.contains("-32602"));
    assert!(!format!("{:?}", session.events(0, 256).unwrap()).contains(SECRET));
    assert_eq!(
        fs::read_to_string(root.join("calls"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        operations
    );
    session.close().await.unwrap();
    drop(session);
    marker(root, "closed").await;
}

#[tokio::test]
async fn quickjs_discovers_and_calls_the_exact_stdio_tool_in_one_script() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let code = r#"
        const found = await tools.tool_search({source:"repo", query:"echo"});
        const [target] = found.tools;
        if (!target.scriptable || !target.deferred) throw new Error("unavailable");
        const reply = await tools[target.name]({operation:"structured"});
        const saved = await (await tools.read_output({id:reply.output_ref.id})).json();
        const bad = await tools[target.name]({operation:"tool-error"}).catch(error => error);
        const lines = [];
        for await (const line of (await tools.read_output({id:bad.output_ref.id})).lines()) {
            lines.push(line);
        }
        return {
            name:target.name, operation:reply.data.operation, saved, lines,
            failure:[bad instanceof Error, bad.status, bad.message.includes("first line"),
                     bad.data.operation, bad.capture_complete, "result" in bad]
        };
    "#;
    let model = Model(vec![("script", "run_js", json!({"code":code}))]);
    let session = start_model(
        root,
        server(root, "normal"),
        model,
        &[TOOL, "run_js", "read_output"],
    )
    .await;
    assert_eq!(
        session.wait_for_agent("main").await.unwrap().status,
        AgentStatus::Idle
    );
    let (_, facts) = result(&session, "script", "ok");
    assert_eq!(
        facts["value"],
        json!({
            "name":TOOL, "operation":"structured", "saved":{"operation":"structured"},
            "lines":["first line","second line"], "failure":[true,"error",true,"tool-error",true,false]
        })
    );
    assert_eq!(facts["actions"][0]["tool"], "tool_search");
    assert_eq!(facts["actions"][1]["tool"], TOOL);
    assert_eq!(facts["actions"][2]["tool"], "read_output");
    assert_eq!(facts["actions"][3]["tool"], TOOL);
    assert_eq!(facts["actions"][3]["status"], "error");
    assert_eq!(facts["actions"][4]["tool"], "read_output");
    assert_eq!(
        fs::read_to_string(root.join("calls"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["structured", "tool-error"]
    );
    session.close().await.unwrap();
    drop(session);
    marker(root, "closed").await;
}

#[tokio::test]
async fn an_idle_list_change_replaces_the_complete_selection_on_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let options = options(root, server(root, "burst"), Model(vec![])).await;
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .create_agent(
            "child",
            "child",
            AgentConfig {
                tools: Some(vec!["mcp__repo__first".into()]),
                ..Default::default()
            },
        )
        .unwrap();
    let child_tools = || {
        session
            .agent_selection("child")
            .unwrap()
            .tools
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>()
    };
    assert!(child_tools().iter().any(|name| name == "mcp__repo__first"));
    let selected = || {
        session
            .agent_selection("main")
            .unwrap()
            .tools
            .into_iter()
            .filter(|t| t.name.starts_with("mcp__"))
            .collect::<Vec<_>>()
    };
    assert!(selected().iter().any(|t| t.name == "mcp__repo__first"));
    for id in ["first", "updated", "same"] {
        if id == "updated" {
            fs::write(root.join("refresh"), "").unwrap();
            marker(root, "updated").await;
            let tools = selected();
            assert_eq!(child_tools(), ["tool_search", "call_tool"]);
            assert_eq!(tools.len(), 2);
            assert!(tools.iter().any(|t| t.name == "mcp__repo__added"));
            assert!(tools.iter().any(
                |t| t.name == TOOL && t.input_schema["properties"]["extra"]["type"] == "string"
            ));
        }
        session.send(Input::new(id, "main", id)).unwrap();
        session.wait_for_agent("main").await.unwrap();
    }
    let events = session.events(0, 256).unwrap();
    let facts = events
        .iter()
        .filter_map(|e| match &e.payload {
            EventPayload::Unknown(v) => Some(v),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        facts
            .iter()
            .filter(|v| v["kind"] == "runtime.context_segment")
            .count(),
        1
    );
    assert_eq!(
        facts
            .iter()
            .filter(|v| v["kind"] == "runtime.step_prepared")
            .count(),
        3
    );
    assert_eq!(
        facts
            .iter()
            .filter(|v| v["catalog_changes"] == json!(["tools"]))
            .count(),
        1
    );
    assert!(!root.join("calls").exists());
    session.close().await.unwrap();
}

#[tokio::test]
async fn approval_resume_keeps_discovery_but_rechecks_the_live_destination() {
    for (mode, allow) in [
        ("watch", false),
        ("watch", true),
        ("empty", true),
        ("growth", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let first = "mcp__repo__first";
        let model = Model(vec![
            (
                "op",
                "call_tool",
                json!({"name":TOOL,"arguments":{"operation":"echo"}}),
            ),
            ("search", "tool_search", json!({"names":[first]})),
            (
                "script",
                "run_js",
                json!({"code":r#"
                const found = await tools.tool_search({names:['mcp__repo__first']});
                const status = await tools['mcp__repo__Second.echo']({operation:'echo'})
                    .then(() => 'ok', error => error.status);
                return [found.total_count, status];
            "#}),
            ),
        ]);
        let mut options = options(root, server(root, mode), model).await;
        options.permission_mode = PermissionMode::Ask;
        if mode == "growth" {
            options.mcp_servers.push(
                named_server(root, "other", "normal")
                    .connect()
                    .await
                    .unwrap(),
            );
        }
        let session = Session::open(options).await.unwrap();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        session
            .send(Input::new("first", "main", "propose"))
            .unwrap();
        let waiting = session.wait_for_agent("main").await.unwrap();
        assert_eq!(waiting.status, AgentStatus::Waiting);
        let turn = waiting.turn.unwrap();
        let permission = waiting.permission.unwrap();
        assert_eq!(permission.tool, TOOL);
        fs::write(root.join("refresh"), "").unwrap();
        marker(root, "updated").await;
        let selected = || session.agent_selection("main").unwrap().tools;
        assert!(selected().iter().any(|t| t.name == first));
        session
            .reply_permission("reply", "main", &permission.id, allow)
            .unwrap();
        let done = session.wait_for_agent("main").await.unwrap();
        assert_eq!(
            done.status,
            AgentStatus::Idle,
            "{mode}: {:?}",
            done.last_error
        );
        result(&session, "op", "blocked");
        assert_eq!(
            result(&session, "search", "ok").1["tools"][0]["name"],
            first
        );
        assert_eq!(
            result(&session, "script", "ok").1["value"],
            json!([1, "blocked"])
        );
        assert!(!root.join("calls").exists());
        assert!(!selected().iter().any(|t| t.name == first));
        if mode == "growth" {
            assert!(!selected().iter().any(|t| t.name.starts_with("mcp__repo__")));
            assert!(
                selected()
                    .iter()
                    .any(|t| t.name == "mcp__other__Second.echo")
            );
        }
        session
            .send(Input::new("second", "main", "continue"))
            .unwrap();
        assert_eq!(
            session.wait_for_agent("main").await.unwrap().status,
            AgentStatus::Idle
        );
        let mut prepared = Vec::new();
        for event in session.events(0, 256).unwrap() {
            if let EventPayload::Unknown(data) = event.payload {
                assert!(data["kind"] != "runtime.tool_dispatched" || data["tool_call_id"] != "op");
                if data["kind"] == "runtime.step_prepared" {
                    prepared.push((
                        data["turn"].as_u64().unwrap(),
                        data["catalog_changes"].clone(),
                    ));
                }
            }
        }
        assert_eq!(prepared.len(), 3);
        assert_eq!(&prepared[..2], &[(turn, Value::Null), (turn, Value::Null)]);
        assert_ne!(prepared[2].0, turn);
        assert_eq!(prepared[2].1, json!(["tools"]));
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn reopening_rechecks_the_stdio_binding_and_permission_before_dispatch() {
    for (mode, policy, allowed) in [
        (Some("normal"), PermissionMode::Ask, true),
        (Some("alternate"), PermissionMode::Ask, false),
        (Some("normal"), PermissionMode::ReadOnly, false),
        (None, PermissionMode::Ask, false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let model = Model(vec![(
            "op",
            "call_tool",
            json!({"name":TOOL,"arguments":{"operation":"echo"}}),
        )]);
        let mut initial = options(root, server(root, "normal"), model).await;
        initial.permission_mode = PermissionMode::Ask;
        let session = Session::open(initial).await.unwrap();
        let id = session.id().to_owned();
        session
            .create_agent(
                "create",
                "main",
                AgentConfig {
                    tools: Some(vec![TOOL.into()]),
                    ..Default::default()
                },
            )
            .unwrap();
        session
            .send(Input::new("input", "main", "propose"))
            .unwrap();
        let request = session
            .wait_for_agent("main")
            .await
            .unwrap()
            .permission
            .unwrap();
        session.close().await.unwrap();
        drop(session);
        marker(root, "closed").await;

        let mut reopened = model_options(root, Model(vec![]));
        if let Some(mode) = mode {
            reopened
                .mcp_servers
                .push(server(root, mode).connect().await.unwrap());
        }
        reopened.session_id = Some(id);
        reopened.permission_mode = policy;
        let session = Session::open(reopened).await.unwrap();
        let selection = session.agent_selection("main").unwrap();
        assert_eq!(
            selection.tools.iter().any(|t| t.name == TOOL),
            mode == Some("normal")
        );
        assert!(selection.tools.iter().any(|t| t.name == "call_tool"));
        session
            .reply_permission("grant", "main", &request.id, true)
            .unwrap();
        assert_eq!(
            session.wait_for_agent("main").await.unwrap().status,
            AgentStatus::Idle
        );
        result(&session, "op", if allowed { "ok" } else { "blocked" });
        assert_eq!(root.join("calls").exists(), allowed);
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn reopening_a_waiting_turn_only_rebinds_unchanged_mcp_tools() {
    let first = "mcp__repo__first";
    let added = "mcp__repo__added";
    for revision in ["added", "changed", "first-connection"] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let connected = revision != "first-connection";
        let proposal = if connected {
            (
                "op",
                "call_tool",
                json!({"name":TOOL,"arguments":{"operation":"echo"}}),
            )
        } else {
            (
                "op",
                "write_file",
                json!({"path":"never.txt","content":"never"}),
            )
        };
        let mut initial = model_options(
            root,
            Model(vec![
                proposal,
                (
                    "search",
                    "tool_search",
                    json!({"names":[first, TOOL, added]}),
                ),
            ]),
        );
        initial.permission_mode = PermissionMode::Ask;
        if connected {
            initial
                .mcp_servers
                .push(server(root, "rebind").connect().await.unwrap());
        }
        let session = Session::open(initial).await.unwrap();
        let id = session.id().to_owned();
        session
            .create_agent("create", "main", AgentConfig::default())
            .unwrap();
        session
            .send(Input::new("first", "main", "propose"))
            .unwrap();
        let request = session
            .wait_for_agent("main")
            .await
            .unwrap()
            .permission
            .unwrap();
        session.close().await.unwrap();
        drop(session);
        if connected {
            marker(root, "closed").await;
        }

        fs::write(root.join("revision"), revision).unwrap();
        let mut reopened = options(root, server(root, "rebind"), Model(vec![])).await;
        reopened.session_id = Some(id);
        reopened.permission_mode = PermissionMode::Ask;
        let session = Session::open(reopened).await.unwrap();
        let selected = || session.agent_selection("main").unwrap().tools;
        let waiting = selected();
        let active = session.agent("main").unwrap().active_config.unwrap();
        assert_eq!(
            session.selection_for_config("main", active).unwrap().tools,
            waiting
        );
        let unchanged = revision == "added";
        assert_eq!(waiting.iter().any(|t| t.name == first), connected);
        assert_eq!(waiting.iter().any(|t| t.name == TOOL), unchanged);
        assert!(!waiting.iter().any(|t| t.name == added));
        session
            .reply_permission("reply", "main", &request.id, connected)
            .unwrap();
        let done = session.wait_for_agent("main").await.unwrap();
        assert_eq!(
            done.status,
            AgentStatus::Idle,
            "{revision}: {:?}",
            done.last_error
        );
        assert_eq!(done.turn, Some(request.turn));
        result(&session, "op", if unchanged { "ok" } else { "blocked" });
        assert_eq!(root.join("calls").exists(), unchanged);
        let search = result(&session, "search", "ok").1;
        let names: Vec<_> = search["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        let expected: &[&str] = match revision {
            "added" => &[first, TOOL],
            "changed" => &[first],
            _ => &[],
        };
        assert_eq!(names, expected);
        assert!(selected().iter().any(|t| t.name == added));
        session
            .send(Input::new("next", "main", "continue"))
            .unwrap();
        assert_eq!(
            session.wait_for_agent("main").await.unwrap().status,
            AgentStatus::Idle
        );
        let mut prepared = Vec::new();
        let mut directories = Vec::new();
        for event in session.events(0, 256).unwrap() {
            if let EventPayload::Unknown(data) = event.payload {
                if data["kind"] == "runtime.step_prepared" {
                    prepared.push(data);
                } else if data["kind"] == "runtime.context_admitted"
                    && data["origin"] == "tool_directory"
                {
                    directories.push(data["turn"].as_u64().unwrap());
                }
            }
        }
        assert_eq!(prepared.len(), 3);
        assert_eq!(prepared[1]["catalog_changes"], Value::Null, "{revision}");
        assert_eq!(prepared[2]["catalog_changes"], json!(["tools"]));
        if revision == "changed" {
            assert_eq!(prepared[1]["segment"], prepared[0]["segment"]);
            assert_eq!(
                prepared[1]["prefix_context_head"],
                prepared[0]["context_head"]
            );
            assert_eq!(prepared[1]["confirmed_tools"], Value::Null);
            assert_eq!(
                directories,
                [request.turn, prepared[2]["turn"].as_u64().unwrap()]
            );
        }
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn an_oversized_combined_refresh_does_not_interrupt_unrelated_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut options = options(root, server(root, "growth"), Model(vec![])).await;
    options.mcp_servers.push(
        named_server(root, "other", "normal")
            .connect()
            .await
            .unwrap(),
    );
    let session = Session::open(options).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec![]),
                ..Default::default()
            },
        )
        .unwrap();
    fs::write(root.join("refresh"), "").unwrap();
    marker(root, "updated").await;
    assert!(session.agent_selection("main").unwrap().tools.is_empty());
    for id in ["first", "second"] {
        let receipt = session.send(Input::new(id, "main", id)).unwrap();
        let done = session.wait_for_agent("main").await.unwrap();
        assert_eq!(done.status, AgentStatus::Idle);
        assert_eq!(done.pending_inputs, 0);
        assert!(matches!(
            session.input_outcome(&receipt).unwrap(),
            InputOutcome::Completed { .. }
        ));
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_final_reply_is_delivered_even_when_the_server_exits_immediately() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let session = start(root, server(root, "normal"), &["final-reply"]).await;
    session.wait_for_agent("main").await.unwrap();
    let (content, _) = result(&session, "final-reply", "ok");
    assert!(content.starts_with("first line\nsecond line"));
    session.close().await.unwrap();
}

#[tokio::test]
async fn broken_or_changed_connections_never_replay_or_redirect_a_call() {
    for (ops, expected) in [
        (&["disconnect", "later"], "error"),
        (&["changed", "later"], "ok"),
        (&["broken-refresh", "later"], "ok"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let session = start(root, server(root, "normal"), ops).await;
        session.wait_for_agent("main").await.unwrap();
        result(&session, ops[0], expected);
        let (blocked, _) = result(&session, "later", "blocked");
        if ops[0] == "changed" {
            // Depending on when the response arrives, either the Session's
            // dispatch check or the connection can reject the stale call.
            assert!(blocked.contains("changed"), "{blocked}");
            let selection = session.agent_selection("main").unwrap();
            assert!(
                selection
                    .tools
                    .iter()
                    .any(|t| t.name == TOOL && t.description == "Revised definition")
            );
        }
        assert_eq!(
            fs::read_to_string(root.join("calls")).unwrap().trim(),
            ops[0]
        );
        session.close().await.unwrap();
    }
}

#[tokio::test]
async fn authorization_for_another_workspace_cannot_drive_the_server() {
    let server_dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let session = start(
        workspace.path(),
        server(server_dir.path(), "normal"),
        &["echo"],
    )
    .await;
    session.wait_for_agent("main").await.unwrap();
    assert!(result(&session, "echo", "blocked").0.contains("workspace"));
    assert!(!server_dir.path().join("calls").exists());
    session.close().await.unwrap();
    drop(session);
    marker(server_dir.path(), "closed").await;
}

#[tokio::test]
async fn stalled_refresh_does_not_own_a_queued_call_or_the_last_server_handle() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let server = server(root, "stall").timeout(Duration::from_secs(120));
    let model = Model(vec![(
        "queued",
        "call_tool",
        json!({"name":TOOL,"arguments":{"operation":"echo"}}),
    )]);
    let options = options(root, server, model).await;
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    fs::write(root.join("refresh"), "").unwrap();
    marker(root, "refreshing").await;
    session.send(Input::new("first", "main", "run")).unwrap();
    timeout(common::SESSION_EVENT_TIMEOUT, async {
        loop {
            if session.events(0, 128).unwrap().iter().any(|event| {
                matches!(&event.payload, EventPayload::Unknown(v) if v["kind"] == "runtime.tool_dispatched")
            }) {
                break;
            }
            sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    timeout(common::SESSION_EVENT_TIMEOUT, session.cancel("main"))
        .await
        .unwrap()
        .unwrap();
    let (_, facts) = result(&session, "queued", "cancelled");
    assert_ne!(facts["outcome_unknown"], true);
    assert!(!root.join("cancelled").exists());
    assert!(!root.join("calls").exists());
    session.close().await.unwrap();
    drop(session);
    marker(root, "closed").await;
    assert!(root.join("cancelled").exists());
}

#[tokio::test]
async fn cancellation_and_deadline_close_the_in_flight_request_before_returning() {
    for (ops, cancel) in [(&["wait"], true), (&["stubborn"], false)] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let deadline = Duration::from_secs(if cancel { 30 } else { 3 });
        let session = start(root, server(root, "normal").timeout(deadline), ops).await;
        marker(root, "calls").await;
        if cancel {
            session.cancel("main").await.unwrap();
        } else {
            session.wait_for_agent("main").await.unwrap();
        }
        let (content, facts) = result(&session, ops[0], if cancel { "cancelled" } else { "error" });
        assert!(content.contains(if cancel { "cancelled" } else { "timed out" }));
        assert!(content.contains("External outcome unknown. Verify effects before retrying."));
        assert_eq!(facts["cleanup_incomplete"], false);
        assert_eq!(facts["outcome_unknown"], true);
        assert!(root.join("cancelled").exists());
        assert_eq!(root.join("closed").exists(), cancel);
        assert_eq!(
            fs::read_to_string(root.join("calls")).unwrap().trim(),
            ops[0]
        );
        session.close().await.unwrap();
    }
}
