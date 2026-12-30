mod common;

use std::sync::Arc;
use std::time::Duration;

use common::TestServer;
use common::mock_provider::{self, ControlledProvider, ProviderCall, text_response};
use httpmock::Method;
use kuku::config::ModelRef;
use kuku::event::{EventPayload, EventStore};
use kuku::session::{
    Activation, AgentConfig, Input, InputSource, InputTiming, Session, SessionOptions,
};
use kuku_client::{
    Action, Client, Command, MemoryAction, MemoryMode, MemoryScope, MemoryStatus, Observation,
    Target,
};
use serde_json::{Value, json};

fn memory_client(server: &TestServer) -> Client {
    Client::remote(&server.base_url, server.state.password.as_deref().unwrap()).unwrap()
}

#[tokio::test]
async fn memory_commands_replay_once_and_refresh_the_selected_agent() {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "memory-control";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"start","text":"Start work","create":{}}),
        )
        .await;
    provider.next().await.reply(text_response("Done."));
    let initial = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["status"] == "idle")
        .await;
    assert_eq!(1, initial["agent"]["usage"]["model_requests"]);
    let target = Target {
        workspace: server.workspace.path().to_owned(),
        session_id: id.into(),
        agent: "main".into(),
    };
    let client = memory_client(&server);
    let current = client.memory_documents(&target).await.unwrap();
    let mut command = Command {
        target,
        command_id: "suggest-only".into(),
        recovery: None,
        action: Action::Memory {
            action: MemoryAction::SetMode {
                workspace: current.workspace.clone(),
                mode: MemoryMode::Suggest,
            },
        },
    };
    let ack = client.submit(&command).await.unwrap();
    assert!(!ack.replayed);
    assert_eq!(None, ack.status);
    let mut stream = client.subscribe(&command.target, initial["cursor"].as_u64().unwrap());
    tokio::time::timeout_at(server.deadline, async {
        loop {
            if let Observation::Committed {
                agent,
                operation: Some(operation),
                state_changed,
                ..
            } = stream.next().await.unwrap()
                && operation == "memory_mode"
            {
                assert_eq!(Some("main"), agent.as_deref());
                assert!(state_changed);
                break;
            }
        }
    })
    .await
    .unwrap();
    drop(stream);
    server.restart().await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(0);
    let client = memory_client(&server);
    let recovered = client.recover(&command).await.unwrap().unwrap();
    assert!(recovered.replayed);
    assert_eq!(ack.receipt, recovered.receipt);
    command.action = Action::Memory {
        action: MemoryAction::SetMode {
            workspace: current.workspace.clone(),
            mode: MemoryMode::Off,
        },
    };
    assert_eq!(
        Some("command_conflict"),
        client.submit(&command).await.unwrap_err().code()
    );
    let view = client.snapshot(&command.target).await.unwrap();
    assert_eq!(MemoryMode::Suggest, view.agent.memory.mode);
    assert_eq!(1, operations(&server, id, "memory_mode"));

    // Direct user edits and undo still work with Agent writes disabled and no foreground capacity.
    command.command_id = "disable".into();
    client.submit(&command).await.unwrap();
    let disabled = client.snapshot(&command.target).await.unwrap();
    assert_eq!(MemoryMode::Off, disabled.agent.memory.mode);
    let document = current
        .documents
        .into_iter()
        .find(|doc| doc.scope == MemoryScope::Project)
        .unwrap();
    command.command_id = "add".into();
    command.action = Action::Memory {
        action: MemoryAction::Edit {
            workspace: current.workspace.clone(),
            scope: MemoryScope::Project,
            before: None,
            after: Some("Include the median in reports.".into()),
            version: document.version.clone(),
        },
    };
    client.submit(&command).await.unwrap();
    let saved = client.snapshot(&command.target).await.unwrap().agent.memory;
    assert_eq!(MemoryStatus::Saved, saved.updates[0].status);
    command.command_id = "stale-edit".into();
    command.action = Action::Memory {
        action: MemoryAction::Edit {
            workspace: current.workspace.clone(),
            scope: MemoryScope::Project,
            before: Some("Include the median in reports.".into()),
            after: None,
            version: document.version,
        },
    };
    assert_eq!(
        Some("invalid_request"),
        client.submit(&command).await.unwrap_err().code()
    );
    command.command_id = "undo".into();
    command.action = Action::Memory {
        action: MemoryAction::Undo {
            id: saved.updates[0].id.clone(),
        },
    };
    client.submit(&command).await.unwrap();
    let undone = client.snapshot(&command.target).await.unwrap().agent.memory;
    assert_eq!(MemoryStatus::Undone, undone.updates[0].status);
    assert_eq!(saved.updates[0].id, undone.updates[0].id);
    provider.assert_idle();
}

#[tokio::test]
async fn memory_write_requires_one_approval_and_preserves_the_supplied_snapshot() {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "memory-approval";
    let target = Target {
        workspace: server.workspace.path().to_owned(),
        session_id: id.into(),
        agent: "main".into(),
    };
    let client = memory_client(&server);
    client
        .set_workspace_permission(&target.workspace, kuku_client::PermissionMode::Ask)
        .await
        .unwrap();
    let note = "Always include the median in project reports.";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"first","text":note,"create":{}}),
        )
        .await;
    let first = provider.next().await;
    assert!(
        first.request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "update_memory")
    );
    first.reply(mock_provider::tool_response(
        "update_memory",
        "save",
        json!({"text":note, "quote":note}),
    ));
    let waiting = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["status"] == "waiting")
        .await;
    let request = &waiting["agent"]["permission"];
    assert_eq!("update_memory", request["tool"]);
    assert_eq!(note, request["arguments"]["text"]);
    assert_eq!("project", request["arguments"]["scope"]);
    let summary = request["summary"].as_str().unwrap();
    assert!(
        summary.contains("project") && summary.contains(note),
        "{summary}"
    );
    assert_eq!(0, operations(&server, id, "memory_updated"));
    let before = client.memory_documents(&target).await.unwrap();
    assert!(before.documents.iter().all(|doc| doc.entries.is_empty()));
    provider.assert_idle();

    server.restart().await;
    let approve = json!({
        "type":"reply_permission","command_id":"allow","request_id":request["id"],"allow":true
    });
    server.submit(id, approve.clone()).await;
    assert_eq!(true, server.submit(id, approve).await["replayed"]);
    provider.next().await.reply(text_response("Report ready."));
    let settled = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["status"] == "idle")
        .await;
    assert_eq!(2, settled["agent"]["usage"]["model_requests"]);
    assert_eq!(1, operations(&server, id, "memory_updated"));
    assert_eq!("saved", settled["agent"]["memory"]["updates"][0]["status"]);
    assert_eq!(
        waiting["agent"]["memory"]["supplied"],
        settled["agent"]["memory"]["supplied"]
    );

    server.restart().await;
    let client = memory_client(&server);
    let head = EventStore::read_head(server.events_path(id)).unwrap();
    let current = client.memory_documents(&target).await.unwrap();
    assert_eq!(2, current.documents.len());
    let project = current
        .documents
        .iter()
        .find(|doc| doc.scope == MemoryScope::Project)
        .unwrap();
    assert_eq!(1, project.entries.len());
    assert_eq!(note, project.entries[0].text);
    assert_eq!("main", project.entries[0].origin.as_ref().unwrap().agent);
    assert_eq!(head, EventStore::read_head(server.events_path(id)).unwrap());
    provider.assert_idle();
}

#[tokio::test]
async fn memory_commands_reject_a_workspace_switch_even_for_identical_empty_documents() {
    let mut provider = ControlledProvider::start().await;
    let config = mock_provider::make_test_config(provider.port());
    let server = TestServer::start(config.clone()).await;
    let other = tempfile::tempdir().unwrap();
    let id = "memory-target";
    let target = Target {
        workspace: server.workspace.path().to_owned(),
        session_id: id.into(),
        agent: "main".into(),
    };
    let mut options = SessionOptions::new(&target.workspace, server.home.path(), config);
    options.session_id = Some(id.into());
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session.close().await.unwrap();

    let client = memory_client(&server);
    let opened = client.memory_documents(&target).await.unwrap();
    server
        .submit(
            id,
            json!({"type":"configure","command_id":"switch",
        "config":{"workspace":other.path()}}),
        )
        .await;
    let current = client.memory_documents(&target).await.unwrap();
    assert_eq!(opened.documents, current.documents);
    assert_ne!(opened.workspace, current.workspace);
    for (key, action) in [
        (
            "add",
            MemoryAction::Edit {
                workspace: opened.workspace.clone(),
                scope: MemoryScope::Project,
                before: None,
                after: Some("Keep reports short.".into()),
                version: String::new(),
            },
        ),
        (
            "mode",
            MemoryAction::SetMode {
                workspace: opened.workspace,
                mode: MemoryMode::Off,
            },
        ),
    ] {
        let command = Command {
            target: target.clone(),
            command_id: key.into(),
            recovery: None,
            action: Action::Memory { action },
        };
        let error = client.submit(&command).await.unwrap_err();
        assert_eq!(Some("invalid_request"), error.code());
        assert!(error.to_string().contains("workspace changed"), "{error}");
    }
    for workspace in [target.workspace.as_path(), other.path()] {
        assert_eq!(
            MemoryMode::Auto,
            MemoryMode::for_workspace(server.home.path(), workspace).unwrap()
        );
        assert!(
            !kuku::session::project_memory_path(server.home.path(), workspace)
                .unwrap()
                .exists()
        );
    }
    provider.assert_idle();
}

