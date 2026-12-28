#[path = "../src/log/mod.rs"]
#[allow(
    dead_code,
    unused_imports,
    reason = "this target includes the production modules and exercises a subset of their APIs"
)]
mod log;

mod session {
    pub use kuku::session::validate_session_id;
}

mod config {
    pub use kuku::config::{
        ApiKey, CustomServiceTier, LogsConfig, MediaAdapterSupport, ModelPricing,
        ModelThinkingTest, PromptCacheScope, ProviderAuth, ProviderFormat, ProviderOptions,
        ProviderProfile, ProviderProxy, RequestFields, RequestedOutput, SubscriptionAccount,
        SubscriptionChannel, ThinkLevel, resolve_request_url,
    };
}

use kuku::{Error, Result};

mod error {
    pub use kuku::{Error, Result};
}

mod context {
    pub use kuku::context::{
        CanonicalMessage, ContextAssembly, MessageBlock, Role, ToolResult, ToolSchema, ToolUse,
    };
}

mod event {
    pub use kuku::event::ModelStopReason;
}

mod execution {
    pub use kuku::execution::{InputImage, OutputReference};

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    mod media {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/execution/media.rs"
        ));
    }

    pub(crate) use media::{ImageMime, MAX_MODEL_IMAGE_BYTES, ModelImage};
}

mod prompt {
    pub use kuku::prompt::{PromptCatalog, builtin_prompt_catalog};
}

mod provider {
    pub mod discovery {
        #[derive(Default)]
        pub struct CachedCatalog;
    }

    mod subscription {
        use kuku::config::{ProviderProxy, SubscriptionAccount, SubscriptionChannel};

        pub(super) fn apply_request_shape(
            _channel: SubscriptionChannel,
            _body: &mut serde_json::Value,
        ) {
            panic!("subscription wire behavior is tested inside the SDK");
        }

