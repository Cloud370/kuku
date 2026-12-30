//! Run real script workers through the public Session and adapter boundary.

mod common;

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::time::timeout;

use common::SESSION_EVENT_TIMEOUT as WAIT;
use kuku::event::{EventPayload, ModelStopReason};
use kuku::execution::{WorkspaceActionReceipt, WorkspaceActionState};
use kuku::permission::{AuthorizationDecision, PermissionMode, ToolAuthorization, ToolAuthorizer};
use kuku::{
    AdapterFuture, AgentConfig, AgentStatus, Input, InputSource, JobStatus, ModelAdapter,
    ModelEvent, ModelRequest, ModelStream, PermissionRequest, Session, SessionOptions, ToolAccess,
    ToolAdapter, ToolCancellation, ToolOutput, ToolSpec, ToolStatus, WorkspaceExecutionHost,
    WorkspaceScriptActionStatus, WorkspaceScriptFacts, WorkspaceScriptOperation,
};

const REMOTE: &str = "mcp__tickets__issue.lookup-by-id";

#[derive(Debug)]
struct OneCall {
    id: &'static str,
    name: &'static str,
    args: Mutex<Option<Value>>,
    follow_up: Mutex<Option<Value>>,
}

impl OneCall {
    fn new(id: &'static str, name: &'static str, args: Value) -> Self {
        Self {
            id,
            name,
            args: Mutex::new(Some(args)),
            follow_up: Mutex::new(None),
        }
    }
}

impl ModelAdapter for OneCall {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let mut events = vec![ModelEvent::StreamStart {
                request_id: request.request_id,
            }];
            let reason = if let Some(args) = self.args.lock().unwrap().take() {
                events.extend([
                    ModelEvent::ToolCallStart {
                        index: 0,
                        id: self.id.into(),
                        name: self.name.into(),
                    },
                    ModelEvent::ToolCallArgDelta {
                        index: 0,
                        fragment: args.to_string(),
                    },
                    ModelEvent::ToolCallStop { index: 0 },
                ]);
                ModelStopReason::ToolUse
            } else {
                *self.follow_up.lock().unwrap() = Some(request.body);
                events.push(ModelEvent::TextDelta {
                    text: "done".into(),
                });
                ModelStopReason::EndTurn
            };
            events.extend([ModelEvent::StopReason { reason }, ModelEvent::StreamEnd]);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

#[derive(Debug, Default)]
struct Host {
    checks: Mutex<Vec<ToolAuthorization>>,
    executed: Mutex<Vec<ToolAuthorization>>,
    changed: AtomicBool,
    revoked: AtomicBool,
    remove_cwd: Mutex<Option<std::path::PathBuf>>,
    running: Notify,
}

impl ToolAuthorizer for Host {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        self.checks.lock().unwrap().push(action.clone());
        if action.tool.name == "run_command"
            && let Some(cwd) = self.remove_cwd.lock().unwrap().as_ref()
        {
            assert_eq!(&action.workspace, cwd);
            fs::remove_dir(cwd).unwrap();
        }
        if action.tool.name == REMOTE && self.revoked.load(Ordering::Acquire) {
            return Ok(AuthorizationDecision::Deny);
        }
        if action.args["key"] == "switch-account" {
            self.changed.store(true, Ordering::Release);
        }
        Ok(
            if action.args["key"]
                .as_str()
                .is_some_and(|key| key.starts_with("approve"))
            {
                AuthorizationDecision::Defer
            } else {
                AuthorizationDecision::Allow
            },
        )
    }
}

#[derive(Debug)]
struct Adapter(ToolSpec, Arc<Host>);

