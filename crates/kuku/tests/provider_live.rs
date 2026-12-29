mod common;
#[path = "common/provider_session.rs"]
mod provider_session;

use std::path::Path;

use kuku::config::{ApiKey, ProviderFormat};
use kuku::event::{EventPayload, EventStore};
use kuku::permission::PermissionMode;
use kuku::{AgentStatus, Session, SessionOptions};
use provider_session::{open_main, provider_config, send_and_wait};

fn live_options(workspace: &Path, home: &Path, format: ProviderFormat) -> SessionOptions {
    assert_eq!(
        std::env::var("KUKU_LIVE_PROVIDER_TESTS").as_deref(),
        Ok("1"),
        "set KUKU_LIVE_PROVIDER_TESTS=1 to run live provider tests"
    );
    let (prefix, limit) = match format {
        ProviderFormat::Anthropic => ("KUKU_TEST_ANTHROPIC", 256),
        ProviderFormat::OpenAiChat | ProviderFormat::OpenAiResponses => ("KUKU_TEST_OPENAI", 128),
    };
    let required = |suffix: &str| {
        let key = format!("{prefix}_{suffix}");
        std::env::var(&key).unwrap_or_else(|_| panic!("{key} required"))
    };
    let mut config = provider_config(
        format,
        &required("MODEL"),
        required("BASE_URL"),
        ApiKey::Env(format!("{prefix}_API_KEY")),
    );
    let settings = config.models.get_mut(&config.default_model).unwrap();
    settings.max_output_tokens = Some(limit);
    settings.request = Some(toml::from_str("[body]\ntemperature = 0.0").unwrap());
    let mut options = SessionOptions::new(workspace, home, config);
    options.permission_mode = PermissionMode::ReadOnly;
    options
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires KUKU_LIVE_PROVIDER_TESTS=1 and Anthropic provider env vars"]
async fn anthropic_live_smoke_reads_a_real_file_via_tool_loop() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let mut options = live_options(workspace.path(), home.path(), ProviderFormat::Anthropic);
    std::fs::write(workspace.path().join("AGENTS.md"), "version one\n").unwrap();
    std::fs::write(
        workspace.path().join("README.md"),
        "# LIVE_PROMPT_CONTEXT_OK\n",
    )
    .unwrap();

    let session = open_main(options.clone()).await;
    let first = send_and_wait(
        &session,
        "read",
        "Use read_file to read README.md and reply with only its heading text.",
        AgentStatus::Idle,
    )
    .await;
    assert!(
        first
            .last_output
            .unwrap()
            .contains("LIVE_PROMPT_CONTEXT_OK")
    );
    options.session_id = Some(session.id().into());
    session.close().await.unwrap();

    std::fs::write(workspace.path().join("AGENTS.md"), "version two\n").unwrap();
    let reopened = Session::open(options).await.unwrap();
    let second = send_and_wait(
        &reopened,
        "recall",
        "Repeat the heading from your last reply without reading any files.",
        AgentStatus::Idle,
    )
    .await;
    assert!(
        second
            .last_output
            .unwrap()
            .contains("LIVE_PROMPT_CONTEXT_OK")
    );
    reopened.close().await.unwrap();

    let events = EventStore::replay(reopened.events_path()).unwrap();
    assert!(events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCall { tool, turn, .. } if tool == "read_file" && Some(*turn) == first.turn
    )));
    assert!(!events.iter().any(|event| matches!(
        event.payload,
        EventPayload::ToolCall { turn, .. } if Some(turn) == second.turn
    )));
    let segments = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(value) if value["kind"] == "runtime.context_segment" => {
                Some(value)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(1, segments.len());
    let rules: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.context_admitted"
                    && value["origin"] == "project_instructions" =>
            {
                Some(value["message"].to_string())
            }
            _ => None,
        })
        .collect();
    assert_eq!(rules.len(), 2);
    assert!(rules[0].contains("version one"));
    assert!(rules[1].contains("version two"));
}

async fn openai_live_smoke(format: ProviderFormat) {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let session = open_main(live_options(workspace.path(), home.path(), format)).await;
    let snapshot = send_and_wait(
        &session,
        "input",
        "Reply with exactly: ok",
        AgentStatus::Idle,
    )
    .await;
    session.close().await.unwrap();

    assert!(!snapshot.last_output.unwrap().trim().is_empty());
    assert!(snapshot.usage.input_tokens.unwrap_or(0) > 0);
    assert!(snapshot.usage.output_tokens.unwrap_or(0) > 0);
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires KUKU_LIVE_PROVIDER_TESTS=1 and OpenAI-compatible provider env vars"]
async fn openai_compatible_live_smoke_returns_text() {
    openai_live_smoke(ProviderFormat::OpenAiChat).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "requires KUKU_LIVE_PROVIDER_TESTS=1 and OpenAI-compatible provider env vars"]
async fn openai_responses_live_smoke_returns_text_and_usage() {
    openai_live_smoke(ProviderFormat::OpenAiResponses).await;
}
