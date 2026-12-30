//! Exercise the ordinary Chat Completions wire, Session recovery and host adapters together.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use httpmock::Mock;
use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use serde_json::{Value, json};

use kuku::event::{EventPayload, StoredEvent};
use kuku::permission::{AuthorizationDecision, PermissionMode, ToolAuthorization, ToolAuthorizer};
use kuku::{
    Action, AdapterFuture, AgentConfig, AgentStatus, BatchDecision, DefaultHarness, Harness, Input,
    InputSource, McpBinding, ProposedCall, Session, SessionOptions, ToolAccess, ToolAdapter,
    ToolCancellation, ToolOutput, ToolSpec, Turn,
};

const REMOTE: &str = "ticket.find-by-id";
const GITHUB: &str = "mcp__github__ticket.find-by-id";
const GITLAB: &str = "mcp__gitlab__ticket.find-by-id";
const HIDDEN: &str = "mcp__private__ticket.find-by-id";
const RESIDENT: &str = "mcp__github__status";

fn ticket(server: &str, scope: &str, access: ToolAccess) -> ToolSpec {
    ToolSpec::new(
        "local_placeholder",
        format!("Look up a ticket on {server}."),
        json!({
            "type":"object",
            "properties":{"ticket":{"type":"string","description":format!("schema_only_{server}")}},
            "required":["ticket"],
            "additionalProperties":false
        }),
        access,
    )
    .mcp(server, REMOTE, scope)
}

#[derive(Debug, Default)]
struct Host {
    checks: Mutex<Vec<ToolAuthorization>>,
    executions: Mutex<Vec<ToolAuthorization>>,
}

impl ToolAuthorizer for Host {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        self.checks.lock().unwrap().push(action.clone());
        Ok(AuthorizationDecision::Allow)
    }
}

#[derive(Debug)]
struct Remote(ToolSpec, Arc<Host>);

impl ToolAdapter for Remote {
    fn definition(&self) -> ToolSpec {
        self.0.clone()
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        _: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        let ticket = action.args["ticket"].as_str().unwrap_or("<invalid>");
        let answer = format!("served by {} for {ticket}", self.0.name);
        self.1.executions.lock().unwrap().push(action);
        Box::pin(async move { Ok(ToolOutput::success(answer)) })
    }
}

struct Fixture {
    root: tempfile::TempDir,
    server: MockServer,
    host: Arc<Host>,
}

impl Fixture {
    async fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
            server: MockServer::start_async().await,
            host: Arc::new(Host::default()),
        }
    }

    fn options(&self, tools: &[ToolSpec]) -> SessionOptions {
        let root = self.root.path();
        let mut config = common::test_config();
        common::set_test_model(&mut config, "openai", "ordinary-chat").think =
            kuku::config::ThinkLevel::Off;
        config.providers.get_mut("openai").unwrap().base_url = self.server.url(self.base_path());
        config.discovery.auto_discover = false;
        config.handoff.enabled = false;
        config.plugin.enabled = false;
        let mut options = SessionOptions::new(root, root.join("data"), config);
        options.session_id = Some("discovery".into());
        options.authorizer = self.host.clone();
        options.limits.max_requests_per_open = Some(6);
        for tool in tools {
            options
                .tools
                .push(Arc::new(Remote(tool.clone(), self.host.clone())));
        }
        options
    }

    fn base_path(&self) -> String {
        format!("/discovery-{}", self.server.port())
    }

    fn path(&self) -> String {
        format!("{}/chat/completions", self.base_path())
    }

    fn requests(&self) -> Vec<Value> {
        common::take_http_requests(&self.path())
    }

    // Each response applies only after the model has received this many tool results.
    async fn reply<const RESULTS: usize>(&self, calls: &[Value]) -> Mock<'_> {
        let (message, reason) = if calls.is_empty() {
            (json!({"content":"done"}), "stop")
        } else {
            (json!({"tool_calls":calls}), "tool_calls")
        };
        let body = common::openai_sse_response(json!({
            "choices":[{"message":message,"finish_reason":reason}],
            "usage":{"prompt_tokens":100,"completion_tokens":20}
        }));
        self.server
            .mock_async(|when, then| {
                when.method(POST)
                    .path(self.path())
                    .matches(common::capture_http_request)
                    .matches(|request: &HttpMockRequest| {
                        let body: Value =
                            serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
                        messages(&body)
                            .iter()
                            .filter(|row| row["role"] == "tool")
                            .count()
                            == RESULTS
                    });
                then.status(200)
                    .header("content-type", "text/event-stream")
                    .body(body);
            })
            .await
    }
}