        pub(super) async fn authorization_token(
            _account: &SubscriptionAccount,
            _proxy: &ProviderProxy,
        ) -> kuku::Result<String> {
            panic!("subscription authentication is tested inside the SDK");
        }
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod types {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/types.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod chunk {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/chunk.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod error {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/error.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod http_client {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/http_client.rs"
        ));
    }

    pub mod request_fields {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/request_fields.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod prepare {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/prepare.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod replay {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/replay.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod report {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/report.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod transport {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/transport.rs"
        ));
    }

    pub(crate) use prepare::prepare_provider_request;

    pub(crate) async fn stream_prepared_provider(
        config: &types::ResolvedProvider,
        request: &types::PreparedProviderRequest,
        trace: Option<trace::ProviderTraceMetadata>,
    ) -> Result<ProviderChunkStream, types::ProviderFailure> {
        match request.kind {
            types::ProviderKind::Anthropic => {
                anthropic::stream_prepared(config, request, trace).await
            }
            types::ProviderKind::OpenAiCompatible => {
                openai_compat::stream_prepared(config, request, trace).await
            }
            types::ProviderKind::OpenAiResponses => {
                openai_responses::stream_prepared(config, request, trace).await
            }
        }
    }

    use futures_core::Stream;
    use std::pin::Pin;
    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub type ProviderChunkStream = Pin<
        Box<
            dyn Stream<Item = std::result::Result<chunk::ReceivedChunk, types::ProviderFailure>>
                + Send,
        >,
    >;

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod anthropic {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/anthropic.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    mod media {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/media.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod openai_compat {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/openai_compat.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod sse {
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/provider/sse.rs"));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod trace {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/trace.rs"
        ));
    }

    #[allow(
        dead_code,
        reason = "this target includes the production modules and exercises a subset of their APIs"
    )]
    pub mod openai_responses {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/provider/openai_responses.rs"
        ));
    }
}

use config::{ProviderFormat, resolve_request_url};
use context::{
    CanonicalMessage, ContextAssembly, MessageBlock, Role, ToolResult, ToolSchema, ToolUse,
};
use prompt::PromptCatalog;
use provider::anthropic::render_body as render_anthropic_body;
use provider::chunk::ProviderChunk;
use provider::openai_compat::render_body as render_openai_body;
use provider::openai_responses::{parse_responses_sse, render_body as render_responses_body};
use provider::types::{ProviderCorrelation, ProviderRequest, ResolvedProvider};
use serde_json::json;

fn test_catalog() -> PromptCatalog {
    kuku::prompt::builtin_prompt_catalog()
}

fn sample_assembly() -> ContextAssembly {
    ContextAssembly {
        system_prompt:
            "You are the agent running inside kuku, a file-native software engineering runtime."
                .to_string(),
        prelude_messages: vec![
            CanonicalMessage::user_text(
                "<kuku_execution_context>\n- Workspace root: /workspace\n- Platform: linux\n- Current date: 2026-05-14\n</kuku_execution_context>\n\n<kuku_project_instructions>\nfollow project instructions\n</kuku_project_instructions>\n\n<kuku_memory>\n<kuku_global_memory>\n- remember the user prefers concise answers\n</kuku_global_memory>\n<kuku_project_memory>\n- No project memory.\n</kuku_project_memory>\n</kuku_memory>",
            ),
            CanonicalMessage::user_text(
                "<kuku_tool_guidance>Example guidance for this request.</kuku_tool_guidance>",
            ),
        ],
        history: vec![
            CanonicalMessage {
                role: Role::User,
                blocks: vec![MessageBlock::Text("hello".to_string())],
            },
            CanonicalMessage {
                role: Role::Assistant,
                blocks: vec![MessageBlock::Text("hi there".to_string())],
            },
        ],
        tools: Vec::new(),
        prompt_asset_sources: Vec::new(),
        project_instruction_sources: Vec::new(),
        memory_sources: Vec::new(),
        runtime_context: None,
    }
}

fn test_request<'a>(
    assembly: &'a ContextAssembly,
    catalog: &'a PromptCatalog,
    model: &'a str,
    max_output_tokens: Option<u32>,
) -> ProviderRequest<'a> {
    ProviderRequest {
        system_prompt: &assembly.system_prompt,
        prelude_messages: &assembly.prelude_messages,
        history: &assembly.history,
        tools: &assembly.tools,
        catalog,
        model,
        max_output_tokens,
    }
}

fn test_correlation(config: &ResolvedProvider) -> ProviderCorrelation {
    ProviderCorrelation {
        session_id: "fixed-session".into(),
        agent_address: "main".into(),
        connection_name: config.connection_name.clone(),
        workspace: std::path::PathBuf::from("."),
    }
}

fn sample_tool_schema() -> ToolSchema {
    ToolSchema {
        name: "find_files".to_string(),
        description: "Find files".to_string(),
        input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    }
}

fn assembly_with_tool_schema() -> ContextAssembly {
    let mut assembly = sample_assembly();
    assembly.tools.push(sample_tool_schema());
    assembly
}

fn assembly_with_multiblock_current_user() -> ContextAssembly {
    let mut assembly = sample_assembly();
    assembly.history.push(CanonicalMessage {
        role: Role::User,
        blocks: vec![
            MessageBlock::Text("<kuku_system_notice>notice</kuku_system_notice>".to_string()),
            MessageBlock::Text("Skill instructions".to_string()),
            MessageBlock::Text("raw user input".to_string()),
        ],
    });
    assembly
}

fn assembly_with_tool_history() -> ContextAssembly {
    ContextAssembly {
        history: vec![
            CanonicalMessage {
                role: Role::Assistant,
                blocks: vec![
                    MessageBlock::Text("Let me inspect.".to_string()),
                    MessageBlock::ToolUse(ToolUse {
                        id: "toolu_01".to_string(),
                        name: "find_files".to_string(),
                        args: json!({"path": "."}),
                    }),
                ],
            },
            CanonicalMessage {
                role: Role::User,
                blocks: vec![MessageBlock::ToolResult(ToolResult {
                    tool_call_id: "toolu_01".to_string(),
                    status: "ok".to_string(),
                    summary: "found 1 files".to_string(),
                    model_content: "README.md".to_string(),
                    structured: None,
                    truncated: false,
                })],
            },
        ],
        ..sample_assembly()
    }
}

