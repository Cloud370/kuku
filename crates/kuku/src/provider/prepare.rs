use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::config::{
    MediaAdapterSupport, PromptCacheScope, ProviderAuth, ProviderFormat, ProviderProfile,
};
use crate::context::MessageBlock;
use crate::execution::ModelImage;

use super::media::{self, ImageTargets, ImageWire};
use super::request_fields::RequestPurpose;
use super::types::{
    PreparedBody, PreparedProviderRequest, ProviderCorrelation, ProviderFailure,
    ProviderFailureKind, ProviderKind, ProviderRequest, ResolvedProvider,
};

pub(crate) fn prepare_provider_request(
    config: &ResolvedProvider,
    request: &ProviderRequest<'_>,
    correlation: &ProviderCorrelation,
) -> Result<PreparedProviderRequest, ProviderFailure> {
    prepare(config, request, correlation, None)
}

pub(crate) fn prepare_provider_request_with_media(
    config: &ResolvedProvider,
    request: &ProviderRequest<'_>,
    correlation: &ProviderCorrelation,
    limit: usize,
    current_user_index: usize,
    load: impl FnMut(&ModelImage) -> crate::Result<Vec<u8>>,
    load_user: impl FnMut(&crate::execution::InputImage) -> crate::Result<Vec<u8>>,
) -> Result<PreparedProviderRequest, ProviderFailure> {
    let mut load = load;
    let mut load_user = load_user;
    prepare(
        config,
        request,
        correlation,
        Some(Media {
            limit,
            current_user_index,
            load: &mut load,
            load_user: &mut load_user,
        }),
    )
}

struct Media<'a> {
    limit: usize,
    current_user_index: usize,
    load: &'a mut dyn FnMut(&ModelImage) -> crate::Result<Vec<u8>>,
    load_user: &'a mut dyn FnMut(&crate::execution::InputImage) -> crate::Result<Vec<u8>>,
}

fn prepare(
    config: &ResolvedProvider,
    request: &ProviderRequest<'_>,
    correlation: &ProviderCorrelation,
    media: Option<Media<'_>>,
) -> Result<PreparedProviderRequest, ProviderFailure> {
    if request.model != config.model {
        return Err(invalid_request(
            "request model differs from the resolved connection",
        ));
    }
    if correlation.connection_name != config.connection_name {
        return Err(invalid_request(
            "transport correlation belongs to another connection",
        ));
    }
    config
        .validate_output_limit(request.max_output_tokens)
        .map_err(invalid_request)?;
    if config.output == crate::config::RequestedOutput::Image {
        return Err(invalid_request(
            "This Agent requests image output. The built-in runtime supports text output only.",
        ));
    }
    if config.capabilities.tool_calls == Some(false) && !request.tools.is_empty() {
        return Err(invalid_request(
            "This OpenAI model requires Responses for tool calls. Switch the model route to Responses.",
        ));
    }
    validate_replay(config, request)?;
    let url = request_url(config)?;
    let mut images = ImageTargets {
        current_user_index: media.as_ref().map(|media| media.current_user_index),
        ..Default::default()
    };
    let media =
        media.filter(|_| config.capabilities.media_adapter != MediaAdapterSupport::TextOnly);
    let mut body = match config.kind {
        ProviderKind::Anthropic => {
            super::anthropic::render_body_with_images(request, media.as_ref().map(|_| &mut images))
        }
        ProviderKind::OpenAiCompatible => super::openai_compat::render_body_with_images(
            request,
            media.as_ref().map(|_| &mut images),
        ),
        ProviderKind::OpenAiResponses => super::openai_responses::render_body_with_images(
            request,
            media.as_ref().map(|_| &mut images),
        ),
    };
    apply_settings(config, &mut body, true);
    let correlation_id = super::request_fields::correlation_id(correlation);
    let fields = super::request_fields::prepare(
        config,
        &url,
        &mut body,
        RequestPurpose::Inference(&correlation_id),
        || prompt_cache_key(config, correlation, &url),
    )?;
    if let Some(account) = &config.options.subscription {
        super::subscription::apply_request_shape(account.channel(), &mut body);
    }
    let mut tool_image_ids = Default::default();
    if let Some(media) = media {
        let wire = ImageWire::for_kind(config.kind);
        media::attach_user_images(
            wire,
            &mut body,
            images.user,
            images.current_input_offset,
            media.limit,
            media.load_user,
        )?;
        if config.capabilities.media_adapter.supports_tool_images() {
            let chat_continuation = (matches!(wire, ImageWire::ChatCompletions)
                && !images.tools.is_empty())
            .then(|| request.catalog.render_chat_tool_image_continuation())
            .transpose()
            .map_err(|error| invalid_request(&error.to_string()))?;
            tool_image_ids = media::attach_tool_images(
                wire,
                &mut body,
                images.tools,
                media.limit,
                media.load,
                chat_continuation.as_deref().map(str::trim),
            );
        }
    }
    if config.kind == ProviderKind::Anthropic
        && let Some(messages) = body["messages"].as_array_mut()
    {
        // A prior image-only input can lose its image to retention or the
        // request budget. Do not send an empty Messages content array.
        messages.retain(|message| {
            message["role"] != "user"
                || message["content"]
                    .as_array()
                    .is_none_or(|parts| !parts.is_empty())
        });
    }
    let mut body = PreparedBody::from_json(body);
    body.tool_image_count = tool_image_ids.len() as u32;
    Ok(PreparedProviderRequest {
        kind: config.kind,
        connection_name: config.connection_name.clone(),
        model: config.model.clone(),
        url,
        body,
        settings: config.settings.clone(),
        correlation_id: Some(correlation_id),
        fields,
    })
}

