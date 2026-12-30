use std::fs;
use std::path::Path;
use std::sync::Arc;

use kuku::event::{EventPayload, ModelStopReason};
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{
    AdapterFuture, AgentConfig, Input, ModelAdapter, ModelEvent, ModelRequest, ModelStream,
    Session, SessionOptions, ToolAccess, ToolAdapter,
};
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::timeout;

use super::{SECRET, WAIT, peer};

const TOOL: &str = "ask_review";

#[derive(Debug)]
struct Model(&'static [&'static str]);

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
                for (index, &text) in (0..).zip(self.0) {
                    let mut args = json!({"prompt":text});
                    if text == "redirect" {
                        args["sessionId"] = json!("elsewhere");
                    }
                    events.extend([
                        ModelEvent::ToolCallStart {
                            index,
                            id: text.into(),
                            name: TOOL.into(),
                        },
                        ModelEvent::ToolCallArgDelta {
                            index,
                            fragment: args.to_string(),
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

#[derive(Debug)]
struct Gate(String);

impl ToolAuthorizer for Gate {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        assert_eq!(action.tool.name, TOOL);
        assert_eq!(action.tool.description, self.0);
        Ok(if action.args["prompt"] == "denied" {
            AuthorizationDecision::Deny
        } else {
            AuthorizationDecision::Allow
        })
    }
}

async fn start(
    root: &Path,
    tool: Arc<dyn ToolAdapter>,
    prompts: &'static [&'static str],
) -> Session {
    let config = kuku::config::parse_config_text(
        r#"
default_model = { connection = "test", model = "fixture" }
[provider.test]
format = "openai-chat"
base_url = "https://provider.invalid/v1"
api_key = "fixture-only"
"#,
    )
    .unwrap()
    .resolve()
    .unwrap();
    let mut options = SessionOptions::new(root, root.join("data"), config);
    options.authorizer = Arc::new(Gate(tool.definition().description));
    options.tools.push(tool);
    options.model_adapter = Some(Arc::new(Model(prompts)));
    options.limits.max_requests_per_open = Some(2);
    let session = Session::open(options).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(vec![TOOL.into()]),
                no_skills: true,
                no_agents: true,
                ..Default::default()
            },
        )
        .unwrap();
    session.send(Input::new("input", "main", "review")).unwrap();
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
                Some((model_content, structured.unwrap_or_default()))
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
async fn tool_is_bound_to_the_launch_authority_and_remote_session_without_disclosing_secrets() {
    let root = tempfile::tempdir().unwrap();
    let client = peer(root.path(), "normal").spawn().await.unwrap();
    let remote = client.new_session().await.unwrap();
    let tool = remote.tool(TOOL, "work").unwrap();
    let spec = tool.definition();
    assert_eq!(spec.access, ToolAccess::Execute);
    assert_ne!(spec, remote.tool(TOOL, "personal").unwrap().definition());
    assert_ne!(
        spec,
        client
            .load_session("loaded")
            .await
            .unwrap()
            .tool(TOOL, "work")
            .unwrap()
            .definition()
    );
    let other = peer(root.path(), "normal")
        .env("SCOPE", "other")
        .spawn()
        .await
        .unwrap();
    assert_ne!(
        spec,
        other
            .new_session()
            .await
            .unwrap()
            .tool(TOOL, "work")
            .unwrap()
            .definition()
    );
    other.close().await.unwrap();
    let visible = format!("{tool:?} {spec:?}");
    for secret in [SECRET, "private child value", "peer.py"] {
        assert!(!visible.contains(secret));
    }
    let other_root = tempfile::tempdir().unwrap();
    let session = start(other_root.path(), tool, &["other"]).await;
    timeout(WAIT, session.wait_for_agent("main"))
        .await
        .unwrap()
        .unwrap();
    assert!(result(&session, "other", "blocked").0.contains("workspace"));
    assert!(!root.path().join("calls").exists());
    session.close().await.unwrap();
    client.close().await.unwrap();
}

#[tokio::test]
async fn ordinary_batch_authorization_and_capture_keep_only_the_bound_assistant_reply() {
    let root = tempfile::tempdir().unwrap();
    let client = peer(root.path(), "normal").spawn().await.unwrap();
    let tool = client
        .load_session("loaded")
        .await
        .unwrap()
        .tool(TOOL, "work")
        .unwrap();
    let session = start(
        root.path(),
        tool,
        &[
            "denied", "redirect", "default", "limited", "long", "crash", "later",
        ],
    )
    .await;
    timeout(WAIT, session.wait_for_agent("main"))
        .await
        .unwrap()
        .unwrap();
    let (text, facts) = result(&session, "default", "ok");
    assert!(text.starts_with("Reply default"));
    assert!(!text.contains("private thoughts") && !text.contains("unrelated text"));
    assert_eq!(facts["output_ref"]["bytes"], "Reply default".len());
    assert_eq!(facts["data"]["stopReason"], "end_turn");
    let (limited, facts) = result(&session, "limited", "error");
    assert_eq!(limited.matches("Reply limited").count(), 1);
    assert!(!limited.contains("private thoughts") && !limited.contains("unrelated text"));
    assert_eq!(facts["data"]["stopReason"], "max_tokens");
    assert_eq!(facts["data"]["incomplete"], true);
    let (preview, facts) = result(&session, "long", "ok");
    assert!(preview.len() < 40000);
    assert_eq!(facts["output_ref"]["bytes"], 40006);
    assert_eq!(facts["preview_truncated"], true);
    assert_eq!(
        result(&session, "crash", "error").1["outcome_unknown"],
        true
    );
    result(&session, "later", "blocked");
    assert_eq!(
        fs::read_to_string(root.path().join("calls"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["default", "limited", "long", "crash"]
    );
    session.close().await.unwrap();
    client.close().await.unwrap();
}

#[tokio::test]
async fn local_cancellation_waits_for_the_remote_stop_result() {
    let root = tempfile::tempdir().unwrap();
    let pending = Arc::new(Notify::new());
    let entered = pending.clone();
    let client = peer(root.path(), "normal")
        .on_permission(move |_| {
            entered.notify_one();
            std::future::pending()
        })
        .spawn()
        .await
        .unwrap();
    let remote = client.new_session().await.unwrap();
    let session = start(root.path(), remote.tool(TOOL, "work").unwrap(), &["wait"]).await;
    timeout(WAIT, pending.notified()).await.unwrap();
    timeout(WAIT, session.cancel("main"))
        .await
        .unwrap()
        .unwrap();
    assert!(root.path().join("cancelled").exists());
    result(&session, "wait", "cancelled");
    assert_eq!(
        remote.prompt("next").await.unwrap()["stopReason"],
        "end_turn"
    );
    session.close().await.unwrap();
    client.close().await.unwrap();
}
