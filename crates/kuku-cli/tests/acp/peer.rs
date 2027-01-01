//! A plain JSON-RPC peer. Only the child process uses the ACP implementation.

use std::fs;
use std::path::Path;
use std::process::Stdio;

use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdout, Command};
use tokio::time::timeout;

use super::common::{SESSION_EVENT_TIMEOUT, openai_sse_response};

pub(super) fn configure(root: &Path, url: &str) {
    fs::create_dir(root.join("work")).unwrap();
    fs::write(
        root.join("config.toml"),
        format!(
            r#"
default_model = {{ connection = "local", model = "first" }}
[model.local.first]
think = "off"
context_window = 65536
[model.local.second]
think = "off"
[provider.local]
format = "openai-chat"
base_url = "{url}"
api_key = "acp-fixture-key"
profile = "compatible"
reasoning_efforts = ["none", "low", "high"]
service_tiers = ["default", "ultrafast", "priority"]
[discovery]
auto_discover = false
[handoff]
enabled = false
[plugin]
enabled = false
"#
        ),
    )
    .unwrap();
}

pub(super) async fn mock<'a>(
    server: &'a MockServer,
    path: &str,
    matches: fn(&HttpMockRequest) -> bool,
    message: Value,
) -> httpmock::Mock<'a> {
    let finish = if message["tool_calls"].is_array() {
        "tool_calls"
    } else {
        "stop"
    };
    let sse = openai_sse_response(json!({
        "choices":[{"message":message,"finish_reason":finish}],
        "usage":{"prompt_tokens":100,"completion_tokens":10}
    }));
    server
        .mock_async(move |when, then| {
            when.method(POST).path(path).matches(matches);
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(sse);
        })
        .await
}

pub(super) fn tool(id: &str, name: &str, args: Value) -> Value {
    json!({"tool_calls":[{"id":id,"type":"function","function":{
        "name":name,"arguments":args.to_string()
    }}]})
}

pub(super) fn results(request: &HttpMockRequest) -> Vec<Value> {
    let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .cloned()
        .collect()
}

pub(super) fn assert_output(result: &Value, text: &str) {
    let block = &result["content"][0];
    assert_eq!(block["type"], "content");
    assert_eq!(block["content"]["type"], "text");
    for value in [&result["rawOutput"]["output"], &block["content"]["text"]] {
        assert!(value.as_str().is_some_and(|s| s.contains(text)), "{result}");
    }
}

pub(super) struct Peer {
    child: Child,
    output: Lines<BufReader<ChildStdout>>,
    id: u64,
    pub updates: Vec<Value>,
}

impl Peer {
    pub async fn start(root: &Path, args: &[&str]) -> Self {
        Self::with_capabilities(root, args, json!({})).await
    }

    pub async fn with_capabilities(root: &Path, args: &[&str], capabilities: Value) -> Self {
        Self::negotiated(root, args, capabilities, 1).await
    }

    pub async fn v2(root: &Path) -> Self {
        Self::negotiated(root, &[], json!({"elicitation":{"form":{}}}), 2).await
    }