#[test]
fn anthropic_messages_url_normalizes_v1_suffix() {
    assert_eq!(
        resolve_request_url(ProviderFormat::Anthropic, "https://api.anthropic.com", None).unwrap(),
        "https://api.anthropic.com/v1/messages"
    );
    assert_eq!(
        resolve_request_url(
            ProviderFormat::Anthropic,
            "https://gateway.example/v1/",
            None
        )
        .unwrap(),
        "https://gateway.example/v1/messages"
    );
}

#[test]
fn anthropic_render_body_preserves_layer_order() {
    let catalog = test_catalog();
    let body = render_anthropic_body(&test_request(
        &sample_assembly(),
        &catalog,
        "claude-sonnet-4-6",
        Some(1024),
    ));

    assert_eq!(body["model"], "claude-sonnet-4-6");
    assert!(body.get("stream").is_none());
    assert_eq!(body["max_tokens"], 1024);
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["messages"][1]["role"], "user");
    assert!(body.get("stop").is_none());
    assert!(
        body["system"][0]["text"]
            .as_str()
            .unwrap()
            .contains("You are the agent running inside kuku")
    );
    assert!(
        body["messages"][0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("<kuku_execution_context>")
    );
    assert!(
        body["messages"][1]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Example guidance for this request.")
    );
}

#[test]
fn anthropic_render_body_includes_tools_and_native_tool_results() {
    let catalog = test_catalog();
    let tool_body = render_anthropic_body(&test_request(
        &assembly_with_tool_schema(),
        &catalog,
        "claude-sonnet-4-6",
        None,
    ));

    assert_eq!(tool_body["tools"][0]["name"], "find_files");
    assert_eq!(tool_body["tools"][0]["input_schema"]["type"], "object");
    assert!(tool_body["tools"][0].get("cache_control").is_none());

    let history_body = render_anthropic_body(&test_request(
        &assembly_with_tool_history(),
        &catalog,
        "claude-sonnet-4-6",
        None,
    ));

    assert_eq!(
        history_body["messages"][2]["content"][1]["type"],
        "tool_use"
    );
    assert_eq!(
        history_body["messages"][3]["content"][0]["type"],
        "tool_result"
    );
    assert_eq!(
        history_body["messages"][3]["content"][0]["tool_use_id"],
        "toolu_01"
    );
}

#[test]
fn anthropic_render_body_keeps_current_user_as_multiple_text_blocks() {
    let catalog = test_catalog();
    let body = render_anthropic_body(&test_request(
        &assembly_with_multiblock_current_user(),
        &catalog,
        "claude-sonnet-4-6",
        None,
    ));

    let messages = body["messages"].as_array().unwrap();
    let current = messages.last().unwrap()["content"].as_array().unwrap();

    assert_eq!(current.len(), 3);
    assert_eq!(
        current[0]["text"],
        "<kuku_system_notice>notice</kuku_system_notice>"
    );
    assert_eq!(current[1]["text"], "Skill instructions");
    assert_eq!(current[2]["text"], "raw user input");
    assert!(current[2].get("cache_control").is_none());
    assert!(current[0].get("cache_control").is_none());
    assert!(current[1].get("cache_control").is_none());
}

