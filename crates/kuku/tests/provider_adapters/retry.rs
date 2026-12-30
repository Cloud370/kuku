use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use httpmock::prelude::{MockServer, POST};
use serde_json::{Value, json};

use super::common;
use kuku::config::{ProviderFormat, ProviderProfile, ThinkLevel};
use kuku::event::{EventPayload, EventStore};
use kuku::{
    AdapterFuture, AgentConfig, AgentStatus, Error, Input, ModelAdapter, ModelRequest, ModelStream,
    Observation, ProviderFailureKind, Session, SessionObserver, SessionOptions,
};

type AttemptRecord = (String, Vec<u8>);
type RecordedAttempts = Arc<Mutex<Vec<AttemptRecord>>>;

#[derive(Debug)]
struct AlwaysTransientModel(RecordedAttempts);

impl ModelAdapter for AlwaysTransientModel {
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
        let attempts = self.0.clone();
        Box::pin(async move {
            attempts.lock().unwrap().push((
                request.request_id,
                serde_json::to_vec(&request.body).unwrap(),
            ));
            Err(Error::Provider {
                kind: ProviderFailureKind::RateLimited,
                message: "transient fixture failure".into(),
                provider: None,
                model: None,
            })
        })
    }
}

fn openai_options(
    server: &MockServer,
    workspace: &Path,
    data: &Path,
    format: ProviderFormat,
) -> SessionOptions {
    let mut config = common::test_config();
    let provider = config.providers.get_mut("openai").unwrap();
    provider.base_url = server.url("");
    provider.format = format;
    provider.options.profile = ProviderProfile::OpenRouter;
    let model_settings =
        common::set_test_model(&mut config, "openai", "deepseek/deepseek-v4.1-flash-1017");
    model_settings.think = ThinkLevel::Off;
    config.handoff.enabled = false;
    config.plugin.enabled = false;
    SessionOptions::new(workspace, data, config)
}

fn anthropic_options(server: &MockServer, workspace: &Path, data: &Path) -> SessionOptions {
    let mut config = common::test_config();
    let provider = config.providers.get_mut("anthropic").unwrap();
    provider.base_url = server.url("/retry-stream");
    provider.options.profile = ProviderProfile::Anthropic;
    config.handoff.enabled = false;
    config.plugin.enabled = false;
    SessionOptions::new(workspace, data, config)
}

async fn open_session(options: SessionOptions) -> Session {
    let session = Session::open(options).await.unwrap();
    // These fixtures exercise provider attempts without loading workspace Skills.
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                no_skills: true,
                ..AgentConfig::default()
            },
        )
        .unwrap();
    session
}

