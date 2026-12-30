mod compaction;
mod dispatch;
mod retry;

use dispatch::dispatch_provider_step;

pub(super) use dispatch::PreparedStep;
pub(super) use retry::{
    RetryEvent, RetryPhase, RetryStopReason, record_retry_event, record_terminal_stop,
};

use crate::context::{CanonicalMessage, MessageBlock};
use crate::error::Result;
use crate::event::EventPayload;
use crate::log::{LogLevel, LogRecord, LogScope};
use crate::provider::types::{ProviderCorrelation, ResolvedProvider};

use super::frozen::Preparation;
use super::helpers::now_timestamp;
use super::types::{StepOutcome, TurnState, UiEvent};

impl TurnState {
    pub(super) fn usage_fact(
        &self,
        ts: &str,
        request_id: &str,
        attempt: u8,
        usage: &mut Option<crate::ProviderUsage>,
        cost: crate::provider::RequestCost,
    ) -> Result<serde_json::Value> {
        let agent = self.conversation.as_str();
        // The fact keeps the provider's measurements. Only the counters
        // representable in the Turn total can flow into the worker's sum.
        let mut fact = serde_json::json!({
            "kind":"runtime.model_usage", "ts":ts, "agent":agent, "turn":self.turn,
            "request_id":request_id, "attempt":attempt, "usage":usage, "cost":cost,
        });
        if self.session.check_attempt_usage(agent, usage, &cost)? {
            fact["usage_error"] = "counter_overflow".into();
        }
        Ok(fact)
    }
}

pub(super) async fn call_provider_step(pending: &mut TurnState) -> Result<StepOutcome> {
    pending.request_num += 1;
    let (resolved, title, preparation) = apply_runtime_boundary(pending)?;
    if pending
        .input_skills
        .iter()
        .any(|name| name == crate::skill::bundle::NAME)
    {
        pending.verify_bundled_skill().await?;
    }
    let context = super::frozen::prepare(pending, &resolved, title.as_deref(), preparation).await?;
    dispatch_provider_step(pending, resolved, context).await
}

fn request_correlation(pending: &TurnState, resolved: &ResolvedProvider) -> ProviderCorrelation {
    ProviderCorrelation {
        session_id: pending.session_id.clone(),
        agent_address: pending.conversation.as_str().into(),
        connection_name: resolved.connection_name.clone(),
        workspace: pending.workspace.clone(),
    }
}

pub(super) async fn compact_context(pending: &mut TurnState, closed_turn: bool) -> Result<()> {
    let mut resolved = pending.resolved.config.clone();
    if let Some(limit) = pending
        .session
        .request_context_limit(pending.conversation.as_str())
    {
        resolved.max_context_tokens = limit;
    }
    let Some(_permit) = super::budget::acquire_model_permit(
        &pending.session.inner.model_capacity,
        &mut pending.stop,
    )
    .await?
    else {
        return Ok(());
    };
    let title = pending.session.agent(pending.conversation.as_str())?.title;
    let mut context = super::frozen::prepare(
        pending,
        &resolved,
        title.as_deref(),
        Preparation::ManualCompaction,
    )
    .await?;
    let correlation = request_correlation(pending, &resolved);
    let before_bytes =
        match dispatch::prepare_request(pending, &resolved, &correlation, &context.request) {
            Ok(request) => {
                context.account_tool_images(&request);
                Some(request.body.as_bytes().len())
            }
            Err(crate::Error::Provider {
                kind: crate::provider::types::ProviderFailureKind::ContextTooLarge,
                ..
            }) => None,
            Err(error) => return Err(error),
        };
    if matches!(
        Box::pin(compaction::compact(
            pending,
            &mut context,
            &resolved,
            &correlation,
            before_bytes,
            compaction::Trigger::Manual { closed_turn }
        ))
        .await?,
        compaction::Outcome::Keep
    ) {
        return Err(crate::Error::InvalidArgument(
            "this context could not be made smaller within the available limits".into(),
        ));
    }
    Ok(())
}

fn require_runtime_execution(pending: &TurnState) -> Result<()> {
    let (session, execution) = (pending.session.clone(), pending.execution);
    session.require_execution(pending.conversation.as_str(), execution)
}

fn commit_model_fact(pending: &TurnState, payload: EventPayload) -> Result<()> {
    let (session, execution) = (pending.session.clone(), pending.execution);
    session.commit_model_facts(pending.conversation.as_str(), execution, [payload])
}

fn apply_runtime_boundary(
    pending: &mut TurnState,
) -> Result<(ResolvedProvider, Option<String>, Preparation)> {
    let (session, execution) = (pending.session.clone(), pending.execution);
    let boundary = session.prepare_step_boundary(
        pending.conversation.as_str(),
        execution,
        pending.turn,
        pending.skill_registry.as_ref(),
    )?;
    if let Some(input) = boundary.admission {
        pending.admitted(input);
    }
    if let Some(config) = boundary.config {
        if let Some(routes) = &boundary.route_config {
            pending.config.clone_from(routes);
        }
        pending.resolved =
            session.resolve_runtime(pending.conversation.as_str(), &config, &pending.config)?;
        pending.selection = config;
    }
    let mut resolved = pending.resolved.config.clone();
    if let Some(tokens) = boundary.context_limit {
        resolved.max_context_tokens = tokens;
    }
    if let Some(routes) = boundary.route_config {
        crate::provider::config::refresh_context_capacity(&mut resolved, &routes);
    }
    // Input admission sees live catalog updates, but this Turn can still
    // be pinned to a text-only route. Never silently drop a new attachment.
    if boundary.pending_image {
        crate::session::runtime::require_image_input(
            &resolved,
            session.inner.options.model_adapter.is_none(),
        )?;
    }
    #[cfg(feature = "test_support")]
    crate::test_support::wait_after_runtime_boundary(&pending.events_path);
    Ok((
        resolved,
        boundary.title,
        Preparation::Step {
            pending_image: boundary.pending_image,
        },
    ))
}

