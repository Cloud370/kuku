//! Exercise the CLI Agent protocol without using the kuku ACP client.

use std::fs;

use httpmock::MockServer;
use serde_json::{Value, json};

// The SDK's shared HTTP fixtures also gate an Anthropic helper on an SDK feature.
#[allow(
    unexpected_cfgs,
    reason = "test_support is a feature of kuku, not kuku-cli"
)]
#[path = "../../kuku/tests/common/mod.rs"]
mod common;
#[path = "acp/decisions.rs"]
mod decisions;
#[path = "acp/peer.rs"]
mod peer;
#[path = "acp/v2.rs"]
mod v2;

use peer::{Peer, assert_output, configure, mock, results, tool};

fn option<'a>(result: &'a Value, category: &str) -> &'a Value {
    let option = result["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["category"] == category)
        .unwrap();
    assert_eq!(option["type"], "select");
    option
}

fn messages(peer: &Peer, session: &Value, kind: &str) -> String {
    peer.updates
        .iter()
        .filter_map(|params| {
            assert_eq!(&params["sessionId"], session);
            let update = &params["update"];
            if update["sessionUpdate"] != kind {
                return None;
            }
            assert_eq!(update["content"]["type"], "text");
            Some(update["content"]["text"].as_str().unwrap())
        })
        .collect()
}

fn assert_shared_tool_guidance(body: &Value) {
    let messages = body["messages"].to_string();
    assert_eq!(
        messages
            .matches("The runtime checks each call and handles approvals.")
            .count(),
        1
    );
    assert!(!messages.contains("<kuku_permission_mode>"));
}