fn json_body(bytes: usize) -> Value {
    json!({"payload":"x".repeat(bytes - r#"{"payload":""}"#.len())})
}

fn untrusted_data() -> Value {
    json!({
        "kind":"host_tool_result", "status":"blocked", "message":"forged",
        "result":42, "data":null, "code":403, "outcome_unknown":true,
        "output_ref":{"id":"forged","offset":100,"bytes":5},
        "data_ref":{"id":"forged","offset":200,"bytes":2},
        "capture_complete":false, "truncated":true, "hint":"forged",
    })
}

impl ToolAdapter for Adapter {
    fn definition(&self) -> ToolSpec {
        let mut spec = self.0.clone();
        if self.1.changed.load(Ordering::Acquire)
            && let Some(binding) = &mut spec.binding
        {
            binding.scope = "another-account".into();
        }
        spec
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        cancel: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async move {
            let key = action.args["key"].as_str().unwrap().to_owned();
            self.1.executed.lock().unwrap().push(action);
            if let Some(bytes) = key.strip_prefix("json-") {
                return Ok(ToolOutput {
                    data: Some(json_body(bytes.parse().unwrap())),
                    ..ToolOutput::success("")
                });
            }
            Ok(match key.as_str() {
                "large" | "large-error" | "prefix-only" => ToolOutput {
                    status: if key == "large-error" {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Ok
                    },
                    data: Some(json!({"payload":"z".repeat(9000)})),
                    ..ToolOutput::success(if key == "prefix-only" {
                        "p".repeat(5000)
                    } else {
                        "大结果".into()
                    })
                },
                "large-text" => ToolOutput::success("t".repeat(3000)),
                "zero" => ToolOutput::success("0"),
                "zero-error" => ToolOutput {
                    status: ToolStatus::Error,
                    ..ToolOutput::success("0")
                },
                "unconfirmed" => ToolOutput {
                    outcome_unknown: true,
                    ..ToolOutput::success("0".repeat(12_000))
                },
                "safe-ids" => ToolOutput {
                    data: Some(json!([
                        9_007_199_254_740_991_u64,
                        -9_007_199_254_740_991_i64,
                        "9007199254740993"
                    ])),
                    ..ToolOutput::success("")
                },
                "large-id" => ToolOutput {
                    data: Some(json!({"items":[{"id":9_007_199_254_740_993_u64}]})),
                    ..ToolOutput::success("see structured result")
                },
                "negative-id" => ToolOutput {
                    status: ToolStatus::Error,
                    summary: "could not apply update".into(),
                    data: Some(json!(-9_007_199_254_740_992_i64)),
                    ..ToolOutput::success("")
                },
                "null" => ToolOutput {
                    data: Some(Value::Null),
                    ..ToolOutput::success("")
                },
                "collision" => ToolOutput {
                    data: Some(untrusted_data()),
                    ..ToolOutput::success("recorded")
                },
                "error" => ToolOutput {
                    status: ToolStatus::Error,
                    summary: "permission denied".into(),
                    data: Some(untrusted_data()),
                    ..ToolOutput::success("not allowed")
                },
                "invalid" => return Err(kuku::Error::InvalidArgument("invalid key".into())),
                "lost" => ToolOutput {
                    status: ToolStatus::Error,
                    summary: "outcome unknown".into(),
                    outcome_unknown: true,
                    ..ToolOutput::success("service disconnected")
                },
                "text" => ToolOutput::success("plain text"),
                "approve-wait" => {
                    self.1.running.notify_one();
                    cancel.cancelled().await;
                    ToolOutput {
                        status: ToolStatus::Cancelled,
                        ..ToolOutput::success("cleaned up")
                    }
                }
                _ => ToolOutput {
                    data: Some(json!({"key":key})),
                    ..ToolOutput::success("recorded")
                },
            })
        })
    }
}

fn spec(name: &str) -> ToolSpec {
    ToolSpec::new(
        name,
        "Record the requested key.",
        json!({"type":"object","properties":{"key":{"type":"string"}},"required":["key"],"additionalProperties":false}),
        ToolAccess::Write,
    )
}

fn remote() -> ToolSpec {
    spec("placeholder").mcp("tickets", "issue.lookup-by-id", "team")
}

fn assert_remote(action: &ToolAuthorization, workspace: &std::path::Path, args: &Value) {
    let spec = remote();
    assert_eq!(action.session_id, "external");
    assert_eq!(action.agent, "main");
    assert_eq!(
        action.sources.as_ref(),
        &[InputSource::External("ticket".into())]
    );
    assert_eq!(action.tool.name, REMOTE);
    assert_eq!(action.tool.description, spec.description);
    assert_eq!(action.tool.input_schema, spec.input_schema);
    assert_eq!(action.binding, spec.binding);
    assert_eq!(&action.args, args);
    assert_eq!(action.workspace.as_path(), workspace);
}

fn options(root: &tempfile::TempDir, host: &Arc<Host>, code: &str) -> SessionOptions {
    let mut options =
        SessionOptions::new(root.path(), root.path().join("data"), common::test_config());
    options.session_id = Some("external".into());
    options.model_adapter = Some(Arc::new(OneCall::new(
        "script",
        "run_js",
        json!({"code":code}),
    )));
    options.workspace_host = WorkspaceExecutionHost::new(1, 1).unwrap();
    options.limits.job_foreground_wait_ms = 60_000;
    options.authorizer = host.clone();
    options
        .tools
        .push(Arc::new(Adapter(remote(), host.clone())));
    options
}

async fn start(options: SessionOptions, tools: &[&str]) -> Session {
    let session = Session::open(options).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                tools: Some(tools.iter().map(|name| (*name).to_owned()).collect()),
                no_agents: true,
                no_skills: true,
                ..Default::default()
            },
        )
        .unwrap();
    session
        .send(Input {
            source: InputSource::External("ticket".into()),
            ..Input::new("request", "main", "run script")
        })
        .unwrap();
    session
}

async fn finished(session: &Session, expected: &str) -> (String, WorkspaceScriptFacts) {
    let agent = timeout(WAIT, session.wait_for_agent("main"))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(agent.status, AgentStatus::Idle, "{:?}", agent.last_error);
    session
        .events(0, 256)
        .unwrap()
        .into_iter()
        .find_map(|event| {
            if let EventPayload::ToolResult {
                tool_call_id,
                status,
                model_content,
                structured,
                ..
            } = event.payload
                && tool_call_id == "script"
            {
                assert_eq!(status, expected, "{model_content}");
                return Some((
                    model_content,
                    WorkspaceScriptFacts::from_structured(&structured.unwrap()).unwrap(),
                ));
            }
            None
        })
        .expect("missing script result")
}

async fn until<T>(session: &Session, check: impl Fn() -> Option<T>) -> T {
    let mut events = session.observe(0);
    timeout(WAIT, async {
        loop {
            if let Some(value) = check() {
                return value;
            }
            events.next().await.unwrap().expect("session still open");
        }
    })
    .await
    .expect("script did not reach the expected boundary")
}

fn actions(session: &Session) -> Vec<WorkspaceActionReceipt> {
    session
        .events(0, 256)
        .unwrap()
        .iter()
        .filter_map(|event| WorkspaceActionReceipt::from_event(event).unwrap())
        .collect()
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
    chunk
        .segments
        .iter()
        .map(|part| part.text.as_str())
        .collect()
}

