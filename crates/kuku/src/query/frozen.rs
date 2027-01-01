use std::borrow::Cow;
use std::sync::Arc;
use std::time::Instant;

use serde_json::json;
use sha2::{Digest, Sha256};

use crate::config::MediaAdapterSupport;
use crate::context::assembly::assemble_segment_context;
use crate::context::runtime::{
    AdmittedMessage, CheckpointFileChanges, ConfirmedCatalog, ContextCursor, FrozenSegment,
    MessageOrigin, RecentDirectory, RouteSelectors, budget_new_evidence,
};
use crate::context::{CanonicalMessage, ContextInput, EnvironmentSource, MessageBlock};
use crate::prompt::PromptCatalog;
use crate::provider::prepare::adapt_new_segment_tools;
use crate::provider::types::{
    PreparedProviderRequest, ProviderCapabilities, ProviderKind, ResolvedProvider,
};
use crate::{Error, Result};

use super::helpers::{current_date_string, load_memory_sources, now_timestamp, platform_label};
use super::request::OwnedRequestBase;
use super::types::TurnState;

mod admission;
mod commit;
mod compaction;
mod instructions;
mod memory;
mod skill_catalog;

use admission::{admit_skills, model_history, select_turns};
use commit::commit_context;

pub(super) struct PreparedContext {
    pub(super) request: OwnedRequestBase,
    pub(super) commit: ContextCommit,
    /// Last confirmed request's history length, input tokens and tool image allowance.
    pub(super) measured_prefix: Option<(usize, u32, u32)>,
    pub(super) tool_image_tokens: u32,
}

impl PreparedContext {
    pub(super) fn account_tool_images(&mut self, prepared: &PreparedProviderRequest) {
        self.tool_image_tokens = prepared.body.tool_image_count * super::request::IMAGE_TOKENS;
        self.commit.estimated_input_tokens = self.request.with_tool_images(
            self.commit.estimated_input_tokens,
            self.measured_prefix.map_or(0, |(_, _, images)| images),
            self.tool_image_tokens,
        );
    }
}

#[derive(Clone)]
pub(super) struct ContextCommit {
    segment: Arc<FrozenSegment>,
    messages: Arc<Vec<AdmittedMessage>>,
    recent_dirs: Arc<Vec<RecentDirectory>>,
    source_head: u64,
    current_input: usize,
    runtime_date_index: Option<usize>,
    prefix_context_head: usize,
    new_segment: bool,
    memory_reused: bool,
    reason: &'static str,
    checkpointed_messages: usize,
    checkpoint_file_delta: CheckpointFileChanges,
    pub(in crate::query) estimated_input_tokens: u32,
    context_prepare_us: u64,
    events_read: u64,
    input_skills: Vec<String>,
    confirmed_skills: Option<Arc<ConfirmedCatalog>>,
    confirmed_tools: Option<Arc<ConfirmedCatalog>>,
    catalog_changes: Vec<&'static str>,
}

pub(super) enum Preparation {
    Step { pending_image: bool },
    ManualCompaction,
}

impl Preparation {
    // A Harness can accept a dependency reply after an unsent image. The
    // provider must include media from this input onwards even at its byte limit.
    fn current_input(
        &self,
        messages: &[AdmittedMessage],
        turn: u64,
        accepted: &std::collections::HashSet<u64>,
    ) -> Result<usize> {
        messages
            .iter()
            .rposition(|entry| {
                entry.origin.is_input()
                    && match self {
                        Self::ManualCompaction => true,
                        Self::Step { pending_image } => {
                            (entry.turn == turn || accepted.contains(&entry.turn))
                                && (!pending_image
                                    || entry
                                        .message
                                        .blocks
                                        .iter()
                                        .any(|block| matches!(block, MessageBlock::InputImage(_))))
                        }
                    }
            })
            .ok_or_else(|| match self {
                Self::ManualCompaction => Error::InvalidArgument(
                    "there is no remaining conversation history to compact".into(),
                ),
                Self::Step { .. } => Error::InvalidEventStream(
                    "prepared context has no admitted current input".into(),
                ),
            })
    }
}

