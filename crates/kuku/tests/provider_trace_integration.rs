mod common;
#[path = "common/provider_session.rs"]
mod provider_session;

use std::path::Path;

use common::{TestEnv, openai_sse_response};
use httpmock::prelude::*;
use kuku::config::{ApiKey, ProviderFormat};
use kuku::{AgentStatus, ProviderTraceMode, Session, SessionOptions};
use provider_session::{open_main, provider_config, send_and_wait};
use serde_json::Value;

async fn trace_session(
    env: &TestEnv,
    server: &MockServer,
    id: &str,
    format: ProviderFormat,
    key: &str,
    mode: ProviderTraceMode,
) -> Session {
    let model = match format {
        ProviderFormat::OpenAiChat => "test-chat",
        ProviderFormat::OpenAiResponses => "test-responses",
        ProviderFormat::Anthropic => unreachable!(),
    };
    let config = provider_config(
        format,
        model,
        server.base_url(),
        ApiKey::Plaintext(key.into()),
    );
    let mut options = SessionOptions::new(&env.workspace, &env.home, config);
    options.session_id = Some(id.into());
    options.provider_trace = mode;
    options.limits.retry_transient_provider_errors = false;
    open_main(options).await
}

fn trace_contents(home: &Path, session_id: &str) -> String {
    let root = home.join("logs").join("provider-trace");
    let records = std::fs::read_dir(root)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .map(|path| std::fs::read_to_string(path).unwrap())
        .collect::<Vec<_>>()
        .join("");
    records
        .lines()
        .filter(|line| serde_json::from_str::<Value>(line).unwrap()["session_id"] == session_id)
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_redacted_trace(raw: &str, provider: &str, secret: &str) {
    let records = raw
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();

    assert!(records.iter().any(|record| {
        record["provider"] == provider
            && record["direction"] == "request"
            && record["headers"]["authorization"] == "<redacted>"
    }));
    assert!(
        records
            .iter()
            .any(|record| record["provider"] == provider && record["direction"] == "event")
    );
    assert!(
        records
            .iter()
            .any(|record| record["provider"] == provider && record["direction"] == "response")
    );
    assert!(!raw.contains(secret));
}

#[tokio::test(flavor = "current_thread")]
async fn openai_adapters_write_redacted_provider_traces() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(openai_adapters_write_redacted_provider_traces),
    ) else {
        return;
    };

    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(POST)
            .path("/chat/completions")
            .header("authorization", "Bearer chat-secret");
        then.status(200)
            .header("content-type", "text/event-stream")
            .body(openai_sse_response(serde_json::json!({
                "choices": [{"message": {"content": "chat ok"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 3, "completion_tokens": 2}
            })));
    });
    server.mock(|when, then| {
        when.method(POST)
            .path("/responses")
            .header("authorization", "Bearer responses-secret");
        then.status(200)
            .header("content-type", "text/event-stream")
            .body(concat!(
                "event: response.created\n",
                "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_trace\",\"status\":\"in_progress\"}}\n\n",
                "event: response.output_text.delta\n",
                "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"responses ok\"}\n\n",
                "event: response.completed\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_trace\",\"status\":\"completed\",\"usage\":{\"input_tokens\":4,\"output_tokens\":2}}}\n\n",
            ));
    });

    for (id, format, key, prompt, answer) in [
        (
            "s_trace_chat",
            ProviderFormat::OpenAiChat,
            "chat-secret",
            "chat trace",
            "chat ok",
        ),
        (
            "s_trace_responses",
            ProviderFormat::OpenAiResponses,
            "responses-secret",
            "responses trace",
            "responses ok",
        ),
    ] {
        let session = trace_session(&env, &server, id, format, key, ProviderTraceMode::Full).await;
        let snapshot = send_and_wait(&session, "input", prompt, AgentStatus::Idle).await;
        assert_eq!(snapshot.last_output.as_deref(), Some(answer));
        session.close().await.unwrap();
        // Both formats use the same named connection in provider_config.
        assert_redacted_trace(&trace_contents(&env.home, id), "openai", key);
    }

    let request = server.mock(|when, then| {
        when.method(POST)
            .path("/chat/completions")
            .header("authorization", "Bearer HEADER_SECRET")
            .body_contains("REQUEST_SECRET");
        then.status(200)
            .header("x-fixture", "RESPONSE_HEADER_VALUE")
            .body(concat!(
                "data: {\"choices\":[{\"delta\":{\"content\":\"REPLY_SECRET\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"reasoning_details\":[{\"type\":\"reasoning.encrypted\",\"index\":0,\"id\":\"ID_SECRET\",\"format\":\"google-gemini-v1\",\"data\":\"CIPHER_SECRET\"}]}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"reasoning_details\":[{\"type\":\"reasoning.text\",\"index\":0,\"id\":\"SECOND_ID_SECRET\",\"signature\":\"SIGNATURE_SECRET\"},{\"id\":\"ID_SECRET\",\"data\":\"MORE_SECRET\"}]}}]}\n\n",
                "data: MALFORMED_SECRET\n\n",
            ));
    });
    for (id, mode) in [
        ("s_default_trace", ProviderTraceMode::Auto),
        ("s_trace_diagnostic", ProviderTraceMode::Diagnostic),
        ("s_trace_disabled", ProviderTraceMode::Off),
    ] {
        let session = trace_session(
            &env,
            &server,
            id,
            ProviderFormat::OpenAiChat,
            "HEADER_SECRET",
            mode,
        )
        .await;
        send_and_wait(
            &session,
            "input",
            "REQUEST_SECRET",
            AgentStatus::Interrupted,
        )
        .await;
        session.close().await.unwrap();
    }
    request.assert_hits(3);
    let raw = trace_contents(env.home.as_path(), "s_trace_diagnostic");
    let auto = trace_contents(env.home.as_path(), "s_default_trace");
    assert!(auto.contains("REQUEST_SECRET") && auto.contains("RESPONSE_HEADER_VALUE"));
    assert!(auto.contains("REPLY_SECRET"));
    assert!(auto.contains("<redacted>") && !auto.contains("Bearer HEADER_SECRET"));
    assert!(trace_contents(env.home.as_path(), "s_trace_disabled").is_empty());
    assert!(
        !raw.contains("SECRET") && !raw.contains("RESPONSE_HEADER_VALUE"),
        "{raw}"
    );
    let records = raw
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(records[0]["direction"], "request");
    assert_eq!(records[1]["status"], 200);
    assert_eq!(records[2]["sequence"], 1);
    let first = &records[3]["reasoning_details"][0];
    let second = &records[4]["reasoning_details"][0];
    assert_eq!(first["index"], second["index"]);
    assert_eq!(first["format"], "google-gemini-v1");
    assert_eq!(second["type"], "reasoning.text");
    assert_ne!(first["id_alias"], second["id_alias"]);
    assert_eq!(
        first["id_alias"],
        records[4]["reasoning_details"][1]["id_alias"]
    );
    assert_eq!(records[6]["failure_kind"], "invalid_response");
    assert_eq!(records[6]["after_sequence"], 4);
}