#[tokio::test]
async fn memory_mode_follows_the_selected_workspace_without_reopening_idle_sessions() {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    for id in ["reader", "editor"] {
        server
            .submit(
                id,
                json!({"type":"send","command_id":"start","text":"Check reports","create":{}}),
            )
            .await;
        provider.next().await.reply(text_response("Done."));
        server
            .wait_for_snapshot(id, "main", |view| view["agent"]["status"] == "idle")
            .await;
    }
    let other = tempfile::tempdir().unwrap();
    server.submit("reader", json!({"type":"create_agent","command_id":"peer","agent":"reviewer","config":{"workspace":other.path()}})).await;
    server.restart().await;
    let path = server.events_path("reader");
    let cursor = EventStore::read_head(&path).unwrap();
    server.submit("editor", json!({"type":"memory","command_id":"change","action":{"kind":"set_mode","workspace":server.workspace.path().canonicalize().unwrap(),"mode":"suggest"}})).await;
    assert_eq!(
        "suggest",
        server.snapshot("reader", "main").await["agent"]["memory"]["mode"]
    );
    assert_eq!(
        "auto",
        server.snapshot("reader", "reviewer").await["agent"]["memory"]["mode"]
    );
    let peer_path = kuku::session::project_memory_path(server.home.path(), other.path()).unwrap();
    std::fs::create_dir_all(peer_path.parent().unwrap()).unwrap();
    std::fs::write(peer_path, "- Reviewer only\n").unwrap();
    let peer = Target {
        workspace: server.workspace.path().to_owned(),
        session_id: "reader".into(),
        agent: "reviewer".into(),
    };
    let documents = memory_client(&server)
        .memory_documents(&peer)
        .await
        .unwrap();
    assert_eq!(other.path().canonicalize().unwrap(), documents.workspace);
    let documents = documents.documents;
    assert_eq!(1, documents.len());
    assert_eq!(MemoryScope::Project, documents[0].scope);
    assert_eq!("Reviewer only", documents[0].entries[0].text);
    let project = kuku::session::project_home(server.home.path(), server.workspace.path()).unwrap();
    std::fs::write(project.join("memory.mode"), "invalid").unwrap();
    assert_eq!(
        "off",
        server.snapshot("reader", "main").await["agent"]["memory"]["mode"]
    );
    server.close().await;
    assert_eq!(cursor, EventStore::read_head(path).unwrap());
    provider.assert_idle();
}

#[tokio::test]
async fn session_listing_keeps_healthy_sessions_when_one_journal_is_corrupt() {
    let mock = mock_provider::start_mock_provider().await;
    let server = TestServer::start(mock_provider::make_test_config(mock.port())).await;
    let healthy = server.events_path("healthy-session");
    EventStore::open(&healthy).unwrap();
    let damaged = server.events_path("damaged-session");
    std::fs::create_dir_all(damaged.parent().unwrap()).unwrap();
    std::fs::write(&damaged, b"{this is not a valid record}\n").unwrap();

    let response = server
        .request(wreq::Method::GET, "/sessions")
        .query(&[("workspace", server.workspace.path())])
        .send()
        .await
        .unwrap();
    assert_eq!(200, response.status());
    let body = response.json::<Value>().await.unwrap();
    let sessions = body["sessions"].as_array().unwrap();
    assert_eq!(1, sessions.len());
    assert_eq!("healthy-session", sessions[0]["session_id"]);
}

#[tokio::test]
async fn first_send_returns_one_durable_receipt_after_response_loss_and_restart() {
    let mock = mock_provider::start_mock_provider().await;
    let provider = mock.mock(|when, then| {
        when.method(Method::POST).path("/v1/messages");
        then.status(200).body(text_response("one result"));
    });
    let mut server = TestServer::start(mock_provider::make_test_config(mock.port())).await;
    let fixture: Value =
        serde_json::from_str(include_str!("common/fixtures/interactive-protocol.json")).unwrap();
    let mut send = fixture["first_send"].clone();
    send["workspace"] = json!(server.workspace.path());
    send["create"] = json!({"reasoning_effort":"high"});
    let id = "first-send-lost-response";
    let unconsumed = server.command_response(id, send.clone()).await;
    assert_eq!(200, unconsumed.status());
    drop(unconsumed);
    let receipt = server
        .session_request(id, "receipts/send-example", &[])
        .send()
        .await
        .unwrap();
    assert_eq!(200, receipt.status());
    let original = receipt.json::<Value>().await.unwrap()["receipt"].clone();
    assert_eq!(
        fixture["receipt"]["receipt"]["command_id"],
        original["command_id"]
    );
    assert_eq!(fixture["receipt"]["receipt"]["agent"], original["agent"]);
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "one result"
        })
        .await;
    server.restart().await;
    let mut changed = (**server.state.config.load()).clone();
    changed
        .providers
        .get_mut("anthropic")
        .unwrap()
        .options
        .reasoning_efforts = Some(vec!["none".into()]);
    server.state.config.store(Arc::new(changed));
    let replay = server.submit(id, send.clone()).await;
    assert_eq!(true, replay["replayed"]);
    assert_eq!(original, replay["receipt"]);

    send["text"] = json!("different first intent");
    let (status, conflict) = server.command(id, send).await;
    assert_eq!(409, status);
    assert_eq!("session_creation_conflict", conflict["code"]);
    assert_eq!(1, operations(&server, id, "input_delivered"));
    provider.assert_hits(1);
}

#[tokio::test]
async fn a_preset_patch_validates_the_new_name_and_keeps_explicit_overrides() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "preset-patch";
    server
        .submit(id, json!({
            "type":"send","command_id":"first","text":"review",
            "create":{"preset":"review","tools":["read_file"],"instructions":"Only read the file."}
        }))
        .await;
    finish_work(&server, id, provider.next().await).await;

    let mut patch = json!({
        "type":"send","command_id":"second","text":"explore",
        "config_patch":{"preset":"missing-preset"}
    });
    let (status, error) = server.command(id, patch.clone()).await;
    assert_eq!(400, status, "{error}");
    assert_eq!("invalid_request", error["code"]);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("missing-preset")
    );
    assert_eq!(1, operations(&server, id, "input_delivered"));
    assert_eq!(
        "review",
        server.snapshot(id, "main").await["agent"]["config"]["preset"]
    );
    provider.assert_idle();

    patch["config_patch"]["preset"] = json!("explore");
    let sent = server.submit(id, patch).await;
    assert_eq!(false, sent["replayed"]);
    let call = provider.next().await;
    let view = server.snapshot(id, "main").await;
    let config = &view["agent"]["config"];
    assert_eq!("explore", config["preset"]);
    assert_eq!(json!(["read_file"]), config["tools"]);
    assert_eq!("Only read the file.", config["instructions"]);
    call.reply(text_response("Explored."));
    server
        .wait_for_snapshot(id, "main", |view| {
            view["agent"]["last_output"] == "Explored."
        })
        .await;
    provider.assert_idle();
}

