mod compaction;
mod dispatch;
mod resolve;
mod retry;

use dispatch::dispatch_provider_step;

pub(super) use resolve::ensure_resolved;
pub(super) use retry::{
    RetryEvent, RetryPhase, RetryStopReason, record_retry_event, record_terminal_stop,
};

use crate::context::{
    CanonicalMessage, ContextInput, EnvironmentSource, MessageBlock, PluginRegistryProvenance,
    PromptCapabilityMetadata, PromptRendererIdentity, Role, SkillRegistryProvenance,
    ToolRegistryProvenance, rebuild_history, restore_prompt_snapshot,
};
use crate::error::Result;
use crate::event::{EventPayload, EventStore};
use crate::log::{LogLevel, LogRecord, LogScope};
use crate::notice::{
    NoticeAssemblyInput, build_runtime_notices, render_notice_body, types::ContextHeadroom,
};
use crate::provider::types::ResolvedProvider;
use crate::tool;

use super::helpers::{
    append_model_error, append_turn_interrupted, current_date_string, last_input_tokens,
    load_memory_sources, load_project_instruction_sources, now_timestamp, platform_label,
};
use super::request::OwnedRequestBase;
use super::types::{PendingRun, PendingStep, UiEvent};

pub(super) async fn call_provider_step(mut pending: PendingRun) -> Result<PendingStep> {
    pending.request_num += 1;

    let context = apply_runtime_boundary(&mut pending)?;
    ensure_resolved(&mut pending)?;
    let bundled = crate::skill::bundle::NAME;
    if pending
        .query
        .input_skills
        .iter()
        .any(|name| name == bundled)
        || pending
            .bootstrap_skill
            .as_ref()
            .and_then(|skill| skill.name.as_deref())
            == Some(bundled)
    {
        pending.verify_bundled_skill().await?;
    }
    let resolved = pending.resolved.as_ref().expect("resolved runtime exists");
    let mut resolved_config = resolved.config.clone();
    context.apply(&mut resolved_config);
    let registry = resolved.registry.clone();
    if pending.query.runtime.is_some() {
        let context = super::frozen::prepare(&mut pending, false).await?;
        pending.request_base = Some(context.request);
        return dispatch_provider_step(pending, resolved_config, Vec::new(), Some(context.commit))
            .await;
    }
    let existing_events = EventStore::replay(&pending.events_path)?;
    let (handoff_summary, history) = rebuild_history(&existing_events, &pending.conversation);
    let max_bytes = pending.query.runtime_limits.workspace_io.context_file_bytes;
    let project_instructions = load_project_instruction_sources(&pending.workspace, max_bytes)?;
    let super::helpers::Notes {
        global: global_memory,
        project: project_memory,
        ..
    } = load_memory_sources(&pending).await?;
    let platform = platform_label().to_string();
    let current_date = current_date_string();

    let catalog = if let Some(dir) = &pending.prompts_dir {
        crate::prompt::PromptCatalog::load_from_dir(dir).map_err(|e| {
            crate::error::Error::PromptRender(format!(
                "failed to load prompts from {}: {e}",
                dir.display()
            ))
        })?
    } else {
        crate::prompt::builtin_prompt_catalog()
    };

    let mut tools = tool::to_tool_schemas(&registry);
    render_tool_descriptions(&mut tools, &catalog)?;
    let behavior = render_agent_behavior(&pending, &tools, &catalog, &resolved_config)?;
    let (skills_text, runtime_blocks) = build_runtime_blocks(
        &pending.workspace,
        pending.conversation.as_str(),
        pending.turn,
        pending.skill_registry.as_ref(),
        &tools,
        pending.previous_skill_registry.as_ref(),
        &resolved_config,
        &existing_events,
        &catalog,
    )?;

    let runtime_blocks = if pending.turn == 1 {
        if let Some(ref plugin_reg) = pending.plugin_registry {
            if !plugin_reg.is_empty() {
                let pkg_names = plugin_reg.names().join(", ");
                let notice = format!(
                    "Plugins loaded: {pkg_names}. \
                     If not relevant to your current task, ignore."
                );
                let wrapped = catalog.render(
                    "blocks/system-notice.md",
                    minijinja::context! {
                        notice_body => notice,
                    },
                )?;
                Some(match runtime_blocks {
                    Some(existing) => format!("{existing}\n\n{wrapped}"),
                    None => wrapped,
                })
            } else {
                runtime_blocks
            }
        } else {
            runtime_blocks
        }
    } else {
        runtime_blocks
    };

    let mut assembly = match crate::context::assembly::assemble_context_for_model(
        ContextInput {
            environment: EnvironmentSource {
                workspace_path: pending.workspace.display().to_string(),
                platform: platform.clone(),
                current_date: current_date.clone(),
            },
            project_instructions,
            global_memory,
            project_memory,
            history,
            tools,
            models: Vec::new(),
            runtime_blocks,
            enable_memory: true,
            agent_instructions: behavior,
            response_contract: pending.query.response_contract.clone(),
        },
        &catalog,
        crate::context::assembly::agent_prompt_facts(Some(&resolved_config), false),
    ) {
        Ok(assembly) => assembly,
        Err(error) => {
            let request_id = format!("req_{}", pending.request_num);
            append_model_error(
                &pending.events_path,
                &pending.conversation,
                pending.turn,
                request_id,
                "prompt_render",
                &error.to_string(),
            )?;
            append_turn_interrupted(
                &pending.events_path,
                &pending.conversation,
                pending.turn,
                "prompt_render_error",
            )?;
            return Err(error);
        }
    };

    let frozen = restore_prompt_snapshot(&existing_events, pending.conversation.as_str());
    let is_first_request = frozen.is_none();
    if let Some(frozen) = frozen {
        assembly.prelude_messages = frozen;
    }
    let bootstrap = pending.bootstrap_skill.as_ref();
    let generic_bootstrap = bootstrap.filter(|skill| {
        skill.name.as_deref() != Some(crate::skill::bundle::NAME) && !skill.body.is_empty()
    });
    let bootstrap_was_frozen = generic_bootstrap
        .and_then(|skill| skill.name.as_ref())
        .is_some_and(|name| {
            existing_events.iter().any(|event| {
                matches!(&event.payload, EventPayload::PromptSnapshot { conversation, turn, bootstrap_loaded, .. }
                    if conversation == pending.conversation.as_str() && *turn == pending.turn
                        && bootstrap_loaded.contains(name))
            })
        });

    // Inject the skill catalog into the snapshot prelude (first turn only;
    // subsequent turns reuse the frozen snapshot)
    if is_first_request {
        if let Some(skills_text) = skills_text {
            if !skills_text.is_empty() {
                assembly
                    .prelude_messages
                    .push(CanonicalMessage::user_text(skills_text));
            }
        }
        if let Some(skill) = generic_bootstrap {
            assembly
                .prelude_messages
                .push(CanonicalMessage::user_text(&skill.body));
        }
    }

    set_model_modalities(
        &mut assembly.prelude_messages,
        &assembly.tools,
        &resolved_config,
        false,
        &catalog,
    )?;
    assembly.handoff_summary = handoff_summary;

    let estimated_input = last_input_tokens(
        &resolved_config.kind,
        &existing_events,
        pending.conversation.as_str(),
    );
    let headroom = resolved_config.context_headroom(
        resolved_config.max_output_tokens,
        resolved_config.think_level,
        estimated_input,
    );

    let handoff_instruction = {
        let handoff_config = pending.config.handoff();
        if !pending.handoff_triggered
            && handoff_config.enabled
            && should_trigger_handoff(&headroom, handoff_config.threshold)
        {
            pending.handoff_triggered = true;
            pending.handoff_keep_turns = handoff_config.keep_turns;
            Some(catalog.render("runtime/handoff-instruction.md", minijinja::context! {})?)
        } else {
            None
        }
    };

    let prelude_snapshot = assembly.snapshot_prelude();
    let runtime_date_text = crate::prompt::render_runtime_date(&catalog, &current_date)?;
    let runtime_date = if contains_current_date(&assembly, &runtime_date_text)
        || custom_project_policy_has_date(&assembly, &catalog, &current_date)
    {
        None
    } else {
        Some(runtime_date_text)
    };
    let dynamic_turn_prefix = assembly_runtime_prefix(
        assembly.runtime_context.as_deref(),
        bootstrap
            .filter(|skill| {
                skill.name.as_deref() == Some(crate::skill::bundle::NAME)
                    || (!bootstrap_was_frozen
                        && !assembly.prelude_messages.iter().any(|message| {
                            matches!(message.blocks.as_slice(), [MessageBlock::Text(text)] if *text == skill.body)
                        }))
            })
            .map(|skill| skill.body.as_str()),
        runtime_date.as_deref(),
        &catalog,
    )?;
    let mut current_turn_prefix = pending
        .frozen_turn_prefix
        .freeze_or_reuse(dynamic_turn_prefix);
    if let Some(instruction) = handoff_instruction {
        current_turn_prefix =
            append_handoff_instruction(current_turn_prefix, &instruction, &catalog)?;
        pending
            .frozen_turn_prefix
            .replace(current_turn_prefix.clone());
    }
    let prompt = crate::context::replay::render_input(
        &pending.query.prompt,
        &pending.query.input_source,
        None,
    );
    let current_input = build_current_user_message(current_turn_prefix, &prompt);
    let current_user_index = if let Some(index) =
        replace_latest_user_message(&mut assembly.history, &prompt, current_input.clone())
    {
        index
    } else {
        assembly.history.push(current_input.clone());
        assembly.history.len() - 1
    };

    if !pending.hook_context.is_empty() {
        let hook_text = pending.hook_context.join("\n");
        pending.hook_context.clear();
        if let Some(last_user) = assembly
            .history
            .iter_mut()
            .rev()
            .find(|m| m.role == crate::context::Role::User)
        {
            let text =
                catalog.render("blocks/hook-context.md", minijinja::context! { hook_text })?;
            insert_current_turn_metadata_block(last_user, text);
        }
    }

    let request_id = format!("req_{}", pending.request_num);
    let think = resolved_config.think_level;
    let max_output = resolved_config.max_output_tokens;

    {
        let mut store = EventStore::open(&pending.events_path)?;
        if is_first_request {
            let tool_registry = ToolRegistryProvenance {
                hash: format!("count:{}", assembly.tools.len()),
                names: assembly
                    .tools
                    .iter()
                    .map(|tool| tool.name.clone())
                    .collect(),
                tool_count: assembly.tools.len(),
            };
            let skill_registry =
                pending
                    .skill_registry
                    .as_ref()
                    .map(|registry| SkillRegistryProvenance {
                        hash: registry.hash().to_string(),
                        names: registry.names().to_vec(),
                    });
            let plugin_registry =
                pending
                    .plugin_registry
                    .as_ref()
                    .map(|registry| PluginRegistryProvenance {
                        hash: format!("count:{}", registry.names().len()),
                        names: registry.names().to_vec(),
                        count: registry.names().len(),
                    });
            store.append(EventPayload::PromptSnapshot {
                ts: now_timestamp()?,
                conversation: pending.conversation.as_str().to_string(),
                snapshot_id: format!(
                    "{}:{}:{}",
                    pending.conversation.as_str(),
                    pending.turn,
                    pending.request_num
                ),
                turn: pending.turn,
                messages: prelude_snapshot,
                project_instruction_sources: assembly
                    .project_instruction_sources
                    .iter()
                    .map(|source| crate::context::FileSource {
                        path: source.path.clone(),
                        hash: source.hash.clone(),
                    })
                    .collect(),
                memory_sources: assembly
                    .memory_sources
                    .iter()
                    .map(|source| crate::context::FileSource {
                        path: source.path.clone(),
                        hash: source.hash.clone(),
                    })
                    .collect(),
                prompt_asset_sources: assembly.prompt_asset_sources.clone(),
                skills: pending.skill_registry.as_ref().map_or_else(
                    || serde_json::json!({}),
                    |registry| serde_json::json!({"fingerprint": registry.hash()}),
                ),
                bootstrap_loaded: pending
                    .bootstrap_skill
                    .as_ref()
                    .and_then(|skill| skill.name.clone())
                    .into_iter()
                    .collect(),
                provider: resolved_config.kind.as_str().to_string(),
                model: resolved_config.model.clone(),
                renderer: PromptRendererIdentity {
                    provider: resolved_config.kind.as_str().to_string(),
                    renderer: resolved_config.kind.as_str().to_string(),
                },
                tool_registry: Box::new(tool_registry),
                agent_registry: None,
                skill_registry: Box::new(skill_registry),
                plugin_registry: Box::new(plugin_registry),
                capabilities: PromptCapabilityMetadata {
                    context_budget_tier: match headroom.tier {
                        crate::notice::types::ContextBudgetTier::Tight => "tight",
                        crate::notice::types::ContextBudgetTier::Normal => "normal",
                        crate::notice::types::ContextBudgetTier::Roomy => "roomy",
                    }
                    .to_string(),
                    max_context_tokens: Some(headroom.max_context_tokens),
                    remaining_input_tokens: headroom.remaining_input_tokens,
                },
            })?;
        }
        store.append(EventPayload::ContextSources {
            turn: pending.turn,
            ts: now_timestamp()?,
            request_id: request_id.clone(),
            project_instruction_sources: assembly
                .project_instruction_sources
                .iter()
                .map(|source| crate::context::FileSource {
                    path: source.path.clone(),
                    hash: source.hash.clone(),
                })
                .collect(),
            memory_sources: assembly
                .memory_sources
                .iter()
                .map(|source| crate::context::FileSource {
                    path: source.path.clone(),
                    hash: source.hash.clone(),
                })
                .collect(),
        })?;
    }

    let current_input = assembly
        .history
        .get(current_user_index)
        .cloned()
        .ok_or_else(|| {
            crate::error::Error::InvalidEventStream(
                "assembled request has no current user message".to_string(),
            )
        })?;
    let request_base = OwnedRequestBase::new(
        assembly,
        catalog,
        crate::provider::types::CanonicalPromptInput {
            parts: vec![current_input],
        },
        resolved_config.model.clone(),
        max_output,
        pending.query.temperature,
        think,
        resolved_config.thinking.clone(),
        current_user_index,
    )?;
    pending.request_base = Some(request_base);

    dispatch_provider_step(pending, resolved_config, existing_events, None).await
}