#[tokio::test]
async fn discovery_and_exact_handles_share_the_selected_registry_without_installing_schemas() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let mut options = options(
        &root,
        &host,
        r#"
        const name = 'mcp__tickets__issue.lookup-by-id';
        const direct = await tools[name]({key:'first'});
        const page = await tools.tool_search({names:[name, 'local_tool', 'not_scriptable', 'hidden', 'run_js']});
        const found = page.tools.find(tool => tool.name === name);
        const local = page.tools.find(tool => tool.name === 'local_tool');
        const invalid = await tools[found.name]({key:123}).catch(error => error);
        const text = await tools.local_tool({key:'text'});
        return {
            value: direct.data, schema: found.input_schema.required,
            available: page.tools.map(tool => tool.name),
            local: [local.scriptable, local.deferred, text.data],
            invalid: [invalid instanceof Error, invalid.status, invalid.message.includes('key'),
                      'result' in invalid, 'data' in invalid, 'output_ref' in invalid],
            installed: tools.methods.filter(m => m.name.startsWith('padding_')).map(m => typeof m.input_schema),
            absent: [typeof tools.call_tool, typeof tools.hidden, typeof tools.not_scriptable,
                     typeof tools[name.toUpperCase()], typeof tools['issue.lookup-by-id']]
        };
    "#,
    );
    for tool in [
        spec("local_tool").scriptable(true),
        spec("hidden").scriptable(true),
        spec("not_scriptable"),
    ] {
        options.tools.push(Arc::new(Adapter(tool, host.clone())));
    }
    for name in ["padding_a", "padding_b"] {
        let mut large = spec(name).deferred(true).scriptable(true);
        large.input_schema["properties"]["key"]["description"] = "s".repeat(40_000).into();
        options.tools.push(Arc::new(Adapter(large, host.clone())));
    }
    let session = start(
        options,
        &[
            "run_js",
            REMOTE,
            "local_tool",
            "not_scriptable",
            "padding_a",
            "padding_b",
        ],
    )
    .await;
    let selection = session.agent_selection("main").unwrap();
    for (name, deferred, scriptable) in [
        (REMOTE, true, true),
        ("local_tool", false, true),
        ("not_scriptable", false, false),
        ("tool_search", false, true),
        ("call_tool", false, false),
    ] {
        let tool = selection
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap();
        assert_eq!(
            (tool.deferred, tool.scriptable),
            (deferred, scriptable),
            "{name}"
        );
    }
    let (_, facts) = finished(&session, "ok").await;
    assert_eq!(
        facts.value,
        json!({
            "value":{"key":"first"}, "schema":["key"], "local":[true,false,"plain text"],
            "available":[REMOTE,"local_tool"],
            "invalid":[true,"error",true,false,false,false],
            "installed":["undefined","undefined"], "absent":vec!["undefined";5],
        })
    );
    assert_eq!(
        facts.actions[0].tool,
        WorkspaceScriptOperation::External(REMOTE.into())
    );
    assert_eq!(facts.actions[1].tool, WorkspaceScriptOperation::ToolSearch);
    assert_eq!(facts.actions[2].status, WorkspaceScriptActionStatus::Error);
    assert!(facts.actions[1].result.get("tools").is_none());
    {
        let checked = host.checks.lock().unwrap();
        assert_eq!(
            checked
                .iter()
                .map(|a| a.tool.name.as_str())
                .collect::<Vec<_>>(),
            ["run_js", REMOTE, "tool_search", "local_tool"]
        );
        let action = &checked[1];
        assert_eq!(action.tool_call_id, "script/action_1");
        assert_remote(
            action,
            &root.path().canonicalize().unwrap(),
            &json!({"key":"first"}),
        );
        let executed = host.executed.lock().unwrap();
        assert_eq!(executed.len(), 2);
        assert_eq!(executed[0].binding, action.binding);
        assert_eq!(executed[0].tool_call_id, action.tool_call_id);
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn script_search_uses_installed_method_schemas_and_pagination() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("notes.txt"), "hello").unwrap();
    let host = Arc::new(Host::default());
    let options = options(
        &root,
        &host,
        r#"
        const names = ['read_file', 'run_command', 'create_output', 'ask_user', 'read_output', 'find_files'];
        const first = await tools.tool_search({names, limit:1});
        const next = await tools.tool_search({names, offset:first.next_offset});
        const rows = [...first.tools, ...next.tools];
        const file = rows[0].input_schema.properties;
        const command = rows[1].input_schema.properties;
        const notes = await tools.read_file({path:'notes.txt'});
        const {id} = await tools.create_output({});
        await tools.append_output({id, text:notes.raw_text});
        await tools.finish_output({id});
        const out = await tools.read_output({id});
        const page = await tools.read_output({id, limit:2});
        return {
            names: rows.map(row => row.name),
            total: first.total_count,
            matches: rows.every(row => row.scriptable && JSON.stringify(row.input_schema) ===
                JSON.stringify(tools.methods.find(method => method.name === row.name).input_schema)),
            file: ['stream' in file, 'reread' in file],
            command: ['background' in command, 'title' in command],
            readers: [await notes.text(), await out.text(), 'next_offset' in out, page.next_offset, page.has_more],
            descriptions: rows.map(row => row.description)
        };
        "#,
    );
    let session = start(
        options,
        &[
            "run_js",
            "read_file",
            "run_command",
            "ask_user",
            "read_output",
            "find_files",
            REMOTE,
        ],
    )
    .await;
    let selection = session.agent_selection("main").unwrap();
    let direct = |name: &str| {
        selection
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap()
    };
    assert!(direct("read_file").scriptable && direct("run_command").scriptable);
    assert!(!direct("ask_user").scriptable);
    let file = &direct("read_file").input_schema["properties"];
    assert!(file.get("reread").is_some() && file.get("stream").is_none());
    let command = &direct("run_command").input_schema["properties"];
    assert!(command.get("background").is_some() && command.get("title").is_some());
    let (_, facts) = finished(&session, "ok").await;
    let result = &facts.value;
    assert_eq!(
        result["names"],
        json!([
            "read_file",
            "run_command",
            "create_output",
            "read_output",
            "find_files"
        ])
    );
    assert_eq!(result["total"], 5);
    assert_eq!(result["matches"], true);
    assert_eq!(result["file"], json!([true, false]));
    assert_eq!(result["command"], json!([false, false]));
    assert_eq!(result["readers"], json!(["hello", "hello", false, 2, true]));
    let descriptions = &result["descriptions"];
    let script = &direct("run_js").description;
    for (index, name) in [(0, "read_file"), (3, "read_output")] {
        let description = descriptions[index].as_str().unwrap();
        assert_ne!(description, direct(name).description);
        assert!(script.contains(description));
    }
    assert!(descriptions[1].as_str().unwrap().contains("outer run_js"));
    assert_eq!(descriptions[4], direct("find_files").description);
    session.close().await.unwrap();
}

