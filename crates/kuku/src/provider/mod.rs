pub(crate) mod anthropic;
pub(crate) mod capabilities;
pub(crate) mod chunk;
pub(crate) mod config;
pub(crate) mod cost;
mod discovery;
pub(crate) mod error;
pub(crate) mod http_client;
mod media;
pub(crate) mod openai_compat;
pub(crate) mod openai_responses;
mod openrouter_catalog;
pub(crate) mod prepare;
pub(crate) mod replay;
pub(crate) mod report;
mod request_fields;
mod setup_api;
mod setup_probes;
mod setup_reasoning;
pub(crate) mod sse;
pub(crate) mod subscription;
pub(crate) mod trace;
pub(crate) mod transport;
mod trial;
pub(crate) mod types;

pub use capabilities::setup_requires_responses_for_tools;
pub use cost::{EstimateBasis, RequestCost};
pub use discovery::{
    DiscoveredModel, ModelListTarget, discover_models, model_list_targets, setup_model_list_targets,
};
pub use openrouter_catalog::{
    RouteQuote, openrouter_quote_url, openrouter_quotes, route_quote_for_display,
};
pub use setup_api::{SetupApiEvidence, setup_api_candidates, setup_endpoint_format};
#[cfg(feature = "test_support")]
pub use setup_probes::completed_image_probe;
pub use setup_probes::{
    Probe, ProbeBatch, ProbeProgress, ProbeResult, ProbeRow, SetupTextCheck, TrialSelection,
    plan_model_trials,
};
pub use setup_reasoning::{ReasoningCheck, ReasoningCheckResult};
pub use trial::{
    ModelTrial, TRIAL_OUTPUT_TOKENS, TrialResult, trial_model, trial_model_with_route_request,
};
pub use types::{
    CapabilitySource, DeclaredCapability, ProviderCapabilities, ProviderReport, ProviderSettings,
    ProviderUsage,
};

use std::pin::Pin;

use futures_core::Stream;

pub(crate) use error::classify_stream_error;
use trace::ProviderTraceMetadata;
use types::{PreparedProviderRequest, ProviderFailure, ProviderKind, ResolvedProvider};

pub(crate) type ProviderChunkStream =
    Pin<Box<dyn Stream<Item = Result<chunk::ReceivedChunk, ProviderFailure>> + Send>>;

