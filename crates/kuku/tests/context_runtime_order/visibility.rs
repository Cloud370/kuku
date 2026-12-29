use std::sync::Arc;

use kuku::event::EventPayload;
use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};

use super::super::{add_alternate_connection, settled};
use super::{
    Input, MockServer, POST, Session, Value, agent, assert_wire_prefix, capture, common, facts, fs,
    idle, is_rule, json, options, response,
};

// Stop after the first HTTP response, before the next Step can take its snapshot.
// Automatic instruction reads remain allowed.
#[derive(Debug)]
struct PauseCall;

impl ToolAuthorizer for PauseCall {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(if action.tool_call_id == "pause" {
            AuthorizationDecision::Defer
        } else {
            AuthorizationDecision::Allow
        })
    }
}

async fn pause_at_tool(
    session: &Session,
    server: &MockServer,
    path: &str,
    name: &str,
    args: Value,
) -> String {
    let call = json!({"id":"pause","type":"function","function":{
        "name":name,"arguments":args.to_string()
    }});
    let proposal = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(path)
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"tool_calls":[call]}), "tool_calls"));
        })
        .await;
    session
        .send(Input::new("task", "main", "CURRENT_TASK"))
        .unwrap();
    let waiting = settled(session, "main").await;
    assert_eq!(
        waiting.status,
        kuku::AgentStatus::Waiting,
        "{:?}",
        waiting.last_error
    );
    let permission = waiting.permission.expect("tool must wait for approval");
    assert_eq!(permission.tool, name);
    proposal.assert_hits_async(1).await;
    proposal.delete_async().await;
    permission.id
}

fn assert_only_rule(body: &Value, marker: &str) {
    let mut rules = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| is_rule(m));
    assert!(
        rules.next().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains(marker)
    );
    assert!(rules.next().is_none());
    assert_eq!(body["messages"].to_string().matches(marker).count(), 1);
}

#[tokio::test]
async fn switching_routes_mid_turn_keeps_the_root_rule_outside_the_handoff_window() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut options, path) = options(&server, workspace.path(), data.path());
    options.config.handoff.keep_turns = 1;
    options.authorizer = Arc::new(PauseCall);
    add_alternate_connection(&mut options);
    let other = format!("{path}/other");
    options
        .config
        .providers
        .get_mut("other")
        .unwrap()
        .options
        .endpoint_url = Some(server.url(&other));
    let session = Session::open(options).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    let seed = capture(&server, &path).await;
    fs::write(workspace.path().join("AGENTS.md"), "CURRENT_ROOT").unwrap();
    // The one retained prior Turn has no rule admission of its own.
    for id in ["DROPPED_INPUT", "RETAINED_INPUT"] {
        session.send(Input::new(id, "main", id)).unwrap();
        idle(&session, "main").await;
    }
    seed.assert_hits_async(2).await;
    seed.delete_async().await;
    let permission = pause_at_tool(&session, &server, &path, "list_models", json!({})).await;
    let finish = capture(&server, &other).await;
    let mut config = agent();
    config.connection = Some("other".into());
    config.model = Some("context-fixture".into());
    session.configure_agent("switch", "main", config).unwrap();
    session
        .reply_permission("allow", "main", &permission, true)
        .unwrap();
    idle(&session, "main").await;
    let steps = facts(
        &session.events(0, 256).unwrap(),
        "runtime.step_prepared",
        "main",
    );
    session.close().await.unwrap();

    finish.assert_hits_async(1).await;
    let before = common::take_http_requests(&path);
    let after = common::take_http_requests(&other);
    assert_eq!(steps.len(), 4);
    assert_eq!(before.len(), 3);
    assert_eq!(after.len(), 1);
    assert_eq!(steps[2]["turn"], steps[3]["turn"]);
    assert_ne!(steps[2]["segment"], steps[3]["segment"]);
    assert_wire_prefix(&before[0], &before[1]);
    assert_wire_prefix(&before[1], &before[2]);
    assert_only_rule(&before[0], "CURRENT_ROOT");
    assert_only_rule(&before[2], "CURRENT_ROOT");
    let history = after[0]["messages"].to_string();
    assert!(!history.contains("DROPPED_INPUT"));
    assert!(history.contains("RETAINED_INPUT") && history.contains("CURRENT_TASK"));
    assert!(
        after[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["tool_call_id"] == "pause")
    );
    assert_only_rule(&after[0], "CURRENT_ROOT");
}

#[tokio::test]
async fn rewinding_steering_preserves_the_rule_for_the_surviving_read() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    fs::create_dir(workspace.path().join("a")).unwrap();
    fs::write(workspace.path().join("a/file"), "READ_EVIDENCE").unwrap();
    fs::write(workspace.path().join("a/AGENTS.md"), "DIRECTORY_RULE").unwrap();
    let (mut options, path) = options(&server, workspace.path(), data.path());
    options.authorizer = Arc::new(PauseCall);
    let session = Session::open(options).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    let permission = pause_at_tool(
        &session,
        &server,
        &path,
        "read_file",
        json!({"path":"a/file"}),
    )
    .await;
    let finish = capture(&server, &path).await;
    session
        .send(Input::new("steer", "main", "RETRACT_ME"))
        .unwrap();
    session
        .reply_permission("allow", "main", &permission, true)
        .unwrap();
    idle(&session, "main").await;
    let events = session.events(0, 256).unwrap();
    let steering = events
        .iter()
        .find(|event| {
            matches!(
                &event.payload,
                EventPayload::MessageUser { delivery, .. }
                    if delivery.command_id == "steer" && delivery.steering
            )
        })
        .expect("input was admitted as steering");
    session
        .rewind_message("undo", "main", steering.id, "RETRACT_ME", false)
        .unwrap();
    session
        .send(Input::new("next", "main", "CONTINUE"))
        .unwrap();
    idle(&session, "main").await;
    fs::write(workspace.path().join("a/AGENTS.md"), "AFTER_REWIND").unwrap();
    session
        .send(Input::new("check", "main", "CHECK_AGAIN"))
        .unwrap();
    idle(&session, "main").await;
    session.close().await.unwrap();

    finish.assert_hits_async(3).await;
    let bodies = common::take_http_requests(&path);
    let [initial, steered, rewound, changed] = bodies.as_slice() else {
        panic!("expected initial, steered and rewound requests");
    };
    assert!(!initial.to_string().contains("DIRECTORY_RULE"));
    for body in [steered, rewound] {
        let suffix = assert_wire_prefix(initial, body);
        assert!(suffix.iter().any(|m| m["tool_call_id"] == "pause"
            && m["content"].as_str().unwrap().contains("READ_EVIDENCE")));
        assert_only_rule(body, "DIRECTORY_RULE");
    }
    assert!(steered.to_string().contains("RETRACT_ME"));
    assert!(!rewound.to_string().contains("RETRACT_ME"));
    assert!(rewound.to_string().contains("CONTINUE"));
    assert!(assert_wire_prefix(rewound, changed).iter().any(|message| {
        is_rule(message)
            && message["content"]
                .as_str()
                .unwrap()
                .contains("AFTER_REWIND")
    }));
}
