mod common;
#[path = "session_execution/diagnostics.rs"]
mod diagnostics;
#[cfg(unix)]
#[path = "session_execution/mutator_ordering.rs"]
mod mutator_ordering;
#[path = "session_execution/permission_recovery.rs"]
mod permission_recovery;
#[path = "common/provider_session.rs"]
mod provider_session;

use std::path::Path;

use httpmock::Mock;
use httpmock::prelude::{MockServer, POST};
use kuku::config::{ApiKey, ProviderFormat};
use kuku::event::{EventPayload, StoredEvent};
use kuku::{AgentStatus, Error, Session, SessionOptions};
use serde_json::{Value, json};

fn options(workspace: &Path, data: &Path, base_url: String) -> SessionOptions {
    let mut config = provider_session::provider_config(
        ProviderFormat::Anthropic,
        "claude-sonnet-4-6",
        base_url,
        ApiKey::Plaintext("test-key".into()),
    );
    config.handoff.enabled = false;
    let mut options = SessionOptions::new(workspace, data, config);
    options.limits.retry_transient_provider_errors = false;
    options.limits.max_requests_per_open = Some(2);
    options
}

async fn tool_batch(server: &MockServer, calls: Value) -> Mock<'_> {
    server
        .mock_async(|when, then| {
            when.method(POST).path("/v1/messages").matches(|request| {
                let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
                !body["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter_map(|message| message["content"].as_array())
                    .flatten()
                    .any(|block| block["type"] == "tool_result")
            });
            then.status(200).body(common::anthropic_sse_response(json!({
                "content": calls,
                "stop_reason": "tool_use"
            })));
        })
        .await
}

fn assert_single_terminal(events: &[StoredEvent], turn: u64, expected: AgentStatus) {
    let terminals: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::TurnCancelled {
                conversation, turn, ..
            } => Some((conversation.as_str(), *turn, AgentStatus::Stopped)),
            EventPayload::TurnInterrupted {
                conversation, turn, ..
            } => Some((conversation.as_str(), *turn, AgentStatus::Interrupted)),
            payload => payload
                .completed_turn()
                .map(|(agent, turn)| (agent, turn, AgentStatus::Idle)),
        })
        .collect();
    assert_eq!(terminals, [("main", turn, expected)]);
}

#[tokio::test]
async fn invalid_session_ids_fail_before_creating_session_paths() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut options = SessionOptions::new(workspace.path(), data.path(), common::test_config());
    for id in [
        "../bad",
        "CON",
        "con",
        "COM1",
        "LPT9",
        "CON.txt",
        "aux.log",
        "LPT1.json",
        "name.",
        "name ",
    ] {
        options.session_id = Some(id.into());
        assert!(matches!(
            Session::open(options.clone()).await,
            Err(Error::InvalidSessionId(value)) if value == id
        ));
    }
    assert!(!data.path().join("p").exists());
}