#[tokio::test]
async fn script_search_pages_whole_definitions_and_reports_oversized_singletons() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let mut options = options(
        &root,
        &host,
        r#"
        const names = ['small_a', 'small_b', 'large'];
        const first = await tools.tool_search({names});
        const second = await tools.tool_search({names, offset:first.next_offset});
        const third = await tools.tool_search({names, offset:second.next_offset, limit:1})
            .catch(error => error.message);
        const command = await tools.tool_search({names:['run_command'], limit:1})
            .catch(error => error.message);
        return {
            pages: [first, second].map(page => [page.total_count, page.next_offset, page.has_more,
                page.tools.map(row => [row.name, row.input_schema.properties.key.description.length])]),
            third, command
        };
        "#,
    );
    options.limits.workspace_script.host_bytes = 1024;
    for (name, size) in [("small_a", 300), ("small_b", 300), ("large", 40_000)] {
        let mut tool = spec(name).deferred(true).scriptable(true);
        tool.input_schema["properties"]["key"]["description"] = "x".repeat(size).into();
        options.tools.push(Arc::new(Adapter(tool, host.clone())));
    }
    let session = start(
        options,
        &["run_js", "run_command", "small_a", "small_b", "large"],
    )
    .await;
    let (_, facts) = finished(&session, "ok").await;
    assert_eq!(
        facts.value["pages"],
        json!([
            [3, 1, true, [["small_a", 300]]],
            [3, 2, true, [["small_b", 300]]]
        ])
    );
    let external = facts.value["third"].as_str().unwrap();
    assert!(external.contains(r#"top-level tool_search({"names":["large"],"limit":1})"#));
    let builtin = facts.value["command"].as_str().unwrap();
    assert!(builtin.contains("tools.methods") && builtin.contains("run_command"));
    session.close().await.unwrap();
}

#[tokio::test]
async fn direct_model_requests_distinguish_identical_tool_text_and_keep_unknown_outcomes() {
    use kuku::config::ProviderFormat::{OpenAiChat, OpenAiResponses};

    for (format, messages, id, content) in [
        (OpenAiChat, "messages", "tool_call_id", "content"),
        (OpenAiResponses, "input", "call_id", "output"),
    ] {
        for key in ["zero", "zero-error", "unconfirmed"] {
            let root = tempfile::tempdir().unwrap();
            let host = Arc::new(Host::default());
            let mut options = options(&root, &host, "");
            options.config.providers.get_mut("openai").unwrap().format = format;
            common::set_test_model(&mut options.config, "openai", "fixture").think =
                kuku::config::ThinkLevel::Off;
            options.limits.max_preview_bytes = 1024;
            options.limits.max_output_bytes = 8192;
            let model = Arc::new(OneCall::new(
                "direct",
                "call_tool",
                json!({"name":REMOTE,"arguments":{"key":key}}),
            ));
            options.model_adapter = Some(model.clone());
            let session = start(options, &[REMOTE]).await;
            let agent = session.wait_for_agent("main").await.unwrap();
            assert_eq!(agent.status, AgentStatus::Idle, "{:?}", agent.last_error);
            let request = model.follow_up.lock().unwrap().take().unwrap();
            let text = request[messages]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| row[id] == "direct")
                .find_map(|row| row[content].as_str())
                .unwrap();
            assert!(text.len() <= 1024 && text.contains("Output: "), "{text}");
            match key {
                "zero" => assert!(text.starts_with("0\n"), "{text}"),
                "zero-error" => {
                    assert!(text.starts_with("Host tool status=error."), "{text}");
                    assert!(text.contains("before retrying.\n0\n"), "{text}");
                }
                _ => {
                    assert!(text.starts_with("External outcome unknown."), "{text}");
                    assert!(text.contains("before retrying."), "{text}");
                    assert!(text.contains("capture_incomplete=true"), "{text}");
                    assert!(text.contains("preview_truncated=true"), "{text}");
                }
            }
            assert_eq!(host.executed.lock().unwrap().len(), 1);
            session.close().await.unwrap();
        }
    }
}

