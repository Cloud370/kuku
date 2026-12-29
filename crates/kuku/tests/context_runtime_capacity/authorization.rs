use std::sync::{Arc, Mutex};

use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use kuku::{Action, AgentConfig, Harness, InputSource, Turn};

use super::*;

#[derive(Debug, Default)]
struct UserOnlyRules(Mutex<Vec<InputSource>>);

impl ToolAuthorizer for UserOnlyRules {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        if action.tool.name == "read_file" && action.args["path"] == "AGENTS.md" {
            self.0.lock().unwrap().extend_from_slice(&action.sources);
            if !action.sources.iter().all(InputSource::is_user) {
                return Ok(AuthorizationDecision::Deny);
            }
        }
        Ok(AuthorizationDecision::Allow)
    }
}

#[derive(Debug)]
struct DelegateOnce;

impl Harness for DelegateOnce {
    fn next(&self, turn: &Turn<'_>) -> kuku::Result<Action> {
        if turn.last_batch()?.is_empty() {
            return Ok(Action::Delegate {
                to: "main".into(),
                task: "Review the earlier answer.".into(),
                values: Vec::new(),
            });
        }
        Ok(Action::Deliver("Review requested.".into()))
    }
}

#[tokio::test]
async fn manual_compaction_authorizes_as_the_visible_delegation_after_rewind() {
    check_compaction_source(AgentStatus::Idle, false).await;
}

#[tokio::test]
async fn manual_compaction_authorizes_as_the_interrupted_external_input() {
    check_compaction_source(AgentStatus::Interrupted, false).await;
}

#[tokio::test]
async fn manual_compaction_preserves_all_origins_in_the_last_visible_batch() {
    check_compaction_source(AgentStatus::Interrupted, true).await;
}

async fn check_compaction_source(status: AgentStatus, mixed: bool) {
    const PRIVATE: &str = "RULE_FOR_INTERACTIVE_USERS_ONLY";
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let (mut config, path) = options(&server, workspace.path(), data.path());
    let policy = Arc::new(UserOnlyRules::default());
    config.authorizer = policy.clone();
    if status == AgentStatus::Idle {
        config = config.with_harness("sender", Arc::new(DelegateOnce));
    }
    let session = Session::open(config.clone()).await.unwrap();
    session.create_agent("create", "main", agent()).unwrap();
    let ordinary = server
        .mock_async(|when, then| {
            when.method(POST).path(&path);
            then.status(200)
                .body(response(json!({"content": EARLIER_REPLY}), "stop"));
        })
        .await;
    send_and_settle(&session, "prior", &"Completed earlier work. ".repeat(480)).await;

    let expected = if status == AgentStatus::Idle {
        session
            .create_agent("create-sender", "sender", AgentConfig::default())
            .unwrap();
        session
            .send(Input::new("ask", "sender", "Delegate."))
            .unwrap();
        idle(&session, "sender").await;
        idle(&session, "main").await;
        let delegated = EventStore::replay(session.events_path())
            .unwrap()
            .into_iter()
            .find_map(|event| match event.payload {
                EventPayload::MessageUser {
                    source: source @ InputSource::Delegation { .. },
                    conversation,
                    ..
                } if conversation == "main" => Some(source),
                _ => None,
            })
            .expect("the worker accepted the delegation");
        // The physically latest message has greater permissions but belongs
        // to a discarded branch. Its Turn ID can still be in the snapshot.
        send_and_settle(&session, "later", "Discard me.").await;
        let (history, _) = session.history_snapshot().unwrap();
        let (messages, _) = history.user_messages_before("main", None, 1).unwrap();
        session
            .rewind_message("undo", "main", messages[0].id, "Discard me.", false)
            .unwrap();
        ordinary.delete_async().await;
        vec![delegated]
    } else {
        ordinary.delete_async().await;
        let failure = server
            .mock_async(|when, then| {
                when.method(POST)
                    .path(&path)
                    .body_contains("External review");
                then.status(400).body("provider unavailable");
            })
            .await;
        let source = InputSource::External("inbox".into());
        session
            .send(Input {
                activation: Activation::Enqueue,
                source: source.clone(),
                ..Input::new("external", "main", "External review")
            })
            .unwrap();
        let mut expected = vec![source];
        if mixed {
            session
                .send(Input {
                    activation: Activation::Enqueue,
                    ..Input::new("user", "main", "Please also check this.")
                })
                .unwrap();
            expected.push(InputSource::User);
        }
        session.advance("main").unwrap();
        assert_eq!(status, session.wait_for_agent("main").await.unwrap().status);
        failure.assert_hits_async(1).await;
        failure.delete_async().await;
        expected
    };
    config.session_id = Some(session.id().into());
    session.close().await.unwrap();

    // The new rule has never been sent to the model. Only an authorized
    // refresh could put its contents into the successor segment.
    std::fs::write(workspace.path().join("AGENTS.md"), PRIVATE).unwrap();
    let summary = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("Write a checkpoint");
            then.status(200)
                .body(response(json!({"content": CHECKPOINT}), "stop"));
        })
        .await;
    let reopened = Session::open(config).await.unwrap();
    reopened.compact_command("manual", "main").unwrap();
    let state = reopened.wait_for_agent("main").await.unwrap();
    assert_eq!(status, state.status);
    assert_eq!(None, state.last_error);
    assert_eq!(*policy.0.lock().unwrap(), expected);
    summary.assert_hits_async(1).await;
    summary.delete_async().await;
    let events = EventStore::replay(reopened.events_path()).unwrap();
    let finished = facts(&events, "runtime.compaction_finished", "main");
    assert_eq!("completed", finished[0]["status"]);
    let rules = facts(&events, "runtime.context_admitted", "main");
    assert!(rules.iter().any(|event| {
        event["segment"] == finished[0]["segment"]
            && event["instructions"]["scope"] == "."
            && event["instructions"]["state"] == "unavailable"
    }));
    assert!(!serde_json::to_string(&rules).unwrap().contains(PRIVATE));

    let resumed = server
        .mock_async(|when, then| {
            when.method(POST)
                .path(&path)
                .body_contains("<kuku_checkpoint>")
                .matches(common::capture_http_request);
            then.status(200)
                .body(response(json!({"content": "Done."}), "stop"));
        })
        .await;
    if status == AgentStatus::Interrupted {
        reopened.advance("main").unwrap();
    } else {
        reopened
            .send(Input {
                source: InputSource::External("inbox".into()),
                ..Input::new("followup", "main", "Continue.")
            })
            .unwrap();
    }
    idle(&reopened, "main").await;
    send_and_settle(&reopened, "interactive", "Check the current rules.").await;
    resumed.assert_hits_async(2).await;
    let requests = common::take_http_requests(&path);
    assert!(!requests[0].to_string().contains(PRIVATE));
    assert!(requests[1].to_string().contains(PRIVATE));
    reopened.close().await.unwrap();
}
