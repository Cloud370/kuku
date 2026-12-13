use crate::error::Result;
use crate::event::EventStore;
use crate::provider::config::{ResolveConfigInput, resolve_config};
use crate::query::helpers::{append_model_error, append_turn_interrupted};
use crate::query::types::{PendingRun, ResolvedRuntime};
use crate::tool;

impl crate::Query {
    pub(in crate::query) fn resolve_provider(
        &self,
        config: Option<&crate::config::Config>,
    ) -> Result<crate::provider::types::ResolvedProvider> {
        resolve_config(ResolveConfigInput {
            provider: self.provider,
            model: self.model.clone(),
            base_url: self.base_url.clone(),
            api_key: self.api_key.clone(),
            max_output_tokens: self.max_output_tokens,
            max_output_tokens_per_request: self.runtime_limits.max_output_tokens_per_request,
            config,
            connection: self.connection.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            output: self.output,
            service_tier: self.service_tier.clone(),
        })
    }
}

pub(in crate::query) fn ensure_resolved(pending: &mut PendingRun) -> Result<()> {
    if pending.resolved.is_some() {
        return Ok(());
    }

    let config = match pending.query.resolve_provider(Some(&pending.config)) {
        Ok(config) => config,
        Err(error) => {
            let request_id = format!(
                "req_{}",
                EventStore::open(&pending.events_path)?.last_id() + 1
            );
            append_model_error(
                &pending.events_path,
                &pending.conversation,
                pending.turn,
                request_id,
                "missing_config",
                &error.to_string(),
            )?;
            append_turn_interrupted(
                &pending.events_path,
                &pending.conversation,
                pending.turn,
                "missing_config",
            )?;
            return Err(error);
        }
    };

    let mut registry = if let Some(ref overridden) = pending.tool_registry_override {
        overridden.clone()
    } else if pending.query.runtime.is_some() {
        tool::registry::session_registry(!pending.query.disable_skills)
    } else {
        tool::builtin_registry(!pending.query.disable_skills)
    };
    if pending.query.runtime.is_some() {
        registry.retain(|tool| tool.name != "fetch_web");
        if pending.query.tool_registry_override.is_none() {
            registry.extend(crate::query::runtime_tools::definitions());
        }
        if pending.query.disable_agents {
            registry.retain(|tool| {
                !matches!(
                    tool.name.as_str(),
                    "delegate" | "send_message" | "list_agents"
                )
            });
        }
        registry.retain(|tool| {
            crate::query::runtime_tool_supported(
                &config,
                pending.query.model_adapter.is_none(),
                &tool.name,
            )
        });
    }
    pending.resolved = Some(ResolvedRuntime { config, registry });
    Ok(())
}