#[tokio::test]
async fn invalid_first_model_leaves_no_journal_and_can_be_corrected_on_the_same_session() {
    let mock = mock_provider::start_mock_provider().await;
    let provider = mock.mock(|when, then| {
        when.method(Method::POST)
            .path("/v1/messages")
            .body_contains("keep this original prompt");
        then.status(200).body(text_response("corrected route"));
    });
    let config = mock_provider::make_test_config(mock.port());
    let server = TestServer::start(config).await;
    let id = "correct-first-model";
    let (status, rejected) = server
        .command(
            id,
            json!({
                "type":"send","command_id":"invalid-model","text":"keep this original prompt","create":{},
                "config_patch":{"connection":"anthropic"}
            }),
        )
        .await;
    assert_eq!(400, status);
    assert_eq!("invalid_request", rejected["code"]);
    assert!(!server.events_path(id).exists());
    let mut send = json!({
        "type":"send","command_id":"invalid-model","text":"keep this original prompt",
        "create":{"preset":"review","reasoning_effort":"unsupported"}
    });
    let (status, rejected) = server.command(id, send.clone()).await;
    assert_eq!(400, status);
    assert_eq!("model_configuration", rejected["code"]);
    assert!(!server.events_path(id).exists());
    let listed: Value = server
        .request(wreq::Method::GET, "/sessions")
        .query(&[("workspace", server.workspace.path())])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(json!([]), listed["sessions"]);
    let missing = server
        .session_request(id, "receipts/invalid-model", &[])
        .send()
        .await
        .unwrap();
    assert_eq!(404, missing.status());

    send["command_id"] = json!("fixed-model");
    send["create"]["reasoning_effort"] = json!("low");
    let acknowledgement = server.submit(id, send).await;
    assert_eq!("fixed-model", acknowledgement["receipt"]["command_id"]);
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "corrected route"
        })
        .await;
    assert_eq!(1, operations(&server, id, "session_claimed"));
    assert_eq!(1, operations(&server, id, "input_delivered"));
    provider.assert_hits(1);
}

#[tokio::test]
async fn compatible_model_preview_and_first_send_leave_undeclared_reasoning_unset() {
    let mock = mock_provider::start_mock_provider().await;
    let provider = mock.mock(|when, then| {
        when.method(Method::POST)
            .path("/v1/messages")
            .header("x-api-key", "test-key")
            .json_body_partial(r#"{"model":"claude-haiku-4-5-20251001","stream":true}"#)
            .matches(|request| {
                serde_json::from_slice::<Value>(request.body.as_deref().unwrap_or_default())
                    .is_ok_and(|body| {
                        ["thinking", "output_config", "reasoning", "reasoning_effort"]
                            .iter()
                            .all(|key| body.get(key).is_none())
                    })
            });
        then.status(200)
            .body(text_response("compatible model result"));
    });
    let mut config = mock_provider::make_test_config(mock.port());
    config.providers.get_mut("anthropic").unwrap().options = Default::default();
    let haiku = ModelRef::new("anthropic", "claude-haiku-4-5-20251001");
    let settings = config.models[&config.default_model].clone();
    config.models.insert(haiku.clone(), settings.clone());
    config.models.insert(
        ModelRef::new("anthropic", "unavailable-settings"),
        kuku::config::ModelConfig {
            reasoning_effort: Some("none".into()),
            ..settings
        },
    );
    config.default_model = haiku;
    let server = TestServer::start(config).await;

    let response = server
        .request(wreq::Method::GET, "/models/resolve")
        .send()
        .await
        .unwrap();
    assert_eq!(200, response.status());
    let selection = response.json::<Value>().await.unwrap()["selection"].clone();
    assert_eq!("claude-haiku-4-5-20251001", selection["model"]);
    assert_eq!(48_000, selection["max_output_tokens"]);
    assert_eq!("compatible", selection["capabilities"]["profile"]);
    assert_eq!(json!([]), selection["capabilities"]["reasoning_efforts"]);
    assert_eq!("off", selection["settings"]["requested_reasoning_effort"]);
    assert_eq!(Value::Null, selection["settings"]["reasoning_effort"]);

    let invalid = server
        .request(wreq::Method::GET, "/models/resolve")
        .query(&[
            ("connection", "anthropic"),
            ("model", "unavailable-settings"),
        ])
        .send()
        .await
        .unwrap();
    assert_eq!(400, invalid.status());
    assert_eq!(
        "model_configuration",
        invalid.json::<Value>().await.unwrap()["code"]
    );
    provider.assert_hits(0);

    let id = "compatible-haiku";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"compatible-first","text":"Use the default model","create":{}}),
        )
        .await;
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "compatible model result"
        })
        .await;
    provider.assert_hits(1);
}

#[tokio::test]
async fn exact_model_pair_controls_http_requests_and_session_defaults() {
    let mut first = ControlledProvider::start().await;
    let mut second = ControlledProvider::start().await;
    let mut config = mock_provider::make_test_config(first.port());
    let original = config.default_model.clone();
    let alternate = ModelRef::new("alternate", &original.model);
    let mut provider = config.providers[&original.connection].clone();
    provider.base_url = format!("http://127.0.0.1:{}", second.port());
    config
        .providers
        .insert(alternate.connection.clone(), provider);
    config.models.insert(
        alternate.clone(),
        kuku::config::ModelConfig {
            max_output_tokens: Some(1024),
            ..config.models[&original].clone()
        },
    );
    let server = TestServer::start(config.clone()).await;
    let catalog: Value = server
        .request(wreq::Method::GET, "/models")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(json!(original), catalog["default_model"]);
    assert_eq!(2, catalog["models"].as_array().unwrap().len());

    let old_session = "original-default";
    server
        .submit(
            old_session,
            json!({"type":"send","command_id":"old-first","text":"first","create":{}}),
        )
        .await;
    let call = first.next().await;
    assert_eq!(original.model, call.request["model"]);
    assert_eq!(48_000, call.request["max_tokens"]);
    call.reply(text_response("original result"));
    server
        .wait_for_snapshot(old_session, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "original result"
        })
        .await;
    second.assert_idle();

    config.default_model = alternate.clone();
    server.state.config.store(Arc::new(config));
    server
        .submit(
            old_session,
            json!({"type":"send","command_id":"old-again","text":"Use the same model"}),
        )
        .await;
    let call = first.next().await;
    assert_eq!(48_000, call.request["max_tokens"]);
    call.reply(text_response("original default retained"));
    server
        .wait_for_snapshot(old_session, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "original default retained"
        })
        .await;

    server.submit(
        "new-default",
        json!({"type":"send","command_id":"new-first","text":"Use the new default","create":{}}),
    ).await;
    let call = second.next().await;
    assert_eq!(alternate.model, call.request["model"]);
    assert_eq!(1024, call.request["max_tokens"]);
    call.reply(text_response("new default applied"));
    server
        .wait_for_snapshot("new-default", "main", |snapshot| {
            snapshot["agent"]["last_output"] == "new default applied"
        })
        .await;

    server
        .submit(
            old_session,
            json!({
                "type":"send","command_id":"old-switch","text":"Use the alternate connection",
                "config_patch":{"connection":alternate.connection,"model":alternate.model}
            }),
        )
        .await;
    let call = second.next().await;
    assert_eq!(alternate.model, call.request["model"]);
    assert_eq!(1024, call.request["max_tokens"]);
    call.reply(text_response("old agent switched"));
    server
        .wait_for_snapshot(old_session, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "old agent switched"
        })
        .await;
    first.assert_idle();
}

#[tokio::test]
async fn multiple_projects_share_one_host_and_each_agent_resolves_its_named_connection() {
    let first = mock_provider::start_mock_provider().await;
    let second = mock_provider::start_mock_provider().await;
    mock_provider::mock_text_response(&first, "first result");
    let selected = second.mock(|when, then| {
        when.method(Method::POST)
            .path("/v1/messages")
            .body_contains("second material")
            .matches(|request| {
                !String::from_utf8_lossy(request.body.as_deref().unwrap_or_default())
                    .contains("first material")
            });
        then.status(200).body(text_response("second result"));
    });
    let mut config = mock_provider::make_test_config(first.port());
    let mut connection = config.providers["anthropic"].clone();
    connection.base_url = second.base_url();
    config.providers.insert("secondary".into(), connection);
    let model = config.default_model.model.clone();
    config.models.insert(
        ModelRef::new("secondary", &model),
        config.models[&config.default_model].clone(),
    );
    let server = TestServer::start(config).await;
    let workspace = tempfile::tempdir().unwrap();
    let id = "shared-service";
    server.submit(id, json!({"type":"send","command_id":"same","text":"first material","create":{"connection":"anthropic","model":model}})).await;
    server.submit(id, json!({"type":"send","command_id":"same","text":"second material","workspace":workspace.path(),
        "create":{"connection":"secondary","model":model}})).await;

    let snapshot = server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "first result"
        })
        .await;
    assert_eq!("anthropic", snapshot["selection"]["connection"]);
    let second_workspace = workspace.path().canonicalize().unwrap();
    let seen = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response: Value = server
                .request(wreq::Method::GET, &format!("/sessions/{id}/snapshot"))
                .query(&[("workspace", second_workspace.to_str().unwrap())])
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            if response["agent"]["last_output"] == "second result" {
                break response;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!("secondary", seen["selection"]["connection"]);
    assert_eq!(json!(second_workspace), seen["workspace"]);
    selected.assert_hits(1);
}