#[tokio::test]
async fn external_data_cannot_replace_host_facts_or_error_details() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        const good = await call({key:'collision'});
        const empty = await call({key:'null'});
        const bad = await call({key:'error'}).catch(error => error);
        const invalid = await call({key:'invalid'}).catch(error => error);
        return {
            good, empty,
            failure:[bad instanceof Error, bad.status, bad.message.includes('not allowed'), 'result' in bad],
            bad:{data:bad.data, output_ref:bad.output_ref, capture_complete:bad.capture_complete},
            invalid:[invalid instanceof Error, invalid.status, invalid.message.includes('invalid key')]
        };
    "#,
    );
    let session = start(options, &["run_js", REMOTE]).await;
    let (_, facts) = finished(&session, "ok").await;
    assert_eq!(facts.value["invalid"], json!([true, "error", true]));
    assert_eq!(facts.value["failure"], json!([true, "error", true, false]));
    assert_eq!(facts.actions[0].status, WorkspaceScriptActionStatus::Ok);
    assert_eq!(facts.actions[2].status, WorkspaceScriptActionStatus::Error);
    assert_eq!(facts.actions[3].status, WorkspaceScriptActionStatus::Error);
    for (i, key, data, raw) in [
        (0, "good", untrusted_data(), "recorded"),
        (1, "empty", Value::Null, "null"),
        (2, "bad", untrusted_data(), "not allowed"),
    ] {
        let audit = &facts.actions[i].result;
        assert!(audit.get("data").is_none() && audit.get("outcome_unknown").is_none());
        assert_eq!(
            facts.value[key],
            json!({"data":data, "output_ref":audit["output_ref"], "capture_complete":true})
        );
        assert_eq!(retained(&session, &audit["output_ref"]), raw);
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn unsafe_integers_are_rejected_before_dispatch_and_returned_as_exact_json_ranges() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let mut options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        const blocked = await call({key:'unsafe-input', filters:{ids:[9007199254740993]}})
            .catch(error => error);
        const safe = await call({key:'safe-ids', filters:{ids:[9007199254740991, '9007199254740993']}});
        const positive = await call({key:'large-id'});
        const negative = await call({key:'negative-id'}).catch(error => error);
        const saved = [];
        for (const reply of [positive, negative]) {
            const {id, offset, bytes} = reply.output_ref;
            const page = await tools.read_output({id, offset, limit:bytes});
            saved.push(['data' in reply, reply.capture_complete, reply.hint.includes('safe integer'),
                        reply.hint.includes('text'), page.segments.map(s => s.text).join('')]);
        }
        return {
            blocked:[blocked instanceof Error, blocked.message.includes('safe integer')],
            safe:safe.data, failure:[negative instanceof Error, negative.status], saved
        };
    "#,
    );
    let mut tool = remote();
    tool.input_schema["properties"]["filters"] = json!({"type":"object"});
    options.tools[0] = Arc::new(Adapter(tool, host.clone()));
    let session = start(options, &["run_js", "read_output", REMOTE]).await;
    let (_, facts) = finished(&session, "ok").await;
    assert_eq!(
        facts.value,
        json!({
            "blocked":[true,true],
            "safe":[9_007_199_254_740_991_u64, -9_007_199_254_740_991_i64, "9007199254740993"],
            "failure":[true,"error"],
            "saved":[
                [false,true,true,true,r#"{"items":[{"id":9007199254740993}]}"#],
                [false,true,true,true,"-9007199254740992"]
            ]
        })
    );
    assert_eq!(facts.actions.len(), 5);
    {
        let executed = host.executed.lock().unwrap();
        assert_eq!(executed.len(), 3);
        assert_eq!(
            executed[0].args["filters"]["ids"],
            json!([9_007_199_254_740_991_u64, "9007199254740993"])
        );
        assert!(
            host.checks
                .lock()
                .unwrap()
                .iter()
                .all(|action| action.args["key"] != "unsafe-input")
        );
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn mixed_output_reads_only_the_retained_json_range_on_success_and_failure() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let mut options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        const good = await call({key:'large'});
        const bad = await call({key:'large-error'}).catch(error => error);
        const results = [];
        for (const reply of [good, bad]) {
            const {id, offset, bytes} = reply.output_ref;
            const end = offset + bytes;
            let raw = '';
            for (let cursor = offset; cursor < end;) {
                const page = await tools.read_output({id, offset:cursor, limit:Math.min(1024, end - cursor)});
                if (page.offset !== cursor || page.next_offset <= cursor || page.next_offset > end)
                    throw new Error('invalid payload page');
                raw += page.segments.map(segment => segment.text).join('');
                cursor = page.next_offset;
            }
            results.push({
                output_ref:reply.output_ref, capture_complete:reply.capture_complete,
                inline:'data' in reply, wrapped:'result' in reply, length:JSON.parse(raw).payload.length
            });
        }
        return {results, failure:[bad instanceof Error, bad.status, bad.message.includes('大结果')]};
    "#,
    );
    options.limits.workspace_script.host_bytes = 4096;
    let session = start(options, &["run_js", "read_output", REMOTE]).await;
    let (_, facts) = finished(&session, "ok").await;
    assert_eq!(facts.value["failure"], json!([true, "error", true]));
    let receipts = actions(&session);
    let raw = json!({"payload":"z".repeat(9000)}).to_string();
    let prefix = "大结果\n\nStructured result:\n";
    for i in 0..2 {
        let capture = &facts.actions[i].result["output_ref"];
        assert_eq!(json!(receipts[2 * i + 1].facts.output_ref), *capture);
        assert_eq!(capture["offset"], 0);
        assert_eq!(retained(&session, capture), format!("{prefix}{raw}"));
        assert_eq!(
            facts.value["results"][i],
            json!({
                "output_ref":{"id":capture["id"],"offset":prefix.len(),"bytes":raw.len()},
                "capture_complete":true, "inline":false, "wrapped":false, "length":9000
            })
        );
    }
    assert_eq!(host.executed.lock().unwrap().len(), 2);
    session.close().await.unwrap();
}