fn call(id: &str, name: &str, args: Value) -> Value {
    json!({"id":id,"type":"function","function":{"name":name,"arguments":args.to_string()}})
}

fn invoke(id: &str, name: &str) -> Value {
    call(
        id,
        "call_tool",
        json!({"name":name,"arguments":{"ticket":id}}),
    )
}

async fn open(options: SessionOptions, selected: &[&str]) -> Session {
    let session = Session::open(options).await.unwrap();
    let config = AgentConfig {
        tools: Some(selected.iter().map(|name| (*name).to_owned()).collect()),
        no_skills: true,
        no_agents: true,
        ..Default::default()
    };
    session.create_agent("create", "main", config).unwrap();
    session
}

fn send(session: &Session, command: &str) {
    session
        .send(Input {
            source: InputSource::External("triage".into()),
            ..Input::new(command, "main", command)
        })
        .unwrap();
}

async fn done(session: &Session) {
    let end = session.wait_for_agent("main").await.unwrap();
    assert_eq!(end.status, AgentStatus::Idle, "{:?}", end.last_error);
    assert_eq!(end.last_output.as_deref(), Some("done"));
}

fn messages(body: &Value) -> &[Value] {
    body["messages"].as_array().unwrap()
}

fn result<'a>(body: &'a Value, id: &str) -> &'a str {
    let mut matches = messages(body)
        .iter()
        .filter(|row| row["role"] == "tool" && row["tool_call_id"] == id);
    let row = matches
        .next()
        .unwrap_or_else(|| panic!("no result for {id}"));
    assert!(matches.next().is_none(), "duplicate result for {id}");
    row["content"].as_str().unwrap()
}

fn assert_prefix(before: &Value, after: &Value) {
    assert_eq!(before["model"], after["model"]);
    assert_eq!(before["tools"], after["tools"]);
    let prefix = messages(before);
    assert_eq!(prefix[0]["role"], "system");
    assert!(messages(after).len() > prefix.len());
    assert!(
        messages(after).starts_with(prefix),
        "admitted history changed"
    );
}