#[tokio::test]
async fn first_send_completes_a_creation_claim_left_by_a_failed_process() {
    let mock = mock_provider::start_mock_provider().await;
    mock_provider::mock_text_response(&mock, "recovered");
    let config = mock_provider::make_test_config(mock.port());
    let server = TestServer::start(config.clone()).await;
    let id = "started-before-crash";
    let mut options = SessionOptions::new(server.workspace.path(), server.home.path(), config);
    options.session_id = Some(id.into());
    let original = Input::new("original", "main", "recover the original input");
    let claimed = Session::open_for_creation(options, &original, &AgentConfig::default())
        .await
        .unwrap();
    drop(claimed);
    assert_eq!(1, operations(&server, id, "session_claimed"));
    assert_eq!(0, operations(&server, id, "input_delivered"));
    let absent = server
        .session_request(id, "receipts/original", &[])
        .send()
        .await
        .unwrap();
    assert_eq!(404, absent.status());
    assert_eq!(
        "receipt_not_found",
        absent.json::<Value>().await.unwrap()["code"]
    );

    let first_line = std::fs::read(server.events_path(id))
        .unwrap()
        .split_inclusive(|byte| *byte == b'\n')
        .next()
        .unwrap()
        .len();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(server.events_path(id))
        .unwrap();
    file.set_len(first_line as u64).unwrap();
    file.sync_all().unwrap();
    drop(file);

    let payload = json!({"type":"send","command_id":"original","text":original.text,"create":{}});
    let mut independent = payload.clone();
    independent["command_id"] = json!("independent");
    let (status, conflict) = server.command(id, independent).await;
    assert_eq!(409, status);
    assert_eq!("session_creation_conflict", conflict["code"]);
    let acknowledged = server.submit(id, payload).await;
    assert_eq!(false, acknowledged["replayed"]);
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "recovered"
        })
        .await;
    assert_eq!(1, operations(&server, id, "session_claimed"));
    assert_eq!(1, operations(&server, id, "agent_created"));
    assert_eq!(1, operations(&server, id, "input_delivered"));
}

#[tokio::test]
async fn replay_only_refuses_an_uncommitted_send_without_creating_a_session() {
    let mock = mock_provider::start_mock_provider().await;
    let server = TestServer::start(mock_provider::make_test_config(mock.port())).await;
    let response = server.request(wreq::Method::POST, "/sessions/uncommitted/commands?replay_only=true")
        .json(&json!({"type":"send","workspace":server.workspace.path(),"agent":"main","command_id":"send","text":"do not create","create":{}}))
        .send().await.unwrap();
    assert_eq!(404, response.status());
    assert_eq!(
        "receipt_not_found",
        response.json::<Value>().await.unwrap()["code"]
    );
    assert!(!server.events_path("uncommitted").exists());
}

#[tokio::test]
async fn image_directories_follow_markers_through_delivery_receipts_and_drafts() {
    use kuku::config::{ModelCapabilityDeclaration, ModelCapabilityEntry};

    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==";
    let mut provider = ControlledProvider::start().await;
    let mut config = mock_provider::make_test_config(provider.port());
    let options = &mut config.providers.get_mut("anthropic").unwrap().options;
    options.model_capabilities.insert(
        config.default_model.model.clone(),
        ModelCapabilityEntry {
            manual: Some(ModelCapabilityDeclaration {
                input_modalities: Some(vec!["text".into(), "image".into()]),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let mut server = TestServer::start(config).await;
    let id = "image-directories";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"start","text":"Start","create":{}}),
        )
        .await;
    let held = provider.next().await;
    let send = json!({
        "type":"send", "command_id":"pictures", "timing":"next_turn", "text":"[A] [B]",
        "images":[
            {"offset":4, "label":"[B]", "data":PNG, "source_dir":"设计/screens"},
            {"offset":0, "label":"[A]", "data":PNG}
        ]
    });
    let mut invalid = send.clone();
    invalid["images"][0]["source_dir"] = json!("/private/local");
    let (status, error) = server.command(id, invalid).await;
    assert_eq!(400, status);
    assert!(!error.to_string().contains("/private/local"));

    let original = server.submit(id, send.clone()).await;
    let queued: Value = server
        .session_request(id, "queued/pictures/draft", &[("agent", "main")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(queued["images"][0]["label"], "[A]");
    assert!(queued["images"][0].get("source_dir").is_none());
    assert_eq!(queued["images"][1]["label"], "[B]");
    assert_eq!(queued["images"][1]["source_dir"], "设计/screens");
    held.reply(text_response("Ready"));
    provider.next().await.reply(text_response("Done"));
    server
        .wait_for_snapshot(id, "main", |view| view["agent"]["last_output"] == "Done")
        .await;
    server.restart().await;

    let event = EventStore::replay(server.events_path(id)).unwrap().into_iter()
        .find(|event| matches!(&event.payload, EventPayload::MessageUser { images, .. } if !images.is_empty()))
        .unwrap();
    let draft: Value = server
        .session_request(
            id,
            &format!("events/{}/draft", event.id),
            &[("agent", "main")],
        )
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(draft, queued);
    assert_eq!(
        server.submit(id, send.clone()).await["receipt"],
        original["receipt"]
    );
    let mut changed = send;
    changed["images"][0]["source_dir"] = json!("elsewhere");
    let (status, error) = server.command(id, changed).await;
    assert_eq!(409, status);
    assert_eq!(error["code"], "command_conflict");

    let other = tempfile::tempdir().unwrap();
    server
        .submit(
            id,
            json!({
                "type":"configure", "command_id":"switch", "config":{"workspace":other.path()}
            }),
        )
        .await;
    for closed in [false, true] {
        if closed {
            server.restart().await;
        }
        let switched: Value = server
            .session_request(
                id,
                &format!("events/{}/draft", event.id),
                &[("agent", "main")],
            )
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(switched["images"][1]["data"], PNG);
        assert!(switched["images"][1].get("source_dir").is_none());
        assert!(!switched.to_string().contains("source_workspace_hash"));
    }
    provider.assert_idle();
}

#[tokio::test]
async fn busy_delivery_is_durable_and_rejects_conflicting_payload_recipient_timing_and_config() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = "busy-deliveries";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"first","text":"hold for deliveries","create":{}}),
        )
        .await;
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "running"
        })
        .await;
    let held = provider.next().await;
    let queued_payload = json!({"type":"send","command_id":"queued","text":"keep for later","timing":"next_turn","config_patch":{"no_agents":true},"channel":"kuku CLI"});
    let delivery = server.submit(id, queued_payload.clone()).await;
    assert_eq!("queued", delivery["status"]);
    assert_eq!(
        "kuku CLI",
        server.snapshot(id, "main").await["pending"][0]["input"]["channel"]
    );
    assert_eq!(
        delivery["receipt"],
        server.submit(id, queued_payload.clone()).await["receipt"]
    );
    for (field, change) in [
        ("text", json!("changed")),
        ("channel", json!("kuku TUI")),
        ("agent", json!("other")),
        ("timing", json!("steer")),
        ("config_patch", json!({"no_skills":true})),
    ] {
        let mut changed = queued_payload.clone();
        changed[field] = change;
        let (status, conflict) = server.command(id, changed).await;
        assert_eq!(409, status);
        assert_eq!("command_conflict", conflict["code"]);
    }
    let withdrawal = json!({"type":"withdraw","command_id":"withdraw","input_command_id":"queued"});
    let withdrawn = server.submit(id, withdrawal.clone()).await;
    assert_eq!("withdrawn", withdrawn["status"]);
    assert_eq!(
        withdrawn["receipt"],
        server.submit(id, withdrawal).await["receipt"]
    );
    let slots = server.state.run_manager.lock().await.active_run_ids();
    assert_eq!(1, slots.len());
    held.reply(text_response("ready"));
    server
        .wait_for_snapshot(id, "main", |snapshot| snapshot["agent"]["status"] == "idle")
        .await;
    let accepted = server
        .submit(
            id,
            json!({"type":"withdraw","command_id":"too-late","input_command_id":"first"}),
        )
        .await;
    assert_eq!("accepted", accepted["status"]);
    assert_eq!(2, operations(&server, id, "input_delivered"));
    provider.assert_idle();
}

