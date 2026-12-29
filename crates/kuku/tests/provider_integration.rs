mod common;
#[path = "common/provider_session.rs"]
mod provider_session;

use common::{TestEnv, anthropic_sse_response, openai_sse_response};
use httpmock::When;
use httpmock::prelude::{HttpMockRequest, MockServer, POST};
use kuku::config::{ApiKey, ProviderFormat, ProviderProfile};
use kuku::event::{EventPayload, EventStore, ModelStopReason};
use kuku::{AgentConfig, AgentStatus, Error, Input, Session, SessionOptions};
use provider_session::{open_main, provider_config, send_and_wait};

const ANTHROPIC_MODEL: &str = "claude-sonnet-4-6";

fn anthropic_options(env: &TestEnv, server: &MockServer) -> SessionOptions {
    let mut config = provider_config(
        ProviderFormat::Anthropic,
        ANTHROPIC_MODEL,
        server.base_url(),
        ApiKey::Plaintext("test-key".into()),
    );
    config.models.get_mut(&config.default_model).unwrap().think = kuku::config::ThinkLevel::Medium;
    SessionOptions::new(&env.workspace, &env.home, config)
}

/// Match the first request before the assistant's tool calls and results enter history.
fn is_initial_request(req: &HttpMockRequest) -> bool {
    !body_contains(req, br#""type":"tool_use""#) && !body_contains(req, br#""type":"tool_result""#)
}

fn body_contains(req: &HttpMockRequest, needle: &[u8]) -> bool {
    req.body
        .as_ref()
        .is_some_and(|body| body.windows(needle.len()).any(|window| window == needle))
}

fn responses_sse(id: &str, text: &str, terminal: &str) -> String {
    format!(
        "event: response.created\n\
         data: {{\"type\":\"response.created\",\"response\":{{\"id\":\"{id}\",\"status\":\"in_progress\"}}}}\n\n\
         event: response.output_text.delta\n\
         data: {{\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":{text}}}\n\n\
         {terminal}",
        text = serde_json::to_string(text).unwrap(),
    )
}

fn has_read_tool_result_only(req: &HttpMockRequest) -> bool {
    body_contains(req, b"\"tool_use_id\":\"toolu_read\"")
        && !body_contains(req, b"\"tool_use_id\":\"toolu_edit\"")
}

fn has_edit_tool_result(req: &HttpMockRequest) -> bool {
    body_contains(req, b"\"tool_use_id\":\"toolu_edit\"")
}

fn has_read_and_edit_tool_results(req: &HttpMockRequest) -> bool {
    body_contains(req, b"\"tool_use_id\":\"toolu_read\"")
        && body_contains(req, b"\"tool_use_id\":\"toolu_edit\"")
}

fn context_conditions(when: When, prompt: &str) -> When {
    when.body_contains(r#""tools""#)
        .body_contains("<kuku_execution_context>")
        .body_contains("- Workspace root: ")
        .body_contains("- Platform: ")
        .body_contains("<kuku_tool_guidance>")
        .body_contains(prompt)
        .matches(is_initial_request)
}

include!("provider_integration/protocols.rs");
include!("provider_integration/context.rs");
include!("provider_integration/tools.rs");