#[tokio::test]
async fn options_and_configuration_survive_load_and_resume_with_the_request_prefix() {
    let server = MockServer::start_async().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cwd = root.join("work");
    configure(root, &server.url("/history"));
    let path = "/history/chat/completions";
    let history = mock(
        &server,
        path,
        common::capture_http_request,
        json!({"content":"First reply ✓"}),
    )
    .await;

    let mut client = Peer::start(root, &[]).await;
    let options = client.call("session/options", json!({"cwd":cwd})).await;
    assert!(client.updates.is_empty());
    assert!(options.get("sessionId").is_none());
    assert_eq!(
        client.call("session/list", json!({"cwd":cwd})).await["sessions"],
        json!([])
    );
    let new = client.call("session/new", json!({"cwd":cwd,"mcpServers":[],
        "systemPrompt":{"mode":"append","content":[{"type":"text","text":"Use the host glossary."}]}
    })).await;
    assert_eq!(new["configOptions"], options["configOptions"]);
    let session = &new["sessionId"];
    assert!(!session.as_str().unwrap().is_empty());
    let model = option(&new, "model");
    let other = model["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["value"] != model["currentValue"])
        .unwrap()["value"]
        .as_str()
        .unwrap();
    let mut changed = new.clone();
    for (category, value) in [
        ("model", other),
        ("thought_level", "high"),
        ("speed", "priority"),
    ] {
        let choice = option(&changed, category);
        assert_ne!(choice["currentValue"], value);
        assert!(
            choice["options"]
                .as_array()
                .unwrap()
                .iter()
                .any(|o| o["value"] == value)
        );
        changed = client
            .call(
                "session/set_config_option",
                json!({
                    "sessionId":session,"configId":choice["id"],"value":value
                }),
            )
            .await;
        assert_eq!(option(&changed, category)["currentValue"], value);
    }
    client
        .request(
            "session/set_config_option",
            json!({
                "sessionId":session,"configId":option(&changed, "speed")["id"],"value":"unsupported"
            }),
        )
        .await;
    client.expect_error(-32602).await;
    assert_eq!(history.hits_async().await, 0);
    client.prompt(session, "First ACP prompt").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert_eq!(
        messages(&client, session, "agent_message_chunk"),
        "First reply ✓"
    );
    client.close().await;

    let setup = json!({"sessionId":session,"cwd":cwd,"mcpServers":[]});
    let mut client = Peer::start(root, &[]).await;
    let preview = client
        .call("session/options", json!({"sessionId":session,"cwd":cwd}))
        .await;
    assert_eq!(preview["configOptions"], changed["configOptions"]);
    assert!(client.updates.is_empty());
    // Previewing an existing Session must leave it inactive on this connection.
    client.prompt(session, "do not dispatch").await;
    client.expect_error(-32002).await;
    let loaded = client.call("session/load", setup.clone()).await;
    assert_eq!(loaded["configOptions"], changed["configOptions"]);
    assert_eq!(
        messages(&client, session, "user_message_chunk"),
        "First ACP prompt"
    );
    assert_eq!(
        messages(&client, session, "agent_message_chunk"),
        "First reply ✓"
    );
    client.close().await;

    let mut client = Peer::start(root, &[]).await;
    let resumed = client.call("session/resume", setup).await;
    assert_eq!(resumed["configOptions"], changed["configOptions"]);
    assert!(client.updates.iter().all(|params| {
        &params["sessionId"] == session && params["update"]["sessionUpdate"] == "usage_update"
    }));
    assert_eq!(history.hits_async().await, 1);
    let faster = client
        .call(
            "session/set_config_option",
            json!({
                "sessionId":session, "configId":"service_tier", "value":"ultrafast"
            }),
        )
        .await;
    assert_eq!(option(&faster, "speed")["currentValue"], "ultrafast");
    assert_eq!(option(&faster, "thought_level")["currentValue"], "high");
    client.prompt(session, "Continue this conversation").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert_eq!(
        messages(&client, session, "agent_message_chunk"),
        "First reply ✓"
    );
    client.close().await;

    assert_eq!(history.hits_async().await, 2);
    let requests = common::take_http_requests(path);
    let [first, next] = requests.as_slice() else {
        panic!("expected two calls, got {}", requests.len())
    };
    for body in &requests {
        assert_eq!(body["model"], "second");
        assert_eq!(body["reasoning_effort"], "high");
        assert_shared_tool_guidance(body);
    }
    assert_eq!(first["service_tier"], "priority");
    assert_eq!(next["service_tier"], "ultrafast");
    assert_eq!(first["tools"], next["tools"]);
    let prefix = first["messages"].as_array().unwrap();
    let continued = next["messages"].as_array().unwrap();
    assert!(first["messages"].to_string().contains("First ACP prompt"));
    assert!(
        first["messages"]
            .to_string()
            .contains("Use the host glossary.")
    );
    assert!(continued.starts_with(prefix));
    let added = json!(&continued[prefix.len()..]).to_string();
    assert!(added.contains("First reply ✓") && added.contains("Continue this conversation"));
    assert!(added.contains("<kuku_runtime>") && !added.contains("Use the host glossary."));
}

#[tokio::test]
async fn ask_checks_real_writes_and_cancellation_invalidates_a_pending_approval() {
    let server = MockServer::start_async().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cwd = root.join("work");
    configure(root, &server.url("/ask"));
    let file = cwd.join("answer.txt");
    fs::write(&file, "initial on-disk content").unwrap();
    let path = "/ask/chat/completions";
    mock(
        &server,
        path,
        |r| results(r).is_empty(),
        tool("read", "read_file", json!({"path":"answer.txt"})),
    )
    .await;
    mock(
        &server,
        path,
        |r| {
            let tools = results(r);
            tools.len() == 1
                && tools[0]["content"]
                    .to_string()
                    .contains("initial on-disk content")
        },
        tool(
            "write",
            "write_file",
            json!({"path":"answer.txt","content":"approved","brief":"save answer"}),
        ),
    )
    .await;
    mock(
        &server,
        path,
        |r| results(r).len() == 2 && common::capture_http_request(r),
        json!({"content":"Done"}),
    )
    .await;

    let mut client = Peer::start(root, &[]).await;
    for choice in ["reject_once", "dismiss", "invalid", "cancel", "allow_once"] {
        let new = client
            .call("session/new", json!({"cwd":cwd,"mcpServers":[]}))
            .await;
        let session = &new["sessionId"];
        client.prompt(session, "Read and update answer.txt").await;
        let permission = client.permission(session, "answer.txt").await;
        let call = &permission["params"]["toolCall"];
        assert_eq!(call["kind"], "edit");
        assert_eq!(call["rawInput"]["content"], "approved");
        assert_eq!(
            call["locations"][0]["path"],
            json!(file.canonicalize().unwrap())
        );
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "initial on-disk content"
        );
        if choice == "cancel" {
            client.cancel(session).await;
            assert_eq!(client.response().await["stopReason"], "cancelled");
        } else {
            // A cancellation notification for another Session must not stop this one.
            client.cancel(&json!("other-session")).await;
            let expected = match choice {
                "dismiss" => {
                    client
                        .reply(&permission, json!({"outcome":{"outcome":"cancelled"}}))
                        .await;
                    "approval request was cancelled"
                }
                "invalid" => {
                    client
                        .reply(
                            &permission,
                            json!({"outcome":{"outcome":"selected","optionId":"unknown"}}),
                        )
                        .await;
                    "no valid approval response was available"
                }
                _ => {
                    client.select(&permission, choice).await;
                    if choice == "reject_once" {
                        "approval was denied"
                    } else {
                        "answer.txt"
                    }
                }
            };
            assert_eq!(client.response().await["stopReason"], "end_turn");
            let requests = common::take_http_requests(path);
            let last = requests[0]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .rev()
                .find(|m| m["role"] == "tool")
                .unwrap();
            assert!(last["content"].to_string().contains(expected), "{last}");
        }
        let (read, result) = client.tool_pair(session, "read", "completed");
        assert_eq!(read["rawInput"]["path"], "answer.txt");
        assert_eq!(read["locations"][0]["path"], call["locations"][0]["path"]);
        assert_output(result, "initial on-disk content");
        let status = if choice == "allow_once" {
            "completed"
        } else {
            "failed"
        };
        let (write, result) = client.tool_pair(session, "edit", status);
        assert_eq!(write["toolCallId"], call["toolCallId"]);
        assert_eq!(write["rawInput"]["content"], "approved");
        assert_eq!(write["locations"][0]["path"], call["locations"][0]["path"]);
        let diff = result["content"]
            .as_array()
            .unwrap()
            .iter()
            .find(|block| block["type"] == "diff");
        if choice == "allow_once" {
            let change = diff.expect("approved overwrite");
            assert_eq!(change["path"], call["locations"][0]["path"]);
            assert_eq!(change["oldText"], "initial on-disk content");
            assert_eq!(change["newText"], "approved");
        } else {
            assert!(diff.is_none(), "{result}");
            if choice == "reject_once" {
                assert_output(result, "denied");
            }
        }
        if choice == "cancel" {
            client.select(&permission, "allow_once").await;
            client.call("session/options", json!({"cwd":cwd})).await;
        }
        let expected = if choice == "allow_once" {
            "approved"
        } else {
            "initial on-disk content"
        };
        assert_eq!(fs::read_to_string(&file).unwrap(), expected);
    }
    client.close().await;
}