pub(super) async fn prepare(
    pending: &mut TurnState,
    resolved: &ResolvedProvider,
    title: Option<&str>,
    preparation: Preparation,
) -> Result<PreparedContext> {
    let compact_only = matches!(preparation, Preparation::ManualCompaction);
    let pending_image = matches!(
        preparation,
        Preparation::Step {
            pending_image: true
        }
    );
    let started = Instant::now();
    let mut cursor = pending.context_cursor.take().unwrap_or_default();
    let read_before = cursor.events_read;
    cursor.refresh(
        &pending.events_path,
        pending.conversation.as_str(),
        pending.session.inner.options.limits.context_replay_bytes(),
    )?;
    let route_selectors = RouteSelectors {
        connection: pending.selection.connection.clone(),
        model: pending.selection.model.clone(),
    };
    let configuration = cursor.configuration_for(&route_selectors);
    let endpoint_hash = resolved_endpoint_hash(resolved)?;
    // Authorize against the latest confirmed route, even when undo selected
    // an older prefix. Each response's native data is checked separately.
    let route_changed = {
        let latest = cursor.route_after_cut(&pending.events_path)?;
        let projected = cursor.segment.as_deref();
        if let Some(route) = latest.as_ref().or(projected) {
            check_route_snapshot(
                pending.conversation.as_str(),
                route,
                configuration,
                resolved,
                &route_selectors,
                &endpoint_hash,
            )? || (latest.is_some()
                && projected.is_some_and(|segment| {
                    route_differs(segment, resolved, &route_selectors, &endpoint_hash)
                }))
        } else {
            false
        }
    };
    let previous = cursor.segment.as_ref();
    let catalog = match previous {
        Some(segment) => Cow::Borrowed(&segment.catalog),
        None => Cow::Owned(load_catalog(pending)?),
    };
    let current_date = current_date_string();
    let mut tools = super::discovery::declarations(&pending.session, &pending.resolved.registry);
    super::provider::render_tool_descriptions(&mut tools, &catalog)?;
    let behavior = super::provider::render_agent_behavior(pending, &tools, &catalog, resolved)?;
    let current_signature = signature(pending, resolved, &route_selectors, &endpoint_hash, &tools)?;
    let new_segment =
        route_changed || previous.is_none_or(|segment| segment.signature != current_signature);
    let workspace_changed =
        previous.is_some_and(|segment| segment.workspace != pending.workspace.to_string_lossy());
    let tool_names_changed = previous.is_some_and(|segment| {
        !segment
            .tools
            .iter()
            .map(|tool| &tool.name)
            .eq(tools.iter().map(|tool| &tool.name))
    });
    let rebuild = route_changed || workspace_changed || tool_names_changed;
    // Reopening or writing a note does not invalidate any admitted bytes. The
    // original prelude remains authoritative until a route or scope rebuild.
    let memory_reused = previous.is_some() && !rebuild;
    let mut messages = cursor.history(&pending.conversation);
    budget_new_evidence(
        &mut messages[cursor.admitted.len()..],
        &cursor,
        pending
            .session
            .inner
            .options
            .limits
            .max_batch_evidence_bytes,
    );
    let mut segment = match previous {
        Some(segment) if !rebuild => Arc::clone(segment),
        _ => Arc::new(
            initial_segment(
                pending,
                catalog.into_owned(),
                &tools,
                &behavior,
                resolved,
                &route_selectors,
                &current_date,
            )
            .await?,
        ),
    };
    let date_message = CanonicalMessage::user_text(crate::prompt::render_runtime_date(
        &segment.catalog,
        &current_date,
    )?);
    let date_in_policy = segment.policy_date.as_deref() == Some(&current_date);
    if rebuild {
        // Corrections, tool directories and Skill notices belong to this selection.
        messages.retain_mut(|entry| {
            memory::reset_corrections(entry);
            !matches!(
                entry.origin,
                MessageOrigin::Memory | MessageOrigin::ToolDirectory | MessageOrigin::AgentBehavior
            ) && !skill_catalog::is_notice(entry)
                && !(entry.origin == MessageOrigin::Runtime
                    && date_in_policy
                    && entry.message == date_message)
        });
    }
    let handoff = route_changed || workspace_changed;
    let accepted = if handoff || pending.resume_input_turn.is_some() || pending_image {
        pending
            .session
            .accepted_input_turns(pending.conversation.as_str(), pending.execution)?
    } else {
        Default::default()
    };
    if workspace_changed {
        messages.retain(|entry| entry.instructions.is_none());
    }
    if handoff {
        select_turns(
            &mut messages,
            pending.turn,
            &accepted,
            pending.config.handoff().keep_turns,
        );
    }
    let date_already_admitted = date_in_policy
        || messages.iter().any(|admitted| {
            admitted.origin == MessageOrigin::Runtime && admitted.message == date_message
        });
    if new_segment {
        let segment = Arc::make_mut(&mut segment);
        segment.signature = current_signature;
        segment.configuration = configuration.max(segment.configuration);
        segment.connection = resolved.connection_name.clone();
        segment.protocol = resolved.kind.format().as_str().into();
        segment.model = resolved.model.clone();
        segment.endpoint = crate::config::journal_url(&resolved.base_url, false);
        segment.endpoint_hash = endpoint_hash;
        segment.capabilities = resolved.capabilities.clone();
        segment.route_selectors = route_selectors.clone();
        super::provider::set_model_modalities(
            &mut segment.prelude,
            &tools,
            resolved,
            pending.session.inner.options.model_adapter.is_none(),
            &segment.catalog,
        )?;
        segment.tools = tools;
        adapt_new_segment_tools(resolved, &mut segment.tools);
    }
    cursor.retain_native_replay(&mut messages, &segment);
    let frozen_head = if new_segment {
        0
    } else {
        cursor.admitted.len()
    };
    if memory_reused {
        memory::append_updates(pending, &cursor, &mut messages, frozen_head).await?;
    }
    let recent_dirs = instructions::append(
        pending,
        &cursor,
        &segment.catalog,
        &mut messages,
        frozen_head,
        workspace_changed,
        compact_only || new_segment,
    )
    .await?;
    append_dynamic(
        pending,
        &mut messages,
        &segment.catalog,
        (!date_already_admitted).then_some(&date_message),
        frozen_head,
    )?;
    // The initial role belongs to the frozen prelude. A return to that role
    // still needs a notice if a later override survives in the visible history.
    if behavior != segment.behavior
        || messages
            .iter()
            .any(|entry| entry.origin == MessageOrigin::AgentBehavior)
    {
        let text = segment.catalog.render(
            "runtime/agent-behavior.md",
            minijinja::context! { behavior => behavior },
        )?;
        append_changed_notice(
            &mut messages,
            pending.turn,
            &CanonicalMessage::user_text(text),
            MessageOrigin::AgentBehavior,
            frozen_head,
        );
    }
    // Resolve settings for this request, independent of the frozen system and tool prefix.
    let mut settings = json!({
        "agent": pending.conversation.as_str(),
        "title": title,
        "model": resolved.model,
        "reasoning_effort": resolved.settings.reasoning_effort,
        "service_tier": resolved.settings.service_tier,
        "host_guidance": pending.session.inner.options.host_guidance.as_deref(),
    });
    if let Some(guidance) = pending
        .session
        .inner
        .options
        .config_cli_guidance(&pending.resolved.registry, &segment.catalog)?
    {
        settings["config_cli"] = guidance.into();
    }
    let text = segment.catalog.render(
        "runtime/settings.md",
        minijinja::context! { settings => super::helpers::model_json(&settings) },
    )?;
    append_changed_notice(
        &mut messages,
        pending.turn,
        &CanonicalMessage::user_text(text),
        MessageOrigin::RuntimeSettings,
        frozen_head,
    );
    append_permission_mode(
        pending,
        &mut messages,
        &segment.tools,
        &segment.catalog,
        frozen_head,
    )?;
    let mut catalog_changes = Vec::new();
    // A manual checkpoint retains the last admitted directory. Let the next
    // task request announce fresh tools and Skills together.
    let confirmed_tools = if compact_only {
        cursor.confirmed_tools.clone()
    } else {
        prepare_tool_directory(pending, &cursor, &mut messages, frozen_head, rebuild)?
    };
    if confirmed_tools != cursor.confirmed_tools && previous.is_some() {
        catalog_changes.push("tools");
    }
    // Admission repairs torn deliveries. Only the visible projection knows
    // which inputs survived rewinds and compaction.
    let mut current_input = preparation.current_input(&messages, pending.turn, &accepted)?;
    let skills = skill_catalog::append_notice(
        pending,
        &segment,
        &mut messages,
        frozen_head,
        cursor.confirmed_skills.as_ref(),
    )?;
    if skills.changed {
        catalog_changes.push("skills");
    }
    if skills.index.is_some_and(|index| index <= current_input) {
        current_input += 1;
    }
    let (input_skills, _) = admit_skills(
        pending,
        &mut messages,
        &segment.prelude,
        handoff,
        skills.confirmed.as_deref(),
    )?;
    let request = OwnedRequestBase::new(
        Arc::clone(&segment),
        model_history(&messages),
        &messages[current_input].message,
        resolved.max_output_tokens,
        current_input,
    )?;
    let measured = cursor.measured_input.filter(|_| !new_segment);
    let estimated_input_tokens =
        request.estimated_input_tokens(measured.map(|(head, tokens, _)| (head, tokens)));
    let commit = ContextCommit {
        segment,
        runtime_date_index: messages.iter().rposition(|entry| {
            entry.origin == MessageOrigin::Runtime && entry.message == date_message
        }),
        messages: Arc::new(messages),
        recent_dirs,
        source_head: cursor.after,
        current_input,
        prefix_context_head: frozen_head,
        new_segment,
        memory_reused,
        checkpointed_messages: 0,
        checkpoint_file_delta: CheckpointFileChanges::default(),
        estimated_input_tokens,
        reason: if previous.is_none() {
            "initial"
        } else {
            "configuration"
        },
        context_prepare_us: micros(started),
        events_read: cursor.events_read - read_before,
        input_skills,
        confirmed_skills: skills.confirmed,
        confirmed_tools,
        catalog_changes,
    };
    pending.context_cursor = Some(cursor);
    Ok(PreparedContext {
        request,
        commit,
        measured_prefix: measured.map(|(head, tokens, images)| {
            (
                head,
                tokens,
                images.saturating_mul(super::request::IMAGE_TOKENS),
            )
        }),
        tool_image_tokens: 0,
    })
}