pub(crate) fn request_url(config: &ResolvedProvider) -> Result<String, ProviderFailure> {
    if let Some(account) = &config.options.subscription {
        account
            .validate_connection(config.kind.format(), &config.base_url, &config.options)
            .map_err(|error| invalid_request(&error.to_string()))?;
    }
    crate::config::resolve_request_url(
        config.kind.format(),
        &config.base_url,
        config.options.endpoint_url.as_deref(),
    )
    .map_err(|error| invalid_request(&error.to_string()))
}

// Keep this out of the signature and provider serializer so an admitted segment
// reuses its original declaration, including when reopened by a newer binary.
pub(crate) fn adapt_new_segment_tools(
    resolved: &ResolvedProvider,
    tools: &mut [crate::context::ToolSchema],
) {
    if resolved.kind != ProviderKind::OpenAiCompatible
        || !resolved.model.starts_with("google/gemini-")
        || !request_url(resolved)
            .ok()
            .and_then(|url| url::Url::parse(&url).ok())
            .is_some_and(|url| is_official_openrouter(&url))
    {
        return;
    }
    // OpenRouter's Gemini conversion turns a root oneOf into a required "input"
    // object. Keep the properties flat; the tool handlers still enforce exactly
    // one selector for retained output and one evidence source for memory.
    for tool in tools {
        if matches!(
            tool.name.as_str(),
            "read_output" | "search_output" | "save_value" | "update_memory"
        ) {
            if let Some(schema) = tool.input_schema.as_object_mut() {
                schema.remove("oneOf");
            }
        }
    }
}

pub(crate) fn is_official_openrouter(url: &url::Url) -> bool {
    url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("openrouter.ai" | "us.openrouter.ai" | "eu.openrouter.ai")
        )
        && url.port_or_known_default() == Some(443)
}

pub(crate) fn authentication(config: &ResolvedProvider) -> ProviderAuth {
    authentication_for(
        config.kind.format(),
        config.capabilities.profile,
        &config.options,
    )
}

pub(crate) fn authentication_for(
    format: ProviderFormat,
    profile: ProviderProfile,
    options: &crate::config::ProviderOptions,
) -> ProviderAuth {
    options.auth.unwrap_or_else(|| {
        if profile == ProviderProfile::OpenRouter {
            ProviderAuth::Bearer
        } else if format == ProviderFormat::Anthropic {
            ProviderAuth::ApiKey
        } else {
            ProviderAuth::Bearer
        }
    })
}

pub(crate) fn invalid_request(message: &str) -> ProviderFailure {
    ProviderFailure {
        kind: ProviderFailureKind::InvalidRequest,
        message: message.into(),
        status: None,
        provider_request_id: None,
        retry_after: None,
        retryable: false,
    }
}

pub(crate) fn invalid_response(message: &str) -> ProviderFailure {
    ProviderFailure {
        kind: ProviderFailureKind::InvalidResponse,
        message: message.into(),
        status: None,
        provider_request_id: None,
        retry_after: None,
        retryable: false,
    }
}