pub(super) fn request_correlation(
    pending: &PendingRun,
    resolved: &crate::provider::types::ResolvedProvider,
) -> crate::provider::types::ProviderCorrelation {
    crate::provider::types::ProviderCorrelation {
        session_id: pending.session_id.clone(),
        agent_address: pending.conversation.as_str().into(),
        connection_name: resolved.connection_name.clone(),
        workspace: pending.workspace.clone(),
    }
}

fn apply_request_context_limit(
    pending: &PendingRun,
    resolved: &mut ResolvedProvider,
) -> Result<()> {
    if let Some(execution) = pending.query.runtime_execution
        && let Some(tokens) = runtime_session(pending, execution)?
            .request_context_limit(pending.conversation.as_str())
    {
        resolved.max_context_tokens = tokens;
    }
    Ok(())
}

pub(super) async fn compact_context(mut pending: PendingRun, closed_turn: bool) -> Result<()> {
    ensure_resolved(&mut pending)?;
    let mut resolved = pending
        .resolved
        .as_ref()
        .expect("resolved runtime exists")
        .config
        .clone();
    apply_request_context_limit(&pending, &mut resolved)?;
    let capacity = pending
        .query
        .model_capacity
        .clone()
        .expect("Session model capacity");
    let _permit = tokio::select! {
        biased;
        _ = pending.cancel_token.notified() => return Ok(()),
        permit = capacity.acquire_owned() => permit.map_err(|_| crate::Error::InvalidArgument("session model capacity is closed".into()))?,
    };
    let mut context = super::frozen::prepare(&mut pending, true).await?;
    let correlation = request_correlation(&pending, &resolved);
    let before_bytes =
        match dispatch::prepare_request(&pending, &resolved, &correlation, &context.request) {
            Ok(request) => Some(request.body.as_bytes().len()),
            Err(crate::Error::Provider {
                kind: crate::provider::types::ProviderFailureKind::ContextTooLarge,
                ..
            }) => None,
            Err(error) => return Err(error),
        };
    pending.request_base = Some(context.request);
    if matches!(
        Box::pin(compaction::compact(
            &mut pending,
            &mut context.commit,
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

pub(super) fn require_runtime_execution(pending: &PendingRun) -> Result<()> {
    if let Some(execution) = pending.query.runtime_execution {
        runtime_session(pending, execution)?
            .require_execution(pending.conversation.as_str(), execution)?;
    }
    Ok(())
}

#[derive(Default)]
struct RequestContext {
    limit: Option<u32>,
    routes: Option<std::sync::Arc<crate::config::Config>>,
}

impl RequestContext {
    fn apply(self, resolved: &mut ResolvedProvider) {
        if let Some(tokens) = self.limit {
            resolved.max_context_tokens = tokens;
        }
        if let Some(routes) = self.routes {
            crate::provider::config::refresh_context_capacity(resolved, &routes);
        }
    }
}

fn apply_runtime_boundary(pending: &mut PendingRun) -> Result<RequestContext> {
    let Some(execution) = pending.query.runtime_execution else {
        return Ok(RequestContext::default());
    };
    let session = runtime_session(pending, execution)?;
    let boundary = session.prepare_step_boundary(
        pending.conversation.as_str(),
        execution,
        pending.turn,
        pending.request_num == 1,
        pending.skill_registry.as_ref(),
    )?;
    for name in boundary.skills {
        if !pending.query.input_skills.contains(&name) {
            pending.query.input_skills.push(name);
        }
    }
    pending.feedback_before_wait |= boundary.user_or_host_steered;
    if let Some(source) = boundary.source {
        pending.query.input_source = source;
    }
    if let Some(config) = boundary.config {
        pending.config = std::sync::Arc::new(session.current_model_config().into_owned());
        pending.query.connection = config.connection;
        pending.query.model = config.model;
        pending.query.reasoning_effort = config.reasoning_effort;
        pending.query.output = config.output;
        pending.query.service_tier = config.service_tier;
        pending.query.max_output_tokens = config.max_output_tokens;
        pending.resolved = None;
    }
    #[cfg(feature = "test_support")]
    crate::test_support::wait_after_runtime_boundary(&pending.events_path);
    Ok(RequestContext {
        limit: boundary.context_limit,
        routes: boundary.route_config,
    })
}

pub(super) fn runtime_session(pending: &PendingRun, execution: u64) -> Result<crate::Session> {
    pending
        .query
        .runtime
        .as_ref()
        .and_then(std::sync::Weak::upgrade)
        .map(|inner| crate::Session { inner })
        .ok_or(crate::Error::ExecutionNotActive(execution))
}

pub(super) fn pending_failure_step(
    mut pending: PendingRun,
    lead_events: Vec<UiEvent>,
    error: crate::error::Error,
) -> PendingStep {
    pending.pending_events.extend(lead_events.into_iter().rev());
    pending.flush_runtime_logs();
    pending.pending_error = Some(error);
    PendingStep::Pending {
        pending: Box::new(pending),
        slot: None,
        event: None,
    }
}

pub(super) fn emit_runtime_log(
    pending: &mut PendingRun,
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
    pending.pending_events.push_back(UiEvent::Log { record });
    Ok(())
}

pub(super) fn should_trigger_handoff(headroom: &ContextHeadroom, threshold: f64) -> bool {
    let Some(remaining) = headroom.remaining_input_tokens else {
        return false;
    };
    let budget = headroom.input_budget();
    if budget == 0 {
        return false;
    }

    let used_ratio = 1.0 - (f64::from(remaining) / f64::from(budget));
    used_ratio >= threshold
}

#[allow(
    clippy::too_many_arguments,
    reason = "context assembly keeps runtime settings and prompt sources separate"
)]
fn build_runtime_blocks(
    workspace: &std::path::Path,
    conversation: &str,
    turn: u64,
    skill_registry: Option<&crate::skill::registry::SkillRegistry>,
    tools: &[crate::context::ToolSchema],
    previous_skill_registry: Option<&crate::skill::registry::SkillRegistry>,
    resolved_config: &crate::provider::types::ResolvedProvider,
    existing_events: &[crate::event::StoredEvent],
    catalog: &crate::prompt::PromptCatalog,
) -> Result<(Option<String>, Option<String>)> {
    let estimated_input = last_input_tokens(&resolved_config.kind, existing_events, conversation);
    let context_headroom = resolved_config.context_headroom(
        resolved_config.max_output_tokens,
        resolved_config.think_level,
        estimated_input,
    );

    // Build skill catalog — this goes into snapshot prelude, not runtime_blocks
    let skills_text = skill_registry
        .and_then(|registry| crate::skill::catalog::render_static_skill_catalog(registry, tools));
    let skill_changes = if turn > 1 && skills_text.is_some() {
        skill_registry.and_then(|skill_registry| {
            previous_skill_registry.and_then(|previous| {
                crate::skill::registry::detect_skill_changes(previous, skill_registry)
            })
        })
    } else {
        None
    };

    // Dynamic notices remain in runtime_blocks.
    let mut notice_bodies: Vec<String> = Vec::new();

    if turn > 1 {
        let conversation = crate::conversation::address::ConversationAddress::parse(conversation)
            .unwrap_or(crate::conversation::address::ConversationAddress::MAIN);
        let notices = build_runtime_notices(NoticeAssemblyInput {
            workspace,
            events: existing_events,
            context_budget_tier: context_headroom.tier,
            conversation: &conversation,
        });
        for notice in &notices {
            if let Some(body) = render_notice_body(notice, catalog)? {
                notice_bodies.push(body);
            }
        }
        let skill_change_line = skill_changes
            .as_ref()
            .and_then(crate::skill::catalog::render_skill_change_notice);
        if let Some(change_line) = skill_change_line {
            notice_bodies.push(catalog.render(
                "blocks/notice-skill-changes.md",
                minijinja::context! {
                    skill_changes => change_line,
                },
            )?);
        }
    }

    // Notices are now self-wrapped with <kuku_system_notice> via templates;
    // just join them without adding an outer wrapper.
    let runtime_blocks = if notice_bodies.is_empty() {
        None
    } else {
        Some(notice_bodies.join("\n\n"))
    };

    Ok((skills_text, runtime_blocks))
}

fn assembly_runtime_prefix(
    runtime_context: Option<&str>,
    skill_body: Option<&str>,
    runtime_date: Option<&str>,
    catalog: &crate::prompt::PromptCatalog,
) -> Result<Option<String>> {
    let renderer = catalog.renderer();
    let mut parts = Vec::new();
    if let Some(runtime_context) = runtime_context.filter(|value| !value.is_empty()) {
        parts.push(renderer.render(
            "blocks/runtime-notices.md",
            minijinja::context! {
                runtime_notices_content => runtime_context
            },
        )?);
    }
    if let Some(runtime_date) = runtime_date.filter(|value| !value.is_empty()) {
        parts.push(runtime_date.to_string());
    }
    if let Some(skill_body) = skill_body.filter(|value| !value.is_empty()) {
        parts.push(renderer.render(
            "blocks/skill-input.md",
            minijinja::context! {
                skill_input_content => skill_body
            },
        )?);
    }
    Ok((!parts.is_empty()).then(|| parts.join("\n")))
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
        let description = catalog.render(
            "tools/run-js.md",
            minijinja::context! {
                tools => minijinja::value::Serde(&names),
            },
        )?;
        let description = description.trim();
        let original = &mut tools[index].description;
        if let Some(suffix) = original
            .strip_prefix(crate::tool::run_js::SCRIPT_DESCRIPTION)
            .filter(|suffix| !suffix.is_empty())
        {
            *original = format!("{description}\n{suffix}");
        } else {
            *original = description.to_owned();
        }
    }
    Ok(())
}

pub(super) fn render_agent_behavior(
    pending: &PendingRun,
    tools: &[crate::context::ToolSchema],
    catalog: &crate::prompt::PromptCatalog,
    resolved: &crate::provider::types::ResolvedProvider,
) -> Result<String> {
    if let Some(instructions) = &pending.query.agent_instructions {
        return Ok(instructions.clone());
    }
    let names: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
    let agent = crate::context::assembly::agent_prompt_facts(
        Some(resolved),
        pending.query.runtime.is_some() && pending.query.model_adapter.is_none(),
    );
    catalog.render(
        "agents/main.md",
        minijinja::context! {
            agent => minijinja::context! { address => pending.conversation.as_str(), ..agent },
            tools => minijinja::value::Serde(&names),
            workspace_root => pending.workspace.to_string_lossy().as_ref(),
        },
    )
}

const MODEL_MODALITIES_TAG: &str = "<kuku_model_modalities>";

pub(super) fn model_modalities_slot(prelude: &[CanonicalMessage]) -> Option<usize> {
    prelude.iter().position(|message| {
        matches!(message.blocks.as_slice(), [MessageBlock::Text(text)] if text.starts_with(MODEL_MODALITIES_TAG))
    })
}

pub(super) fn set_model_modalities(
    prelude: &mut Vec<CanonicalMessage>,
    tools: &[crate::context::ToolSchema],
    resolved: &crate::provider::types::ResolvedProvider,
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

fn contains_current_date(assembly: &crate::context::ContextAssembly, runtime_date: &str) -> bool {
    assembly
        .prelude_messages
        .iter()
        .chain(&assembly.history)
        .any(|message| {
            message.blocks.iter().any(
                |block| matches!(block, MessageBlock::Text(text) if text.contains(runtime_date)),
            )
        })
}

fn custom_project_policy_has_date(
    assembly: &crate::context::ContextAssembly,
    catalog: &crate::prompt::PromptCatalog,
    current_date: &str,
) -> bool {
    catalog.blocks.get("project-policy").is_some_and(|template| {
        assembly.prelude_messages.iter().any(|message| {
            message.blocks.iter().any(|block| {
                matches!(block, MessageBlock::Text(text) if crate::prompt::render::project_policy_has_date(text, &template.text, current_date))
            })
        })
    })
}

pub(super) fn append_handoff_instruction(
    prefix: Option<String>,
    instruction: &str,
    catalog: &crate::prompt::PromptCatalog,
) -> Result<Option<String>> {
    let Some(prefix) = prefix else {
        let renderer = catalog.renderer();
        let notices = renderer.render(
            "blocks/runtime-notices.md",
            minijinja::context! {
                runtime_notices_content => instruction,
            },
        )?;
        let inbox = renderer.render(
            "blocks/skill-input.md",
            minijinja::context! {
                skill_input_content => "",
            },
        )?;
        return Ok(Some(format!("{notices}\n{inbox}")));
    };

    Ok(Some(
        if let Some(index) = prefix.rfind("</kuku_runtime_notices>") {
            let (before, after) = prefix.split_at(index);
            format!("{before}\n\n{instruction}{after}")
        } else {
            format!("{prefix}\n{instruction}")
        },
    ))
}

fn build_current_user_message(
    prefix: Option<String>,
    prompt: &str,
) -> crate::context::CanonicalMessage {
    let mut blocks = Vec::new();
    if let Some(prefix) = prefix {
        blocks.push(crate::context::MessageBlock::Text(prefix));
    }
    blocks.push(crate::context::MessageBlock::Text(prompt.to_string()));
    crate::context::CanonicalMessage::user(blocks)
}

fn replace_latest_user_message(
    history: &mut [CanonicalMessage],
    prompt: &str,
    mut replacement: CanonicalMessage,
) -> Option<usize> {
    for (index, message) in history.iter_mut().enumerate().rev() {
        if message.role != Role::User {
            continue;
        }
        let Some((MessageBlock::Text(text), attachments)) = message.blocks.split_first() else {
            continue;
        };
        if text == prompt
            && attachments
                .iter()
                .all(|block| matches!(block, MessageBlock::InputImage(_)))
        {
            replacement.blocks.extend_from_slice(attachments);
            *message = replacement;
            return Some(index);
        }
    }
    None
}

fn insert_current_turn_metadata_block(message: &mut CanonicalMessage, text: String) {
    let insert_at = message
        .blocks
        .iter()
        .rposition(|block| matches!(block, MessageBlock::Text(_)))
        .unwrap_or(0);
    message
        .blocks
        .insert(insert_at, crate::context::MessageBlock::Text(text));
}

#[cfg(test)]
mod tests;