fn assert_wire_invocation(body: &Value, id: &str, name: &str) {
    let mut calls = messages(body)
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .filter(|call| call["id"] == id);
    let function = &calls.next().expect("retained model proposal")["function"];
    assert!(calls.next().is_none(), "duplicate proposal for {id}");
    assert_eq!(function["name"], "call_tool");
    let args: Value = serde_json::from_str(function["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(args, json!({"name": name, "arguments": {"ticket": id}}));
}

fn discovered(body: &Value, id: &str, spec: &ToolSpec) -> String {
    let content = result(body, id);
    let page: Value = serde_json::from_str(content).unwrap_or_else(|_| panic!("{id}: {content}"));
    assert_eq!(page["has_more"], false);
    let tools = page["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1, "{page}");
    let row = &tools[0];
    assert_eq!(row["name"], spec.name);
    assert_eq!(row["description"], spec.description);
    assert_eq!(row["input_schema"], spec.input_schema);
    assert_eq!(row["deferred"], true);
    assert_eq!(row["scriptable"], false, "run_js was not selected");
    row["name"].as_str().unwrap().to_owned()
}

fn assert_target(action: &ToolAuthorization, id: &str, spec: &ToolSpec, root: &std::path::Path) {
    assert_eq!(action.agent, "main");
    assert_eq!(
        action.sources.as_ref(),
        &[InputSource::External("triage".into())]
    );
    assert_eq!(action.tool_call_id, id);
    assert_eq!(action.tool.name, spec.name);
    assert_eq!(action.tool.description, spec.description);
    assert_eq!(action.tool.input_schema, spec.input_schema);
    assert_eq!(action.binding, spec.binding);
    assert_eq!(action.args, json!({"ticket":id}));
    assert_eq!(
        action.workspace.canonicalize().unwrap(),
        root.canonicalize().unwrap()
    );
}

// The model proposal and result keep the provider's ID. Dispatch and permission
// evidence must describe the underlying action, even when several calls use the same wrapper.
fn assert_invocation(events: &[StoredEvent], id: &str, name: &str, expected: &str) {
    let mut calls = Vec::new();
    let mut allowed = Vec::new();
    let mut dispatched = Vec::new();
    let mut results = Vec::new();
    for event in events {
        match &event.payload {
            EventPayload::ToolCall {
                tool_call_id,
                tool,
                args,
                ..
            } if tool_call_id == id => {
                assert_eq!(*args, json!({"name":name,"arguments":{"ticket":id}}));
                calls.push(tool.as_str());
            }
            EventPayload::PermissionAllow {
                tool_call_id, tool, ..
            } if tool_call_id == id => {
                allowed.push(tool.as_str());
            }
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.tool_dispatched" && value["tool_call_id"] == id =>
            {
                dispatched.push(value["tool"].as_str().unwrap());
            }
            EventPayload::ToolResult {
                tool_call_id,
                status,
                structured,
                ..
            } if tool_call_id == id => {
                if status == "ok" {
                    assert_eq!(structured.as_ref().unwrap()["tool"], name);
                }
                results.push(status.as_str());
            }
            _ => {}
        }
    }
    assert_eq!(calls, ["call_tool"]);
    assert_eq!(results, [expected]);
    if expected == "ok" {
        assert_eq!(allowed, [name]);
        assert_eq!(dispatched, [name]);
    } else {
        assert!(allowed.is_empty() && dispatched.is_empty());
    }
}

#[tokio::test]
async fn chat_can_copy_discovered_names_without_js_and_reuse_the_prefix_after_reopen() {
    let fixture = Fixture::new().await;
    let github = ticket("github", "org-a", ToolAccess::Read);
    let gitlab = ticket("gitlab", "org-b", ToolAccess::Read);
    assert_eq!(github.name, GITHUB);
    assert_eq!(gitlab.name, GITLAB);
    let options = fixture.options(&[
        github.clone(),
        gitlab.clone(),
        ticket("private", "org-c", ToolAccess::Read),
    ]);
    let discover = fixture
        .reply::<0>(&[
            call(
                "scoped",
                "tool_search",
                json!({"query":"ticket","source":"github"}),
            ),
            call("exact", "tool_search", json!({"names":[GITLAB]})),
            call("page", "tool_search", json!({"query":"ticket","limit":1})),
        ])
        .await;
    let found = fixture.reply::<3>(&[]).await;
    let session = open(options.clone(), &[GITHUB, GITLAB]).await;
    let selected = session.agent_selection("main").unwrap();
    assert_eq!(selected.tools.len(), 4);
    for tool in &selected.tools {
        assert_eq!(tool.deferred, matches!(tool.name.as_str(), GITHUB | GITLAB));
        assert!(!tool.scriptable);
    }
    send(&session, "discover");
    done(&session).await;
    discover.assert_async().await;
    found.assert_async().await;
    found.delete_async().await;

    let [first, search]: [Value; 2] = fixture.requests().try_into().unwrap();
    let mut names = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["function"]["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(names, ["call_tool", "tool_search"]);
    let initial = first.to_string();
    assert!(initial.contains(GITHUB) && initial.contains(GITLAB));
    assert!(!initial.contains("schema_only_"));
    assert_prefix(&first, &search);
    let a = discovered(&search, "scoped", &github);
    let b = discovered(&search, "exact", &gitlab);
    let page: Value = serde_json::from_str(result(&search, "page")).unwrap();
    assert_eq!(page["tools"].as_array().unwrap().len(), 1);
    assert_eq!(page["has_more"], true);
    assert!(fixture.host.executions.lock().unwrap().is_empty());

    // Both names come from model-visible results. The original remote name is identical.
    let invoke_both = fixture
        .reply::<3>(&[invoke("a", &a), invoke("b", &b)])
        .await;
    let finish = fixture.reply::<5>(&[]).await;
    send(&session, "use both");
    done(&session).await;
    session.close().await.unwrap();
    drop(session);
    let session = Session::open(options).await.unwrap();
    send(&session, "recap");
    done(&session).await;
    invoke_both.assert_async().await;
    finish.assert_hits_async(2).await;
    let [next, called, reopened]: [Value; 3] = fixture.requests().try_into().unwrap();
    assert_prefix(&search, &next);
    assert_prefix(&next, &called);
    assert_prefix(&called, &reopened);
    for body in [&first, &search, &next, &called, &reopened] {
        assert!(!body.to_string().contains(HIDDEN));
        assert!(!body.to_string().contains("schema_only_private"));
    }
    let events = session.events(0, 256).unwrap();
    for (id, spec) in [("a", &github), ("b", &gitlab)] {
        assert_invocation(&events, id, &spec.name, "ok");
        assert_wire_invocation(&reopened, id, &spec.name);
        assert!(result(&reopened, id).contains(&format!("served by {} for {id}", spec.name)));
        for log in [&fixture.host.checks, &fixture.host.executions] {
            let actions = log.lock().unwrap();
            let mut matching = actions.iter().filter(|action| action.tool_call_id == id);
            assert_target(matching.next().unwrap(), id, spec, fixture.root.path());
            assert!(matching.next().is_none());
        }
    }
    assert_eq!(fixture.host.executions.lock().unwrap().len(), 2);
    session.close().await.unwrap();
}

#[tokio::test]
async fn a_large_directory_can_be_browsed_by_source_and_next_offset_alone() {
    let fixture = Fixture::new().await;
    let mut specs = (0..64)
        .map(|i| {
            ToolSpec::new(
                "ticket",
                "x".repeat(128),
                json!({"type":"object"}),
                ToolAccess::Read,
            )
            .mcp("repo", format!("ticket_{i:02}"), "account")
        })
        .collect::<Vec<_>>();
    specs.extend([
        ticket("host", "account", ToolAccess::Read),
        ticket("builtin", "account", ToolAccess::Read),
        ToolSpec::new(
            "local.get",
            "Local lookup",
            json!({"type":"object"}),
            ToolAccess::Read,
        ),
    ]);
    let mut names = specs
        .iter()
        .map(|spec| spec.name.as_str())
        .collect::<Vec<_>>();
    names.push("read_file");
    let calls = [
        call("first", "tool_search", json!({"source":"repo","limit":3})),
        call(
            "second",
            "tool_search",
            json!({"source":"repo","offset":3,"limit":3}),
        ),
        call("host", "tool_search", json!({"source":"host"})),
        call("builtin", "tool_search", json!({"source":"builtin"})),
        call("remote-host", "tool_search", json!({"source":"mcp:host"})),
        call(
            "remote-builtin",
            "tool_search",
            json!({"source":"mcp:builtin"}),
        ),
    ];
    let lookup = fixture.reply::<0>(&calls).await;
    let finish = fixture.reply::<6>(&[]).await;
    let session = open(fixture.options(&specs), &names).await;
    send(&session, "browse");
    done(&session).await;
    lookup.assert_async().await;
    finish.assert_async().await;
    let [before, after]: [Value; 2] = fixture.requests().try_into().unwrap();
    assert_prefix(&before, &after);
    assert!(!before.to_string().contains(names[0]));
    assert!(messages(&before).iter().any(|message| {
        message["content"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .is_some_and(|value| {
                value["deferred_tools_by_source"]
                    == json!({
                        "repo":64, "host":1, "mcp:host":1, "mcp:builtin":1
                    })
            })
    }));
    for (page, id) in ["first", "second"].into_iter().enumerate() {
        let result: Value = serde_json::from_str(result(&after, id)).unwrap();
        assert_eq!(result["total_count"], 64);
        assert_eq!(result["tools"][0]["name"], names[page * 3]);
        assert_eq!(result["next_offset"], (page + 1) * 3);
    }
    for (id, source, name) in [
        ("host", "host", "local.get"),
        ("builtin", "builtin", "read_file"),
        ("remote-host", "mcp:host", "mcp__host__ticket.find-by-id"),
        (
            "remote-builtin",
            "mcp:builtin",
            "mcp__builtin__ticket.find-by-id",
        ),
    ] {
        let page: Value = serde_json::from_str(result(&after, id)).unwrap();
        assert_eq!(page["total_count"], 1);
        assert_eq!(page["tools"][0]["name"], name);
        assert_eq!(page["tools"][0]["source"], source);
        assert_eq!(page["tools"][0]["scriptable"], false);
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn changing_the_deferred_catalog_appends_one_notice_without_rewriting_the_prefix() {
    let fixture = Fixture::new().await;
    let first = ticket("alpha", "account", ToolAccess::Read);
    let replacement = ticket("beta", "account", ToolAccess::Read);
    let finish = fixture.reply::<0>(&[]).await;
    let session = Session::open(fixture.options(std::slice::from_ref(&first)))
        .await
        .unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                no_skills: true,
                no_agents: true,
                ..Default::default()
            },
        )
        .unwrap();
    send(&session, "start");
    done(&session).await;
    session.close().await.unwrap();
    drop(session);

    let session = Session::open(fixture.options(std::slice::from_ref(&replacement)))
        .await
        .unwrap();
    for id in ["changed", "same"] {
        send(&session, id);
        done(&session).await;
    }
    finish.assert_hits_async(3).await;
    let [before, changed, same]: [Value; 3] = fixture.requests().try_into().unwrap();
    assert_prefix(&before, &changed);
    assert_prefix(&changed, &same);
    assert!(before.to_string().contains(&first.name));
    assert!(!before.to_string().contains(&replacement.name));
    let text = same.to_string();
    assert_eq!(text.matches(&first.name).count(), 1);
    assert_eq!(text.matches(&replacement.name).count(), 1);
    assert!(!text.contains("schema_only_"));
    session.close().await.unwrap();
}

#[tokio::test]
async fn default_discovery_survives_first_add_revision_and_last_removal() {
    let fixture = Fixture::new().await;
    let first = ticket("repo", "account", ToolAccess::Read);
    let mut revised = first.clone();
    revised.input_schema["properties"]["ticket"]["description"] = json!("schema_only_revised");
    let mut rebound = revised.clone();
    rebound.binding.as_mut().unwrap().scope = "other-account".into();
    let finish = fixture.reply::<0>(&[]).await;
    for (id, tools, changed) in [
        ("empty", vec![], false),
        ("add", vec![first], true),
        ("update", vec![revised], true),
        ("rebind", vec![rebound], true),
        ("remove", vec![], true),
        ("unchanged", vec![], false),
    ] {
        let session = Session::open(fixture.options(&tools)).await.unwrap();
        if id == "empty" {
            session
                .create_agent("create", "main", AgentConfig::default())
                .unwrap();
        }
        let start = session.events(0, 512).unwrap().last().unwrap().id;
        send(&session, id);
        done(&session).await;
        let updates: Vec<_> = session
            .events(start, 128)
            .unwrap()
            .into_iter()
            .filter_map(|event| match event.payload {
                EventPayload::Unknown(data) if data["catalog_changes"].is_array() => {
                    Some(data["catalog_changes"].clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            updates,
            if changed {
                vec![json!(["tools"])]
            } else {
                vec![]
            },
            "{id}"
        );
        session.close().await.unwrap();
    }
    finish.assert_hits_async(6).await;
    let requests = fixture.requests();
    for pair in requests.windows(2) {
        assert_prefix(&pair[0], &pair[1]);
    }
    for helper in ["tool_search", "call_tool"] {
        assert!(
            requests[0]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|t| t["function"]["name"] == helper)
        );
    }
    let notices: Vec<_> = messages(requests.last().unwrap())
        .iter()
        .filter_map(|m| serde_json::from_str::<Value>(m["content"].as_str()?).ok())
        .filter(|value| value["deferred_tools"].is_object())
        .collect();
    assert_eq!(notices.len(), 4);
    assert_ne!(notices[0]["revision"], notices[1]["revision"]);
    assert_ne!(notices[1]["revision"], notices[2]["revision"]);
    assert_eq!(notices[3], json!({"deferred_tools":{}}));
    assert!(
        !notices
            .iter()
            .any(|v| v.to_string().contains("other-account")
                || v.to_string().contains("schema_only"))
    );
}

#[tokio::test]
async fn rebuilding_the_same_directory_does_not_announce_a_tool_update() {
    let fixture = Fixture::new().await;
    let tool = ticket("repo", "account", ToolAccess::Read);
    let finish = fixture.reply::<0>(&[]).await;
    let session = open(fixture.options(std::slice::from_ref(&tool)), &[&tool.name]).await;
    send(&session, "first");
    done(&session).await;
    let mut config = session.agent("main").unwrap().config;
    config.tools.as_mut().unwrap().push("read_file".into());
    session
        .configure_agent("allow-reading", "main", config)
        .unwrap();
    send(&session, "second");
    done(&session).await;
    finish.assert_hits_async(2).await;
    let requests = fixture.requests();
    assert_ne!(requests[0]["tools"], requests[1]["tools"]);
    for request in requests {
        assert_eq!(
            request["messages"].to_string().matches(&tool.name).count(),
            1
        );
    }
    assert!(!session.events(0, 256).unwrap().iter().any(|event| {
        matches!(&event.payload, EventPayload::Unknown(data) if data["catalog_changes"].is_array())
    }));
    session.close().await.unwrap();
}

#[tokio::test]
async fn an_exact_lookup_can_retrieve_one_large_schema_with_a_small_batch_budget() {
    let fixture = Fixture::new().await;
    let mut spec = ticket("github", "org-a", ToolAccess::Read);
    spec.description = "d".repeat(8 * 1024);
    spec.input_schema["properties"]["ticket"]["description"] = json!("s".repeat(60 * 1024));
    let mut options = fixture.options(std::slice::from_ref(&spec));
    options.limits.max_batch_evidence_bytes = 1024;
    let lookup = fixture
        .reply::<0>(&[call(
            "exact",
            "tool_search",
            json!({"names":[GITHUB], "limit":1}),
        )])
        .await;
    let finish = fixture.reply::<1>(&[]).await;
    let session = open(options, &[GITHUB]).await;
    send(&session, "get one schema");
    done(&session).await;
    lookup.assert_async().await;
    finish.assert_async().await;
    let [first, second]: [Value; 2] = fixture.requests().try_into().unwrap();
    assert_prefix(&first, &second);
    assert_eq!(discovered(&second, "exact", &spec), GITHUB);
    session.close().await.unwrap();
}

#[tokio::test]
async fn explicit_empty_selection_exposes_no_catalog_or_invocation_tools() {
    let fixture = Fixture::new().await;
    let finish = fixture.reply::<0>(&[]).await;
    let session = open(
        fixture.options(&[ticket("private", "org-c", ToolAccess::Read)]),
        &[],
    )
    .await;
    send(&session, "answer");
    done(&session).await;
    finish.assert_async().await;
    let [body]: [Value; 1] = fixture.requests().try_into().unwrap();
    assert!(body.get("tools").is_none());
    assert!(!body.to_string().contains(HIDDEN));
    assert!(!body.to_string().contains("schema_only_private"));
    assert!(fixture.host.checks.lock().unwrap().is_empty());
    assert!(fixture.host.executions.lock().unwrap().is_empty());
    session.close().await.unwrap();
}

#[tokio::test]
async fn only_exact_selected_deferred_targets_are_callable_by_name() {
    let fixture = Fixture::new().await;
    let resident = ToolSpec::new(
        "local_status",
        "Check service status.",
        json!({"type":"object","properties":{"ticket":{"type":"string"}},"required":["ticket"]}),
        ToolAccess::Read,
    )
    .mcp("github", "status", "org-a")
    .deferred(false);
    let options = fixture.options(&[
        ticket("github", "org-a", ToolAccess::Read),
        ticket("private", "org-c", ToolAccess::Read),
        resident.clone(),
    ]);
    let calls = [
        call("direct", RESIDENT, json!({"ticket":"direct"})),
        call("undeclared", GITHUB, json!({"ticket":"undeclared"})),
        invoke("resident", RESIDENT),
        invoke("hidden", HIDDEN),
        invoke("bare", REMOTE),
        invoke("typo", "mcp__github__ticket_find-by-id"),
        call(
            "invalid",
            "call_tool",
            json!({"name":GITHUB,"arguments":{"ticket":7}}),
        ),
        call(
            "ambiguous",
            "tool_search",
            json!({"query":"ticket","names":[GITHUB]}),
        ),
        call("hidden-name", "tool_search", json!({"names":[HIDDEN]})),
    ];
    let first = fixture.reply::<0>(&calls).await;
    let finish = fixture.reply::<9>(&[]).await;
    let session = open(options, &[GITHUB, RESIDENT]).await;
    send(&session, "check access");
    done(&session).await;
    first.assert_async().await;
    finish.assert_async().await;
    let [initial, followup]: [Value; 2] = fixture.requests().try_into().unwrap();
    let tools = initial["tools"].as_array().unwrap();
    let declared = tools
        .iter()
        .find(|row| row["function"]["name"] == RESIDENT)
        .unwrap();
    assert_eq!(declared["function"]["parameters"], resident.input_schema);
    assert!(!tools.iter().any(|row| row["function"]["name"] == GITHUB));
    assert!(!initial.to_string().contains(HIDDEN));
    assert!(!followup.to_string().contains("schema_only_private"));
    assert!(!result(&followup, "hidden-name").contains("Look up a ticket on private."));
    assert!(result(&followup, "direct").contains(RESIDENT));
    for id in ["bare", "typo"] {
        let hint = result(&followup, id);
        assert!(hint.contains(GITHUB) && !hint.contains(HIDDEN), "{hint}");
    }
    let events = session.events(0, 128).unwrap();
    assert!(!events.iter().any(|event| matches!(&event.payload,
        EventPayload::Unknown(value) if value["kind"] == "runtime.tool_dispatched"
            && value["tool_call_id"] == "undeclared"
    )));
    for id in [
        "undeclared",
        "resident",
        "hidden",
        "bare",
        "typo",
        "invalid",
        "ambiguous",
    ] {
        assert!(!result(&followup, id).is_empty());
        assert!(
            events.iter().any(|event| matches!(&event.payload,
                EventPayload::ToolResult { tool_call_id, status, .. }
                    if tool_call_id == id && matches!(status.as_str(), "error" | "blocked")
            )),
            "{id} must fail"
        );
    }
    {
        let executed = fixture.host.executions.lock().unwrap();
        assert_eq!(executed.len(), 1);
        assert_target(&executed[0], "direct", &resident, fixture.root.path());
        let checks = fixture.host.checks.lock().unwrap();
        let actions: Vec<_> = checks
            .iter()
            .filter(|check| check.tool.name != "tool_search")
            .collect();
        assert_eq!(actions.len(), 1);
        assert_target(actions[0], "direct", &resident, fixture.root.path());
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn two_scopes_cannot_register_the_same_public_name() {
    let fixture = Fixture::new().await;
    let options = fixture.options(&[
        ticket("github", "org-a", ToolAccess::Read),
        ticket("github", "org-b", ToolAccess::Read),
    ]);
    assert!(matches!(
        Session::open(options).await,
        Err(kuku::Error::InvalidArgument(_))
    ));
}

#[tokio::test]
async fn reopening_an_approval_cannot_redirect_it_to_a_different_account() {
    for scope in ["org-a", "org-b"] {
        let fixture = Fixture::new().await;
        let write = ticket("github", "org-a", ToolAccess::Write);
        let mut options = fixture.options(std::slice::from_ref(&write));
        options.permission_mode = PermissionMode::Ask;
        let proposal = fixture
            .reply::<0>(&[
                invoke("update", GITHUB),
                call(
                    "bad-args",
                    "call_tool",
                    json!({"name":GITHUB,"arguments":null}),
                ),
            ])
            .await;
        let finish = fixture.reply::<2>(&[]).await;
        let session = open(options, &[GITHUB]).await;
        send(&session, "update");
        let waiting = session.wait_for_agent("main").await.unwrap();
        assert_eq!(
            waiting.status,
            AgentStatus::Waiting,
            "{:?}",
            waiting.last_error
        );
        let pending = waiting.permission.unwrap();
        assert_eq!(pending.tool_call_id, "update");
        assert_eq!(pending.tool, GITHUB);
        assert_eq!(pending.arguments, Some(json!({"ticket":"update"})));
        assert_eq!(
            pending.binding,
            Some(McpBinding {
                server: "github".into(),
                tool: REMOTE.into(),
                scope: "org-a".into(),
            })
        );
        assert_target(
            &fixture.host.checks.lock().unwrap()[0],
            "update",
            &write,
            fixture.root.path(),
        );
        assert!(fixture.host.executions.lock().unwrap().is_empty());
        session.close().await.unwrap();
        drop(session);

        // Keep server, public name, schema, access and policy identical on both paths.
        let mut reopened = fixture.options(&[ticket("github", scope, ToolAccess::Write)]);
        reopened.permission_mode = PermissionMode::Ask;
        let session = Session::open(reopened).await.unwrap();
        assert_eq!(
            session.pending_approvals(),
            [kuku::PendingApproval {
                kind: kuku::ApprovalKind::Tool,
                request: pending.clone(),
                job_id: None,
                blocks_turn: true
            }]
        );
        let reply = session
            .reply_permission("grant", "main", &pending.id, true)
            .unwrap();
        done(&session).await;
        assert_eq!(session.receipt("grant").unwrap(), Some(reply));
        assert!(session.pending_approvals().is_empty());
        proposal.assert_async().await;
        finish.assert_async().await;
        let [first, after]: [Value; 2] = fixture.requests().try_into().unwrap();
        assert_prefix(&first, &after);
        assert_wire_invocation(&after, "update", GITHUB);
        assert!(result(&after, "bad-args").contains("arguments object"));
        let evidence = result(&after, "update");
        let events = session.events(0, 128).unwrap();
        if scope == "org-a" {
            assert_invocation(&events, "update", GITHUB, "ok");
            assert!(evidence.contains(GITHUB));
            let executions = fixture.host.executions.lock().unwrap();
            assert_eq!(executions.len(), 1);
            assert_target(&executions[0], "update", &write, fixture.root.path());
        } else {
            assert_invocation(&events, "update", GITHUB, "blocked");
            assert!(!evidence.is_empty() && !evidence.contains("served by"));
            assert!(fixture.host.executions.lock().unwrap().is_empty());
        }
        session.close().await.unwrap();
    }
}

#[derive(Debug, Default)]
struct ReadOnly(AtomicUsize);

impl Harness for ReadOnly {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        DefaultHarness.next(turn)
    }

    fn review(&self, _: &Turn<'_>, calls: &[ProposedCall<'_>]) -> kuku::Result<BatchDecision> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let access: Vec<_> = calls.iter().map(|call| (call.id, call.read_only)).collect();
        assert_eq!(access, [("read", true), ("write", false)]);
        Ok(if calls.iter().all(|call| call.read_only) {
            BatchDecision::Submit
        } else {
            BatchDecision::Decline("This plan contains a write.".into())
        })
    }
}

#[tokio::test]
async fn harness_sees_the_deferred_write_and_declines_the_entire_batch_before_authorization() {
    let fixture = Fixture::new().await;
    let policy = Arc::new(ReadOnly::default());
    let options = fixture
        .options(&[
            ticket("github", "org-a", ToolAccess::Read),
            ticket("gitlab", "org-b", ToolAccess::Write),
        ])
        .with_harness("main", policy.clone());
    let proposal = fixture
        .reply::<0>(&[invoke("read", GITHUB), invoke("write", GITLAB)])
        .await;
    let finish = fixture.reply::<2>(&[]).await;
    let session = open(options, &[GITHUB, GITLAB]).await;
    send(&session, "review");
    done(&session).await;
    proposal.assert_async().await;
    finish.assert_async().await;
    assert_eq!(policy.0.load(Ordering::SeqCst), 1);
    assert!(fixture.host.checks.lock().unwrap().is_empty());
    assert!(fixture.host.executions.lock().unwrap().is_empty());
    let events = session.events(0, 128).unwrap();
    assert!(!events.iter().any(|event| matches!(
        event.payload.kind_name(),
        "runtime.tool_batch_submitted" | "runtime.tool_prepared" | "runtime.tool_dispatched"
    )));
    let [_, followup]: [Value; 2] = fixture.requests().try_into().unwrap();
    for (id, name) in [("read", GITHUB), ("write", GITLAB)] {
        assert_invocation(&events, id, name, "blocked");
        assert!(result(&followup, id).contains("This plan contains a write."));
    }
    session.close().await.unwrap();
}