#[tokio::test]
async fn external_inputs_are_read_only_in_the_http_queue() {
    let mock = mock_provider::start_mock_provider().await;
    let config = mock_provider::make_test_config(mock.port());
    let server = TestServer::start(config.clone()).await;
    let id = "external-input";
    let mut options = SessionOptions::new(server.workspace.path(), server.home.path(), config);
    options.session_id = Some(id.into());
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input {
            activation: Activation::Enqueue,
            source: InputSource::External("issues".into()),
            ..Input::new("issue", "main", "[from: user] new issue")
        })
        .unwrap();
    session.close().await.unwrap();
    let source = json!({"kind":"external","identity":"issues"});
    assert_eq!(
        source,
        server.snapshot(id, "main").await["pending"][0]["input"]["source"]
    );
    let draft = server
        .session_request(id, "queued/issue/draft", &[("agent", "main")])
        .send()
        .await
        .unwrap();
    assert!(draft.status().is_client_error());
    for body in [
        json!({"type":"replace_queued", "command_id":"edit","input_command_id":"issue","text":"updated"}),
        json!({"type":"withdraw", "command_id":"remove","input_command_id":"issue"}),
    ] {
        assert!(
            server
                .command_response(id, body)
                .await
                .status()
                .is_client_error()
        );
    }
    assert_eq!(
        source,
        server.snapshot(id, "main").await["pending"][0]["input"]["source"]
    );
}

#[tokio::test]
async fn queued_replacement_replays_and_observes_exact_delivery_ids_after_restart() {
    let mock = mock_provider::start_mock_provider().await;
    let reply = mock.mock(|when, then| {
        when.method(Method::POST)
            .path("/v1/messages")
            .body_contains("edited follow-up");
        then.status(200)
            .body(text_response("edited delivery accepted"));
    });
    let config = mock_provider::make_test_config(mock.port());
    let mut server = TestServer::start(config.clone()).await;
    let id = "queued-replacement";
    let mut options = SessionOptions::new(server.workspace.path(), server.home.path(), config);
    options.session_id = Some(id.into());
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    for command_id in ["first", "second"] {
        session
            .send(Input {
                activation: Activation::Enqueue,
                timing: InputTiming::NextTurn,
                channel: Some("kuku CLI".into()),
                ..Input::new(command_id, "main", "identical follow-up")
            })
            .unwrap();
    }
    session.close().await.unwrap();
    let start = server.snapshot(id, "main").await;
    let after = start["cursor"].as_u64().unwrap().to_string();

    let replacement = json!({"type":"replace_queued", "command_id":"replacement", "channel":"kuku TUI",
        "input_command_id":"first", "text":"edited follow-up", "agent":"main", "workspace":server.workspace.path()});
    let unconsumed = server.command_response(id, replacement.clone()).await;
    assert_eq!(200, unconsumed.status());
    drop(unconsumed);
    let snapshot = server.snapshot(id, "main").await;
    assert_eq!(
        "replacement",
        snapshot["pending"][0]["receipt"]["command_id"]
    );
    assert_eq!("edited follow-up", snapshot["pending"][0]["input"]["text"]);
    assert_eq!("kuku TUI", snapshot["pending"][0]["input"]["channel"]);
    assert_eq!("kuku CLI", snapshot["pending"][1]["input"]["channel"]);
    assert_eq!("next_turn", snapshot["pending"][0]["input"]["timing"]);
    assert_eq!(start["pending"][1], snapshot["pending"][1]);
    let receipt = snapshot["pending"][0]["receipt"].clone();

    server.restart().await;
    let reopened = server.snapshot(id, "main").await;
    assert_eq!(snapshot["pending"], reopened["pending"]);
    for (key, status) in [("first", "withdrawn"), ("replacement", "queued")] {
        let found: Value = server
            .session_request(id, &format!("receipts/{key}"), &[])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(true, found["ok"]);
        assert_eq!(key, found["receipt"]["command_id"]);
        assert_eq!(status, found["status"]);
    }
    let replay: Value = server
        .request(wreq::Method::POST, &format!("/sessions/{id}/commands"))
        .query(&[("replay_only", true)])
        .json(&replacement)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(true, replay["replayed"]);
    assert_eq!(receipt, replay["receipt"]);
    assert_eq!("queued", replay["status"]);
    let mut changed_client = replacement.clone();
    changed_client["channel"] = json!("kuku CLI");
    assert_eq!(409, server.command(id, changed_client).await.0);
    let mut conflicting = replacement.clone();
    conflicting["input_command_id"] = json!("second");
    let (status, conflict) = server.command(id, conflicting).await;
    assert_eq!(409, status);
    assert_eq!("command_conflict", conflict["code"]);

    server
        .submit(
            id,
            json!({"type":"withdraw", "command_id":"withdraw-second", "input_command_id":"second"}),
        )
        .await;
    server
        .submit(id, json!({"type":"advance", "command_id":"resume"}))
        .await;
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "edited delivery accepted"
        })
        .await;
    let replayed = server.submit(id, replacement).await;
    assert_eq!(receipt, replayed["receipt"]);
    assert_eq!(true, replayed["replayed"]);
    assert_eq!("accepted", replayed["status"]);
    let (status, rejected) = server
        .command(
            id,
            json!({"type":"replace_queued", "command_id":"late",
        "input_command_id":"replacement", "text":"past the admission boundary"}),
        )
        .await;
    assert_eq!(409, status);
    assert_eq!("input_not_queued", rejected["code"]);
    let missing = server
        .session_request(id, "receipts/late", &[])
        .send()
        .await
        .unwrap();
    assert_eq!(404, missing.status());
    assert_eq!(1, operations(&server, id, "input_replacement"));

    let mut stream = server
        .session_request(id, "observe", &[("agent", "main"), ("after", &after)])
        .send()
        .await
        .unwrap()
        .bytes_stream();
    let mut buffer = Vec::new();
    let deliveries = tokio::time::timeout(Duration::from_secs(10), async {
        let mut deliveries = Vec::new();
        while deliveries.len() < 3 {
            let frame =
                common::stream::next_json_line(&mut stream, &mut buffer, "queued delivery").await;
            if let Some(delivery) = frame.get("delivery") {
                deliveries.push(delivery.clone());
            }
        }
        deliveries
    })
    .await
    .unwrap();
    assert_eq!(
        vec![
            json!({"status":"replaced", "input_id":"first", "replacement_id":"replacement"}),
            json!({"status":"withdrawn", "input_id":"second"}),
            json!({"status":"accepted", "receipt_ids":[receipt["event_id"]]}),
        ],
        deliveries
    );
    let admitted: Vec<_> = EventStore::replay(server.events_path(id))
        .unwrap()
        .into_iter()
        .filter_map(|event| match event.payload {
            EventPayload::MessageUser { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert_eq!(vec!["edited follow-up"], admitted);
    reply.assert_hits(1);
}

#[tokio::test]
async fn a_late_stop_cannot_cancel_a_replacement_execution() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "cancel-exact-execution";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"first","text":"first work","create":{}}),
        )
        .await;
    let first = provider.next().await;
    let snapshot = server.snapshot(id, "main").await;
    let previous = snapshot["agent"]["execution_id"].as_u64().unwrap();
    let stop = json!({"type":"cancel","command_id":"old-stop","execution_id":previous});
    let cancelled = server.submit(id, stop.clone()).await;
    server
        .submit(
            id,
            json!({"type":"send","command_id":"new","text":"replacement work"}),
        )
        .await;
    let replacement = provider.next().await;
    drop(first);
    let current = server.snapshot(id, "main").await;
    assert_ne!(previous, current["agent"]["execution_id"].as_u64().unwrap());
    let (status, stale) = server
        .command(
            id,
            json!({"type":"cancel","command_id":"stale","execution_id":previous}),
        )
        .await;
    assert_eq!(409, status);
    assert_eq!("execution_not_active", stale["code"]);
    let replayed = server.submit(id, stop).await;
    assert_eq!(cancelled["receipt"], replayed["receipt"]);
    replacement.reply(text_response("replacement finished"));
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "replacement finished"
        })
        .await;
}

async fn start_work(
    server: &TestServer,
    provider: &mut ControlledProvider,
    id: &str,
) -> ProviderCall {
    let command = json!({"type":"send","command_id":"start","text":id,"create":{}});
    server.submit(id, command).await;
    provider.next().await
}