pub(super) fn record_prepared(
    pending: &mut TurnState,
    request_id: &str,
    prepared: &PreparedProviderRequest,
    context: &mut ContextCommit,
    request_prepare_us: u64,
    input_limit_tokens: u32,
    route_context_window: Option<u32>,
) -> Result<()> {
    let body = prepared.body.as_json();
    let wire = prepared.body.as_bytes();
    let body_hash = format!("{:x}", Sha256::digest(wire));
    let prefix_hash = segment_prefix_hash(&context.segment)?;
    let cursor = pending
        .context_cursor
        .as_ref()
        .expect("runtime context cursor exists");
    let history_prefix_hash = cursor.history_prefix_hash(context.prefix_context_head);
    let url = crate::config::journal_url(
        &prepared.url,
        pending.resolved.config.options.endpoint_url.is_some(),
    );
    let mut payload = json!({"kind":"runtime.step_prepared","ts":now_timestamp()?,"agent":pending.conversation.as_str(),"turn":pending.turn,"request_id":request_id,
        "current_input":context.current_input,
        "connection":prepared.connection_name,"protocol":context.segment.protocol,"model":prepared.model,"url":url,"endpoint_hash":context.segment.endpoint_hash,
        "settings":prepared.settings,"correlation_id":prepared.correlation_id,
        "max_output_tokens":body.get("max_output_tokens").or_else(|| body.get("max_tokens")).or_else(|| body.get("max_completion_tokens")),"temperature":body.get("temperature"),
        "context_window_tokens":route_context_window,
        "input_limit_tokens":input_limit_tokens,"max_request_bytes":pending.session.inner.options.limits.max_request_bytes,"request_bytes":wire.len(),
        "body_hash":body_hash,"prefix_context_head":context.prefix_context_head,"prefix_hash":prefix_hash,"history_prefix_hash":history_prefix_hash,
        "context_prepare_us":context.context_prepare_us,"request_prepare_us":request_prepare_us,"context_events_read":context.events_read,
        "input_skills":context.input_skills});
    // Even a Step with no new admissions confirms which checkpoint results
    // are now visible to file tools, just as replaying its receipt does.
    let images = prepared.body.tool_image_count;
    if images > 0 {
        payload["tool_image_count"] = images.into();
    }
    commit_context(pending, context, payload, Some((request_id, images)))?;
    context.new_segment = false;
    context.prefix_context_head = context.messages.len();
    context.context_prepare_us = 0;
    context.events_read = 0;
    context.input_skills.clear();
    Ok(())
}