pub(super) fn emit_runtime_log(
    pending: &mut TurnState,
    level: LogLevel,
    kind: impl Into<String>,
    message: impl Into<String>,
    data: Option<serde_json::Value>,
) -> Result<()> {
    let mut record = LogRecord::new(now_timestamp()?, level, LogScope::Runtime);
    record.kind = kind.into();
    record.message = message.into();
    record.session_id = Some(pending.session_id.clone());
    record.run_id = Some(pending.session_id.clone());
    record.workspace = Some(pending.workspace.display().to_string());
    record.turn = Some(pending.turn);
    record.data = data;
    pending.publish(UiEvent::Log { record });
    Ok(())
}

pub(super) fn render_tool_descriptions(
    tools: &mut [crate::context::ToolSchema],
    catalog: &crate::prompt::PromptCatalog,
) -> Result<()> {
    for (name, template) in [
        ("ask_user", "tools/ask-user.md"),
        ("update_memory", "tools/update-memory.md"),
    ] {
        if let Some(tool) = tools.iter_mut().find(|tool| tool.name == name) {
            tool.description = catalog
                .render(template, minijinja::context! {})?
                .trim()
                .to_owned();
        }
    }
    if let Some(index) = tools.iter().position(|tool| tool.name == "run_js") {
        let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
        let intro = catalog.render(
            "tools/run-js.md",
            minijinja::context! {
                tools => minijinja::value::Serde(&names),
            },
        )?;
        // The registry already contains the complete built-in description.
        if intro.trim() != crate::tool::run_js::SCRIPT_DESCRIPTION.trim() {
            tools[index].description = crate::tool::run_js::script_description(&intro, |name| {
                tools
                    .iter()
                    .find(|tool| tool.name == name)
                    .map(|tool| &tool.input_schema)
            });
        }
    }
    Ok(())
}

pub(super) fn render_agent_behavior(
    pending: &TurnState,
    tools: &[crate::context::ToolSchema],
    catalog: &crate::prompt::PromptCatalog,
    resolved: &ResolvedProvider,
) -> Result<String> {
    if let Some(instructions) = &pending.selection.instructions {
        return Ok(instructions.clone());
    }
    if !pending.conversation.is_main() {
        return Ok(String::new());
    }
    let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
    let agent = crate::context::assembly::agent_prompt_facts(
        Some(resolved),
        pending.session.inner.options.model_adapter.is_none(),
    );
    let rendered = catalog.render(
        "agents/main.md",
        minijinja::context! {
            agent => minijinja::context! { address => pending.conversation.as_str(), ..agent },
            tools => minijinja::value::Serde(&names),
            workspace_root => pending.workspace.to_string_lossy().as_ref(),
        },
    )?;
    Ok(crate::util::yaml::split_yaml_frontmatter(&rendered)
        .1
        .trim()
        .to_owned())
}

const MODEL_MODALITIES_TAG: &str = "<kuku_model_modalities>";

fn model_modalities_slot(prelude: &[CanonicalMessage]) -> Option<usize> {
    prelude.iter().position(|message| {
        matches!(message.blocks.as_slice(), [MessageBlock::Text(text)] if text.starts_with(MODEL_MODALITIES_TAG))
    })
}

pub(super) fn set_model_modalities(
    prelude: &mut Vec<CanonicalMessage>,
    tools: &[crate::context::ToolSchema],
    resolved: &ResolvedProvider,
    builtin_adapter: bool,
    catalog: &crate::prompt::PromptCatalog,
) -> Result<()> {
    use crate::config::{ImageInputSupport, RequestedOutput};
    use crate::context::assembly::render_modalities;

    let capabilities = &resolved.capabilities;
    let image_input = capabilities.image_input_support(builtin_adapter);
    let supported = image_input == ImageInputSupport::Supported;
    let declared_input = capabilities
        .input_modalities
        .as_ref()
        .map(|entry| entry.value.as_slice());
    let declared_output = capabilities
        .output_modalities
        .as_ref()
        .map(|entry| entry.value.as_slice());
    let tools: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
    let text = catalog.renderer().render("runtime/model-modalities.md", minijinja::context! {
        agent => crate::context::assembly::agent_prompt_facts(Some(resolved), builtin_adapter),
        tools => minijinja::value::Serde(&tools),
        // These values also support previously recorded catalog assets.
        input_modalities => render_modalities(declared_input),
        output_modalities => render_modalities(declared_output),
        route_input => image_input.modalities().join(", "),
        output_modality => match resolved.output {
            RequestedOutput::Text => "text",
            RequestedOutput::Image => "image",
        },
        image_input => image_input.label(),
        image_visibility => if supported { "can see image attachments" } else { "cannot see any images" },
        view_image => if tools.contains(&"view_image") { "available" } else { "unavailable" },
    })?;
    let message = CanonicalMessage::user_text(format!(
        "{MODEL_MODALITIES_TAG}\n{}\n</kuku_model_modalities>",
        text.trim_end(),
    ));
    if let Some(index) = model_modalities_slot(prelude) {
        prelude[index] = message;
    } else {
        prelude.push(message);
    }
    Ok(())
}