async fn finish_work(server: &TestServer, id: &str, call: ProviderCall) {
    call.reply(text_response("Done"));
    server
        .wait_for_snapshot(id, "main", |view| view["agent"]["last_output"] == "Done")
        .await;
}

async fn assert_execution_limit(server: &TestServer, id: &str, command: Value) {
    let (status, problem) = server.command(id, command).await;
    assert_eq!(429, status, "{problem}");
    assert_eq!("execution_limit", problem["code"]);
}

async fn assert_replays(
    server: &TestServer,
    id: &str,
    mut command: Value,
    mut expected: Value,
    conflict: (&str, Value),
) {
    command["workspace"] = json!(server.workspace.path());
    command["agent"] = json!("main");
    expected["replayed"] = json!(true);
    let mut changed = command.clone();
    changed[conflict.0] = conflict.1;
    for replay_only in [true, false] {
        let submit = |body: &Value| {
            server
                .request(wreq::Method::POST, &format!("/sessions/{id}/commands"))
                .query(&[("replay_only", replay_only)])
                .json(body)
                .send()
        };
        let response = submit(&command).await.unwrap();
        assert_eq!(200, response.status());
        assert_eq!(expected, response.json::<Value>().await.unwrap());
        let response = submit(&changed).await.unwrap();
        assert_eq!(409, response.status());
        assert_eq!(
            "command_conflict",
            response.json::<Value>().await.unwrap()["code"]
        );
    }
}

#[test]
#[ignore = "subprocess fixture for the background Job capacity test"]
fn capacity_gate() {
    if std::path::Path::new("capacity-gate").exists() {
        kuku::test_support::run_gated_tool(Duration::from_secs(20)).unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_finished_job_waits_for_the_occupied_execution_slot() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = "job-capacity";
    std::fs::write(server.workspace.path().join("capacity-gate"), "").unwrap();
    start_work(&server, &mut provider, id)
        .await
        .reply(mock_provider::tool_response(
            "run_command",
            "launch",
            json!({
                "program":std::env::current_exe().unwrap(),
                "args":["--ignored","--exact","capacity_gate","--nocapture"],
                "title":"Wait for the capacity gate",
                "background":true
            }),
        ));
    provider.next().await.reply(text_response("Started."));
    server
        .wait_for_snapshot(id, "main", |view| {
            view["agent"]["status"] == "idle" && view["agent"]["running_jobs"] == 1
        })
        .await;

    let occupied = start_work(&server, &mut provider, "occupied").await;
    std::fs::write(server.workspace.path().join("release-tool"), "").unwrap();
    let queued = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["running_jobs"] == 0)
        .await;
    assert_eq!("idle", queued["agent"]["status"]);
    assert_eq!(1, queued["agent"]["pending_inputs"]);
    assert_eq!(1, operations(&server, id, "execution_started"));
    assert_execution_limit(
        &server,
        id,
        json!({"type":"advance","command_id":"advance"}),
    )
    .await;
    provider.assert_idle();

    finish_work(&server, "occupied", occupied).await;
    let resumed = provider.next().await;
    assert!(
        resumed.request["messages"]
            .to_string()
            .contains("Job job-1 (run_command): Completed")
    );
    finish_work(&server, id, resumed).await;
    assert_eq!(2, operations(&server, id, "execution_started"));
    provider.assert_idle();
}

#[tokio::test]
async fn a_queued_retry_behind_an_oversized_input_returns_its_original_receipt() {
    let mut provider = ControlledProvider::start().await;
    let config = mock_provider::make_test_config(provider.port());
    let server = TestServer::start(config.clone()).await;
    let id = "reduced-limit";
    let mut options = SessionOptions::new(server.workspace.path(), server.home.path(), config);
    options.session_id = Some(id.into());
    let size = options.limits.max_input_bytes + 1;
    options.limits.max_input_bytes = size;
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
        .send(Input {
            activation: Activation::Enqueue,
            ..Input::new("large", "main", "x".repeat(size))
        })
        .unwrap();
    session.close().await.unwrap();

    let send = json!({"type":"send","command_id":"later","text":"still queued"});
    let queued = server.submit(id, send.clone()).await;
    assert_eq!("queued", queued["status"]);
    assert_replays(&server, id, send, queued, ("text", json!("different"))).await;
    assert_eq!(0, operations(&server, id, "execution_started"));
    provider.assert_idle();
}

#[tokio::test]
async fn send_message_waits_for_independent_capacity_and_respects_wake_false() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = "sender-only-instruction";
    let sender = start_work(&server, &mut provider, id).await;
    for target in ["worker", "silent"] {
        server
            .submit(
                id,
                json!({"type":"create_agent","command_id":target,"agent":target,"config":{}}),
            )
            .await;
    }
    sender.reply(mock_provider::tool_response(
        "send_message",
        "silent-note",
        json!({"to":"silent","message":"For later.","wake":false}),
    ));
    provider.next().await.reply(mock_provider::tool_response(
        "send_message",
        "active-note",
        json!({"to":"worker","message":"Check the change."}),
    ));
    let sender = provider.next().await;
    assert!(sender.request["messages"].to_string().contains(id));
    let queued = server.snapshot(id, "worker").await;
    assert_eq!("idle", queued["agent"]["status"]);
    assert_eq!("Check the change.", queued["pending"][0]["input"]["text"]);
    assert_eq!(1, operations(&server, id, "execution_started"));
    provider.assert_idle();

    finish_work(&server, id, sender).await;
    let worker = provider.next().await;
    assert_eq!(
        1,
        worker.request["messages"]
            .to_string()
            .matches("Check the change.")
            .count()
    );
    worker.reply(text_response("Checked."));
    server
        .wait_for_snapshot(id, "worker", |view| {
            view["agent"]["last_output"] == "Checked."
        })
        .await;
    let silent = server.snapshot(id, "silent").await;
    assert_eq!("idle", silent["agent"]["status"]);
    assert_eq!("For later.", silent["pending"][0]["input"]["text"]);
    assert_eq!(2, operations(&server, id, "execution_started"));
    provider.assert_idle();
}

#[tokio::test]
async fn next_turn_send_cannot_wake_a_recovered_question_reply_at_capacity() {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "queued-question-reply";
    let first = start_work(&server, &mut provider, id).await;
    first.reply(mock_provider::tool_response(
        "ask_user",
        "question",
        json!({"question":"Which name?","options":["Ada","Ren"],"required":true}),
    ));
    provider
        .next()
        .await
        .reply(text_response("Waiting for a name."));
    let waiting = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["status"] == "waiting")
        .await;
    let answer = json!({
        "type":"reply_question","command_id":"answer","text":"chosen-name","channel":"kuku Web",
        "request_id":waiting["agent"]["questions"][0]["id"]
    });
    let mut reply = server.submit(id, answer.clone()).await;
    finish_work(&server, id, provider.next().await).await;
    server.restart_after_reply(id, &reply).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    assert_eq!(1, operations(&server, id, "question_replied"));
    // Opening the recovered Session makes its queued reply eligible for dispatch.
    let ongoing = start_work(&server, &mut provider, "occupied").await;
    let recovered = server.snapshot(id, "main").await;
    let input = &recovered["pending"][0]["input"];
    assert_eq!("kuku Web", input["channel"]);
    assert_eq!(
        json!({"kind":"question_reply","identity":{
            "request":answer["request_id"],"turn":waiting["agent"]["turn"],
            "question":"Which name?","required":true
        }}),
        input["source"]
    );
    reply["status"] = json!("queued");
    assert_replays(&server, id, answer, reply, ("channel", json!("kuku TUI"))).await;

    let next =
        json!({"type":"send","command_id":"next","text":"separate-task","timing":"next_turn"});
    let queued = server.submit(id, next.clone()).await;
    assert_eq!("queued", queued["status"]);
    assert_eq!(1, operations(&server, id, "execution_started"));
    assert_replays(&server, id, next, queued, ("timing", json!("steer"))).await;
    let blocked = server.snapshot(id, "main").await;
    assert_eq!("waiting", blocked["agent"]["status"]);
    assert_eq!(2, blocked["agent"]["pending_inputs"]);
    assert_execution_limit(&server, id, json!({"type":"advance","command_id":"resume"})).await;
    provider.assert_idle();

    finish_work(&server, "occupied", ongoing).await;
    let resumed = provider.next().await;
    let messages = resumed.request["messages"].to_string();
    assert_eq!(1, messages.matches("chosen-name").count());
    assert!(!messages.contains("separate-task"));
    let turn = &waiting["agent"]["turn"];
    assert_eq!(*turn, server.snapshot(id, "main").await["agent"]["turn"]);
    resumed.reply(text_response("Answered"));
    let later = provider.next().await;
    assert_eq!(
        1,
        later.request["messages"]
            .to_string()
            .matches("separate-task")
            .count()
    );
    assert_ne!(*turn, server.snapshot(id, "main").await["agent"]["turn"]);
    finish_work(&server, id, later).await;
    assert_eq!(3, operations(&server, id, "execution_started"));
    provider.assert_idle();
}