async fn settle(session: &Session) -> kuku::AgentSnapshot {
    tokio::time::timeout(common::SESSION_EVENT_TIMEOUT, async {
        loop {
            let snapshot = session.agent("main").unwrap();
            if snapshot.status != AgentStatus::Running {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("provider fixture did not settle")
}

async fn wait_for_retry_phase(observer: &mut SessionObserver, phase: &str) -> Value {
    tokio::time::timeout(common::SESSION_EVENT_TIMEOUT, async {
        loop {
            let update = observer
                .next()
                .await
                .unwrap()
                .expect("Session closed during retry");
            if let Observation::Committed(event) = update
                && let EventPayload::Unknown(value) = event.payload
                && value["kind"] == "runtime.model_retry"
                && value["phase"] == phase
            {
                return value;
            }
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "retry phase {phase} missing through event {}",
            observer.cursor()
        )
    })
}

fn retry_events(session: &Session) -> Vec<Value> {
    EventStore::replay(session.events_path())
        .unwrap()
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(value) if value["kind"] == "runtime.model_retry" => {
                Some(value.clone())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn actual_provider_retries_stop_after_six_total_attempts() {
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let attempts = Arc::new(Mutex::new(Vec::<AttemptRecord>::new()));
    let mut options = SessionOptions::new(workspace.path(), data.path(), common::test_config());
    options.model_adapter = Some(Arc::new(AlwaysTransientModel(attempts.clone())));
    options.limits.max_requests_per_open = Some(7);
    let session = open_session(options).await;
    session
        .send(Input::new("six-attempts", "main", "keep request unchanged"))
        .unwrap();

    // Preparing the first request includes real workspace I/O on a blocking
    // thread. Advance virtual time only after the retry delay is committed.
    let mut observer = session.observe(0);
    for (index, base_ms) in [2_000, 4_000, 8_000, 16_000, 32_000]
        .into_iter()
        .enumerate()
    {
        let waiting = wait_for_retry_phase(&mut observer, "waiting").await;
        assert_eq!(index + 1, attempts.lock().unwrap().len());
        let delay_ms = waiting["delay_ms"].as_u64().unwrap();
        assert!((base_ms..=base_ms * 5 / 4).contains(&delay_ms));
        tokio::time::advance(Duration::from_millis(delay_ms + 1)).await;
    }
    wait_for_retry_phase(&mut observer, "stopped").await;
    let final_snapshot = settle(&session).await;
    assert_eq!(AgentStatus::Interrupted, final_snapshot.status);
    {
        let recorded = attempts.lock().unwrap();
        assert_eq!(6, recorded.len());
        assert!(
            recorded.iter().all(|(request_id, body)| {
                request_id == &recorded[0].0 && body == &recorded[0].1
            })
        );
    }

    assert_eq!(6, session.agent("main").unwrap().usage.model_requests);
    let events = retry_events(&session);
    assert_eq!(11, events.len());
    for (attempt_index, pair) in events[..10].as_chunks::<2>().0.iter().enumerate() {
        let upcoming_attempt = attempt_index + 2;
        assert_eq!("waiting", pair[0]["phase"]);
        assert_eq!("started", pair[1]["phase"]);
        for event in pair {
            assert_eq!(upcoming_attempt, event["attempt"]);
            assert_eq!(upcoming_attempt - 1, event["failed_attempt"]);
            assert_eq!("rate_limited", event["failed_kind"]);
            assert_eq!(true, event["will_retry"]);
        }
        assert_eq!(0, pair[1]["delay_ms"]);
    }
    let stopped = events.last().unwrap();
    assert_eq!("stopped", stopped["phase"]);
    assert_eq!(6, stopped["attempt"]);
    assert_eq!(6, stopped["failed_attempt"]);
    assert_eq!(6, stopped["max_attempts"]);
    assert_eq!("attempt_limit", stopped["stop_reason"]);
    assert_eq!(false, stopped["will_retry"]);
    assert_eq!(0, stopped["delay_ms"]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn disabled_effort_overrides_high_thinking_in_request_and_input_budget() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let request = server
        .mock_async(|when, then| {
            when.method(POST)
                .path("/retry-stream/v1/messages")
                .body_contains(r#""thinking":{"type":"disabled"}"#);
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(common::anthropic_sse_response(json!({
                    "id":"disabled","type":"message","role":"assistant",
                    "content":[{"type":"text","text":"hello"}],"stop_reason":"end_turn"
                })));
        })
        .await;
    let mut options = anthropic_options(&server, workspace.path(), data.path());
    let model = options
        .config
        .models
        .get_mut(&options.config.default_model)
        .unwrap();
    model.think = ThinkLevel::High;
    model.context_window = Some(16_000);
    model.max_output_tokens = Some(1_024);
    let session = Session::open(options).await.unwrap();
    session
        .create_agent(
            "create",
            "main",
            AgentConfig {
                reasoning_effort: Some("none".into()),
                tools: Some(Vec::new()),
                no_agents: true,
                no_skills: true,
                ..AgentConfig::default()
            },
        )
        .unwrap();
    session.send(Input::new("test", "main", "hello")).unwrap();
    let snapshot = settle(&session).await;
    assert_eq!(
        AgentStatus::Idle,
        snapshot.status,
        "{:?}",
        snapshot.last_error
    );
    assert_eq!(
        Some(12_928),
        snapshot.usage.latest_request.unwrap().input_limit_tokens
    );
    request.assert_hits_async(1).await;
    session.close().await.unwrap();
}

#[tokio::test]
async fn anthropic_first_overload_error_retries_before_any_stream_effect() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let path = "/retry-stream/v1/messages";
    let first = server
        .mock_async(|when, then| {
            when.method(POST).path(path);
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(concat!(
                    "event: error\n",
                    r#"data: {"type":"error","error":{"type":"overloaded_error","message":"overloaded \u001b[31mprivate-token"}}"#,
                    "\n\n"
                ));
        })
        .await;
    let session = open_session(anthropic_options(&server, workspace.path(), data.path())).await;
    session
        .send(Input::new("retry", "main", "retry on initial overload"))
        .unwrap();

    let waiting = wait_for_retry_phase(&mut session.observe(0), "waiting").await;
    assert_eq!("provider_unavailable", waiting["failed_kind"]);
    assert_eq!(1, waiting["failed_attempt"]);
    assert_eq!(2, waiting["attempt"]);
    assert_eq!(6, waiting["max_attempts"]);
    assert_eq!(true, waiting["will_retry"]);
    assert_eq!(Value::Null, waiting["status"]);
    assert_eq!(Value::Null, waiting["stop_reason"]);
    assert_eq!("provider unavailable", waiting["message"]);
    assert!(
        waiting["delay_ms"]
            .as_u64()
            .is_some_and(|delay| (2_000..=2_500).contains(&delay))
    );
    first.assert_hits_async(1).await;
    first.delete_async().await;
    let retry = server
        .mock_async(|when, then| {
            when.method(POST).path(path);
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(common::anthropic_sse_response(json!({
                    "id":"retry_success","type":"message","role":"assistant",
                    "content":[{"type":"text","text":"retried once"}],"stop_reason":"end_turn"
                })));
        })
        .await;

    let snapshot = settle(&session).await;
    assert_eq!(
        AgentStatus::Idle,
        snapshot.status,
        "{:?}",
        snapshot.last_error
    );
    assert_eq!(Some("retried once"), snapshot.last_output.as_deref());
    assert_eq!(2, snapshot.usage.model_requests);
    retry.assert_hits_async(1).await;
    let events = retry_events(&session);
    assert_eq!(2, events.len());
    assert_eq!("waiting", events[0]["phase"]);
    assert_eq!("started", events[1]["phase"]);
    assert_eq!(2, events[1]["attempt"]);
    assert_eq!(1, events[1]["failed_attempt"]);
    assert_eq!(0, events[1]["delay_ms"]);
    session.close().await.unwrap();
}

#[tokio::test]
async fn response_failed_with_usage_is_preflighted_as_rate_limit() {
    retry_after_reported_usage(&[12], 24, None).await;
}

#[tokio::test]
async fn response_failed_with_usage_at_counter_limit_keeps_retry_replayable() {
    retry_after_reported_usage(&[u64::MAX], u64::MAX, Some(2)).await;
}

#[tokio::test]
async fn response_failed_with_usage_overflow_during_retry_keeps_later_measurements() {
    retry_after_reported_usage(&[12, u64::MAX], 24, Some(2)).await;
}

async fn retry_after_reported_usage(
    failed_inputs: &[u64],
    expected: u64,
    overflow_attempt: Option<usize>,
) {
    use kuku::config::{ModelPricing, TokenRates};

    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut options = openai_options(
        &server,
        workspace.path(),
        data.path(),
        ProviderFormat::OpenAiResponses,
    );
    if expected == u64::MAX {
        // Use a direct endpoint for configured rates. Keep the other retry
        // cases on the gateway fixture, which requires route-specific prices.
        let provider = &mut options.config.providers.get_mut("openai").unwrap().options;
        provider.profile = ProviderProfile::Compatible;
        provider.model_pricing.insert(
            options.config.default_model.model.clone(),
            ModelPricing::Configured {
                rates: TokenRates {
                    input: Some(1.0),
                    output: Some(2.0),
                    ..Default::default()
                },
            },
        );
    }
    let session = open_session(options.clone()).await;
    options.session_id = Some(session.id().into());
    let mut observer = session.observe(0);
    for (index, input) in failed_inputs.iter().enumerate() {
        let failed = server
            .mock_async(|when, then| {
                when.method(POST).path("/responses");
                then.status(200)
                    .header("content-type", "text/event-stream")
                    .body(format!(
                        "event: response.failed\ndata: {}\n\n",
                        json!({
                            "type":"response.failed",
                            "response":{
                                "id":"failed_with_usage","status":"failed",
                                "usage":{"input_tokens":input,"output_tokens":0},
                                "error":{"code":"rate_limit_error","message":"retry later"}
                            }
                        })
                    ));
            })
            .await;
        if index == 0 {
            session
                .send(Input::new("retry", "main", "retry response failure"))
                .unwrap();
        }
        let waiting = wait_for_retry_phase(&mut observer, "waiting").await;
        assert_eq!("rate_limited", waiting["failed_kind"]);
        assert_eq!(Value::Null, waiting["status"]);
        assert_eq!(index + 1, waiting["failed_attempt"]);
        failed.assert_hits_async(1).await;
        failed.delete_async().await;
    }
    let retry = server
        .mock_async(|when, then| {
            when.method(POST).path("/responses");
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(concat!(
                    "event: response.created\ndata: {\"response\":{\"id\":\"retry\",\"status\":\"in_progress\"}}\n\n",
                    "event: response.output_text.delta\ndata: {\"delta\":\"response retried\"}\n\n",
                    "event: response.completed\ndata: {\"response\":{\"id\":\"retry\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":2}}}\n\n",
                    "data: [DONE]\n\n"
                ));
        })
        .await;
    let snapshot = settle(&session).await;
    assert_eq!(
        AgentStatus::Idle,
        snapshot.status,
        "{:?}",
        snapshot.last_error
    );
    assert_eq!(Some("response retried"), snapshot.last_output.as_deref());
    let usage = snapshot.usage;
    assert_eq!(failed_inputs.len() as u64 + 1, usage.model_requests);
    assert_eq!(
        u64::from(overflow_attempt.is_some()),
        usage.unreported_requests
    );
    assert_eq!(Some(expected), usage.input_tokens);
    assert_eq!(overflow_attempt.is_none(), usage.input_tokens_complete());
    assert!(usage.output_tokens_complete());
    assert_eq!(Some(2), usage.output_tokens);
    assert_eq!(
        Some(12),
        usage.latest_request.as_ref().unwrap().input_tokens
    );
    assert_eq!(usage.latest_context.as_ref().unwrap().input_tokens, 12);
    let events = session.events(0, 128).unwrap();
    let reports = events
        .iter()
        .filter_map(|event| match &event.payload {
            EventPayload::Unknown(value) if value["kind"] == "runtime.model_usage" => Some(value),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(reports.len(), failed_inputs.len() + 1);
    for (index, report) in reports.iter().enumerate() {
        assert_eq!(report["attempt"], index + 1);
        assert_eq!(
            report["usage_error"] == "counter_overflow",
            overflow_attempt == Some(index + 1)
        );
        assert_eq!(
            report["usage"]["input_tokens"],
            failed_inputs.get(index).copied().unwrap_or(12)
        );
    }
    assert_eq!(1, usage.ttft_requests);
    assert_eq!(2, usage.measured_output_tokens);
    assert_eq!(0, usage.costs.reported_requests);
    retry.assert_hits_async(1).await;
    let usage = if expected == u64::MAX {
        // Token overflow must not hide this request's charge or the next one.
        assert_eq!(reports.last().unwrap()["cost"]["nanodollars"], 16_000);
        assert_eq!(usage.costs.estimated_requests, 1);
        assert_eq!(usage.costs.estimated_nanodollars, 16_000);
        session
            .send(Input::new("next", "main", "another request"))
            .unwrap();
        let next = settle(&session).await;
        assert_eq!(next.status, AgentStatus::Idle);
        assert_eq!(next.usage.input_tokens, Some(u64::MAX));
        assert_eq!(next.usage.costs.estimated_requests, 2);
        assert_eq!(next.usage.costs.estimated_nanodollars, 32_000);
        retry.assert_hits_async(2).await;
        next.usage
    } else {
        usage
    };
    let path = session.events_path().to_owned();
    session.close().await.unwrap();
    assert_eq!(
        usage,
        Session::read_view(&path, "main").unwrap().snapshot.usage
    );
    let reopened = Session::open(options).await.unwrap();
    assert_eq!(usage, reopened.agent("main").unwrap().usage);
    reopened.close().await.unwrap();
}

#[tokio::test]
async fn chat_code_only_quota_error_is_not_retried() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let quota = server
        .mock_async(|when, then| {
            when.method(POST).path("/chat/completions");
            then.status(200)
                .header("content-type", "text/event-stream")
                .body("data: {\"error\":{\"code\":\"insufficient_quota\",\"message\":\"quota unavailable\"}}\n\n");
        })
        .await;
    let session = open_session(openai_options(
        &server,
        workspace.path(),
        data.path(),
        ProviderFormat::OpenAiChat,
    ))
    .await;
    session
        .send(Input::new("quota", "main", "do not retry quota"))
        .unwrap();
    let stopped = wait_for_retry_phase(&mut session.observe(0), "stopped").await;
    assert_eq!("quota_exhausted", stopped["failed_kind"]);
    assert_eq!("non_retryable", stopped["stop_reason"]);
    assert_eq!(false, stopped["will_retry"]);
    assert_eq!(1, stopped["attempt"]);
    let snapshot = settle(&session).await;
    assert_eq!(AgentStatus::Interrupted, snapshot.status);
    quota.assert_hits_async(1).await;
    assert_eq!(1, retry_events(&session).len());
    session.close().await.unwrap();
}

#[tokio::test]
async fn partial_stream_error_stops_with_stream_started_and_no_redispatch() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let partial = server
        .mock_async(|when, then| {
            when.method(POST).path("/retry-stream/v1/messages");
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(concat!(
                    "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"partial\",\"usage\":{\"input_tokens\":1}}}\n\n",
                    "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                    "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial answer\"}}\n\n",
                    "event: error\ndata: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"after output\"}}\n\n"
                ));
        })
        .await;
    let session = open_session(anthropic_options(&server, workspace.path(), data.path())).await;
    session
        .send(Input::new(
            "partial",
            "main",
            "do not repeat partial output",
        ))
        .unwrap();
    let stopped = wait_for_retry_phase(&mut session.observe(0), "stopped").await;
    assert_eq!("provider_unavailable", stopped["failed_kind"]);
    assert_eq!("stream_started", stopped["stop_reason"]);
    assert_eq!(1, stopped["attempt"]);
    assert_eq!(false, stopped["will_retry"]);
    let snapshot = settle(&session).await;
    assert_eq!(AgentStatus::Interrupted, snapshot.status);
    assert_eq!(Some(1), snapshot.usage.input_tokens);
    assert_eq!(None, snapshot.usage.output_tokens);
    assert_eq!(1, snapshot.usage.unreported_requests);
    assert_eq!(0, snapshot.usage.ttft_requests);
    partial.assert_hits_async(1).await;
    let events = EventStore::replay(session.events_path()).unwrap();
    assert!(!events.iter().any(|event| matches!(
        &event.payload,
        EventPayload::ToolCall { .. } | EventPayload::ToolResult { .. }
    )));
    session.close().await.unwrap();
}

#[tokio::test]
async fn cancellation_during_retry_wait_does_not_start_or_count_an_attempt() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let first = server
        .mock_async(|when, then| {
            when.method(POST).path("/retry-stream/v1/messages");
            then.status(503)
                .header("retry-after", "30")
                .body("temporarily unavailable");
        })
        .await;
    let session = open_session(anthropic_options(&server, workspace.path(), data.path())).await;
    session
        .send(Input::new("cancel", "main", "cancel retry wait"))
        .unwrap();
    let waiting = wait_for_retry_phase(&mut session.observe(0), "waiting").await;
    assert_eq!(30_000, waiting["delay_ms"]);
    let execution = session.agent("main").unwrap().execution_id.unwrap();
    session
        .cancel_execution("cancel-retry", "main", execution, kuku::StopRequester::User)
        .await
        .unwrap();
    first.assert_hits_async(1).await;
    assert_eq!(AgentStatus::Stopped, session.agent("main").unwrap().status);
    assert_eq!(1, session.agent("main").unwrap().usage.model_requests);
    assert_eq!(
        vec!["waiting"],
        retry_events(&session)
            .iter()
            .map(|event| event["phase"].as_str().unwrap())
            .collect::<Vec<_>>()
    );
    session.close().await.unwrap();
}

#[tokio::test]
async fn retry_without_credentials_preserves_the_remaining_dispatch_budget() {
    let server = MockServer::start_async().await;
    let workspace = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let key = data.path().join("fixture-key");
    common::write_fixture_key(&key);
    let mut options = anthropic_options(&server, workspace.path(), data.path());
    options
        .config
        .providers
        .get_mut("anthropic")
        .unwrap()
        .api_key = kuku::config::ApiKey::File(key.clone());
    options.limits.max_requests_per_open = Some(2);
    let first = server
        .mock_async(|when, then| {
            when.method(POST).path("/retry-stream/v1/messages");
            then.status(429).body("too many requests");
        })
        .await;
    let session = open_session(options).await;
    session
        .send(Input::new("retry", "main", "keep this input"))
        .unwrap();
    wait_for_retry_phase(&mut session.observe(0), "waiting").await;
    std::fs::remove_file(&key).unwrap();
    let stopped = settle(&session).await;
    assert_eq!(AgentStatus::Interrupted, stopped.status);
    assert!(stopped.last_error.unwrap().contains("credentials"));
    assert_eq!(1, stopped.usage.model_requests);
    let phases: Vec<_> = retry_events(&session)
        .into_iter()
        .map(|v| v["phase"].clone())
        .collect();
    assert_eq!(phases, ["waiting", "stopped"]);
    first.assert_hits_async(1).await;
    first.delete_async().await;
    let next = server
        .mock_async(|when, then| {
            when.method(POST).path("/retry-stream/v1/messages");
            then.status(200)
                .header("content-type", "text/event-stream")
                .body(common::anthropic_sse_response(json!({
                    "id":"success","type":"message","role":"assistant",
                    "content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn"
                })));
        })
        .await;
    common::write_fixture_key(&key);
    session.advance("main").unwrap();
    let done = settle(&session).await;
    assert_eq!(AgentStatus::Idle, done.status, "{:?}", done.last_error);
    assert_eq!(2, done.usage.model_requests);
    next.assert_hits_async(1).await;
    session.close().await.unwrap();
}