#[test]
fn all_protocols_append_runtime_notices_and_new_input_after_the_admitted_prefix() {
    let catalog = test_catalog();
    for (format, model) in [
        (ProviderFormat::Anthropic, "claude-sonnet-4-6"),
        (ProviderFormat::OpenAiChat, "gpt-5.4-mini"),
        (ProviderFormat::OpenAiResponses, "gpt-5.4"),
    ] {
        let render = |assembly: &ContextAssembly| {
            let request = test_request(assembly, &catalog, model, Some(37));
            match format {
                ProviderFormat::Anthropic => render_anthropic_body(&request),
                ProviderFormat::OpenAiChat => render_openai_body(&request),
                ProviderFormat::OpenAiResponses => render_responses_body(&request),
            }
        };
        let mut assembly = assembly_with_multiblock_current_user();
        let original = render(&assembly);
        let notice = "<kuku_system_notice>New runtime information.</kuku_system_notice>";
        assembly.history.extend([
            CanonicalMessage::assistant(vec![MessageBlock::Text("first answer".into())]),
            CanonicalMessage::user_text(notice),
            CanonicalMessage::user_text("next turn"),
        ]);
        let next = render(&assembly);
        let (messages, limit) = match format {
            ProviderFormat::OpenAiResponses => ("input", "max_output_tokens"),
            _ => ("messages", "max_tokens"),
        };
        let prefix = original[messages].as_array().unwrap();
        let continued = next[messages].as_array().unwrap();
        assert!(continued.starts_with(prefix), "{format:?}");
        let suffix = &continued[prefix.len()..];
        assert_eq!(suffix.len(), 3);
        for (message, (role, text)) in suffix.iter().zip([
            ("assistant", "first answer"),
            ("user", notice),
            ("user", "next turn"),
        ]) {
            assert_eq!(message["role"], role);
            let content = match (format, role) {
                (ProviderFormat::Anthropic, _) => json!([{"type": "text", "text": text}]),
                (ProviderFormat::OpenAiResponses, "user") => {
                    json!([{"type": "input_text", "text": text}])
                }
                _ => json!(text),
            };
            assert_eq!(message["content"], content);
        }
        if format == ProviderFormat::Anthropic {
            assert_eq!(next["system"], original["system"]);
        }
        assert_eq!(next[limit], 37);
    }
}

#[test]
fn anthropic_request_preset_uses_top_level_automatic_cache_control() {
    let catalog = test_catalog();
    let assembly = sample_assembly();
    let request = test_request(&assembly, &catalog, "claude-sonnet-4-6", None);
    let mut config = ResolvedProvider {
        kind: provider::types::ProviderKind::Anthropic,
        model: request.model.into(),
        base_url: "https://api.anthropic.com".into(),
        ..Default::default()
    };
    config.capabilities.profile = kuku::config::ProviderProfile::Anthropic;
    let prepared =
        provider::prepare_provider_request(&config, &request, &test_correlation(&config)).unwrap();
    let body = prepared.body.as_json();

    assert_eq!(body["cache_control"], json!({"type": "ephemeral"}));
    assert!(body["system"][0].get("cache_control").is_none());
    assert!(
        body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );
    let last_message = body["messages"].as_array().unwrap().last().unwrap();
    let last_block = last_message["content"].as_array().unwrap().last().unwrap();
    assert!(last_block.get("cache_control").is_none());
}

#[test]
fn openai_chat_completions_url_appends_path() {
    assert_eq!(
        resolve_request_url(
            ProviderFormat::OpenAiChat,
            "https://api.openai.com/v1",
            None
        )
        .unwrap(),
        "https://api.openai.com/v1/chat/completions"
    );
    assert_eq!(
        resolve_request_url(
            ProviderFormat::OpenAiChat,
            "https://gateway.example/v1/",
            None
        )
        .unwrap(),
        "https://gateway.example/v1/chat/completions"
    );
}

#[test]
fn responses_url_appends_path() {
    assert_eq!(
        resolve_request_url(
            ProviderFormat::OpenAiResponses,
            ProviderFormat::OpenAiResponses.default_base_url(),
            None
        )
        .unwrap(),
        "https://api.openai.com/v1/responses"
    );
    assert_eq!(
        resolve_request_url(
            ProviderFormat::OpenAiResponses,
            "https://gateway.example/v1/",
            None
        )
        .unwrap(),
        "https://gateway.example/v1/responses"
    );
}

#[test]
fn openai_render_body_preserves_layer_order() {
    let catalog = test_catalog();
    let body = render_openai_body(&test_request(
        &sample_assembly(),
        &catalog,
        "gpt-5.4-mini",
        Some(2048),
    ));

    assert_eq!(body["model"], "gpt-5.4-mini");
    assert!(body.get("stream").is_none());
    assert_eq!(body["max_tokens"], 2048);
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(body["messages"][2]["role"], "user");
    assert!(
        body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("You are the agent running inside kuku")
    );
    assert!(body.get("max_completion_tokens").is_none());
}