#[tokio::test]
async fn permission_replay_after_restart_waits_for_explicit_advance_at_capacity() {
    let mut provider = ControlledProvider::start().await;
    let mut server =
        TestServer::start_deferred(mock_provider::make_test_config(provider.port())).await;
    let id = "committed-approval";
    let first = start_work(&server, &mut provider, id).await;
    first.reply(mock_provider::tool_response(
        "write_file",
        "write",
        json!({"path":"approved.txt","content":"approved\n","brief":"write after approval"}),
    ));
    let waiting = server
        .wait_for_snapshot(id, "main", |view| view["agent"]["permission"].is_object())
        .await;
    let decision = json!({
        "type":"reply_permission","command_id":"allow","allow":true,
        "request_id":waiting["agent"]["permission"]["id"]
    });
    let original = server.submit(id, decision.clone()).await;
    finish_work(&server, id, provider.next().await).await;
    server.restart_after_reply(id, &original).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    // The approved write had not happened at this journal position.
    let proof = server.workspace.path().join("approved.txt");
    std::fs::remove_file(&proof).unwrap();
    assert_eq!(1, operations(&server, id, "permission_replied"));

    let ongoing = start_work(&server, &mut provider, "occupied").await;
    assert_replays(&server, id, decision, original, ("allow", json!(false))).await;
    assert_eq!(1, operations(&server, id, "execution_started"));
    assert!(!proof.exists());
    provider.assert_idle();
    let advance = json!({"type":"advance","command_id":"resume"});
    assert_execution_limit(&server, id, advance.clone()).await;
    assert_eq!(0, operations(&server, id, "agent_resumed"));

    finish_work(&server, "occupied", ongoing).await;
    server.submit(id, advance).await;
    finish_work(&server, id, provider.next().await).await;
    assert_eq!("approved\n", std::fs::read_to_string(proof).unwrap());
    assert_eq!(1, operations(&server, id, "permission_replied"));
    assert_eq!(2, operations(&server, id, "execution_started"));
    let events = EventStore::replay(server.events_path(id)).unwrap();
    assert_eq!(
        1,
        events
            .iter()
            .filter(
                |event| matches!(&event.payload, EventPayload::Unknown(value)
        if value["kind"] == "runtime.tool_dispatched" && value["tool_call_id"] == "write")
            )
            .count()
    );
    provider.assert_idle();
}

#[tokio::test]
async fn queued_send_replay_after_cancel_stays_queued_at_capacity() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let id = "cancel-with-queue";
    let first = start_work(&server, &mut provider, id).await;
    let execution = server.snapshot(id, "main").await["agent"]["execution_id"].clone();
    let queued =
        json!({"type":"send","command_id":"later","text":"Queued follow-up","timing":"next_turn"});
    let original = server.submit(id, queued.clone()).await;
    assert_eq!("queued", original["status"]);
    let cancel = json!({"type":"cancel","command_id":"cancel","execution_id":execution});
    server.submit(id, cancel).await;
    drop(first);

    let ongoing = start_work(&server, &mut provider, "occupied").await;
    let conflict = ("text", json!("Conflicting work"));
    assert_replays(&server, id, queued.clone(), original.clone(), conflict).await;
    let fresh = json!({"type":"send","command_id":"new","text":"New work"});
    assert_execution_limit(&server, id, fresh).await;
    let advance = json!({"type":"advance","command_id":"resume"});
    assert_execution_limit(&server, id, advance.clone()).await;
    finish_work(&server, "occupied", ongoing).await;
    assert_eq!("queued", server.submit(id, queued.clone()).await["status"]);
    assert_eq!(
        "stopped",
        server.snapshot(id, "main").await["agent"]["status"]
    );
    assert_eq!(1, operations(&server, id, "execution_started"));
    assert_eq!(2, operations(&server, id, "input_delivered"));
    provider.assert_idle();

    server.submit(id, advance).await;
    let resumed = provider.next().await;
    assert!(
        resumed.request["messages"]
            .to_string()
            .contains("Queued follow-up")
    );
    finish_work(&server, id, resumed).await;
    let accepted = server.submit(id, queued).await;
    assert_eq!(original["receipt"], accepted["receipt"]);
    assert_eq!("accepted", accepted["status"]);
    assert_eq!(2, operations(&server, id, "execution_started"));
    provider.assert_idle();
}

#[tokio::test]
async fn editing_an_interrupted_input_respects_the_server_execution_limit() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    *server.state.run_manager.lock().await = kuku_server::run_manager::RunManager::new(1);
    let session = "interrupted-edit";
    server
        .submit(
            session,
            json!({"type":"send","command_id":"original","text":"Original input","create":{}}),
        )
        .await;
    provider.next().await.reject_invalid_request();
    server
        .wait_for_snapshot(session, "main", |snapshot| {
            snapshot["agent"]["status"] == "interrupted"
        })
        .await;
    let original_event = EventStore::replay(server.events_path(session))
        .unwrap()
        .into_iter()
        .find(|event| matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "Original input"))
        .unwrap()
        .id;

    let ongoing = start_work(&server, &mut provider, "occupied").await;
    let edited = json!({
        "type":"send","command_id":"edit","text":"Replacement input","original_message":original_event
    });
    assert_execution_limit(&server, session, edited.clone()).await;
    assert_eq!(0, operations(&server, session, "message_rewind"));
    provider.assert_idle();

    finish_work(&server, "occupied", ongoing).await;
    server.submit(session, edited).await;
    let replacement = provider.next().await;
    let messages = replacement.request["messages"].to_string();
    assert!(messages.contains("Replacement input"));
    assert!(!messages.contains("Original input"));
    replacement.reply(text_response("Edited work complete"));
    server
        .wait_for_snapshot(session, "main", |snapshot| {
            snapshot["agent"]["last_output"] == "Edited work complete"
        })
        .await;
    assert_eq!(1, operations(&server, session, "message_rewind"));
}

#[tokio::test]
async fn interrupt_wakes_the_queued_input_under_its_original_receipt_and_replays_safely() {
    let mut provider = ControlledProvider::start().await;
    let mut server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "interrupt-exact-execution";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"first","text":"first work","create":{}}),
        )
        .await;
    let first = provider.next().await;
    let previous = server.snapshot(id, "main").await["agent"]["execution_id"]
        .as_u64()
        .unwrap();
    let queued =
        json!({"type":"send","command_id":"queued","text":"queued follow-up","timing":"next_turn"});
    let original = server.submit(id, queued.clone()).await;
    assert_eq!("queued", original["status"]);
    let interrupt = json!({"type":"interrupt","command_id":"escape","execution_id":previous});
    let interrupted = server.submit(id, interrupt.clone()).await;
    let next = provider.next().await;
    drop(first);
    assert!(
        next.request["messages"]
            .to_string()
            .contains("queued follow-up")
    );
    let active = server.snapshot(id, "main").await;
    assert_ne!(previous, active["agent"]["execution_id"].as_u64().unwrap());
    assert_eq!(0, active["agent"]["pending_inputs"]);
    assert_eq!(
        interrupted["receipt"],
        server.submit(id, interrupt.clone()).await["receipt"]
    );
    let receipt = server.submit(id, queued.clone()).await;
    assert_eq!(original["receipt"], receipt["receipt"]);
    assert_eq!("accepted", receipt["status"]);
    let (status, stale) = server
        .command(
            id,
            json!({"type":"interrupt","command_id":"stale","execution_id":previous}),
        )
        .await;
    assert_eq!(409, status);
    assert_eq!("execution_not_active", stale["code"]);
    next.reply(text_response("queued follow-up completed"));
    server
        .wait_for_snapshot(id, "main", |snapshot| {
            snapshot["agent"]["status"] == "idle"
                && snapshot["agent"]["last_output"] == "queued follow-up completed"
        })
        .await;
    provider.assert_idle();
    server.restart().await;
    assert_eq!(
        interrupted["receipt"],
        server.submit(id, interrupt).await["receipt"]
    );
    assert_eq!(
        original["receipt"],
        server.submit(id, queued).await["receipt"]
    );
    provider.assert_idle();
    assert_eq!(1, operations(&server, id, "agent_stopped"));
    let journal = EventStore::replay(server.events_path(id)).unwrap();
    assert_eq!(
        1,
        journal
            .iter()
            .filter(|event| matches!(&event.payload,
        EventPayload::MessageUser { text, .. } if text == "queued follow-up"))
            .count()
    );
}