#[tokio::test(flavor = "current_thread")]
async fn full_trace_only_records_requests_admitted_by_the_dispatch_budget() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(full_trace_only_records_requests_admitted_by_the_dispatch_budget),
    ) else {
        return;
    };
    let server = MockServer::start();
    let request = server.mock(|when, then| {
        when.method(POST).path("/chat/completions");
        then.status(200)
            .header("content-type", "text/event-stream")
            .body(openai_sse_response(serde_json::json!({
                "choices": [{"message":{"content":"ok"}, "finish_reason":"stop"}]
            })));
    });
    let key = env.home.join("key");
    common::write_fixture_key(&key);
    let config = provider_config(
        ProviderFormat::OpenAiChat,
        "test-chat",
        server.base_url(),
        ApiKey::File(key.clone()),
    );
    let mut options = SessionOptions::new(&env.workspace, &env.home, config);
    options.provider_trace = ProviderTraceMode::Full;
    options.limits.max_requests_per_open = Some(1);
    let session = open_main(options).await;
    std::fs::remove_file(&key).unwrap();
    let failed = send_and_wait(&session, "input", "allowed input", AgentStatus::Interrupted).await;
    assert_eq!(failed.usage.model_requests, 0);
    assert!(failed.last_error.unwrap().contains("credentials"));
    common::write_fixture_key(&key);
    session.advance("main").unwrap();
    assert_eq!(
        session.wait_for_agent("main").await.unwrap().status,
        AgentStatus::Idle
    );

    let blocked = format!("undispatched input {}", "x".repeat(40_000));
    let rejected = send_and_wait(&session, "blocked", &blocked, AgentStatus::Interrupted).await;
    assert!(
        rejected
            .last_error
            .unwrap()
            .contains("model request limit exhausted")
    );
    assert_eq!(rejected.usage.model_requests, 1);
    let events = session.events(0, 128).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.payload.kind_name() == "runtime.model_dispatched")
            .count(),
        1
    );
    session.close().await.unwrap();
    request.assert_hits(1);
    let raw = trace_contents(&env.home, session.id());
    assert!(raw.contains("allowed input") && !raw.contains("undispatched input"));
    assert_eq!(
        raw.lines()
            .filter(|line| serde_json::from_str::<Value>(line).unwrap()["direction"] == "request")
            .count(),
        1
    );
}