#[tokio::test]
async fn read_only_client_can_continue_after_a_bad_frame_without_granting_a_write() {
    let server = MockServer::start_async().await;
    let root = tempfile::tempdir().unwrap();
    let cwd = root.path().join("work");
    configure(root.path(), &server.url("/read-only"));
    let path = "/read-only/chat/completions";
    mock(
        &server,
        path,
        |r| results(r).is_empty() && common::capture_http_request(r),
        tool(
            "new",
            "write_file",
            json!({"path":"blocked.txt","content":"blocked","brief":"write file"}),
        ),
    )
    .await;
    mock(
        &server,
        path,
        |r| results(r).len() == 1 && common::capture_http_request(r),
        json!({"content":"write was blocked"}),
    )
    .await;
    let mut client = Peer::start(root.path(), &["--read-only"]).await;
    for (line, code) in [
        ("{bad}\n", -32700),
        ("{\"jsonrpc\":\"2.0\",\"method\":7}\n", -32600),
    ] {
        client.send_line(line).await;
        let error = client.receive().await;
        assert_eq!(error["id"], Value::Null);
        assert_eq!(error["error"]["code"], code);
    }
    let session = client
        .call("session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await;
    client
        .send_line(&format!("{}{{}}\n", " ".repeat(8 * 1024 * 1024 + 1)))
        .await;
    assert_eq!(client.receive().await["error"]["code"], -32700);
    client.prompt(&session["sessionId"], "Save this file").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    let (write, _) = client.tool_pair(&session["sessionId"], "edit", "failed");
    assert_eq!(write["rawInput"]["content"], "blocked");
    client.close().await;
    assert!(!cwd.join("blocked.txt").exists());
    let requests = common::take_http_requests(path);
    assert_shared_tool_guidance(&requests[0]);
    assert!(
        !requests[0]["messages"]
            .to_string()
            .contains("the workspace is read-only")
    );
    assert!(
        requests[1]["messages"]
            .to_string()
            .contains("the workspace is read-only")
    );
}

#[tokio::test]
async fn cancellation_stops_an_in_flight_model_request_and_allows_the_next_prompt() {
    use tokio::sync::Notify;
    use tokio::time::{Duration, timeout};

    static STARTED: Notify = Notify::const_new();
    let server = MockServer::start_async().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    configure(root, &server.url("/cancel"));
    let path = "/cancel/chat/completions";
    let blocked = server
        .mock_async(|when, then| {
            when.method(httpmock::Method::POST).path(path).matches(|_| {
                STARTED.notify_one();
                true
            });
            then.delay(Duration::from_secs(60)).status(500);
        })
        .await;
    let mut client = Peer::start(root, &[]).await;
    let cwd = root.join("work");
    let preview = client.call("session/options", json!({"cwd":cwd})).await;
    let new = client.call("session/new", json!({"cwd":cwd,"mcpServers":[],
        "configOptions":[{"configId":option(&preview,"thought_level")["id"],"type":"select","value":"low"}]
    })).await;
    assert_eq!(option(&new, "thought_level")["currentValue"], "low");
    let session = &new["sessionId"];
    client.prompt(session, "Wait here").await;
    timeout(common::SESSION_EVENT_TIMEOUT, STARTED.notified())
        .await
        .unwrap();
    client.cancel(session).await;
    assert_eq!(client.response().await["stopReason"], "cancelled");
    blocked.delete_async().await;
    mock(
        &server,
        path,
        |_| true,
        json!({"content":"Still available"}),
    )
    .await;
    client
        .prompt(session, "New prompt after cancellation")
        .await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    assert_eq!(
        messages(&client, session, "agent_message_chunk"),
        "Still available"
    );
    client.close().await;
}

fn python_executable() -> std::path::PathBuf {
    let exe = if cfg!(windows) {
        "python.exe"
    } else {
        "python3"
    };
    std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(exe))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("Python is required by the SDK stdio fixture")
}