// Stop at dispatch so the tests need neither a real side effect nor a cancellation race.
fn record_unconfirmed_command(server: &TestServer, session: &str, turn: u64, id: &str) {
    let ts = "2026-11-25T00:00:00Z";
    let mut writer = EventStore::open(server.events_path(session)).unwrap();
    for fact in [
        EventPayload::ToolCall {
            ts: ts.into(),
            conversation: "main".into(),
            turn,
            tool_call_id: id.into(),
            request_id: "held".into(),
            index: 0,
            tool: "run_command".into(),
            args: json!({}),
        },
        EventPayload::Unknown(json!({
            "kind":"runtime.tool_batch_submitted","ts":ts,"agent":"main","turn":turn,
            "request_id":"held","origin":"model","tool_call_ids":[id],"definitions":{"run_command":"reviewed"},
        })),
        EventPayload::Unknown(json!({
            "kind":"runtime.tool_prepared","ts":ts,"agent":"main","turn":turn,"tool_call_id":id,
            "args":{},"source":kuku::InputSource::User,"workspace":server.workspace.path(),
        })),
        EventPayload::PermissionAllow {
            ts: ts.into(),
            turn,
            tool_call_id: id.into(),
            tool: "run_command".into(),
            source: "host".into(),
        },
        EventPayload::Unknown(json!({
            "kind":"runtime.tool_dispatched","ts":ts,"agent":"main","turn":turn,
            "tool_call_id":id,"tool":"run_command",
        })),
    ] {
        writer.append(fact).unwrap();
    }
}

#[tokio::test]
async fn interrupt_receipt_stays_acknowledged_when_a_dispatched_tool_blocks_cleanup() {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "interrupt-commits-before-cleanup";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"first","text":"first","create":{}}),
        )
        .await;
    let request = provider.next().await;
    let agent = server.snapshot(id, "main").await["agent"].clone();
    let turn = agent["turn"].as_u64().unwrap();
    let execution = agent["execution_id"].as_u64().unwrap();
    let queued =
        json!({"type":"send","command_id":"queued","text":"saved follow-up","timing":"next_turn"});
    let original = server.submit(id, queued.clone()).await;
    assert_eq!("queued", original["status"]);

    record_unconfirmed_command(&server, id, turn, "unresolved");

    let interrupt = json!({"type":"interrupt","command_id":"escape","execution_id":execution});
    let acknowledged = server.submit(id, interrupt.clone()).await;
    assert_eq!("escape", acknowledged["receipt"]["command_id"]);
    assert_eq!(false, acknowledged["replayed"]);
    drop(request);
    let stopped = server.snapshot(id, "main").await;
    assert_eq!("interrupted", stopped["agent"]["status"]);
    assert_eq!(true, stopped["agent"]["resume_blocked"]);
    assert!(
        stopped["agent"]["last_error"]
            .as_str()
            .unwrap()
            .contains("unresolved")
    );
    assert_eq!(1, stopped["agent"]["pending_inputs"]);
    assert_eq!(
        original["receipt"],
        server.submit(id, queued).await["receipt"]
    );
    assert_eq!(
        acknowledged["receipt"],
        server.submit(id, interrupt).await["receipt"]
    );
    let (status, _) = server
        .command(id, json!({"type":"advance","command_id":"continue"}))
        .await;
    assert!(status >= 400, "the unresolved command must block advance");
    assert_eq!(1, operations(&server, id, "agent_stopped"));
    provider.assert_idle();
}

#[tokio::test]
async fn history_switch_pauses_the_turn_and_keeps_the_queue_when_a_tool_outcome_is_unknown() {
    history_switch_with_unknown_tool(false).await;
    history_switch_with_unknown_tool(true).await;
}

async fn history_switch_with_unknown_tool(before_message: bool) {
    let mut provider = ControlledProvider::start().await;
    let server = TestServer::start(mock_provider::make_test_config(provider.port())).await;
    let id = "history-switch-with-unknown-tool";
    server
        .submit(
            id,
            json!({"type":"send","command_id":"first","text":"keep first","create":{}}),
        )
        .await;
    provider.next().await.reply(text_response("kept reply"));
    server
        .wait_for_snapshot(id, "main", |snapshot| snapshot["agent"]["status"] == "idle")
        .await;
    let point = EventStore::replay(server.events_path(id))
        .unwrap()
        .into_iter()
        .find(|event| matches!(event.payload.completed_turn(), Some(("main", _))))
        .unwrap()
        .id;

    server
        .submit(
            id,
            json!({"type":"send","command_id":"discard","text":"discard second"}),
        )
        .await;
    let abandoned = provider.next().await;
    let turn = server.snapshot(id, "main").await["agent"]["turn"]
        .as_u64()
        .unwrap();
    let queued = server
        .submit(
            id,
            json!({"type":"send","command_id":"queued","text":"keep queued","timing":"next_turn"}),
        )
        .await;
    assert_eq!("queued", queued["status"]);
    record_unconfirmed_command(&server, id, turn, "unconfirmed-effect");

    let (operation, switch) = if before_message {
        let message = EventStore::replay(server.events_path(id))
            .unwrap()
            .into_iter()
            .find(|event| matches!(&event.payload, EventPayload::MessageUser { text, .. } if text == "discard second"))
            .unwrap()
            .id;
        (
            "message_rewind",
            json!({"type":"rewind_message","command_id":"rewind","target_event_id":message}),
        )
    } else {
        (
            "history_jump",
            json!({"type":"history_jump","command_id":"rewind","target_event_id":point}),
        )
    };
    let switched = server.submit(id, switch.clone()).await;
    drop(abandoned);
    let snapshot = server.snapshot(id, "main").await;
    assert_eq!(false, snapshot["agent"]["resume_blocked"]);
    assert_eq!(1, snapshot["agent"]["pending_inputs"]);
    assert_eq!(queued["receipt"], snapshot["pending"][0]["receipt"]);
    assert_eq!(
        switched["receipt"],
        server.submit(id, switch).await["receipt"]
    );
    assert_eq!(1, operations(&server, id, operation));
    provider.assert_idle();

    server
        .submit(
            id,
            json!({"type":"send","command_id":"new","text":"new after rewind"}),
        )
        .await;
    let next = provider.next().await;
    let messages = next.request["messages"].to_string();
    assert!(messages.contains("kept reply"), "{messages}");
    assert!(
        messages.contains("keep queued") && messages.contains("new after rewind"),
        "{messages}"
    );
    assert!(
        !messages.contains("discard second") && !messages.contains("unconfirmed-effect"),
        "{messages}"
    );
    next.reply(text_response("done"));
    server
        .wait_for_snapshot(id, "main", |snapshot| snapshot["agent"]["status"] == "idle")
        .await;
    let events = EventStore::replay(server.events_path(id)).unwrap();
    assert_eq!(1, events.iter().filter(|event| matches!(&event.payload, EventPayload::Unknown(value)
        if value["kind"] == "runtime.tool_dispatched" && value["tool_call_id"] == "unconfirmed-effect")).count());
}

#[tokio::test]
async fn server_rejects_relative_workspaces_and_missing_sessions() {
    let mock = mock_provider::start_mock_provider().await;
    let server = TestServer::start(mock_provider::make_test_config(mock.port())).await;
    let (status, invalid) = server
        .command(
            "session",
            json!({"type":"send","command_id":"one","text":"one","workspace":".","create":{}}),
        )
        .await;
    assert_eq!(400, status);
    assert_eq!("invalid_request", invalid["code"]);
    let (status, absent) = server
        .command(
            "session",
            json!({"type":"send","command_id":"two","text":"two"}),
        )
        .await;
    assert_eq!(404, status);
    assert_eq!("session_not_found", absent["code"]);
    assert!(!server.events_path("session").exists());
}

fn operations(server: &TestServer, session: &str, operation: &str) -> usize {
    EventStore::replay(server.events_path(session)).unwrap().iter()
        .filter(|event| matches!(&event.payload, EventPayload::Unknown(value) if value["record"]["operation"] == operation))
        .count()
}