pub(super) fn apply_settings(config: &ResolvedProvider, body: &mut Value, streaming: bool) {
    if streaming {
        body["stream"] = json!(true);
    }
    if let Some(effort) = config.settings.reasoning_effort.as_deref() {
        match config.kind {
            ProviderKind::Anthropic => {
                body["thinking"] = if effort == "none" {
                    json!({"type": "disabled"})
                } else if config.capabilities.profile == ProviderProfile::DeepSeek {
                    json!({"type": "enabled"})
                } else if super::anthropic::supports_summarized_thinking(
                    config.capabilities.profile,
                    &config.model,
                ) {
                    json!({"type": "adaptive", "display": "summarized"})
                } else {
                    json!({"type": "adaptive"})
                };
                if effort != "none" {
                    body["output_config"] = json!({"effort": effort});
                }
            }
            ProviderKind::OpenAiCompatible => {
                if config.capabilities.profile == ProviderProfile::DeepSeek {
                    body["thinking"] =
                        json!({"type": if effort == "none" {"disabled"} else {"enabled"}});
                }
                if config.capabilities.profile == ProviderProfile::OpenRouter {
                    body["reasoning"] = json!({"effort": effort});
                } else if effort != "none"
                    || config.capabilities.profile != ProviderProfile::DeepSeek
                {
                    body["reasoning_effort"] = json!(effort);
                }
            }
            ProviderKind::OpenAiResponses => {
                body["reasoning"] = json!({"effort": effort});
                if effort != "none"
                    && matches!(
                        config.capabilities.profile,
                        ProviderProfile::OpenAi | ProviderProfile::OpenRouter
                    )
                {
                    body["reasoning"]["summary"] = json!("auto");
                }
            }
        }
    }
    if let Some(service) = &config.settings.service_tier {
        body["service_tier"] = json!(service);
    }
    if config.kind == ProviderKind::OpenAiCompatible {
        if streaming {
            body["stream_options"] = json!({"include_usage": true});
        }
        if config.capabilities.profile == ProviderProfile::OpenAi {
            if let Some(max_tokens) = body
                .as_object_mut()
                .and_then(|body| body.remove("max_tokens"))
            {
                body["max_completion_tokens"] = max_tokens;
            }
        }
    }
    if config.kind == ProviderKind::OpenAiResponses {
        body["store"] = json!(false);
        if matches!(
            config.capabilities.profile,
            ProviderProfile::OpenAi | ProviderProfile::OpenRouter
        ) {
            if let Some(tools) = body.get_mut("tools").and_then(Value::as_array_mut) {
                for tool in tools.iter_mut().filter(|tool| tool["type"] == "function") {
                    // Preserve the runtime's original optional parameters on Responses.
                    tool["strict"] = Value::Bool(false);
                }
            }
        }
    }
}

fn prompt_cache_key(
    config: &ResolvedProvider,
    correlation: &ProviderCorrelation,
    url: &str,
) -> Option<String> {
    if config.kind != ProviderKind::OpenAiResponses {
        return None;
    }
    let scope = config.options.prompt_cache_scope;
    let scope_value = match scope {
        PromptCacheScope::Workspace => "workspace",
        PromptCacheScope::Session => "session",
        PromptCacheScope::Off => return None,
    };
    let mut hash = Sha256::new();
    for value in [
        "kuku-prompt-cache-v1".as_bytes(),
        scope_value.as_bytes(),
        config.connection_name.as_bytes(),
        url.as_bytes(),
        config.model.as_bytes(),
    ] {
        update_hash_field(&mut hash, value);
    }
    if scope == PromptCacheScope::Workspace {
        let workspace = std::fs::canonicalize(&correlation.workspace).ok()?;
        for component in workspace.components() {
            update_hash_field(&mut hash, component.as_os_str().as_encoded_bytes());
        }
    } else {
        for value in [
            correlation.session_id.as_bytes(),
            correlation.agent_address.as_bytes(),
            correlation.connection_name.as_bytes(),
        ] {
            update_hash_field(&mut hash, value);
        }
    }
    Some(format!("{:x}", hash.finalize()))
}

fn update_hash_field(hash: &mut Sha256, value: &[u8]) {
    hash.update((value.len() as u64).to_be_bytes());
    hash.update(value);
}