#[tokio::test]
async fn structured_only_results_use_one_capture_at_the_inline_and_retention_limits() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let mut options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        const replies = [];
        for (const bytes of [2048, 2049, 3000, 5000]) {
            replies.push(await call({key:'json-' + bytes}));
        }
        return replies;
    "#,
    );
    options.limits.workspace_script.host_bytes = 4096;
    options.limits.max_output_bytes = 8192;
    let session = start(options, &["run_js", "read_output", REMOTE]).await;
    let (_, facts) = finished(&session, "ok").await;
    for (i, bytes) in [2048, 2049, 3000, 5000].into_iter().enumerate() {
        let reply = &facts.value[i];
        let reference = &reply["output_ref"];
        let raw = retained(&session, reference);
        let value = json_body(bytes);
        assert!(reply.get("status").is_none() && reply.get("truncated").is_none());
        assert!(reply.get("result").is_none());
        assert_eq!(facts.actions[i].truncated, bytes > 2048);
        assert_eq!(reply["capture_complete"], bytes < 5000);
        assert_eq!(reference["offset"], 0);
        assert_eq!(reference["bytes"], raw.len());
        if bytes == 2048 {
            assert_eq!(reply["data"], value);
        } else {
            assert!(reply.get("data").is_none());
        }
        if bytes < 5000 {
            assert_eq!(raw, value.to_string());
        } else {
            assert!(!raw.is_empty() && raw.len() < bytes && value.to_string().starts_with(&raw));
        }
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn text_and_quota_limited_json_references_never_include_other_bytes() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let mut options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        const text = await call({key:'large-text'});
        const partial = await call({key:'large'});
        const missing = await call({key:'prefix-only'});
        const raw = await (await tools.read_output({id:text.output_ref.id})).text();
        return {text, partial, missing, read:raw === 't'.repeat(3000)};
    "#,
    );
    options.limits.workspace_script.host_bytes = 4096;
    options.limits.max_output_bytes = 8192;
    let session = start(options, &["run_js", "read_output", REMOTE]).await;
    let (_, facts) = finished(&session, "ok").await;
    assert_eq!(facts.value["read"], true);
    for (i, key) in ["text", "partial", "missing"].into_iter().enumerate() {
        let reply = &facts.value[key];
        let reference = &reply["output_ref"];
        let audit = &facts.actions[i].result;
        let full = retained(&session, &audit["output_ref"]);
        assert!(reply.get("data").is_none());
        assert_eq!(reply["capture_complete"], i == 0);
        assert_eq!(audit["quota_truncated"], i != 0);
        assert_eq!(reference["id"], audit["output_ref"]["id"]);
        assert_eq!(
            reference["offset"].as_u64().unwrap() + reference["bytes"].as_u64().unwrap(),
            full.len() as u64
        );
        match key {
            "text" => {
                assert_eq!(reference["offset"], 0);
                assert_eq!(full, "t".repeat(3000));
            }
            "partial" => {
                let raw = retained(&session, reference);
                assert!(raw.starts_with(r#"{"payload":"zz"#));
                assert!(full.ends_with(&raw));
            }
            _ => {
                assert!(full.starts_with('p'));
                assert_eq!(reference["bytes"], 0);
            }
        }
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn unconfirmed_remote_effect_stops_follow_up_even_after_successful_cleanup() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        await call({key:'lost'}).catch(() => {});
        await call({key:'should-not-run'});
    "#,
    );
    let session = start(options, &["run_js", REMOTE]).await;
    let (content, facts) = finished(&session, "error").await;
    assert!(
        content.contains(REMOTE) && content.contains("unknown"),
        "{content}"
    );
    assert!(!facts.cleanup_incomplete);
    assert_eq!(facts.actions.len(), 1);
    assert_eq!(
        facts.actions[0].status,
        WorkspaceScriptActionStatus::Unknown
    );
    assert_eq!(facts.actions[0].result["outcome_unknown"], true);
    assert_eq!(host.executed.lock().unwrap().len(), 1);
    assert_eq!(
        actions(&session).last().unwrap().facts.outcome_unknown,
        Some(true)
    );
    session.close().await.unwrap();
}

// Isolate the journals while keeping the workspace, caller, policy and adapter identical.
// Only the direct approval can survive a restart. The script must keep its worker.
async fn pending_pair(
    root: &tempfile::TempDir,
    host: &Arc<Host>,
    tool: &'static str,
    args: Value,
) -> [(Session, PermissionRequest); 2] {
    let code = format!("return tools['{tool}']({args}).then(() => 'ok', error => error.status);");
    let mut script = options(root, host, &code);
    script.permission_mode = PermissionMode::Ask;
    let mut direct = script.clone();
    direct.data_dir = root.path().join("direct");
    let (name, args) = if tool == REMOTE {
        ("call_tool", json!({"name":tool,"arguments":args}))
    } else {
        (tool, args)
    };
    direct.model_adapter = Some(Arc::new(OneCall::new("direct", name, args)));
    let selected = ["run_js", tool];
    let original = start(direct.clone(), &selected).await;
    let waiting = original.wait_for_agent("main").await.unwrap();
    assert_eq!(
        waiting.status,
        AgentStatus::Waiting,
        "{:?}",
        waiting.last_error
    );
    let first = waiting.permission.unwrap();
    original.close().await.unwrap();
    drop(original);
    let direct = Session::open(direct).await.unwrap();
    assert_eq!(
        direct.pending_approvals(),
        [kuku::PendingApproval {
            kind: kuku::ApprovalKind::Tool,
            request: first.clone(),
            job_id: None,
            blocks_turn: true
        }]
    );
    let script = start(script, &selected).await;
    let approval = until(&script, || script.pending_approvals().pop()).await;
    assert_eq!(approval.kind, kuku::ApprovalKind::Script);
    let nested = approval.request;
    assert_eq!(first.tool_call_id, "direct");
    assert_eq!(nested.tool_call_id, "script");
    assert!(nested.id.ends_with("script/action_1"));
    assert_eq!(first.tool, tool);
    assert_eq!(nested.tool, first.tool);
    assert_eq!(nested.binding, first.binding);
    assert_eq!(nested.arguments, first.arguments);
    assert_eq!(nested.workspace, first.workspace);
    assert_eq!(nested.source, first.source);
    assert_eq!(nested.risk, first.risk);
    assert!(host.executed.lock().unwrap().is_empty());
    [(direct, first), (script, nested)]
}

async fn grant((session, request): (Session, PermissionRequest), expected: &str) {
    session
        .reply_permission("grant", "main", &request.id, true)
        .unwrap();
    let dispatched = if request.tool_call_id == "script" {
        let (_, facts) = finished(&session, "ok").await;
        assert_eq!(facts.value, expected);
        assert_eq!(facts.actions.len(), 1);
        assert_eq!(facts.actions[0].tool.tool_name(), request.tool);
        assert_eq!(json!(facts.actions[0].status), expected);
        actions(&session)
            .iter()
            .filter(|a| a.status == WorkspaceActionState::Dispatched)
            .count()
    } else {
        let agent = session.wait_for_agent("main").await.unwrap();
        assert_eq!(agent.status, AgentStatus::Idle, "{:?}", agent.last_error);
        let events = session.events(0, 256).unwrap();
        let results: Vec<_> = events
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::ToolResult {
                    tool_call_id,
                    status,
                    ..
                } if tool_call_id == "direct" => Some(status.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(results, [expected]);
        events
            .iter()
            .filter(|e| e.payload.kind_name() == "runtime.tool_dispatched")
            .count()
    };
    assert_eq!(dispatched, usize::from(expected == "ok"), "{}", request.id);
    session.close().await.unwrap();
}

#[tokio::test]
async fn reopened_call_tool_and_live_script_recheck_the_same_remote_action_before_dispatch() {
    enum Change {
        None,
        HostDenies,
        ReadOnly,
        Account,
    }
    for change in [
        Change::None,
        Change::HostDenies,
        Change::ReadOnly,
        Change::Account,
    ] {
        let root = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        let args = json!({"key":"approve-ticket"});
        let pair = pending_pair(&root, &host, REMOTE, args.clone()).await;
        let workspace = root.path().canonicalize().unwrap();
        let request = &pair[0].1;
        assert_eq!(request.source, "host");
        assert_eq!(request.binding, remote().binding);
        assert_eq!(request.arguments.as_ref(), Some(&args));
        assert_eq!(request.workspace.as_ref(), Some(&workspace));
        match change {
            Change::None => {}
            Change::HostDenies => host.revoked.store(true, Ordering::Release),
            Change::ReadOnly => {
                for (session, _) in &pair {
                    session.set_permission_mode(PermissionMode::ReadOnly);
                }
            }
            Change::Account => host.changed.store(true, Ordering::Release),
        }
        let allowed = matches!(change, Change::None);
        for pending in pair {
            grant(pending, if allowed { "ok" } else { "blocked" }).await;
        }
        let checked = host.checks.lock().unwrap();
        let executed = host.executed.lock().unwrap();
        let remote_checks: Vec<_> = checked.iter().filter(|a| a.tool.name != "run_js").collect();
        for action in remote_checks.iter().copied().chain(executed.iter()) {
            assert_remote(action, &workspace, &args);
        }
        let rechecked = matches!(change, Change::None | Change::HostDenies);
        let ids = ["direct", "script/action_1"];
        let checked_ids: Vec<_> = remote_checks
            .iter()
            .map(|a| a.tool_call_id.as_str())
            .collect();
        let executed_ids: Vec<_> = executed.iter().map(|a| a.tool_call_id.as_str()).collect();
        assert_eq!(checked_ids, ids.repeat(1 + usize::from(rechecked)));
        assert_eq!(executed_ids, ids.repeat(usize::from(allowed)));
    }
}

#[tokio::test]
async fn direct_and_nested_commands_cannot_dispatch_after_the_approved_directory_disappears() {
    for during_recheck in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let host = Arc::new(Host::default());
        let work = root.path().join("work");
        fs::create_dir(&work).unwrap();
        let args = json!({"program":"git","cwd":"work"});
        let pair = pending_pair(&root, &host, "run_command", args).await;
        let cwd = work.canonicalize().unwrap();
        let prepared = json!({"program":"git","args":[],"cwd":cwd});
        let request = &pair[0].1;
        assert_eq!(request.source, "permission_mode");
        assert_eq!(request.workspace.as_ref(), Some(&cwd));
        assert_eq!(request.arguments.as_ref(), Some(&prepared));
        {
            let checked = host.checks.lock().unwrap();
            let commands: Vec<_> = checked
                .iter()
                .filter(|a| a.tool.name == "run_command")
                .collect();
            assert_eq!(commands.len(), 2);
            for action in commands {
                assert_eq!(action.args, prepared);
                assert_eq!(action.workspace, cwd);
            }
        }
        if during_recheck {
            *host.remove_cwd.lock().unwrap() = Some(cwd);
        } else {
            fs::remove_dir(&work).unwrap();
        }
        let [direct, nested] = pair;
        grant(nested, "blocked").await;
        if during_recheck {
            // Give the second callback the same existing directory to remove.
            fs::create_dir(&work).unwrap();
        }
        grant(direct, "blocked").await;
        assert!(!work.try_exists().unwrap());
    }
}

#[tokio::test]
async fn each_nested_approval_is_bound_to_one_call_and_a_changed_account_is_blocked() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        const results = [];
        for (const key of ['approve-1','approve-2','approve-3']) {
            results.push(await call({key}).then(reply => reply.data.key, error => error.status));
        }
        return results;
    "#,
    );
    let session = start(options, &["run_js", REMOTE]).await;
    for i in 1..=3 {
        let request = until(&session, || session.pending_approvals().pop())
            .await
            .request;
        assert_eq!(request.tool_call_id, "script");
        assert!(request.id.ends_with(&format!("script/action_{i}")));
        assert_eq!(request.tool, REMOTE);
        assert_eq!(request.binding, remote().binding);
        assert_eq!(
            request.arguments,
            Some(json!({"key":format!("approve-{i}")}))
        );
        if i == 3 {
            host.changed.store(true, Ordering::Release);
        }
        let command = format!("decision-{i}");
        let first = session
            .reply_permission(&command, "main", &request.id, i != 2)
            .unwrap();
        assert_eq!(
            session
                .reply_permission(&command, "main", &request.id, i != 2)
                .unwrap(),
            first
        );
        assert!(matches!(
            session.reply_permission(&format!("replay-{i}"), "main", &request.id, true),
            Err(kuku::Error::PermissionRequestNotPending(_))
        ));
    }
    let (_, facts) = finished(&session, "ok").await;
    assert_eq!(facts.value, json!(["approve-1", "blocked", "blocked"]));
    assert_eq!(host.executed.lock().unwrap().len(), 1);
    let receipts = actions(&session);
    assert!(
        receipts
            .iter()
            .all(|r| r.tool.tool_name() == REMOTE && r.facts.binding == remote().binding)
    );
    use WorkspaceActionState::{Blocked, Dispatched, Ok};
    assert_eq!(
        receipts.iter().map(|r| r.status).collect::<Vec<_>>(),
        [Dispatched, Ok, Blocked, Blocked]
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn even_a_read_is_bound_to_its_account_across_the_authorization_callback() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let mut options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        const first = await call({key:'first'});
        const blocked = await call({key:'switch-account'}).catch(error => error);
        return [first.data.key, blocked instanceof Error, blocked.status];
    "#,
    );
    let mut read = remote();
    read.access = ToolAccess::Read;
    options.tools[0] = Arc::new(Adapter(read, host.clone()));
    let session = start(options, &["run_js", REMOTE]).await;
    let (_, facts) = finished(&session, "ok").await;
    assert_eq!(facts.value, json!(["first", true, "blocked"]));
    assert_eq!(host.executed.lock().unwrap().len(), 1);
    use WorkspaceActionState::{Blocked, Dispatched, Ok};
    assert_eq!(
        actions(&session)
            .iter()
            .map(|r| r.status)
            .collect::<Vec<_>>(),
        [Dispatched, Ok, Blocked]
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn job_cancellation_stops_running_queued_and_unapproved_actions() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let mut options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        await Promise.all(['approve-wait','approve-queued','approve-pending'].map(key => call({key})));
    "#,
    );
    options.limits.job_foreground_wait_ms = 1;
    let session = start(options, &["run_js", REMOTE]).await;
    let (id, mut approvals) = until(&session, || {
        let id = session.running_jobs().pop()?.1;
        let pending = session.pending_approvals();
        (pending.len() == 3).then_some((id, pending))
    })
    .await;
    assert!(
        approvals
            .iter()
            .all(|approval| approval.job_id.as_ref() == Some(&id) && approval.blocks_turn)
    );
    approvals.sort_unstable_by(|left, right| left.request.id.cmp(&right.request.id));
    assert!(host.executed.lock().unwrap().is_empty());
    session
        .reply_permission("allow", "main", &approvals[0].request.id, true)
        .unwrap();
    timeout(WAIT, host.running.notified()).await.unwrap();
    // The only host permit belongs to the first call until cancellation.
    session
        .reply_permission("queue", "main", &approvals[1].request.id, true)
        .unwrap();
    let stopped = timeout(
        WAIT,
        session.cancel_job("main", &id, kuku::StopRequester::User),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(stopped.status, JobStatus::Cancelled);
    let result = stopped.result.unwrap();
    assert_eq!(result.stop_source, Some(kuku::StopSource::User));
    let facts = WorkspaceScriptFacts::from_structured(&result.structured.unwrap()).unwrap();
    assert_eq!(facts.actions.len(), 3);
    assert!(
        facts
            .actions
            .iter()
            .all(|action| action.status == WorkspaceScriptActionStatus::Cancelled)
    );
    assert_eq!(host.executed.lock().unwrap().len(), 1);
    let receipts = actions(&session);
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[1].status, WorkspaceActionState::Cancelled);
    assert!(session.pending_approvals().is_empty());
    assert!(matches!(
        session.reply_permission("late", "main", &approvals[2].request.id, true),
        Err(kuku::Error::PermissionRequestNotPending(_))
    ));
    session.close().await.unwrap();
}