fn load_catalog(pending: &TurnState) -> Result<PromptCatalog> {
    let Some(dir) = pending.session.inner.options.prompts_dir.as_deref() else {
        return Ok(crate::prompt::builtin_prompt_catalog());
    };
    PromptCatalog::load_from_dir(dir).map_err(|error| {
        Error::PromptRender(format!(
            "failed to load prompts from {}: {error}",
            dir.display()
        ))
    })
}

async fn initial_segment(
    pending: &mut TurnState,
    catalog: PromptCatalog,
    tools: &[crate::context::ToolSchema],
    behavior: &str,
    resolved: &ResolvedProvider,
    route_selectors: &RouteSelectors,
    current_date: &str,
) -> Result<FrozenSegment> {
    let notes = load_memory_sources(pending).await?;
    let super::helpers::Notes {
        global: global_memory,
        project: project_memory,
        supplied,
        unavailable,
    } = notes;
    let input = ContextInput {
        environment: EnvironmentSource {
            workspace_path: pending.workspace.display().to_string(),
            platform: platform_label().into(),
            current_date: current_date.into(),
        },
        project_instructions: Vec::new(),
        global_memory,
        project_memory,
        history: Vec::new(),
        tools: tools.to_vec(),
        models: Vec::new(),
        runtime_blocks: None,
        enable_memory: true,
        agent_instructions: behavior.into(),
    };
    let agent = crate::context::assembly::agent_prompt_facts(
        Some(resolved),
        pending.session.inner.options.model_adapter.is_none(),
    );
    let (mut assembly, policy_date) = assemble_segment_context(input, &catalog, agent)?;
    if let Some(text) = crate::skill::catalog::render_skill_discovery_hint(tools) {
        assembly
            .prelude_messages
            .push(CanonicalMessage::user_text(text));
        if let (Some(registry), Some(id)) = (&pending.skill_registry, &pending.skill_catalog_id) {
            assembly
                .prelude_messages
                .push(crate::skill::model_catalog::full(registry, id));
        }
    }
    Ok(FrozenSegment {
        id: 0,
        signature: String::new(),
        configuration: 0,
        system_prompt: assembly.system_prompt,
        prelude: assembly.prelude_messages,
        tools: assembly.tools,
        catalog,
        connection: String::new(),
        protocol: String::new(),
        model: String::new(),
        endpoint: String::new(),
        endpoint_hash: String::new(),
        capabilities: resolved.capabilities.clone(),
        route_selectors: route_selectors.clone(),
        behavior: behavior.into(),
        memory: Arc::new(supplied),
        memory_unavailable: unavailable,
        policy_date,
        checkpoint_files: Default::default(),
        checkpoint_files_omitted: false,
        workspace: pending.workspace.to_string_lossy().into_owned(),
    })
}

fn resolved_endpoint_hash(resolved: &ResolvedProvider) -> Result<String> {
    let url = crate::provider::prepare::request_url(resolved)
        .map_err(|failure| Error::InvalidArgument(failure.message))?;
    Ok(crate::config::request_url_hash(&url))
}

// Request limits, reasoning and service tier belong to each prepared Step.
// Only changes to the frozen route, scope or prompt should restart admission.
fn signature(
    pending: &TurnState,
    resolved: &ResolvedProvider,
    route_selectors: &RouteSelectors,
    endpoint_hash: &str,
    tools: &[crate::context::ToolSchema],
) -> Result<String> {
    crate::util::json::fingerprint(&(
        resolved.kind.format(),
        &resolved.connection_name,
        endpoint_hash,
        &resolved.model,
        &resolved.capabilities,
        (
            resolved.output,
            resolved
                .capabilities
                .image_input_support(pending.session.inner.options.model_adapter.is_none()),
        ),
        route_selectors,
        &pending.workspace,
        tools,
    ))
}

fn route_differs(
    segment: &FrozenSegment,
    resolved: &ResolvedProvider,
    selectors: &RouteSelectors,
    endpoint_hash: &str,
) -> bool {
    !segment.matches_native_route(
        &resolved.connection_name,
        resolved.kind.format().as_str(),
        &resolved.model,
        endpoint_hash,
    ) || &segment.route_selectors != selectors
}

fn check_route_snapshot(
    agent: &str,
    segment: &FrozenSegment,
    configured: u64,
    resolved: &ResolvedProvider,
    selectors: &RouteSelectors,
    endpoint_hash: &str,
) -> Result<bool> {
    let capabilities = &segment.capabilities;
    let selectors_changed = &segment.route_selectors != selectors;
    let route_changed = route_differs(segment, resolved, selectors, endpoint_hash);
    let capabilities_changed = capabilities != &resolved.capabilities
        && !input_modality_metadata_changed(capabilities, &resolved.capabilities);
    let media_upgraded = !route_changed && builtin_media_adapter_upgraded(capabilities, resolved);
    let explicit_route_change = configured > segment.configuration && selectors_changed;
    if (route_changed || (capabilities_changed && !media_upgraded)) && !explicit_route_change {
        return Err(Error::MissingProviderConfig(format!(
            "agent '{agent}' has a frozen provider route or capabilities that differ from the active configuration; restore the recorded route/profile, explicitly configure a different connection and model pair with configure_agent, or start a new Session"
        )));
    }
    Ok(route_changed)
}