pub(crate) async fn stream_prepared_provider(
    config: &ResolvedProvider,
    request: &PreparedProviderRequest,
    trace: Option<ProviderTraceMetadata>,
) -> Result<ProviderChunkStream, ProviderFailure> {
    match request.kind {
        ProviderKind::Anthropic => anthropic::stream_prepared(config, request, trace).await,
        ProviderKind::OpenAiCompatible => {
            openai_compat::stream_prepared(config, request, trace).await
        }
        ProviderKind::OpenAiResponses => {
            openai_responses::stream_prepared(config, request, trace).await
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn responses_tool_images_follow_the_verified_endpoint_and_subscription_namespace() {
        use crate::config::{
            ImageInputSupport, ModelCapabilityDeclaration, ModelCapabilityEntry,
            SubscriptionAccount, SubscriptionChannel,
        };
        use crate::context::{CanonicalMessage, MessageBlock, ToolResult, ToolSchema, ToolUse};
        use crate::execution::{ImageMime, ModelImage, OutputReference};
        use crate::provider::capabilities::{probe_scope, resolve_capabilities};
        use crate::provider::prepare::{prepare_provider_request_with_media, request_url};
        use crate::provider::types::{
            ProviderCorrelation, ProviderKind, ProviderRequest, ResolvedProvider,
        };
        use serde_json::json;

        let dir = tempfile::tempdir().unwrap();
        let catalog = crate::prompt::builtin_prompt_catalog();
        let tools = [ToolSchema {
            name: "view_image".into(),
            description: "Inspect a PNG".into(),
            input_schema: json!({"type":"object","properties":{"path":{"type":"string"}}}),
        }];
        let image = ModelImage {
            mime: ImageMime::Png,
            output: OutputReference {
                id: "pic".into(),
                offset: 0,
                bytes: 4,
            },
        };
        let history = [
            CanonicalMessage::user_text("Inspect pic.png"),
            CanonicalMessage::assistant(vec![MessageBlock::ToolUse(ToolUse {
                id: "call_image".into(),
                name: "view_image".into(),
                args: json!({"path":"pic.png"}),
            })]),
            CanonicalMessage::user(vec![MessageBlock::ToolResult(ToolResult {
                tool_call_id: "call_image".into(),
                status: "success".into(),
                summary: "preview".into(),
                model_content: "image metadata".into(),
                structured: Some(image.model_facts()),
                truncated: false,
            })]),
        ];
        for (base, subscription, tool_images) in [
            ("https://api.openai.com/v1", true, true),
            ("https://api.openai.com/v1", false, true),
            ("https://gateway.example.invalid/v1", false, false),
        ] {
            let mut config = ResolvedProvider {
                kind: ProviderKind::OpenAiResponses,
                base_url: base.into(),
                ..Default::default()
            };
            let mut entry = ModelCapabilityEntry::default();
            if subscription {
                config.options.subscription = Some(
                    SubscriptionAccount::new(dir.path(), SubscriptionChannel::ChatGpt, "fixture")
                        .unwrap(),
                );
                entry.discovered = Some(ModelCapabilityDeclaration {
                    input_modalities: Some(vec!["text".into(), "image".into()]),
                    ..Default::default()
                });
            } else {
                entry.image_test_scope = Some(probe_scope(
                    &request_url(&config).unwrap(),
                    config.kind.format(),
                    &config.options,
                ));
            }
            config
                .options
                .model_capabilities
                .insert(config.model.clone(), entry);
            config.capabilities = resolve_capabilities(
                &request_url(&config).unwrap(),
                &config.model,
                config.kind,
                &config.options,
            );
            assert_eq!(
                config.capabilities.image_input_support(true),
                ImageInputSupport::Supported
            );
            assert_eq!(
                config.capabilities.media_adapter.supports_tool_images(),
                tool_images
            );
            let request = ProviderRequest {
                tools: if tool_images { &tools } else { &[] },
                max_output_tokens: None,
                system_prompt: "fixed system",
                prelude_messages: &[],
                history: &history,
                model: &config.model,
                catalog: &catalog,
            };
            let prepared = prepare_provider_request_with_media(
                &config,
                &request,
                &ProviderCorrelation {
                    session_id: "session".into(),
                    agent_address: "main".into(),
                    connection_name: config.connection_name.clone(),
                    workspace: dir.path().to_owned(),
                },
                1024 * 1024,
                0,
                |target| {
                    assert!(tool_images);
                    assert_eq!(target, &image);
                    Ok(vec![0; 4])
                },
                |_| panic!("no user attachments"),
            )
            .unwrap();
            let body = prepared.body.as_json();
            let call = &body["input"][2];
            let result = &body["input"][3];
            assert_eq!("view_image", call["name"]);
            assert_eq!("function_call_output", result["type"]);
            assert_eq!("call_image", result["call_id"]);
            if subscription {
                assert_eq!("kuku", body["tools"][0]["name"]);
                assert_eq!("view_image", body["tools"][0]["tools"][0]["name"]);
                assert_eq!("kuku", call["namespace"]);
            } else if tool_images {
                assert_eq!("view_image", body["tools"][0]["name"]);
                assert!(call.get("namespace").is_none());
            }
            if tool_images {
                assert_eq!("image metadata", result["output"][0]["text"]);
                assert_eq!("input_image", result["output"][1]["type"]);
                assert_eq!(
                    "data:image/png;base64,AAAAAA==",
                    result["output"][1]["image_url"]
                );
            } else {
                assert_eq!("image metadata", result["output"]);
            }
        }
    }
}
