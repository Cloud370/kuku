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
use kuku::{
    AdapterFuture, AgentConfig, AgentStatus, Input, ModelAdapter, ModelEvent, ModelRequest,
    ModelStream, Session, SessionOptions, ToolAccess,
};

const TOOL: &str = "mcp__repo__Second.echo";
const SECRET: &str = "test argv & secret";

fn server(root: &Path, mode: &str) -> StdioServer {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/mcp_stdio/server.py");
    let python = if cfg!(windows) { "python" } else { "python3" };
    StdioServer::new(
        "repo",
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
    let tools = server(root, "normal").tools().await.unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].definition().name, "mcp__repo__first");
    let spec = tools[1].definition();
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
        let tools = server(root, mode).tools().await.unwrap();
        assert_eq!(
            mode == "normal",
            spec.binding == tools[1].definition().binding
        );
        drop(tools);
        marker(root, "closed").await;
    }
    for (mode, reason) in [
        ("version", "2025-11-25"),
        ("cycle", "cursor"),
        ("duplicate", "duplicate"),
        ("oversized", "oversized"),
    ] {
        let error = server(root, mode).tools().await.unwrap_err().to_string();
        assert!(error.contains(reason), "{mode}: {error}");
        assert!(!error.contains(SECRET));
    }
    assert!(!root.join("calls").exists());
}

#[tokio::test]
async fn idle_pings_do_not_exhaust_the_in_flight_reply_limit() {
    let root = tempfile::tempdir().unwrap();
    let tools = server(root.path(), "idle").tools().await.unwrap();
    marker(root.path(), "alive").await;
    drop(tools);
    marker(root.path(), "closed").await;
}

#[derive(Debug)]
struct Model(Vec<(&'static str, &'static str, Value)>);

impl ModelAdapter for Model {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let mut events = vec![ModelEvent::StreamStart {
                request_id: request.request_id,
            }];
            let reason = if request.body["messages"]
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
                            fragment: arguments.to_string(),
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

async fn start_model(root: &Path, server: StdioServer, model: Model, tools: &[&str]) -> Session {
    let mut config = common::test_config();
    common::set_test_model(&mut config, "openai", "fixture").think = kuku::config::ThinkLevel::Off;
    let mut options = SessionOptions::new(root, root.join("data"), config);
    options.tools = server.tools().await.unwrap();
    options.model_adapter = Some(Arc::new(model));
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
async fn broken_or_changed_connections_never_replay_or_redirect_a_call() {
    for (ops, expected) in [
        (&["disconnect", "later"], "error"),
        (&["changed", "later"], "ok"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let session = start(root, server(root, "normal"), ops).await;
        session.wait_for_agent("main").await.unwrap();
        result(&session, ops[0], expected);
        result(&session, "later", "blocked");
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