fn input_modality_metadata_changed(old: &ProviderCapabilities, new: &ProviderCapabilities) -> bool {
    let Some(current) = &new.input_modalities else {
        return false;
    };
    let unchanged_input = match &old.input_modalities {
        Some(previous) => previous.value == current.value,
        None => {
            new.subscription_channel == Some(crate::config::SubscriptionChannel::ChatGpt)
                && current.source == crate::CapabilitySource::ModelList
                && current.value == ["text"]
        }
    };
    unchanged_input
        && (ProviderCapabilities {
            input_modalities: new.input_modalities.clone(),
            ..old.clone()
        }) == *new
}

fn builtin_media_adapter_upgraded(old: &ProviderCapabilities, resolved: &ResolvedProvider) -> bool {
    let new = &resolved.capabilities;
    let adapter = new.media_adapter;
    if old.media_adapter == MediaAdapterSupport::ResponsesImageInput {
        // The catalog may confirm an earlier image probe at the same time as
        // the adapter gains tool images. Only the evidence source may change.
        return resolved.kind == ProviderKind::OpenAiResponses
            && adapter == MediaAdapterSupport::ResponsesImageToolResults
            && old.input_modalities.as_ref().map(|input| &input.value)
                == new.input_modalities.as_ref().map(|input| &input.value)
            && (ProviderCapabilities {
                media_adapter: adapter,
                input_modalities: new.input_modalities.clone(),
                ..old.clone()
            }) == *new;
    }
    if old.media_adapter != MediaAdapterSupport::TextOnly
        || !matches!(
            (resolved.kind, adapter),
            (
                ProviderKind::OpenAiCompatible,
                MediaAdapterSupport::ChatCompletionsImageParts
            ) | (
                ProviderKind::Anthropic,
                MediaAdapterSupport::AnthropicMessagesImageBlocks
            ) | (
                ProviderKind::OpenAiResponses,
                MediaAdapterSupport::ResponsesImageInput
                    | MediaAdapterSupport::ResponsesImageToolResults
            )
        )
    {
        return false;
    }
    let other_modalities = |capabilities: &ProviderCapabilities| {
        capabilities.input_modalities.as_ref().map_or_else(
            || vec!["text".to_owned()],
            |input| {
                input
                    .value
                    .iter()
                    .filter(|value| *value != "image")
                    .cloned()
                    .collect()
            },
        )
    };
    // An image-only encoder upgrade is not a route change. Other effective
    // capabilities still have to match so the successor can retain history.
    other_modalities(old) == other_modalities(new)
        && (ProviderCapabilities {
            media_adapter: adapter,
            input_modalities: new.input_modalities.clone(),
            ..old.clone()
        }) == *new
}

fn append_dynamic(
    pending: &TurnState,
    messages: &mut Vec<AdmittedMessage>,
    catalog: &PromptCatalog,
    date_message: Option<&CanonicalMessage>,
    frozen_head: usize,
) -> Result<()> {
    let admitted_at = messages
        .iter()
        .rev()
        .find(|message| message.turn == pending.turn && message.origin.is_input())
        .map_or(0, |message| message.admitted_at);
    if let Some(date_message) = date_message {
        insert_runtime_notice(
            messages,
            pending.turn,
            date_message,
            MessageOrigin::Runtime,
            frozen_head,
            admitted_at,
        );
    }
    if let Some(facts) = pending.session.work_timing(pending.conversation.as_str())? {
        let text = catalog.render(
            "blocks/system-notice.md",
            minijinja::context! {
                notice_body => format!("Work timing at this request (milliseconds): {facts}")
            },
        )?;
        let index = messages
            .iter()
            .rposition(|entry| entry.turn == pending.turn && entry.origin.is_input())
            .map(|index| admission::before_input(messages, index))
            .filter(|index| *index >= frozen_head)
            .unwrap_or(messages.len());
        let evidence_at = messages
            .last()
            .map_or(admitted_at, |entry| entry.admitted_at);
        messages.insert(
            index,
            AdmittedMessage {
                instructions: None,
                turn: pending.turn,
                origin: MessageOrigin::Runtime,
                message: CanonicalMessage::user_text(text),
                admitted_at: evidence_at,
            },
        );
    }
    Ok(())
}

fn append_permission_mode(
    pending: &TurnState,
    messages: &mut Vec<AdmittedMessage>,
    tools: &[crate::context::ToolSchema],
    catalog: &PromptCatalog,
    frozen_head: usize,
) -> Result<()> {
    use crate::permission::PermissionMode;

    let permission_mode = pending.session.permission_mode();
    let client_handles_approvals = permission_mode == PermissionMode::Ask
        && pending.session.inner.options.client_handles_approvals;
    let mode = match permission_mode {
        PermissionMode::Full => "Full",
        PermissionMode::Ask if client_handles_approvals => "Client-managed",
        PermissionMode::Ask => "Ask",
        PermissionMode::ReadOnly => "Read-only",
    };
    let tools: Vec<_> = tools.iter().map(|tool| tool.name.as_str()).collect();
    let text = catalog.renderer().render("runtime/permission-mode.md", minijinja::context! {
        step => minijinja::context! { permission_mode => minijinja::value::Serde(permission_mode) },
        host => minijinja::context! { client_handles_approvals },
        tools => minijinja::value::Serde(&tools),
        mode,
    })?;
    append_changed_notice(
        messages,
        pending.turn,
        &CanonicalMessage::user_text(text),
        MessageOrigin::PermissionMode,
        frozen_head,
    );
    Ok(())
}