fn validate_replay(
    config: &ResolvedProvider,
    request: &ProviderRequest<'_>,
) -> Result<(), ProviderFailure> {
    let protocol = config.kind.format();
    for message in request.prelude_messages.iter().chain(request.history) {
        for block in &message.blocks {
            if let MessageBlock::ProviderReplay {
                protocol: source, ..
            } = block
            {
                if *source != protocol {
                    return Err(invalid_request(
                        "native replay data belongs to another protocol; prepare a successor context segment",
                    ));
                }
            }
        }
        if config.capabilities.profile == ProviderProfile::Anthropic {
            let native = super::replay::native_replay(message, protocol);
            let unsigned_native = native
                .and_then(|value| value.get("content"))
                .and_then(Value::as_array)
                .is_some_and(|blocks| {
                    blocks.iter().any(|block| {
                        block.get("type").and_then(Value::as_str) == Some("thinking")
                            && block
                                .get("signature")
                                .and_then(Value::as_str)
                                .is_none_or(str::is_empty)
                    })
                });
            if unsigned_native
                || (native.is_none()
                    && message
                        .blocks
                        .iter()
                        .any(|block| matches!(block, MessageBlock::Thinking(_))))
            {
                return Err(invalid_request(
                    "native Messages thinking replay requires its original signed block",
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{CanonicalMessage, ToolSchema};
    use crate::provider::types::ProviderSettings;

    fn request<'a>(
        model: &'a str,
        catalog: &'a crate::prompt::PromptCatalog,
        history: &'a [CanonicalMessage],
    ) -> ProviderRequest<'a> {
        ProviderRequest {
            system_prompt: "fixed system",
            prelude_messages: &[],
            history,
            tools: &[],
            catalog,
            model,
            max_output_tokens: Some(64),
        }
    }

    fn provider_config(
        kind: ProviderKind,
        profile: ProviderProfile,
        model: &str,
    ) -> ResolvedProvider {
        let mut config = ResolvedProvider {
            connection_name: "router".into(),
            kind,
            model: model.into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            ..Default::default()
        };
        config.capabilities.profile = profile;
        config
    }

    fn correlation(config: &ResolvedProvider) -> ProviderCorrelation {
        ProviderCorrelation {
            session_id: "session".into(),
            agent_address: "main".into(),
            connection_name: config.connection_name.clone(),
            workspace: std::path::PathBuf::from("."),
        }
    }

    fn prepared_request(
        config: &ResolvedProvider,
        correlation: &ProviderCorrelation,
    ) -> PreparedProviderRequest {
        let catalog = crate::prompt::builtin_prompt_catalog();
        let history = [CanonicalMessage::user_text("fixed input")];
        let request = request(&config.model, &catalog, &history);
        prepare_provider_request(config, &request, correlation).unwrap()
    }

    #[test]
    fn messages_uses_the_resolved_native_effort_and_omits_unrequested_thinking() {
        let mut config = provider_config(
            ProviderKind::Anthropic,
            ProviderProfile::Anthropic,
            "claude-sonnet-4-6",
        );
        let correlation = correlation(&config);
        let prepared = prepared_request(&config, &correlation);
        let body = prepared.body.as_json();
        assert!(body.get("thinking").is_none());
        assert!(body.get("output_config").is_none());
        assert_eq!(true, body["stream"]);

        for effort in ["low", "medium", "high", "max"] {
            config.settings.reasoning_effort = Some(effort.into());
            let prepared = prepared_request(&config, &correlation);
            let body = prepared.body.as_json();
            assert_eq!(
                json!({"type":"adaptive","display":"summarized"}),
                body["thinking"]
            );
            assert_eq!(effort, body["output_config"]["effort"]);
            assert!(body.get("budget_tokens").is_none());
        }
    }

    #[test]
    fn routed_claude_messages_request_summarized_thinking_only_when_enabled() {
        for (profile, model, expected) in [
            (
                ProviderProfile::OpenRouter,
                "anthropic/claude-haiku-5.5",
                json!({"type":"adaptive","display":"summarized"}),
            ),
            (
                ProviderProfile::OpenRouter,
                "google/gemini-4-neon",
                json!({"type":"adaptive"}),
            ),
            (
                ProviderProfile::Compatible,
                "anthropic/claude-haiku-5.5",
                json!({"type":"adaptive"}),
            ),
            (
                ProviderProfile::DeepSeek,
                "deepseek-flash",
                json!({"type":"enabled"}),
            ),
        ] {
            let mut config = provider_config(ProviderKind::Anthropic, profile, model);
            config.settings.reasoning_effort = Some("high".into());
            let body = prepared_request(&config, &correlation(&config)).body;
            assert_eq!(expected, body.as_json()["thinking"]);
            assert_eq!("high", body.as_json()["output_config"]["effort"]);

            config.settings.reasoning_effort = Some("none".into());
            let body = prepared_request(&config, &correlation(&config)).body;
            assert_eq!(json!({"type":"disabled"}), body.as_json()["thinking"]);
            assert!(body.as_json().get("output_config").is_none());
        }
    }

    #[test]
    fn openrouter_claude_protocols_request_automatic_prompt_caching() {
        let workspace = tempfile::tempdir().unwrap();
        let correlation = ProviderCorrelation {
            session_id: "session".into(),
            agent_address: "main".into(),
            connection_name: "router".into(),
            workspace: workspace.path().into(),
        };

        for model in [
            "anthropic/claude-sonnet-5.5",
            "~anthropic/claude-sonnet-latest",
        ] {
            for kind in [
                ProviderKind::OpenAiCompatible,
                ProviderKind::OpenAiResponses,
                ProviderKind::Anthropic,
            ] {
                let mut config = provider_config(kind, ProviderProfile::OpenRouter, model);
                config.capabilities.prompt_cache_control = true;
                let prepared = prepared_request(&config, &correlation);
                assert_eq!(
                    json!({"type": "ephemeral"}),
                    prepared.body.as_json()["cache_control"]
                );
                assert_eq!(model, prepared.body.as_json()["model"]);
                assert_eq!(
                    prepared.correlation_id.as_deref(),
                    prepared.body.as_json()["session_id"].as_str()
                );
            }
        }
    }

    #[test]
    fn connection_trials_keep_routing_without_session_or_inference_cache_fields() {
        let mut config = provider_config(
            ProviderKind::Anthropic,
            ProviderProfile::OpenRouter,
            "anthropic/claude-sonnet-5.5",
        );
        config.capabilities.prompt_cache_control = true;
        let mut body = json!({});
        let fields = super::super::request_fields::prepare(
            &config,
            &request_url(&config).unwrap(),
            &mut body,
            RequestPurpose::Trial,
            || None,
        )
        .unwrap();
        assert_eq!(true, body["provider"]["require_parameters"]);
        assert_eq!("enabled", fields.headers["x-openrouter-metadata"]);
        assert!(body.get("session_id").is_none());
        assert!(body.get("cache_control").is_none());
    }

    #[test]
    fn gateway_cache_control_is_scoped_to_supported_routes() {
        let cases = [
            (
                ProviderKind::OpenAiCompatible,
                ProviderProfile::OpenRouter,
                "openai/gpt-5.4-mini",
            ),
            (
                ProviderKind::OpenAiCompatible,
                ProviderProfile::OpenRouter,
                "claude-sonnet-5.5",
            ),
            (
                ProviderKind::OpenAiCompatible,
                ProviderProfile::Compatible,
                "anthropic/claude-sonnet-5.5",
            ),
            (
                ProviderKind::OpenAiCompatible,
                ProviderProfile::OpenAi,
                "anthropic/claude-sonnet-5.5",
            ),
            (
                ProviderKind::OpenAiCompatible,
                ProviderProfile::DeepSeek,
                "anthropic/claude-sonnet-5.5",
            ),
            (
                ProviderKind::OpenAiCompatible,
                ProviderProfile::DeepSeek,
                "deepseek-chat",
            ),
            (
                ProviderKind::OpenAiResponses,
                ProviderProfile::OpenRouter,
                "openai/gpt-6.2-sol",
            ),
        ];

        for (kind, profile, model) in cases {
            let config = provider_config(kind, profile, model);
            let prepared = prepared_request(&config, &correlation(&config));
            assert!(
                prepared.body.as_json().get("cache_control").is_none(),
                "unexpected cache_control for {kind:?}, {profile:?}, {model}"
            );
        }
    }

    #[test]
    fn responses_starts_with_the_standard_developer_item() {
        for (profile, model) in [
            (ProviderProfile::OpenAi, "gpt-6.2-sol"),
            (ProviderProfile::OpenAi, "gpt-6.2-astra"),
            (ProviderProfile::Compatible, "fixture"),
        ] {
            let config = provider_config(ProviderKind::OpenAiResponses, profile, model);
            let request = prepared_request(&config, &correlation(&config));
            assert!(request.body.as_json().get("instructions").is_none());
            assert!(request.body.as_json().get("include").is_none());
            let input = request.body.as_json()["input"].as_array().unwrap();
            assert_eq!(input.len(), 2);
            assert_eq!(input[0]["role"], "developer");
            assert_eq!(input[0]["content"][0]["text"], "fixed system");
            assert_eq!(input[1]["role"], "user");
        }
    }

    #[test]
    fn route_request_fields_override_connection_fields_and_provider_defaults() {
        let mut config = provider_config(
            ProviderKind::OpenAiResponses,
            ProviderProfile::OpenRouter,
            "openai/gpt-6.2-sol",
        );
        config.options.request = Some(
            toml::from_str(
                r#"
[headers]
"X-Title" = "connection title"
"HTTP-Referer" = "https://example.invalid"
[body.provider]
order = ["openai"]
data_collection = "deny"
allow_fallbacks = false
"#,
            )
            .unwrap(),
        );
        config.route_request = Some(
            toml::from_str(
                r#"
[headers]
"x-title" = "route title"
[body]
metadata = { scope = "{{session_id}}", number = 7 }
"#,
            )
            .unwrap(),
        );
        let correlation = correlation(&config);
        let request = prepared_request(&config, &correlation);
        let body = request.body.as_json();
        assert_eq!("route title", request.fields.headers["x-title"]);
        assert_eq!(
            "https://example.invalid",
            request.fields.headers["http-referer"]
        );
        assert_eq!("enabled", request.fields.headers["x-openrouter-metadata"]);
        assert!(!request.fields.headers.contains_key("x-session-id"));
        assert_eq!(
            body["provider"],
            json!({"order":["openai"],"data_collection":"deny","allow_fallbacks":false})
        );
        assert_eq!(body["metadata"]["scope"], body["session_id"]);
        assert_eq!(body["metadata"]["number"], 7);
        assert!(body.get("prompt_cache_key").is_none());
        assert!(body.get("cache_control").is_none());

        config.route_request.as_mut().unwrap().inherit = false;
        let request = prepared_request(&config, &correlation);
        assert!(!request.fields.headers.contains_key("http-referer"));
        assert!(request.body.as_json().get("session_id").is_none());
        assert!(request.body.as_json().get("provider").is_none());
    }

    #[test]
    fn modern_openai_responses_only_sends_cache_key_when_configured() {
        let workspace = tempfile::tempdir().unwrap();
        let mut config = provider_config(
            ProviderKind::OpenAiResponses,
            ProviderProfile::OpenAi,
            "gpt-6.2-sol",
        );
        config.connection_name = "openai".into();
        let correlation = response_correlation(workspace.path(), "session", "main");
        assert_eq!(None, response_cache_key(&config, &correlation));

        config.options.request =
            Some(toml::from_str("[body]\nprompt_cache_key = \"{{prompt_cache_key}}\"").unwrap());
        assert_eq!(64, response_cache_key(&config, &correlation).unwrap().len());
    }

    #[test]
    fn anthropic_messages_cache_control_is_retained_and_deepseek_omits_it() {
        let mut openrouter = provider_config(
            ProviderKind::Anthropic,
            ProviderProfile::OpenRouter,
            "anthropic/claude-sonnet-5.5",
        );
        openrouter.capabilities.prompt_cache_control = true;
        let direct = provider_config(
            ProviderKind::Anthropic,
            ProviderProfile::Anthropic,
            "claude-haiku-5-5",
        );
        for config in [&openrouter, &direct] {
            let prepared = prepared_request(config, &correlation(config));
            assert_eq!(
                json!({"type": "ephemeral"}),
                prepared.body.as_json()["cache_control"]
            );
            assert!(
                prepared.body.as_json()["system"][0]
                    .get("cache_control")
                    .is_none()
            );
        }

        for (kind, model) in [
            (ProviderKind::OpenAiCompatible, "deepseek-chat"),
            (ProviderKind::Anthropic, "deepseek-chat"),
        ] {
            let deepseek = provider_config(kind, ProviderProfile::DeepSeek, model);
            let prepared = prepared_request(&deepseek, &correlation(&deepseek));
            assert!(prepared.body.as_json().get("cache_control").is_none());
        }
    }

    #[test]
    fn frozen_request_keeps_effective_settings_and_stable_agent_correlation() {
        let catalog = crate::prompt::builtin_prompt_catalog();
        let mut config = ResolvedProvider {
            connection_name: "router".into(),
            model: "deepseek/deepseek-v4.1-flash-1017".into(),
            base_url: "https://openrouter.ai/api/v1".into(),
            settings: ProviderSettings {
                requested_reasoning_effort: Some("low".into()),
                reasoning_effort: Some("low".into()),
                ..Default::default()
            },
            ..Default::default()
        };
        config.capabilities.profile = ProviderProfile::OpenRouter;
        let history = [CanonicalMessage::user_text("fixed input")];
        let mut request = request(&config.model, &catalog, &history);
        let correlation = correlation(&config);
        let first = prepare_provider_request(&config, &request, &correlation).unwrap();
        let repeated = prepare_provider_request(&config, &request, &correlation).unwrap();
        assert_eq!(first, repeated);
        assert_eq!("low", first.body.as_json()["reasoning"]["effort"]);
        assert_eq!(true, first.body.as_json()["provider"]["require_parameters"]);
        assert_eq!(
            first.correlation_id.as_deref(),
            first.body.as_json()["session_id"].as_str()
        );
        request.system_prompt = "later system";
        assert_eq!(
            "fixed system",
            first.body.as_json()["messages"][0]["content"]
        );
        let other = prepare_provider_request(
            &config,
            &request,
            &ProviderCorrelation {
                agent_address: "reviewer".into(),
                ..correlation
            },
        )
        .unwrap();
        assert_ne!(first.correlation_id, other.correlation_id);
        let encoded = first.body.as_bytes();
        assert!(!std::str::from_utf8(encoded).unwrap().contains("api_key"));
        assert_eq!(
            *first.body.as_json(),
            serde_json::from_slice::<Value>(encoded).unwrap()
        );
    }

    fn response_cache_key(
        config: &ResolvedProvider,
        correlation: &ProviderCorrelation,
    ) -> Option<String> {
        prepared_request(config, correlation)
            .body
            .as_json()
            .get("prompt_cache_key")
            .and_then(Value::as_str)
            .map(str::to_string)
    }

    fn response_correlation(
        workspace: &std::path::Path,
        session_id: &str,
        agent_address: &str,
    ) -> ProviderCorrelation {
        ProviderCorrelation {
            session_id: session_id.into(),
            agent_address: agent_address.into(),
            connection_name: "openai".into(),
            workspace: workspace.into(),
        }
    }

    #[test]
    fn workspace_cache_key_is_stable_across_sessions_and_agents_but_scoped_to_route() {
        let workspace = tempfile::tempdir().unwrap();
        let other_workspace = tempfile::tempdir().unwrap();
        let mut config = ResolvedProvider {
            kind: ProviderKind::OpenAiResponses,
            connection_name: "openai".into(),
            model: "gpt-test".into(),
            base_url: "https://api.openai.com/v1".into(),
            ..Default::default()
        };
        config.capabilities.profile = ProviderProfile::OpenAi;
        let main = response_correlation(workspace.path(), "session-one", "main");
        let dotted_workspace = workspace.path().join(".");
        let explore = response_correlation(&dotted_workspace, "session-two", "explore");
        let first = response_cache_key(&config, &main).unwrap();
        assert_eq!(64, first.len());
        assert_eq!(first, response_cache_key(&config, &explore).unwrap());
        let raw_workspace = workspace.path().to_string_lossy();
        assert!(!first.contains(raw_workspace.as_ref()));

        let other_workspace = response_correlation(other_workspace.path(), "session-one", "main");
        assert_ne!(
            first,
            response_cache_key(&config, &other_workspace).unwrap()
        );

        let mut other_route = config.clone();
        other_route.connection_name = "gateway".into();
        other_route.base_url = "https://gateway.example/v1".into();
        other_route.model = "routed-model".into();
        let other_route_correlation = ProviderCorrelation {
            connection_name: "gateway".into(),
            ..main.clone()
        };
        assert_ne!(
            first,
            response_cache_key(&other_route, &other_route_correlation).unwrap()
        );
    }

    #[test]
    fn session_cache_key_is_per_session_and_agent_and_off_omits_it() {
        let workspace = tempfile::tempdir().unwrap();
        let main = response_correlation(workspace.path(), "session-one", "main");
        let mut config = ResolvedProvider {
            kind: ProviderKind::OpenAiResponses,
            connection_name: "openai".into(),
            model: "gpt-test".into(),
            base_url: "https://api.openai.com/v1".into(),
            options: crate::config::ProviderOptions {
                prompt_cache_scope: PromptCacheScope::Session,
                ..Default::default()
            },
            ..Default::default()
        };
        config.capabilities.profile = ProviderProfile::OpenAi;
        let first = response_cache_key(&config, &main).unwrap();
        assert_ne!(
            first,
            response_cache_key(
                &config,
                &response_correlation(workspace.path(), "session-two", "main")
            )
            .unwrap()
        );
        assert_ne!(
            first,
            response_cache_key(
                &config,
                &response_correlation(workspace.path(), "session-one", "explore")
            )
            .unwrap()
        );
        let other_workspace = tempfile::tempdir().unwrap();
        assert_eq!(
            first,
            response_cache_key(
                &config,
                &response_correlation(other_workspace.path(), "session-one", "main")
            )
            .unwrap()
        );
        assert_eq!(first, response_cache_key(&config, &main).unwrap());

        let mut off = config;
        off.options.prompt_cache_scope = PromptCacheScope::Off;
        assert_eq!(None, response_cache_key(&off, &main));

        let missing_path = workspace.path().join("missing");
        let missing_workspace = response_correlation(&missing_path, "session", "main");
        let mut workspace_scope = off;
        workspace_scope.options.prompt_cache_scope = PromptCacheScope::Workspace;
        assert_eq!(
            None,
            response_cache_key(&workspace_scope, &missing_workspace)
        );
    }

    #[test]
    fn prompt_cache_key_is_responses_only_and_rejects_a_mismatched_connection() {
        let workspace = tempfile::tempdir().unwrap();
        let correlation = response_correlation(workspace.path(), "session", "main");
        let mut config = ResolvedProvider {
            kind: ProviderKind::OpenAiCompatible,
            connection_name: "openai".into(),
            model: "gpt-test".into(),
            base_url: "https://api.openai.com/v1".into(),
            ..Default::default()
        };
        assert_eq!(None, response_cache_key(&config, &correlation));
        config.kind = ProviderKind::Anthropic;
        assert_eq!(None, response_cache_key(&config, &correlation));
        config.kind = ProviderKind::OpenAiResponses;
        let catalog = crate::prompt::builtin_prompt_catalog();
        let history = [CanonicalMessage::user_text("fixed input")];
        let request = request(&config.model, &catalog, &history);
        config.connection_name = "other".into();
        let failure = prepare_provider_request(&config, &request, &correlation).unwrap_err();
        assert_eq!(ProviderFailureKind::InvalidRequest, failure.kind);
        assert!(failure.message.contains("another connection"));
    }

    #[test]
    fn deepseek_disabled_thinking_and_stateless_responses_are_explicit() {
        let catalog = crate::prompt::builtin_prompt_catalog();
        let mut config = ResolvedProvider {
            model: "deepseek-flash".into(),
            ..Default::default()
        };
        config.capabilities.profile = ProviderProfile::DeepSeek;
        config.settings.reasoning_effort = Some("none".into());
        let history = [CanonicalMessage::user_text("fixed input")];
        let request = request(&config.model, &catalog, &history);
        let chat = prepare_provider_request(&config, &request, &correlation(&config)).unwrap();
        assert_eq!("disabled", chat.body.as_json()["thinking"]["type"]);
        assert!(chat.body.as_json().get("reasoning_effort").is_none());
        config.kind = ProviderKind::OpenAiResponses;
        let responses = prepare_provider_request(&config, &request, &correlation(&config)).unwrap();
        assert_eq!(false, responses.body.as_json()["store"]);
        assert_eq!("none", responses.body.as_json()["reasoning"]["effort"]);
        assert!(
            responses
                .body
                .as_json()
                .get("previous_response_id")
                .is_none()
        );
    }

    #[test]
    fn openai_and_routed_responses_preserve_optional_function_parameters() {
        let catalog = crate::prompt::builtin_prompt_catalog();
        let schema = json!({
            "type": "object",
            "properties": {"task": {"type": "string"}, "connection": {"type": "string"}},
            "required": ["task"],
        });
        let tools = [ToolSchema {
            name: "delegate".into(),
            description: "Start an Agent".into(),
            input_schema: schema.clone(),
        }];
        let history = [CanonicalMessage::user_text("fixed input")];
        let request = ProviderRequest {
            tools: &tools,
            ..request("fixture", &catalog, &history)
        };
        let mut config = ResolvedProvider {
            kind: ProviderKind::OpenAiResponses,
            model: request.model.into(),
            ..Default::default()
        };
        for (profile, expected_strict) in [
            (ProviderProfile::OpenAi, Some(false)),
            (ProviderProfile::OpenRouter, Some(false)),
            (ProviderProfile::DeepSeek, None),
            (ProviderProfile::Compatible, None),
        ] {
            config.capabilities.profile = profile;
            let prepared =
                prepare_provider_request(&config, &request, &correlation(&config)).unwrap();
            let tool = &prepared.body.as_json()["tools"][0];
            assert_eq!("function", tool["type"]);
            assert_eq!(expected_strict, tool["strict"].as_bool());
            assert_eq!(schema, tool["parameters"]);
        }
        config.kind = ProviderKind::OpenAiCompatible;
        config.capabilities.profile = ProviderProfile::OpenAi;
        let chat = prepare_provider_request(&config, &request, &correlation(&config)).unwrap();
        assert!(
            chat.body.as_json()["tools"][0]["function"]
                .get("strict")
                .is_none()
        );
    }
}