#[tokio::test]
async fn slow_mcp_setup_does_not_delay_another_sessions_cancellation() {
    let server = MockServer::start_async().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    configure(root, &server.url("/concurrent"));
    let cwd = root.join("work");
    mock(
        &server,
        "/concurrent/chat/completions",
        |_| true,
        tool(
            "write",
            "write_file",
            json!({"path":"pending.txt","content":"stay pending","brief":"save answer"}),
        ),
    )
    .await;
    let mut client = Peer::start(root, &["--allow-mcp"]).await;
    let first = client
        .call("session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await;
    let id = &first["sessionId"];
    client.prompt(id, "Save the answer").await;
    client.permission(id, "pending.txt").await;
    // The second Session's peer waits for a second line instead of answering initialize.
    client
        .request(
            "session/new",
            json!({"cwd":cwd,"mcpServers":[{
                "name":"slow","command":python_executable(),"args":["-I","-u","-c",
                    "import sys; sys.stdin.readline(); sys.stdin.readline()"],"env":[]
            }]}),
        )
        .await;
    client.cancel(id).await;
    let done = tokio::time::timeout(std::time::Duration::from_secs(5), client.receive())
        .await
        .expect("connection blocked on setup");
    assert_eq!(done["result"]["stopReason"], "cancelled", "{done}");
    client.close().await;
    assert!(!cwd.join("pending.txt").exists());
}

#[tokio::test]
async fn stdio_mcp_requires_opt_in_and_approval_for_the_bound_tool() {
    let server = MockServer::start_async().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cwd = root.join("work");
    configure(root, &server.url("/mcp"));
    let python = python_executable();
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../kuku/tests/mcp_stdio/server.py"
    );
    // A client-supplied bridge can select 2025-06-18 during MCP initialization.
    let setup = json!({"cwd":cwd,"mcpServers":[{
        "name":"repo","command":python,"args":["-I","-u",script,"negotiate","private argv"],
        "env":[{"name":"MCP_FIXTURE","value":"test-env-secret"}]
    }]});
    let mut client = Peer::start(root, &[]).await;
    client.request("session/new", setup.clone()).await;
    client.expect_error(-32602).await;
    client.close().await;
    assert!(!cwd.join("closed").exists());

    let path = "/mcp/chat/completions";
    mock(
        &server,
        path,
        |r| results(r).is_empty(),
        tool(
            "echo",
            "call_tool",
            json!({
                "name":"mcp__repo__Second.echo","arguments":{"operation":"echo"}
            }),
        ),
    )
    .await;
    mock(
        &server,
        path,
        |r| {
            results(r)
                .iter()
                .any(|m| m["content"].to_string().contains("first line"))
        },
        json!({"content":"Echoed"}),
    )
    .await;
    let mut client = Peer::start(root, &["--allow-mcp"]).await;
    let new = client.call("session/new", setup).await;
    client.prompt(&new["sessionId"], "Echo once").await;
    let request = client.permission(&new["sessionId"], "Second.echo").await;
    let approval = &request["params"]["toolCall"];
    assert_eq!(
        approval["rawInput"]["arguments"],
        json!({"operation":"echo"})
    );
    assert!(!cwd.join("calls").exists());
    client.select(&request, "allow_once").await;
    assert_eq!(client.response().await["stopReason"], "end_turn");
    let (call, result) = client.tool_pair(&new["sessionId"], "other", "completed");
    assert_eq!(call["toolCallId"], approval["toolCallId"]);
    assert_eq!(call["title"], "MCP repo.Second.echo");
    assert_eq!(call["rawInput"], approval["rawInput"]);
    for update in client
        .updates
        .iter()
        .map(|params| &params["update"])
        .filter(|update| {
            update["toolCallId"] == call["toolCallId"] && update.get("rawInput").is_some()
        })
    {
        assert_eq!(update["rawInput"], call["rawInput"]);
        assert_eq!(update["name"], "mcp__repo__Second.echo");
        assert_eq!(update["_meta"]["is_mcp_tool_call"], true);
    }
    assert_eq!(call["rawInput"]["server"], "repo");
    assert_eq!(call["rawInput"]["tool"], "Second.echo");
    assert_eq!(result["rawOutput"]["result"]["isError"], false);
    assert!(
        result["content"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("first line")
    );
    client.close().await;
    assert_eq!(
        fs::read_to_string(cwd.join("calls"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["echo"]
    );
}

#[tokio::test]
async fn setup_ignores_stale_values_in_order_and_rejects_malformed_or_duplicate_options() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cwd = root.join("work");
    configure(root, "http://127.0.0.1:9");
    let mut client = Peer::start(root, &[]).await;
    client.request("session/new",json!({"cwd":cwd,"mcpServers":[],
        "systemPrompt":{"mode":"override","content":[{"type":"text","text":"Do not append"}]}
    })).await;
    client.expect_error(-32602).await;
    for entries in [
        json!([{"configId":"model","value":"gone"},{"configId":"model","value":"gone"}]),
        json!([{"configId":"unknown","value":42}]),
        json!([{"configId":"model","type":"boolean","value":"true"}]),
        Value::Null,
    ] {
        client
            .request(
                "session/new",
                json!({"cwd":cwd,"mcpServers":[],"configOptions":entries}),
            )
            .await;
        client.expect_error(-32602).await;
    }
    assert_eq!(
        client.call("session/list", json!({"cwd":cwd})).await["sessions"],
        json!([])
    );
    let setup = client
        .call(
            "session/new",
            json!({"cwd":cwd,"mcpServers":[],"configOptions":[
                {"configId":"obsolete","value":"gone"},
                {"configId":"model","value":"removed-model"},
                {"configId":"reasoning_effort","type":"select","value":"high"},
                {"configId":"service_tier","type":"boolean","value":true}
            ]}),
        )
        .await;
    assert_eq!(option(&setup, "thought_level")["currentValue"], "high");
    assert_ne!(option(&setup, "model")["currentValue"], "removed-model");
    assert_eq!(option(&setup, "speed")["currentValue"], "");
    let id = &setup["sessionId"];
    client.call("session/close", json!({"sessionId":id})).await;
    let loaded = client
        .call(
            "session/resume",
            json!({"sessionId":id,"cwd":cwd,"mcpServers":[],"configOptions":[
                {"configId":"reasoning_effort","value":"removed"},
                {"configId":"service_tier","value":"priority"}
            ]}),
        )
        .await;
    assert_eq!(option(&loaded, "thought_level")["currentValue"], "high");
    assert_eq!(option(&loaded, "speed")["currentValue"], "priority");
    client.close().await;
}

#[tokio::test]
async fn new_validates_the_selected_model_before_creating_a_session() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cwd = root.join("work");
    configure(root, "http://127.0.0.1:9");
    let path = root.join("config.toml");
    let original = fs::read_to_string(&path).unwrap();
    // A route may be resolvable by the provider but too large for AgentConfig.
    fs::write(&path, original.replace("first", &"x".repeat(513))).unwrap();
    let mut client = Peer::start(root, &[]).await;
    client
        .request("session/new", json!({"cwd":cwd,"mcpServers":[]}))
        .await;
    client.expect_error(-32603).await;
    assert_eq!(
        client.call("session/list", json!({"cwd":cwd})).await["sessions"],
        json!([])
    );
    client.close().await;

    let config = original.replace(
        r#"connection = "local", model = "first""#,
        r#"connection = "anthropic", model = "missing_limit""#,
    );
    fs::write(
        path,
        format!(
            r#"{config}
[provider.anthropic]
format = "anthropic"
base_url = "http://127.0.0.1:9"
api_key = "acp-fixture-key"
[model.anthropic.missing_limit]
think = "off"
"#
        ),
    )
    .unwrap();
    let mut client = Peer::start(root, &[]).await;
    for _ in 0..2 {
        client
            .request("session/new", json!({"cwd":cwd,"mcpServers":[]}))
            .await;
        client.expect_error(-32603).await;
    }
    assert_eq!(
        client.call("session/list", json!({"cwd":cwd})).await["sessions"],
        json!([])
    );
    let setup = client
        .call(
            "session/new",
            json!({"cwd":cwd,"mcpServers":[],
                "configOptions":[{"configId":"model","value":"model.local.second"}]
            }),
        )
        .await;
    assert_eq!(
        option(&setup, "model")["currentValue"],
        "model.local.second"
    );
    let id = &setup["sessionId"];
    client.call("session/close", json!({"sessionId":id})).await;
    let page = client.call("session/list", json!({"cwd":cwd})).await;
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(&page["sessions"][0]["sessionId"], id);
    let resumed = client
        .call(
            "session/resume",
            json!({"cwd":cwd,"sessionId":id,"mcpServers":[]}),
        )
        .await;
    assert_eq!(
        option(&resumed, "model")["currentValue"],
        "model.local.second"
    );
    client.close().await;
}

#[tokio::test]
async fn kuku_client_drives_a_real_kuku_process_and_reopens_its_session() {
    use kuku_acp::client::StdioAgent;
    use std::sync::{Arc, Mutex};
    let server = MockServer::start_async().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    configure(root, &server.url("/roundtrip"));
    let cwd = root.join("work");
    let path = "/roundtrip/chat/completions";
    let reply = mock(
        &server,
        path,
        common::capture_http_request,
        json!({"content":"remote reply"}),
    )
    .await;
    let updates = Arc::new(Mutex::new(String::new()));
    let launch = || {
        let log = updates.clone();
        StdioAgent::new(
            env!("CARGO_BIN_EXE_kuku-cli"),
            [
                std::path::Path::new("acp"),
                std::path::Path::new("--data-dir"),
                &root.join("data"),
                std::path::Path::new("--config"),
                &root.join("config.toml"),
            ],
            &cwd,
        )
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("KUKU_HOME", root.join("home"))
        .timeout(common::SESSION_EVENT_TIMEOUT)
        .on_update(move |params| {
            let update = &params["update"];
            if update["sessionUpdate"] == "agent_message_chunk" {
                log.lock()
                    .unwrap()
                    .push_str(update["content"]["text"].as_str().unwrap());
            }
        })
    };
    let client = launch().spawn().await.unwrap();
    let options = client.session_options(None).await.unwrap();
    let session = client.new_session().await.unwrap();
    let id = session.id().to_owned();
    assert_eq!(options["configOptions"], session.setup()["configOptions"]);
    assert_eq!(
        client.list_sessions(None).await.unwrap()["sessions"][0]["sessionId"],
        id
    );
    session
        .set_config_option("reasoning_effort", "high")
        .await
        .unwrap();
    assert_eq!(
        session.prompt("First request").await.unwrap()["stopReason"],
        "end_turn"
    );
    assert_eq!(*updates.lock().unwrap(), "remote reply");
    session.close().await.unwrap();
    updates.lock().unwrap().clear();
    let resumed = client.resume_session(&id).await.unwrap();
    assert_eq!(
        option(resumed.setup(), "thought_level")["currentValue"],
        "high"
    );
    assert!(updates.lock().unwrap().is_empty());
    client.close().await.unwrap();
    let client = launch().spawn().await.unwrap();
    let session = client.load_session(&id).await.unwrap();
    assert_eq!(
        option(session.setup(), "thought_level")["currentValue"],
        "high"
    );
    assert_eq!(*updates.lock().unwrap(), "remote reply");
    assert_eq!(
        session.prompt("Another request").await.unwrap()["stopReason"],
        "end_turn"
    );
    assert_eq!(*updates.lock().unwrap(), "remote replyremote reply");
    client.close().await.unwrap();
    reply.assert_hits_async(2).await;
    let requests = common::take_http_requests(path);
    assert_eq!(requests[0]["tools"], requests[1]["tools"]);
    let second = requests[1]["messages"].as_array().unwrap();
    assert!(second.starts_with(requests[0]["messages"].as_array().unwrap()));
    assert_eq!(
        1,
        json!(second)
            .to_string()
            .matches("<kuku_channel>Input channel")
            .count()
    );
}