fn prepare_tool_directory(
    pending: &TurnState,
    cursor: &ContextCursor,
    messages: &mut Vec<AdmittedMessage>,
    frozen_head: usize,
    rebuild: bool,
) -> Result<Option<Arc<ConfirmedCatalog>>> {
    let visible = cursor.tool_directory();
    // Reopening can narrow the callable MCP registry to unchanged bindings.
    // Keep that restriction in search and dispatch. This Turn already advertised
    // its directory, even if the last directory message predates the Turn.
    if cursor.confirmed_turn == Some(pending.turn) {
        if rebuild && let Some((directory, _)) = visible {
            append_changed_notice(
                messages,
                pending.turn,
                directory,
                MessageOrigin::ToolDirectory,
                frozen_head,
            );
        }
        return Ok(cursor.confirmed_tools.clone());
    }
    // A restored prefix may need an already announced directory, or already
    // contain a revision to which the live catalog has just returned.
    let empty;
    let directory = match &pending.resolved.directory {
        Some(directory) => directory,
        None if cursor.confirmed_tools.is_some() => {
            empty = CanonicalMessage::user_text(r#"{"deferred_tools":{}}"#);
            &empty
        }
        None => return Ok(None),
    };
    let matching = visible.filter(|(message, _)| *message == directory);
    let inserted = (rebuild || matching.is_none()).then(|| {
        append_changed_notice(
            messages,
            pending.turn,
            directory,
            MessageOrigin::ToolDirectory,
            frozen_head,
        )
    });
    let id = match matching {
        Some((_, id)) => Cow::Borrowed(id),
        None => Cow::Owned(crate::util::json::fingerprint(directory)?),
    };
    if let Some(previous) = &cursor.confirmed_tools
        && previous.id == id.as_ref()
    {
        return Ok(Some(Arc::clone(previous)));
    }
    let admitted_at = inserted.unwrap_or_else(|| {
        admission::input_admissions(
            &messages[frozen_head..],
            pending.turn,
            pending.resume_input_turn,
        )
        .next()
        .map_or(pending.turn, |entry| entry.admitted_at)
    });
    Ok(Some(Arc::new(ConfirmedCatalog {
        id: id.into_owned(),
        admitted_at,
    })))
}

// Use the journal origin rather than matching configurable text or external descriptions.
fn append_changed_notice(
    messages: &mut Vec<AdmittedMessage>,
    turn: u64,
    message: &CanonicalMessage,
    origin: MessageOrigin,
    frozen_head: usize,
) -> u64 {
    let last = messages.iter().rposition(|entry| entry.origin == origin);
    if let Some(i) = last
        && messages[i].message == *message
    {
        return messages[i].admitted_at;
    }
    // A new route can unfreeze the entire Turn. Its current facts must still
    // follow later Steps in that Turn which superseded the initial settings.
    let start = frozen_head.max(last.map_or(0, |i| i + 1));
    let tail = messages.last().map_or(0, |entry| entry.admitted_at);
    let index = insert_runtime_notice(messages, turn, message, origin, start, tail);
    messages[index].admitted_at
}

fn insert_runtime_notice(
    messages: &mut Vec<AdmittedMessage>,
    turn: u64,
    message: &CanonicalMessage,
    origin: MessageOrigin,
    frozen_head: usize,
    admitted_at: u64,
) -> usize {
    let insertion_index = messages
        .iter()
        .enumerate()
        .skip(frozen_head)
        .find(|(_, entry)| entry.turn == turn && entry.origin.is_input())
        .map(|(index, _)| admission::before_input(messages, index))
        .filter(|index| *index >= frozen_head)
        .unwrap_or(messages.len());
    // Rewinding a later member of a batch must preserve earlier inputs and
    // every notice that already preceded them in the submitted request.
    let admitted_at = messages
        .get(insertion_index)
        .map_or(admitted_at, |m| m.admitted_at);
    messages.insert(
        insertion_index,
        AdmittedMessage {
            instructions: None,
            turn,
            origin,
            message: message.clone(),
            admitted_at,
        },
    );
    insertion_index
}

fn segment_prefix_hash(segment: &FrozenSegment) -> Result<String> {
    crate::util::json::fingerprint(&(&segment.system_prompt, &segment.tools, &segment.prelude))
}

fn micros(started: Instant) -> u64 {
    started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
}
#[cfg(test)]
#[path = "frozen/date_tests.rs"]
mod date_tests;
#[cfg(test)]
#[path = "frozen/resume_tests.rs"]
mod resume_tests;
#[cfg(test)]
pub(super) fn snapshot_fixture() -> (FrozenSegment, ResolvedProvider, RouteSelectors) {
    let resolved = ResolvedProvider::default();
    let selectors = RouteSelectors {
        connection: Some("default".into()),
        model: Some("test-model".into()),
    };
    let segment = FrozenSegment {
        memory: Default::default(),
        memory_unavailable: Vec::new(),
        id: 1,
        signature: "fixture".into(),
        configuration: 5,
        system_prompt: String::new(),
        prelude: Vec::new(),
        tools: Vec::new(),
        catalog: crate::prompt::builtin_prompt_catalog(),
        connection: resolved.connection_name.clone(),
        protocol: resolved.kind.format().as_str().into(),
        model: resolved.model.clone(),
        endpoint: resolved.base_url.clone(),
        endpoint_hash: resolved_endpoint_hash(&resolved).unwrap(),
        capabilities: resolved.capabilities.clone(),
        route_selectors: selectors.clone(),
        behavior: String::new(),
        policy_date: None,
        checkpoint_files: Default::default(),
        checkpoint_files_omitted: false,
        workspace: String::new(),
    };
    (segment, resolved, selectors)
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use crate::config::ProviderProfile;
    use crate::provider::types::ProviderKind;

    fn check(
        segment: &FrozenSegment,
        configured: u64,
        resolved: &ResolvedProvider,
        selectors: &RouteSelectors,
    ) -> Result<bool> {
        check_route_snapshot(
            "main",
            segment,
            configured,
            resolved,
            selectors,
            &resolved_endpoint_hash(resolved)?,
        )
    }

    #[test]
    fn new_openrouter_gemini_segments_keep_output_and_memory_selectors_flat() {
        let (mut frozen, mut route, _) = snapshot_fixture();
        let registry = super::super::runtime_tools::definitions();
        frozen.tools = crate::tool::to_tool_schemas(&registry);
        let frozen_bytes = serde_json::to_vec(&frozen.tools).unwrap();
        let original_prefix = segment_prefix_hash(&frozen).unwrap();

        route.model = "google/gemini-4-neon".into();
        let mut declarations = frozen.tools.clone();
        adapt_new_segment_tools(&route, &mut declarations);
        assert_eq!(
            frozen.tools, declarations,
            "other gateways keep their schemas"
        );

        route.base_url = "https://openrouter.ai/api/v1".into();
        adapt_new_segment_tools(&route, &mut declarations);
        assert!(declarations.iter().any(|tool| tool.name == "update_memory"));
        for (before, after) in frozen.tools.iter().zip(&declarations) {
            assert_eq!(before.name, after.name);
            if matches!(
                before.name.as_str(),
                "read_output" | "search_output" | "save_value" | "update_memory"
            ) {
                let mut expected = before.input_schema.clone();
                assert!(expected.as_object_mut().unwrap().remove("oneOf").is_some());
                assert_eq!(expected, after.input_schema);
            } else {
                assert_eq!(before, after);
            }
        }
        assert_eq!(frozen_bytes, serde_json::to_vec(&frozen.tools).unwrap());
        assert_eq!(original_prefix, segment_prefix_hash(&frozen).unwrap());
    }

    #[test]
    fn capability_drift_requires_a_changed_route_selector() {
        let (segment, mut resolved, selectors) = snapshot_fixture();
        resolved.capabilities.profile = ProviderProfile::Anthropic;
        let error = check(&segment, 6, &resolved, &selectors)
            .unwrap_err()
            .to_string();
        assert!(error.contains("restore the recorded route/profile"));
    }

    #[test]
    fn responses_may_enable_user_images_without_changing_a_frozen_route() {
        let (mut segment, mut route, selectors) = snapshot_fixture();
        route.kind = ProviderKind::OpenAiResponses;
        segment.protocol = route.kind.format().as_str().into();
        segment.endpoint_hash = resolved_endpoint_hash(&route).unwrap();
        route.capabilities.media_adapter = MediaAdapterSupport::ResponsesImageInput;
        route.capabilities.input_modalities = Some(crate::DeclaredCapability {
            value: vec!["text".into(), "image".into()],
            source: crate::CapabilitySource::ImageProbe,
        });
        assert!(!check(&segment, 5, &route, &selectors).unwrap());

        let modalities = route.capabilities.input_modalities.as_mut().unwrap();
        modalities.value.push("audio".into());
        assert!(check(&segment, 5, &route, &selectors).is_err());
        route
            .capabilities
            .input_modalities
            .as_mut()
            .unwrap()
            .value
            .pop();
        route.options.endpoint_url = Some("https://another.example.test/responses".into());
        assert!(check(&segment, 5, &route, &selectors).is_err());
    }

    #[test]
    fn adding_tool_images_to_a_frozen_responses_route_preserves_the_session() {
        let (mut segment, mut route, selectors) = snapshot_fixture();
        route.kind = ProviderKind::OpenAiResponses;
        segment.protocol = route.kind.format().as_str().into();
        segment.endpoint_hash = resolved_endpoint_hash(&route).unwrap();
        segment.capabilities.media_adapter = MediaAdapterSupport::ResponsesImageInput;
        route.capabilities.media_adapter = MediaAdapterSupport::ResponsesImageToolResults;
        segment.capabilities.subscription_channel =
            Some(crate::config::SubscriptionChannel::ChatGpt);
        route.capabilities.subscription_channel = segment.capabilities.subscription_channel;
        segment.capabilities.input_modalities = Some(crate::DeclaredCapability {
            value: vec!["text".into(), "image".into()],
            source: crate::CapabilitySource::ImageProbe,
        });
        route.capabilities.input_modalities = segment.capabilities.input_modalities.clone();
        assert!(!check(&segment, 5, &route, &selectors).unwrap());

        route.capabilities.input_modalities.as_mut().unwrap().source =
            crate::CapabilitySource::ModelList;
        assert!(!check(&segment, 5, &route, &selectors).unwrap());

        route
            .capabilities
            .input_modalities
            .as_mut()
            .unwrap()
            .value
            .push("audio".into());
        assert!(check(&segment, 5, &route, &selectors).is_err());
        route
            .capabilities
            .input_modalities
            .as_mut()
            .unwrap()
            .value
            .pop();
        route.options.endpoint_url = Some("https://other.example.test/responses".into());
        assert!(check(&segment, 5, &route, &selectors).is_err());
        route.options.endpoint_url = None;
        route.capabilities.tool_calls = Some(false);
        assert!(check(&segment, 5, &route, &selectors).is_err());
    }

    #[test]
    fn same_image_modalities_do_not_invalidate_a_route_when_provenance_changes() {
        let (mut segment, mut route, selectors) = snapshot_fixture();
        route.capabilities.media_adapter = MediaAdapterSupport::ResponsesImageInput;
        route.capabilities.input_modalities = Some(crate::DeclaredCapability {
            value: vec!["text".into(), "image".into()],
            source: crate::CapabilitySource::ImageProbe,
        });
        segment.capabilities = route.capabilities.clone();
        route.capabilities.input_modalities.as_mut().unwrap().source =
            crate::CapabilitySource::ModelList;
        assert!(!check(&segment, 5, &route, &selectors).unwrap());
        route.capabilities.tool_calls = Some(false);
        assert!(check(&segment, 5, &route, &selectors).is_err());
    }

    #[test]
    fn subscription_catalog_can_confirm_text_only_on_a_frozen_route() {
        let (mut segment, mut route, selectors) = snapshot_fixture();
        route.kind = ProviderKind::OpenAiResponses;
        segment.protocol = route.kind.format().as_str().into();
        segment.endpoint_hash = resolved_endpoint_hash(&route).unwrap();
        route.capabilities.subscription_channel = Some(crate::config::SubscriptionChannel::ChatGpt);
        route.capabilities.input_modalities = None;
        segment.capabilities = route.capabilities.clone();
        route.capabilities.input_modalities = Some(crate::DeclaredCapability {
            value: vec!["text".into()],
            source: crate::CapabilitySource::ModelList,
        });
        assert!(!check(&segment, 5, &route, &selectors).unwrap());

        route.capabilities.tool_calls = Some(false);
        assert!(check(&segment, 5, &route, &selectors).is_err());
    }

    #[test]
    fn builtin_image_encoders_upgrade_without_a_route_change() {
        for (kind, adapter) in [
            (
                ProviderKind::OpenAiCompatible,
                MediaAdapterSupport::ChatCompletionsImageParts,
            ),
            (
                ProviderKind::Anthropic,
                MediaAdapterSupport::AnthropicMessagesImageBlocks,
            ),
        ] {
            let (mut segment, mut route, selectors) = snapshot_fixture();
            route.kind = kind;
            route.options.endpoint_url = Some("https://example.test/v2/generate".into());
            segment.protocol = kind.format().as_str().into();
            segment.endpoint_hash = resolved_endpoint_hash(&route).unwrap();
            route.capabilities.media_adapter = adapter;
            assert!(!check(&segment, 5, &route, &selectors).unwrap());

            route.capabilities.tool_calls = Some(false);
            assert!(check(&segment, 5, &route, &selectors).is_err());
            route.capabilities.tool_calls = None;
            route.options.endpoint_url = Some("https://example.test/v2/other".into());
            assert!(check(&segment, 5, &route, &selectors).is_err());
            route.options.endpoint_url = None;
            assert!(check(&segment, 5, &route, &selectors).is_err());
            route.options.endpoint_url = Some("https://example.test/v2/generate".into());
            route.base_url = "https://unused.example.test".into();
            assert!(!check(&segment, 5, &route, &selectors).unwrap());

            segment.capabilities = route.capabilities.clone();
            route.capabilities.media_adapter = MediaAdapterSupport::TextOnly;
            assert!(check(&segment, 5, &route, &selectors).is_err());
        }
    }

    #[test]
    fn a_new_configured_route_selector_authorizes_projection() {
        let (segment, mut resolved, _) = snapshot_fixture();
        resolved.connection_name = "native".into();
        resolved.kind = ProviderKind::Anthropic;
        resolved.capabilities.profile = ProviderProfile::Anthropic;
        let selectors = RouteSelectors {
            connection: Some("native".into()),
            model: Some("test-model".into()),
        };
        assert!(check(&segment, segment.configuration + 1, &resolved, &selectors).unwrap());
    }

    #[test]
    fn a_configured_boundary_without_route_change_does_not_authorize_drift() {
        let (segment, mut resolved, selectors) = snapshot_fixture();
        resolved.capabilities.profile = ProviderProfile::Anthropic;
        let error = check(&segment, 6, &resolved, &selectors)
            .unwrap_err()
            .to_string();
        assert!(error.contains("configure_agent"));
    }

    #[test]
    fn provider_route_snapshot_requires_capabilities_and_endpoint_hash() {
        let value = serde_json::json!({
            "signature":"fixture", "configuration":0, "system_prompt":"",
            "prelude":[], "tools":[], "catalog":crate::prompt::builtin_prompt_catalog(),
            "connection":"fixture", "protocol":"openai-chat", "model":"fixture", "endpoint":"https://example.test",
            "endpoint_hash":crate::config::request_url_hash("https://example.test/chat/completions"),
            "capabilities":ProviderCapabilities::default(), "route_selectors":{}, "behavior":"",
            "workspace":"", "memory":[], "memory_unavailable":[],
            "checkpoint_files": CheckpointFileChanges::default(), "checkpoint_files_omitted":false,
        });
        assert!(serde_json::from_value::<FrozenSegment>(value.clone()).is_ok());
        for field in ["capabilities", "endpoint_hash"] {
            let mut missing = value.clone();
            missing.as_object_mut().unwrap().remove(field);
            assert!(serde_json::from_value::<FrozenSegment>(missing).is_err());
        }
    }
}