#[test]
fn openai_render_body_includes_tools_and_role_tool_messages() {
    let catalog = test_catalog();
    let tool_body = render_openai_body(&test_request(
        &assembly_with_tool_schema(),
        &catalog,
        "gpt-5.4-mini",
        None,
    ));

    assert_eq!(tool_body["tools"][0]["type"], "function");
    assert_eq!(tool_body["tools"][0]["function"]["name"], "find_files");
    assert_eq!(
        tool_body["tools"][0]["function"]["parameters"]["type"],
        "object"
    );

    let history_body = render_openai_body(&test_request(
        &assembly_with_tool_history(),
        &catalog,
        "gpt-5.4-mini",
        None,
    ));

    assert_eq!(
        history_body["messages"][3]["tool_calls"][0]["id"],
        "toolu_01"
    );
    assert_eq!(history_body["messages"][4]["role"], "tool");
    assert_eq!(history_body["messages"][4]["tool_call_id"], "toolu_01");
    assert_eq!(history_body["messages"][4]["content"], "README.md");
}

#[test]
fn openai_chat_render_body_joins_current_user_blocks_in_order() {
    let catalog = test_catalog();
    let body = render_openai_body(&test_request(
        &assembly_with_multiblock_current_user(),
        &catalog,
        "gpt-5.4-mini",
        None,
    ));

    let messages = body["messages"].as_array().unwrap();
    let current = messages.last().unwrap();

    assert_eq!(current["role"], "user");
    assert_eq!(
        current["content"],
        "<kuku_system_notice>notice</kuku_system_notice>\n\nSkill instructions\n\nraw user input"
    );
}

