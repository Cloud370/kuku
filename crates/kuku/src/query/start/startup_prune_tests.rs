use std::path::Path;
use std::sync::Arc;

use crate::event::{EventPayload, ModelStopReason};
use crate::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use crate::{
    AdapterFuture, AgentConfig, AgentStatus, Input, ModelAdapter, ModelEvent, ModelRequest,
    ModelStream, Session, SessionOptions,
};

#[test]
fn startup_prune_options_exclude_active_runtime_path() {
    let active_path = Path::new("/tmp/kuku/logs/runtime/2026-06-06.jsonl");
    let options = super::startup_prune_options(active_path);
    assert!(options.excludes_active_path(active_path));
}

#[derive(Debug)]
struct LoadSkill;

impl ToolAuthorizer for LoadSkill {
    fn authorize(&self, _: &ToolAuthorization) -> crate::Result<AuthorizationDecision> {
        Ok(AuthorizationDecision::Defer)
    }
}

impl ModelAdapter for LoadSkill {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        Box::pin(async move {
            let mut events = vec![ModelEvent::StreamStart {
                request_id: request.request_id.clone(),
            }];
            if request.request_id == "req_1" {
                events.extend([
                    ModelEvent::ToolCallStart {
                        index: 0,
                        id: "load".into(),
                        name: "use_skill".into(),
                    },
                    ModelEvent::ToolCallArgDelta {
                        index: 0,
                        fragment: r#"{"skill_name":"packaged-skill"}"#.into(),
                    },
                    ModelEvent::ToolCallStop { index: 0 },
                    ModelEvent::StopReason {
                        reason: ModelStopReason::ToolUse,
                    },
                ]);
            } else {
                events.extend([
                    ModelEvent::TextDelta {
                        text: "done".into(),
                    },
                    ModelEvent::StopReason {
                        reason: ModelStopReason::EndTurn,
                    },
                ]);
            }
            events.push(ModelEvent::StreamEnd);
            Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
        })
    }
}

fn package_options(root: &Path, enabled: bool) -> SessionOptions {
    let package = root.join(".kuku/packages/fixture");
    let skill = package.join("skills/packaged-skill");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        package.join("kuku.toml"),
        "[package]\nname = 'fixture'\nversion = '1.0.0'\n",
    )
    .unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: packaged-skill\ndescription: From package\n---\n\nPersisted package instructions.\n",
    )
    .unwrap();

    let mut config = crate::config::test_config();
    config.plugin.enabled = enabled;
    config.discovery.auto_discover = false;
    let mut options = SessionOptions::new(root, root.join("data"), config);
    options.model_adapter = Some(Arc::new(LoadSkill));
    options.authorizer = Arc::new(LoadSkill);
    options
}

#[tokio::test]
async fn resumed_turn_uses_its_package_snapshot_after_reopen() {
    let root = tempfile::tempdir().unwrap();
    let mut options = package_options(root.path(), true);
    let session = Session::open(options.clone()).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session.send(Input::new("task", "main", "load it")).unwrap();
    let waiting = session.wait_for_agent("main").await.unwrap();
    assert_eq!(
        waiting.status,
        AgentStatus::Waiting,
        "{:?}",
        waiting.last_error
    );
    let permission = waiting.permission.unwrap();
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();
    std::fs::remove_dir_all(root.path().join(".kuku/packages/fixture")).unwrap();

    let session = Session::open(options).await.unwrap();
    session
        .reply_permission("approve", "main", &permission.id, true)
        .unwrap();
    let done = session.wait_for_agent("main").await.unwrap();
    assert_eq!(done.status, AgentStatus::Idle, "{:?}", done.last_error);
    assert_eq!(done.turn, waiting.turn);
    let events = session.events(0, 128).unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolResult { tool_call_id, status, model_content, .. }
            if tool_call_id == "load" && status == "ok"
                && model_content.contains("Persisted package instructions.")
    )));
    for kind in ["turn.started", "message.user", "context.skills"] {
        assert_eq!(
            events
                .iter()
                .filter(|event| event.payload.kind_name() == kind)
                .count(),
            1,
            "{kind} must not be repeated on permission resume"
        );
    }
    session.close().await.unwrap();
}

#[tokio::test]
async fn disabled_packages_cannot_supply_an_input_skill() {
    let root = tempfile::tempdir().unwrap();
    let session = Session::open(package_options(root.path(), false))
        .await
        .unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    let mut input = Input::new("task", "main", "load it");
    input.bootstrap_skill = Some("packaged-skill".into());
    session.send(input).unwrap();
    let failed = session.wait_for_agent("main").await.unwrap();
    assert_eq!(failed.status, AgentStatus::Interrupted);
    assert!(failed.last_error.unwrap().contains("packaged-skill"));
    assert_eq!(failed.usage.model_requests, 0);
    session.close().await.unwrap();
}