#[tokio::test(flavor = "current_thread")]
async fn http_failure_trace_keeps_a_bounded_redacted_body_only_in_full_mode() {
    let Some(env) = TestEnv::enter(
        module_path!(),
        stringify!(http_failure_trace_keeps_a_bounded_redacted_body_only_in_full_mode),
    ) else {
        return;
    };
    const API_KEY: &str = "only-local-credential-12345";
    const DETAIL: &str = "Request path cannot be relayed";
    const RESPONSE_REQUEST_ID: &str = "fixture-400";
    const AFTER_CUTOFF: &str = "beyond-sample-limit";
    let first = format!("{DETAIL}; credential={API_KEY}; ");
    let partial = "only-local-credential";
    let padding = "x".repeat(4096 - first.len() - partial.len());
    let error_body = format!("{first}{padding}{API_KEY} {AFTER_CUTOFF}");
    let server = MockServer::start();
    let request = server.mock(|when, then| {
        when.method(POST).path("/chat/completions");
        then.status(400)
            .header("x-request-id", RESPONSE_REQUEST_ID)
            .body(error_body);
    });
    for (id, mode) in [
        ("s_http_full", ProviderTraceMode::Full),
        ("s_http_diagnostic", ProviderTraceMode::Diagnostic),
    ] {
        let session =
            trace_session(&env, &server, id, ProviderFormat::OpenAiChat, API_KEY, mode).await;
        send_and_wait(
            &session,
            "input",
            "A normal request body",
            AgentStatus::Interrupted,
        )
        .await;
        session.close().await.unwrap();
    }
    request.assert_hits(2);

    let raw = trace_contents(env.home.as_path(), "s_http_full");
    let records = raw
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect::<Vec<_>>();
    let [request, response, error] = records.as_slice() else {
        panic!("expected request, response, and error");
    };
    assert_eq!(request["headers"]["authorization"], "<redacted>");
    assert!(
        request["body"]
            .to_string()
            .contains("A normal request body")
    );
    assert_eq!(response["headers"]["x-request-id"], RESPONSE_REQUEST_ID);
    assert_eq!(response["status"], 400);
    assert_eq!(request["request_id"], response["request_id"]);
    assert_eq!(request["request_id"], error["request_id"]);
    assert_eq!(error["failure_kind"], "invalid_request");
    assert_eq!(error["body_truncated"], true);
    assert!(
        error["body"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{DETAIL}; credential=<redacted>;"))
    );
    assert!(error["body"].as_str().unwrap().ends_with("<redacted>"));
    assert!(!raw.contains(partial) && !raw.contains(AFTER_CUTOFF));
    let diagnostic = trace_contents(env.home.as_path(), "s_http_diagnostic");
    assert!(!diagnostic.contains(DETAIL) && !diagnostic.contains(RESPONSE_REQUEST_ID));
    assert!(diagnostic.contains("invalid_request"));
}
