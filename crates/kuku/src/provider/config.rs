use crate::config::{Config, ModelRef, RequestedOutput, ThinkLevel};
use crate::error::{Error, Result};

use super::capabilities::{resolve_capabilities, resolve_settings};
use super::types::{DEFAULT_CONTEXT_LIMIT, ProviderKind, ResolvedProvider, SecretString};

#[derive(Debug, Clone, Default)]
pub(crate) struct ResolveConfigInput {
    pub(crate) connection: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) max_output_tokens: Option<u32>,
    pub(crate) max_output_tokens_per_request: Option<u32>,
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) service_tier: Option<String>,
    pub(crate) output: Option<RequestedOutput>,
}

pub(crate) fn resolve_config(
    config: &Config,
    input: ResolveConfigInput,
) -> Result<ResolvedProvider> {
    resolve(config, input, true)
}

pub(crate) fn validate_model_config(config: &Config, model: &ModelRef) -> Result<()> {
    resolve(
        config,
        ResolveConfigInput {
            connection: Some(model.connection.clone()),
            model: Some(model.model.clone()),
            ..Default::default()
        },
        model == config.default_model(),
    )?;
    Ok(())
}

fn resolve(
    config: &Config,
    input: ResolveConfigInput,
    require_output_limit: bool,
) -> Result<ResolvedProvider> {
    let selection = match (input.connection, input.model) {
        (Some(connection), Some(model)) => ModelRef::new(connection, model),
        (None, None) => config.default_model().clone(),
        _ => {
            return Err(Error::InvalidArgument(
                "specify both connection and exact model ID, or omit both to use the default"
                    .into(),
            ));
        }
    };
    let connection = config.provider(&selection.connection).ok_or_else(|| {
        Error::MissingProviderConfig(format!(
            "connection {:?} for model {:?} is not configured",
            selection.connection, selection.model,
        ))
    })?;
    let model_config = config.model(&selection).ok_or_else(|| {
        Error::MissingProviderConfig(format!(
            "model {:?} is not registered on connection {:?}; register [{}] or choose a configured pair",
            selection.model, selection.connection, selection.config_path(),
        ))
    })?;
    let ModelRef {
        connection: name,
        model,
    } = selection;
    if model.is_empty() || model.trim() != model {
        return Err(Error::InvalidArgument(
            "model ID must be nonempty with no surrounding whitespace".into(),
        ));
    }
    let kind = ProviderKind::from(connection.format);
    let options = &connection.options;
    let endpoint = crate::config::resolve_request_url(
        connection.format,
        &connection.base_url,
        options.endpoint_url.as_deref(),
    )?;
    let (route_context_window, route_max_input_tokens) = context_capacity(
        connection.format,
        &connection.base_url,
        &endpoint,
        &model,
        options,
        model_config.context_window,
    );
    let capabilities = resolve_capabilities(&endpoint, &model, kind, options);
    let output = input.output.unwrap_or(model_config.output);
    if output == RequestedOutput::Image
        && capabilities
            .output_modalities
            .as_ref()
            .is_some_and(|media| !media.value.iter().any(|item| item == "image"))
    {
        return Err(Error::InvalidArgument(format!(
            "connection '{name}', model '{model}' does not declare image output"
        )));
    }
    let settings = resolve_settings(
        &name,
        &capabilities,
        input
            .reasoning_effort
            .or_else(|| model_config.reasoning_effort.clone()),
        Some(model_config.think),
        input
            .service_tier
            .or_else(|| model_config.service_tier.clone()),
    )?;
    if options.routing.is_some()
        && capabilities.profile != crate::config::ProviderProfile::OpenRouter
    {
        return Err(Error::MissingProviderConfig(format!(
            "connection '{name}': routing options require an OpenRouter profile"
        )));
    }
    let requires_output_limit = require_output_limit
        && kind == ProviderKind::Anthropic
        && !matches!(
            capabilities.profile,
            crate::config::ProviderProfile::DeepSeek | crate::config::ProviderProfile::OpenRouter
        );
    let max_output_tokens = input
        .max_output_tokens
        .or(model_config.max_output_tokens)
        .into_iter()
        .chain(input.max_output_tokens_per_request)
        .min();
    if max_output_tokens == Some(0) {
        return Err(Error::InvalidArgument(
            "max_output_tokens must be positive".into(),
        ));
    }
    if max_output_tokens.is_none() && requires_output_limit {
        return Err(Error::MissingProviderConfig(format!(
            "connection '{name}': Anthropic Messages requires max_tokens. Set max_output_tokens for model '{model}' or on the request, or provide a host output limit."
        )));
    }
    let resolved = ResolvedProvider {
        connection_name: name,
        kind,
        model,
        base_url: connection.base_url.clone(),
        api_key: SecretString::from_config(connection.api_key.clone()),
        max_context_tokens: DEFAULT_CONTEXT_LIMIT,
        route_context_window,
        route_max_input_tokens,
        max_output_tokens,
        output,
        options: options.clone(),
        route_request: model_config.request.clone(),
        settings,
        capabilities,
    };
    resolved
        .validate_output_limit(max_output_tokens)
        .map_err(|message| Error::InvalidArgument(message.into()))?;
    Ok(resolved)
}

pub(super) fn context_catalog_scope(
    endpoint: &str,
    catalog: &str,
    format: crate::config::ProviderFormat,
    options: &crate::config::ProviderOptions,
) -> String {
    use sha2::{Digest, Sha256};
    let identity = serde_json::to_vec(&(
        endpoint,
        catalog,
        format,
        options.profile,
        options.auth,
        &options.subscription,
        &options.routing,
    ))
    .expect("serializable catalog route");
    format!("{:x}", Sha256::digest(identity))
}