    async fn negotiated(root: &Path, args: &[&str], capabilities: Value, version: u8) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kuku-cli"))
            .current_dir(root)
            .env_clear()
            .envs(
                ["PATH", "SystemRoot", "WINDIR"]
                    .into_iter()
                    .filter_map(|key| std::env::var_os(key).map(|value| (key, value))),
            )
            .env("HOME", root)
            .env("USERPROFILE", root)
            .env("KUKU_HOME", root.join("home"))
            .args(["acp", "--data-dir"])
            .arg(root.join("data"))
            .arg("--config")
            .arg(root.join("config.toml"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let output = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut peer = Self {
            child,
            output,
            id: 0,
            updates: vec![],
        };
        if version == 2 {
            let init=peer.call("initialize",json!({"protocolVersion":2,"info":{"name":"fixture","version":"1"},"capabilities":capabilities})).await;
            assert_eq!(init["protocolVersion"], 2);
            assert!(init["capabilities"]["session"]["options"].is_object());
            assert!(init["capabilities"]["session"]["mcp"].is_null());
            assert!(init.get("agentCapabilities").is_none());
            return peer;
        }
        let init = peer
            .call(
                "initialize",
                json!({
                    "protocolVersion":1,"clientCapabilities":capabilities,
                    "clientInfo":{"name":"fixture","version":"1"}
                }),
            )
            .await;
        assert_eq!(init["protocolVersion"], 1);
        let caps = &init["agentCapabilities"];
        assert_eq!(caps["loadSession"], true);
        for capability in ["options", "resume", "list"] {
            assert!(
                caps["sessionCapabilities"][capability].is_object(),
                "{caps}"
            );
        }
        peer
    }

    async fn send(&mut self, frame: Value) {
        self.send_line(&format!("{frame}\n")).await;
    }

    pub async fn send_line(&mut self, line: &str) {
        timeout(
            SESSION_EVENT_TIMEOUT,
            self.child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(line.as_bytes()),
        )
        .await
        .unwrap()
        .unwrap();
    }

    pub async fn request(&mut self, method: &str, params: Value) {
        self.updates.clear();
        self.id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}))
            .await;
    }

    pub async fn until_update(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        timeout(SESSION_EVENT_TIMEOUT, async {
            loop {
                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("unexpected ACP EOF");
                let mut frame: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(frame["method"], "session/update", "{frame}");
                let params = frame["params"].take();
                let found = matches(&params["update"]);
                self.updates.push(params);
                if found {
                    return self.updates.last().unwrap()["update"].clone();
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing update: {:?}", self.updates))
    }

    pub async fn wait_for_job(&mut self) {
        timeout(SESSION_EVENT_TIMEOUT, async {
            while !self
                .updates
                .iter()
                .any(|params| params["update"]["rawOutput"]["jobId"].is_string())
            {
                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("unexpected EOF waiting for background job");
                let mut frame: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(frame["method"], "session/update");
                self.updates.push(frame["params"].take());
            }
        })
        .await
        .expect("no job completion after prompt");
    }

    pub async fn receive(&mut self) -> Value {
        timeout(SESSION_EVENT_TIMEOUT, async {
            loop {
                let line = self
                    .output
                    .next_line()
                    .await
                    .unwrap()
                    .expect("unexpected ACP EOF");
                let frame: Value = serde_json::from_str(&line).unwrap();
                assert_eq!(frame["jsonrpc"], "2.0");
                // These launch settings never occur in the conversation or tool arguments.
                for secret in ["acp-fixture-key", "test-env-secret", "private argv"] {
                    assert!(!line.contains(secret));
                }
                if frame["method"] != "session/update" {
                    return frame;
                }
                assert!(frame.get("id").is_none());
                self.updates.push(frame["params"].clone());
            }
        })
        .await
        .expect("timed out waiting for ACP frame")
    }

    // These fixtures issue one call per kind. Progress, thought and usage
    // updates can be interleaved with both ends of each call.
    pub fn tool_pair(&self, session: &Value, kind: &str, status: &str) -> (&Value, &Value) {
        let mut updates = self
            .updates
            .iter()
            .filter(|params| &params["sessionId"] == session)
            .map(|params| &params["update"]);
        let call = updates
            .find(|u| u["sessionUpdate"] == "tool_call" && u["kind"] == kind)
            .unwrap_or_else(|| panic!("missing {kind} call: {:?}", self.updates));
        let id = &call["toolCallId"];
        assert!(id.as_str().is_some_and(|id| !id.is_empty()), "{call}");
        assert!(
            call["title"].as_str().is_some_and(|s| !s.is_empty()),
            "{call}"
        );
        let mut terminal = updates.filter(|u| {
            u["sessionUpdate"] == "tool_call_update"
                && &u["toolCallId"] == id
                && matches!(u["status"].as_str(), Some("completed" | "failed"))
        });
        let result = terminal
            .next()
            .unwrap_or_else(|| panic!("missing result for {id}: {:?}", self.updates));
        assert!(terminal.next().is_none(), "duplicate result for {id}");
        assert_eq!(result["status"], status, "{result}");
        assert_eq!(
            result["rawOutput"]["status"].as_str().unwrap() == "ok",
            status == "completed"
        );
        assert!(
            result["content"].as_array().is_some_and(|c| !c.is_empty()),
            "{result}"
        );
        (call, result)
    }

    pub async fn permission(&mut self, session: &Value, target: &str) -> Value {
        let frame = self.receive().await;
        assert_eq!(frame["method"], "session/request_permission", "{frame}");
        assert!(!frame["id"].is_null());
        assert_eq!(&frame["params"]["sessionId"], session);
        let call = &frame["params"]["toolCall"];
        assert!(call["toolCallId"].is_string());
        assert!(call.to_string().contains(target), "{call}");
        frame
    }

    pub async fn expect_error(&mut self, code: i64) {
        let frame = self.receive().await;
        assert_eq!(frame["id"], self.id, "{frame}");
        assert_eq!(frame["error"]["code"], code, "{frame}");
        assert!(frame.get("result").is_none());
    }

    pub async fn response(&mut self) -> Value {
        let frame = self.receive().await;
        assert_eq!(frame["id"], self.id, "{frame}");
        assert!(
            frame.get("error").is_none() && frame["result"].is_object(),
            "{frame}"
        );
        frame["result"].clone()
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Value {
        self.request(method, params).await;
        self.response().await
    }

    pub async fn prompt(&mut self, session: &Value, text: &str) {
        self.request(
            "session/prompt",
            json!({
                "sessionId":session, "prompt":[{"type":"text","text":text}]
            }),
        )
        .await;
    }

    pub async fn cancel(&mut self, session: &Value) {
        self.send(
            json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}),
        )
        .await;
    }

    pub async fn reply(&mut self, request: &Value, result: Value) {
        assert!(!request["id"].is_null());
        self.send(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
            .await;
    }

    pub async fn select(&mut self, permission: &Value, kind: &str) {
        let option = permission["params"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["kind"] == kind)
            .unwrap();
        let id = option["optionId"].as_str().unwrap();
        self.reply(
            permission,
            json!({
                "outcome":{"outcome":"selected","optionId":id}
            }),
        )
        .await;
    }

    pub async fn close_status(mut self) -> std::process::ExitStatus {
        drop(self.child.stdin.take());
        timeout(SESSION_EVENT_TIMEOUT, self.child.wait())
            .await
            .unwrap()
            .unwrap()
    }

    pub async fn close(self) {
        let status = self.close_status().await;
        assert!(status.success(), "{status}");
    }
}