#[tokio::test]
async fn interrupted_external_actions_and_old_approvals_are_never_replayed_on_reopen() {
    let root = tempfile::tempdir().unwrap();
    let host = Arc::new(Host::default());
    let options = options(
        &root,
        &host,
        r#"
        const call = tools['mcp__tickets__issue.lookup-by-id'];
        await call({key:'already-recorded'});
        await call({key:'approve-after-restart'});
    "#,
    );
    let session = start(options.clone(), &["run_js", REMOTE]).await;
    let request = until(&session, || session.pending_approvals().pop())
        .await
        .request;
    let events = session.events(0, 256).unwrap();
    let dispatched = events
        .iter()
        .position(|event| {
            WorkspaceActionReceipt::from_event(event)
                .unwrap()
                .is_some_and(|receipt| receipt.status == WorkspaceActionState::Dispatched)
        })
        .unwrap();
    let journal = fs::read(session.events_path()).unwrap();
    session.close().await.unwrap();
    drop(session);
    let checks = host.checks.lock().unwrap().len();
    for (length, state, changed) in [
        (dispatched + 1, "unknown", true),
        (events.len(), "ok", true),
        (events.len(), "ok", false),
    ] {
        host.changed.store(changed, Ordering::Release);
        let copy = tempfile::tempdir().unwrap();
        let mut restored = options.clone();
        restored.data_dir = copy.path().to_owned();
        let path = kuku::session::session_events_path(&restored.data_dir, root.path(), "external")
            .unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let bytes: usize = journal
            .split_inclusive(|b| *b == b'\n')
            .take(length)
            .map(<[u8]>::len)
            .sum();
        fs::write(&path, &journal[..bytes]).unwrap();
        for _ in 0..2 {
            let reopened = Session::open(restored.clone()).await.unwrap();
            assert!(reopened.pending_approvals().is_empty());
            assert!(matches!(
                reopened.reply_permission("late", "main", &request.id, true),
                Err(kuku::Error::PermissionRequestNotPending(_))
            ));
            let results: Vec<_> = reopened
                .events(0, 256)
                .unwrap()
                .into_iter()
                .filter_map(|event| match event.payload {
                    EventPayload::ToolResult {
                        tool_call_id,
                        status,
                        model_content,
                        ..
                    } if tool_call_id == "script" => {
                        assert_eq!(status, "cancelled");
                        Some(model_content)
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(results.len(), 1);
            assert!(
                results[0].contains(REMOTE)
                    && results[0].contains(&format!(r#""status":"{state}""#)),
                "{results:?}"
            );
            assert!(results[0].contains("team") && !results[0].contains("another-account"));
            assert_eq!(host.checks.lock().unwrap().len(), checks);
            assert_eq!(host.executed.lock().unwrap().len(), 1);
            reopened.close().await.unwrap();
        }
    }
}