fn context_capacity(
    format: crate::config::ProviderFormat,
    base_url: &str,
    endpoint: &str,
    model: &str,
    options: &crate::config::ProviderOptions,
    configured_window: Option<u32>,
) -> (Option<u32>, Option<u32>) {
    let declaration = options
        .model_capabilities
        .get(model)
        .and_then(|entry| entry.discovered.as_ref())
        .filter(|entry| {
            entry.context_catalog_scope.as_ref().is_some_and(|scope| {
                crate::config::resolve_models_url(format, base_url, options).is_ok_and(|catalog| {
                    context_catalog_scope(endpoint, &catalog, format, options) == *scope
                })
            })
        });
    let route_context_window = configured_window
        .into_iter()
        .chain(
            declaration
                .and_then(|model| model.context_window)
                .filter(|limit| *limit > 0),
        )
        .min();
    let route_max_input_tokens = declaration
        .and_then(|model| model.max_input_tokens)
        .filter(|limit| *limit > 0);
    (route_context_window, route_max_input_tokens)
}

pub(crate) fn refresh_context_capacity(resolved: &mut ResolvedProvider, config: &Config) {
    let selection = ModelRef::new(&resolved.connection_name, &resolved.model);
    let (Some(connection), Some(model)) = (
        config.provider(&selection.connection),
        config.model(&selection),
    ) else {
        return;
    };
    let options = &connection.options;
    let format = resolved.kind.format();
    if connection.format != format
        || resolved.options.profile != options.profile
        || resolved.options.auth != options.auth
        || resolved.options.subscription != options.subscription
        || resolved.options.routing != options.routing
    {
        return;
    }
    let endpoint = |base: &str, endpoint: Option<&str>| {
        crate::config::resolve_request_url(format, base, endpoint)
    };
    let Ok(current) = endpoint(&connection.base_url, options.endpoint_url.as_deref()) else {
        return;
    };
    if endpoint(&resolved.base_url, resolved.options.endpoint_url.as_deref())
        .as_ref()
        .ok()
        != Some(&current)
    {
        return;
    }
    let current_catalog =
        crate::config::resolve_models_url(format, &connection.base_url, options).ok();
    let pinned_catalog =
        crate::config::resolve_models_url(format, &resolved.base_url, &resolved.options).ok();
    if current_catalog != pinned_catalog {
        return;
    }
    (
        resolved.route_context_window,
        resolved.route_max_input_tokens,
    ) = context_capacity(
        format,
        &connection.base_url,
        &current,
        &resolved.model,
        options,
        model.context_window,
    );
}

const CONTEXT_OUTPUT_RESERVE_TOKENS: u32 = 8_192;
const CONTEXT_MARGIN_TOKENS: u32 = 2_048;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContextHeadroom {
    total: u32,
    input: u32,
}

impl ContextHeadroom {
    pub(crate) fn total_budget(&self) -> u32 {
        self.total
    }

    pub(crate) fn input_budget(&self) -> u32 {
        self.input
    }
}

impl ResolvedProvider {
    pub(crate) fn context_headroom(&self, max_output_tokens: Option<u32>) -> ContextHeadroom {
        let input_limit = self
            .max_context_tokens
            .min(self.route_max_input_tokens.unwrap_or(u32::MAX));
        let output_reserve = max_output_tokens
            .unwrap_or(CONTEXT_OUTPUT_RESERVE_TOKENS)
            .min(CONTEXT_OUTPUT_RESERVE_TOKENS);
        // Only reserve a known planning allowance for the effort actually sent.
        // A portable preference can be overridden, translated or omitted.
        let thinking = match self.settings.reasoning_effort.as_deref() {
            Some("low") => ThinkLevel::Low,
            Some("medium") => ThinkLevel::Medium,
            Some("high") => ThinkLevel::High,
            _ => ThinkLevel::ProviderDefault,
        };
        let window = match self.route_context_window {
            Some(window) => window.saturating_sub(thinking.overhead_tokens()),
            // Without a declared window, the configured ceiling limits input alone.
            None => input_limit
                .saturating_add(CONTEXT_MARGIN_TOKENS)
                .saturating_add(output_reserve),
        };
        let total = window - CONTEXT_MARGIN_TOKENS.min(window / 4);
        let input = (total - output_reserve.min(total / 2)).min(input_limit);
        ContextHeadroom { total, input }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headroom_reserves_the_smaller_output_cap_on_a_short_context() {
        let route = ResolvedProvider {
            route_context_window: Some(10_000),
            ..Default::default()
        };
        let headroom = route.context_headroom(Some(1_024));
        assert_eq!(7_952, headroom.total_budget());
        assert_eq!(6_928, headroom.input_budget());
        assert_eq!(3_976, route.context_headroom(None).input_budget());
    }

    #[test]
    fn headroom_reserves_the_planning_budget_for_large_or_undeclared_output() {
        let route = ResolvedProvider {
            route_context_window: Some(200_000),
            ..Default::default()
        };
        let headroom = route.context_headroom(None);
        assert_eq!(headroom, route.context_headroom(Some(393_216)));
        assert_eq!(189_760, headroom.input_budget());
    }

    #[test]
    fn headroom_limits_input_independently_of_the_total_window() {
        let mut route = ResolvedProvider {
            max_context_tokens: 12_000,
            route_max_input_tokens: Some(10_000),
            ..Default::default()
        };
        assert_eq!(10_000, route.context_headroom(None).input_budget());
        route.route_context_window = Some(64_000);
        assert_eq!(10_000, route.context_headroom(None).input_budget());
        route.max_context_tokens = 8_000;
        assert_eq!(8_000, route.context_headroom(None).input_budget());
        route.route_context_window = Some(0);
        assert_eq!(0, route.context_headroom(None).input_budget());
    }
}