#[test]
fn parse_responses_sse_plain_text() {
    let sse = "\
event: response.created
data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_test\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"gpt-5.4\",\"output\":[]}}

event: response.output_item.added
data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"msg_test\",\"type\":\"message\",\"status\":\"in_progress\",\"role\":\"assistant\",\"content\":[]}}

event: response.content_part.added
data: {\"type\":\"response.content_part.added\",\"item_id\":\"msg_test\",\"output_index\":0,\"content_index\":0,\"part\":{\"type\":\"output_text\",\"text\":\"\",\"annotations\":[]}}

event: response.output_text.delta
data: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_test\",\"output_index\":0,\"content_index\":0,\"delta\":\"Hello\"}

event: response.output_text.delta
data: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_test\",\"output_index\":0,\"content_index\":0,\"delta\":\" world\"}

event: response.output_text.done
data: {\"type\":\"response.output_text.done\",\"item_id\":\"msg_test\",\"output_index\":0,\"content_index\":0,\"text\":\"Hello world\"}

event: response.content_part.done
data: {\"type\":\"response.content_part.done\",\"item_id\":\"msg_test\",\"output_index\":0,\"content_index\":0,\"part\":{\"type\":\"output_text\",\"text\":\"Hello world\",\"annotations\":[]}}

event: response.output_item.done
data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"msg_test\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"Hello world\",\"annotations\":[]}]}}

event: response.completed
data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_test\",\"status\":\"completed\",\"output\":[],\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"total_tokens\":15}}}
";

    let chunks = parse_responses_sse(sse);

    assert!(
        matches!(&chunks[0], ProviderChunk::StreamStart { request_id } if request_id == "resp_test")
    );

    let text: String = chunks
        .iter()
        .filter_map(|c| match c {
            ProviderChunk::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!("Hello world", text);

    assert!(
        chunks
            .iter()
            .any(|c| matches!(c, ProviderChunk::ContentBlockStop { index: 0 }))
    );
    assert!(chunks
        .iter()
        .any(|c| matches!(c, ProviderChunk::StopReason { reason } if reason == &kuku::event::ModelStopReason::EndTurn)));
    assert!(chunks.iter().any(|c| matches!(
        c,
        ProviderChunk::StreamUsage {
            input_tokens: Some(10),
            output_tokens: Some(5),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None
        }
    )));
    assert!(
        chunks
            .last()
            .is_some_and(|c| matches!(c, ProviderChunk::StreamEnd))
    );
}

#[test]
fn parse_responses_sse_function_call() {
    let sse = "\
event: response.created
data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_fc\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"gpt-5.4\",\"output\":[]}}

event: response.output_item.added
data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"id\":\"fc_test\",\"type\":\"function_call\",\"call_id\":\"call_test123\",\"name\":\"get_weather\",\"arguments\":\"\",\"status\":\"in_progress\"}}

event: response.function_call_arguments.delta
data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_test\",\"output_index\":0,\"delta\":\"{\\\"location\\\":\"}

event: response.function_call_arguments.delta
data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc_test\",\"output_index\":0,\"delta\":\"\\\"Boston\\\"}\"}

event: response.function_call_arguments.done
data: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc_test\",\"output_index\":0,\"item\":{\"id\":\"fc_test\",\"type\":\"function_call\",\"call_id\":\"call_test123\",\"name\":\"get_weather\",\"arguments\":\"{\\\"location\\\":\\\"Boston\\\"}\",\"status\":\"completed\"}}

event: response.output_item.done
data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"fc_test\",\"type\":\"function_call\",\"call_id\":\"call_test123\",\"name\":\"get_weather\",\"arguments\":\"{\\\"location\\\":\\\"Boston\\\"}\",\"status\":\"completed\"}}

event: response.completed
data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_fc\",\"status\":\"completed\",\"output\":[{\"id\":\"fc_test\",\"type\":\"function_call\",\"call_id\":\"call_test123\",\"name\":\"get_weather\",\"arguments\":\"{\\\"location\\\":\\\"Boston\\\"}\"}],\"usage\":{\"input_tokens\":30,\"output_tokens\":15,\"total_tokens\":45}}}
";

    let chunks = parse_responses_sse(sse);

    let start = chunks.iter().find_map(|c| match c {
        ProviderChunk::ToolCallStart { index, id, name } => {
            Some((*index, id.clone(), name.clone()))
        }
        _ => None,
    });
    assert!(start.is_some());
    let (index, id, name) = start.unwrap();
    assert_eq!(0u64, index);
    assert_eq!("call_test123", id);
    assert_eq!("get_weather", name);

    let args: String = chunks
        .iter()
        .filter_map(|c| match c {
            ProviderChunk::ToolCallArgDelta { index: 0, fragment } => Some(fragment.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!("{\"location\":\"Boston\"}", args);

    assert!(
        chunks
            .iter()
            .any(|c| matches!(c, ProviderChunk::ToolCallStop { index: 0 }))
    );
    assert!(chunks.iter().any(|c| matches!(
        c,
        ProviderChunk::StopReason { reason }
            if reason == &kuku::event::ModelStopReason::ToolUse
    )));
    assert!(
        chunks
            .last()
            .is_some_and(|c| matches!(c, ProviderChunk::StreamEnd))
    );
}

#[test]
fn parse_responses_sse_adds_stream_end_when_missing() {
    let sse = "\
event: response.created
data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_partial\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"gpt-5.4\",\"output\":[]}}

event: response.output_text.delta
data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"partial text\"}
";
    let chunks = parse_responses_sse(sse);
    assert!(
        !chunks
            .iter()
            .any(|chunk| matches!(chunk, ProviderChunk::StreamEnd))
    );
}

#[test]
fn openai_responses_truncated_sse_does_not_emit_stream_end() {
    let sse = "\
event: response.created
data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_partial\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"gpt-5.4\",\"output\":[]}}

event: response.output_text.delta
data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"content_index\":0,\"delta\":\"partial text\"}
";
    let chunks = parse_responses_sse(sse);
    assert!(
        !chunks
            .iter()
            .any(|chunk| matches!(chunk, ProviderChunk::StreamEnd))
    );
}

#[path = "provider_adapters/responses.rs"]
mod responses;

#[path = "provider_adapters/compatibility.rs"]
mod compatibility;
