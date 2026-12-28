mod agents;
pub(super) mod jobs;
mod media;
mod memory;
pub(crate) mod output;
pub(crate) mod values;

use std::path::Path;

use serde::Deserialize;

use crate::context::ToolSchema;
use crate::event::EventPayload;
use crate::permission::{ActionAuthorization, DispatchAccess, ToolAuthorization, authorize_action};
use crate::session::runtime::{AskUser, JobControl};
use crate::tool::builtin::common::{changed_workspace_target, prepare_file_target};
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Error, Result};

use super::helpers::{
    append_permission_decision, append_permission_request, is_skill_tool, now_timestamp,
    permission_candidate,
};
use super::job_slots::ForegroundJob;
use super::run::find_tool_definition;
use super::tool_exec::{append_tool_result, execute_skill};
use super::types::{
    PermissionRequest, QueuedToolCall, ToolCall, ToolKind, ToolPreparation, TurnState, UiEvent,
    WorkspaceAccess,
};

pub(super) async fn advance(
    pending: &mut TurnState,
    mut queued: QueuedToolCall,
    batch: &mut super::batch::ToolBatch,
    grant: Option<&PermissionRequest>,
) -> Result<()> {
    if grant.is_some() && queued.preparation.is_none() {
        return Err(Error::InvalidEventStream(
            "pending action has no durable prepared arguments".into(),
        ));
    }
    let Some(definition) = find_tool_definition(pending, &queued.tool_call.name).cloned() else {
        if grant.is_some() {
            return deny(
                pending,
                queued,
                "active_policy",
                "the tool is no longer available to this Agent",
            );
        }
        let name = &queued.tool_call.name;
        let mut message = format!("unknown tool: {name}");
        if let Some(hint) = super::run_js::method_hint(pending, name)
            .or_else(|| super::discovery::name_hint(&pending.resolved.registry, name))
        {
            message.push_str(". ");
            message.push_str(&hint);
        }
        let result = ToolResultEnvelope::error("unknown tool", message);
        return finish_inline(pending, queued, result);
    };
    if definition.name == "call_tool"
        || queued.wrapped != super::discovery::deferred(&pending.session, &definition.name)
    {
        let result = ToolResultEnvelope::error(
            "invalid call route",
            "Call declared tools directly. For deferred tools use call_tool with an exact name and an arguments object from tool_search.",
        );
        return finish_inline(pending, queued, result);
    }
    let digest =
        super::discovery::fingerprint(&pending.session, &pending.resolved.registry, &definition)?;
    if queued.reviewed_definition.as_ref() != Some(&digest)
        || pending
            .session
            .inner
            .tool_adapters
            .get(&definition.name)
            .is_some_and(|registered| !super::adapters::binding_matches(registered))
    {
        return deny(
            pending,
            queued,
            "active_policy",
            "tool definition changed after batch submission",
        );
    }
    if !pending
        .session
        .can_run_during_job_review(&definition.name, definition.read_only)
        && let Some(job_id) = pending
            .session
            .job_needing_review(pending.conversation.as_str())?
    {
        return finish_inline(pending, queued, job_review_blocked(&job_id));
    }
    if let Some(prepared) = &queued.preparation {
        if let Some(reason) = preparation_rejection(
            prepared,
            &queued.tool_call,
            &pending.input_source,
            &pending.workspace,
        ) {
            return deny(pending, queued, "active_policy", reason);
        }
    } else {
        let prepared = match prepare(pending, &mut queued, &definition).await {
            Ok(prepared) => prepared,
            Err(error @ Error::ExecutionNotActive(_)) => return Err(error),
            Err(error) => {
                return finish_inline(
                    pending,
                    queued,
                    ToolResultEnvelope::error("tool preparation failed", error.to_string()),
                );
            }
        };
        // A failed journal barrier must stop the batch before authorization.
        record_preparation(pending, &queued.tool_call, &prepared)?;
        queued.preparation = Some(prepared);
    }
    let action = prepared_authorization(pending, &queued, &definition);
    if grant.is_some_and(|approved| approved.binding != action.binding) {
        return deny(
            pending,
            queued,
            "active_policy",
            "the approved destination has changed",
        );
    }
    let decision = match authorize_prepared(pending, &definition, &action) {
        Ok(decision) => decision,
        Err(error) => {
            return finish_inline(
                pending,
                queued,
                ToolResultEnvelope::error(
                    "host authorization failed; action was not dispatched",
                    error.to_string(),
                ),
            );
        }
    };
    // A grant is valid only for its prepared arguments, original source and
    // current policy. A fresh check failure follows the same path on resume.
    let decision = if let Some(approved) = grant {
        if let Some(reason) = decision.rejection_after_approval(&approved.source) {
            return deny(pending, queued, "active_policy", reason);
        }
        ActionAuthorization::Allow
    } else {
        decision
    };
    match decision {
        ActionAuthorization::Defer { source } => {
            // Remember this decision while any peers finish. The Session only
            // exposes the request after we have released every foreground slot.
            let request = PermissionRequest {
                id: PermissionRequest::tool_request_id(
                    pending.conversation.as_str(),
                    pending.turn,
                    &queued.tool_call.id,
                ),
                conversation: pending.conversation.clone(),
                turn: pending.turn,
                tool_call_id: queued.tool_call.id.clone(),
                tool: queued.tool_call.name.clone(),
                binding: action.binding,
                risk: definition.risk,
                summary: queued.display_summary.clone(),
                candidate: permission_candidate(&action.tool.name, &action.args),
                source: source.into(),
                workspace: Some(action.workspace),
                arguments: Some(action.args),
            };
            append_permission_request(pending, &request)?;
            queued.approval = Some(Box::new(request));
            batch.queue.push_front(queued);
            Ok(())
        }
        ActionAuthorization::Deny { source, reason } => deny(pending, queued, source, reason),
        ActionAuthorization::Allow => {
            if pending
                .session
                .inner
                .tool_adapters
                .get(&definition.name)
                .is_some_and(|registered| !super::adapters::binding_matches(registered))
            {
                return deny(
                    pending,
                    queued,
                    "active_policy",
                    "the tool changed during authorization",
                );
            }
            append_permission_decision(pending, &queued.tool_call, "host", None)?;
            let access = if definition.name == "run_js" || definition.read_only {
                // A script authorizes each operation separately.
                DispatchAccess::Read
            } else if grant.is_some() {
                DispatchAccess::ApprovedWrite
            } else {
                DispatchAccess::Write
            };
            dispatch(pending, queued, batch, action, access).await
        }
    }
}

pub(super) fn job_review_blocked(job_id: &str) -> ToolResultEnvelope {
    ToolResultEnvelope::blocked(
        format!("job '{job_id}' cleanup needs review"),
        "Inspect the Job and ask the user to review it before dispatching another action.",
    )
}

async fn dispatch(
    pending: &mut TurnState,
    mut queued: QueuedToolCall,
    batch: &mut super::batch::ToolBatch,
    action: ToolAuthorization,
    access: DispatchAccess,
) -> Result<()> {
    use super::slots::RetainedOutputSpec;
    enum Target<'a> {
        Inline,
        Question(AskUser, String),
        Adapter(&'a crate::adapter::RegisteredTool, RetainedOutputSpec),
        Control(JobControl),
        Command(RetainedOutputSpec),
        Script,
        Image,
        Fetch(RetainedOutputSpec),
        Workspace(Vec<crate::event::StoredEvent>),
    }

    let call = &queued.tool_call;
    let name = call.name.as_str();
    let session = pending.session.clone();
    let limits = &session.inner.options.limits;
    let agent = pending.conversation.as_str();
    let active = batch.slots.len();
    if active >= limits.max_tools_per_agent
        || matches!(name, "run_command" | "run_js")
            && active + session.active_jobs(agent) >= limits.max_tools_per_agent
    {
        return finish_inline(
            pending,
            queued,
            ToolResultEnvelope::blocked("tool capacity reached", "the action was not dispatched"),
        );
    }

    // A resumed Skill call needs the admissions from earlier Steps.
    if pending.context_cursor.is_none()
        && (is_skill_tool(name) || crate::tool::dispatch::uses_prior_events(name))
    {
        let mut cursor = Box::new(crate::context::runtime::ContextCursor::default());
        cursor.refresh(&pending.events_path, agent, limits.context_replay_bytes())?;
        pending.context_cursor = Some(cursor);
    }

    // Reserve resources before recording dispatch. No adapter or tool can
    // observe the action until the Session has admitted it under the lock.
    let target = if name == "ask_user" {
        match prepare_question(pending, call) {
            Ok((args, guidance)) => Ok(Target::Question(args, guidance)),
            Err(error) => {
                return finish_inline(
                    pending,
                    queued,
                    ToolResultEnvelope::error("question preparation failed", error.to_string()),
                );
            }
        }
    } else if is_skill_tool(name) || is_inline(name) {
        Ok(Target::Inline)
    } else if let Some(registered) = session.inner.tool_adapters.get(name) {
        output_spec(pending, &call.id).map(|output| Target::Adapter(registered, output))
    } else if let Some(control) = JobControl::for_tool(name) {
        Ok(Target::Control(control))
    } else {
        match name {
            "run_command" => output_spec(pending, &call.id).map(Target::Command),
            "run_js" => Ok(Target::Script),
            "view_image" => Ok(Target::Image),
            "fetch_url" => output_spec(pending, &call.id).map(Target::Fetch),
            name if name == "query_session" || crate::tool::dispatch::is_workspace_file(name) => {
                let prior = if crate::tool::dispatch::uses_prior_events(name) {
                    session.read_workspace_events(
                        agent,
                        pending
                            .context_cursor
                            .as_deref()
                            .expect("file tools load the active context"),
                    )?
                } else {
                    Vec::new()
                };
                Ok(Target::Workspace(prior))
            }
            _ => {
                let result =
                    ToolResultEnvelope::error("unknown tool", format!("unknown tool: {name}"));
                return finish_inline(pending, queued, result);
            }
        }
    };
    let target = match target {
        Ok(target) => target,
        Err(error) => return output_admission_failed(pending, queued, error),
    };
    if let Some(result) =
        changed_workspace_target(name, &call.args, &pending.workspace, &pending.kuku_home)
    {
        return finish_inline(pending, queued, result);
    }
    match session.mark_tool_dispatch(
        agent,
        pending.execution,
        pending.turn,
        &call.id,
        name,
        access,
    ) {
        Ok(true) => {}
        Ok(false) => {
            pending.record_tool_denied();
            return finish_inline(pending, queued, denied_result(DispatchAccess::REVOKED));
        }
        Err(Error::JobCleanupReviewRequired(job_id)) => {
            return finish_inline(pending, queued, job_review_blocked(&job_id));
        }
        Err(error) => return Err(error),
    }

    let tx = &batch.slot_event_tx;
    let slot = match target {
        Target::Inline | Target::Question(..) => {
            start_inline(pending, &mut queued);
            let result = if let Target::Question(args, guidance) = target {
                session.request_question(
                    pending.conversation.as_str(),
                    pending.execution,
                    pending.turn,
                    &queued.tool_call.id,
                    args,
                    guidance.trim(),
                )
            } else {
                Box::pin(execute_inline(pending, &queued.tool_call)).await
            }
            .unwrap_or_else(|error| {
                ToolResultEnvelope::error("session operation failed", error.to_string())
            });
            return record_inline_result(pending, &queued, result);
        }
        Target::Adapter(registered, output) => super::adapters::spawn_tool(
            registered.clone(),
            action,
            output,
            limits.clone(),
            session.workspace_execution_host(),
            tx.clone(),
        ),
        Target::Control(control) => {
            super::slots::spawn_job_control(session, pending, &queued, control, tx.clone())
        }
        Target::Command(output) => super::slots::spawn_command_slot(
            pending,
            &queued,
            tx.clone(),
            output,
            session.workspace_execution_host(),
        ),
        Target::Script => super::run_js::spawn(
            pending,
            &queued,
            ForegroundJob::start(pending, &queued, None),
        ),
        Target::Image => media::spawn(session, pending, &queued, tx.clone()),
        Target::Fetch(output) => super::slots::spawn_fetch_slot(
            pending,
            &queued,
            tx.clone(),
            output,
            session.workspace_execution_host(),
        ),
        Target::Workspace(prior_events) => super::slots::spawn_workspace_slot(
            &queued,
            tx.clone(),
            super::slots::WorkspaceSlot {
                conversation: pending.conversation.clone(),
                workspace: pending.workspace.clone(),
                events_path: pending.events_path.clone(),
                prior_events,
                capacity: session.workspace_execution_host(),
                limits: limits.clone(),
                io_observer: Some(tool_io_observer(pending, &call.id)),
            },
        ),
    };
    pending.record_tool_call(&queued.tool_call.name);
    let event = UiEvent::ToolStart {
        id: queued.tool_call.id,
        tool: queued.tool_call.name,
        summary: queued.display_summary,
        kind: slot.kind.clone(),
    };
    batch.slots.insert(slot.tool_call_id.clone(), slot);
    pending.publish(event);
    Ok(())
}

pub(super) fn workspace_access(pending: &TurnState, name: &str) -> WorkspaceAccess {
    pending.session.inner.tool_adapters.get(name).map_or_else(
        || super::slots::workspace_access(name),
        |tool| super::adapters::workspace_access(tool.spec.access),
    )
}

fn is_inline(name: &str) -> bool {
    matches!(
        name,
        "tool_search"
            | "delegate"
            | "send_message"
            | "list_agents"
            | "list_models"
            | "update_memory"
            | "read_output"
            | "search_output"
            | "save_value"
            | "list_values"
            | "list_jobs"
    )
}

pub(super) fn deny(
    pending: &mut TurnState,
    queued: QueuedToolCall,
    source: &str,
    reason: &str,
) -> Result<()> {
    append_permission_decision(pending, &queued.tool_call, source, Some(reason))?;
    pending.record_tool_denied();
    finish_inline(pending, queued, denied_result(reason))
}

fn denied_result(reason: &str) -> ToolResultEnvelope {
    ToolResultEnvelope::blocked(reason, format!("The action was not dispatched. {reason}."))
}

fn action_workspace<'a>(workspace: &'a Path, call: &'a ToolCall) -> &'a Path {
    if call.name == "run_command"
        && let Some(cwd) = call.args["cwd"].as_str()
    {
        return Path::new(cwd);
    }
    workspace
}

fn prepared_authorization(
    pending: &TurnState,
    queued: &QueuedToolCall,
    definition: &ToolDefinition,
) -> ToolAuthorization {
    ToolAuthorization {
        session_id: pending.session_id.clone(),
        agent: pending.conversation.as_str().into(),
        source: pending.input_source.clone(),
        tool_call_id: queued.tool_call.id.clone(),
        tool: schema(definition),
        binding: pending
            .session
            .inner
            .tool_adapters
            .get(&definition.name)
            .and_then(|registered| registered.spec.binding.clone()),
        args: queued.tool_call.args.clone(),
        workspace: action_workspace(&pending.workspace, &queued.tool_call).to_owned(),
    }
}

fn authorize_prepared(
    pending: &TurnState,
    definition: &ToolDefinition,
    action: &ToolAuthorization,
) -> Result<ActionAuthorization> {
    let mode = pending.session.permission_mode();
    let authority = pending.session.inner.options.authorizer.as_ref();
    let delegates_authorization = definition.name == "run_js";
    authorize_action(
        mode,
        definition.read_only || delegates_authorization,
        authority,
        action,
    )
}

fn preparation_rejection(
    prepared: &ToolPreparation,
    call: &ToolCall,
    source: &crate::InputSource,
    workspace: &Path,
) -> Option<&'static str> {
    if prepared.args != call.args {
        return Some("pending action no longer matches its prepared arguments");
    }
    if &prepared.source != source {
        return Some("input source changed after preparation");
    }
    if prepared.workspace != action_workspace(workspace, call) {
        return Some("workspace changed after preparation");
    }
    if call.name == "run_command"
        && (call.args["cwd"].as_str().is_none()
            || crate::tool::builtin::run_command::changed_command_directory(&call.args).is_some())
    {
        return Some("command directory changed after preparation");
    }
    None
}

fn output_spec(pending: &TurnState, id: &str) -> Result<super::slots::RetainedOutputSpec> {
    use crate::tool::builtin::run_command::ModelOutputAccess;

    let access = match (
        find_tool_definition(pending, "read_output"),
        find_tool_definition(pending, "run_js"),
    ) {
        (Some(_), Some(_)) => ModelOutputAccess::Script {
            search: find_tool_definition(pending, "search_output").is_some(),
        },
        (Some(_), None) => ModelOutputAccess::Read,
        (None, _) => ModelOutputAccess::Unavailable,
    };
    super::adapters::reserve_output(
        &pending.session,
        pending.conversation.as_str(),
        pending.turn,
        id,
        access,
    )
}

fn output_admission_failed(
    pending: &mut TurnState,
    queued: QueuedToolCall,
    error: Error,
) -> Result<()> {
    finish_inline(
        pending,
        queued,
        ToolResultEnvelope::error(
            "output reservation failed before dispatch",
            error.to_string(),
        ),
    )
}

pub(crate) fn supported(
    config: &crate::provider::types::ResolvedProvider,
    builtin_adapter: bool,
    name: &str,
) -> bool {
    name != "view_image"
        || (config.capabilities.tool_calls != Some(false)
            && config.capabilities.media_adapter.supports_tool_images()
            && config.capabilities.image_input_support(builtin_adapter)
                == crate::config::ImageInputSupport::Supported)
}

pub(crate) fn definitions() -> Vec<ToolDefinition> {
    let read_output = output::definition();
    vec![
        crate::tool::run_js::definition(),
        crate::tool::builtin::view_image_definition(),
        crate::tool::builtin::run_command::output::search::definition(&read_output),
        read_output,
        values::save_definition(),
        values::list_definition(),
        jobs::list_definition(),
        jobs::wait_definition(),
        jobs::cancel_definition(),
        definition(
            "ask_user",
            include_str!("../../prompts/tools/ask-user.md"),
            serde_json::json!({
                "type":"object",
                "properties":{
                    "question":{"type":"string","minLength":1},
                    "options":{"type":"array","items":{"type":"string","minLength":1},"minItems":1,"maxItems":4},
                    "if_unanswered":{"type":"string","enum":["wait","use_first","skip"]}
                },
                "required":["question","options","if_unanswered"],
                "additionalProperties":false
            }),
        ),
        memory::definition(),
        agents::delegate_definition(),
        agents::message_definition(),
        agents::list_definition(),
    ]
}

fn prepare_question(pending: &TurnState, call: &ToolCall) -> Result<(AskUser, String)> {
    let args = AskUser::deserialize(&call.args)
        .map_err(|error| Error::InvalidArgument(format!("invalid ask_user arguments: {error}")))?;
    // A resumed question needs only the frozen template. The next model
    // Step may have a smaller replay budget than the one that proposed it.
    let renderer = match pending
        .context_cursor
        .as_ref()
        .and_then(|cursor| cursor.segment.as_ref())
    {
        Some(segment) => segment.catalog.renderer(),
        None => crate::context::runtime::read_frozen_catalog(
            &pending.events_path,
            pending.conversation.as_str(),
        )?
        .ok_or_else(|| Error::InvalidEventStream("ask_user has no frozen context segment".into()))?
        .renderer(),
    };
    let guidance = renderer.render(
        "runtime/question-pending.md",
        minijinja::context! { optional => args.if_unanswered == crate::IfUnanswered::Skip },
    )?;
    Ok((args, guidance))
}

async fn execute_inline(pending: &mut TurnState, call: &ToolCall) -> Result<ToolResultEnvelope> {
    if is_skill_tool(&call.name) {
        return execute_skill(pending, call).await;
    }
    let session = pending.session.clone();
    let agent = pending.conversation.as_str();
    let value = match call.name.as_str() {
        "tool_search" => {
            return Ok(super::discovery::search(
                &session,
                &pending.resolved.registry,
                &call.args,
            ));
        }
        "list_models" => {
            return Ok(crate::tool::builtin::list_models::list_models(
                &call.args,
                &session.current_model_config(),
                pending.session.inner.options.model_adapter.is_none(),
                pending
                    .session
                    .inner
                    .options
                    .limits
                    .max_output_tokens_per_request,
            ));
        }
        "read_output" | "search_output" => {
            let timeout = std::time::Duration::from_millis(
                pending
                    .session
                    .inner
                    .options
                    .limits
                    .workspace_io
                    .output_timeout_ms
                    .get(),
            );
            return output::execute_tool(
                session,
                agent,
                call,
                Some(tool_io_observer(pending, &call.id)),
                timeout,
            )
            .await;
        }
        "save_value" => return values::save(&session, agent, &call.args).await,
        "list_values" => return values::list(&session, agent, &call.args),
        "list_jobs" => return jobs::list(&session, agent, &call.args),
        "delegate" => return agents::delegate(&session, agent, pending.turn, call),
        "send_message" => agents::send_message(&session, agent, pending.turn, call)?,
        "list_agents" => agents::list(&session, &call.args)?,
        "update_memory" => return memory::execute(&session, pending, &call.id, &call.args).await,
        _ => {
            return Err(Error::InvalidArgument(format!(
                "unknown session operation {}",
                call.name
            )));
        }
    };
    Ok(ToolResultEnvelope::ok(
        "session operation committed",
        serde_json::to_string(&value)?,
        value,
    ))
}

pub(super) fn tool_io_observer(
    pending: &TurnState,
    id: &str,
) -> std::sync::Arc<crate::session::runtime::ToolIoObserver> {
    crate::session::runtime::ToolIoObserver::new(
        std::sync::Arc::downgrade(&pending.session.inner),
        pending.conversation.as_str().to_owned(),
        pending.execution,
        pending.turn,
        id.to_owned(),
    )
}

async fn prepare(
    pending: &mut TurnState,
    queued: &mut QueuedToolCall,
    definition: &ToolDefinition,
) -> Result<ToolPreparation> {
    if let Some(registered) = pending.session.inner.tool_adapters.get(&definition.name) {
        super::discovery::validate(&registered.spec, &queued.tool_call.args)?;
    }
    prepare_file_target(
        &queued.tool_call.name,
        &mut queued.tool_call.args,
        &pending.workspace,
        &pending.kuku_home,
    )
    .map_err(|result| Error::InvalidArgument(result.model_content))?;
    if queued.tool_call.name == "run_command" {
        crate::tool::builtin::run_command::prepare_command_args(
            &mut queued.tool_call.args,
            &pending.workspace,
            definition,
        )
        .map_err(|result| Error::InvalidArgument(result.model_content))?;
    }
    if queued.tool_call.name == "run_js"
        && queued
            .tool_call
            .args
            .get("background")
            .is_some_and(|value| !value.is_boolean())
    {
        return Err(Error::InvalidArgument(
            "background must be a boolean".into(),
        ));
    }
    if queued.tool_call.name == "run_js"
        && queued.tool_call.args.get("timeout").is_some_and(|value| {
            !value
                .as_u64()
                .is_some_and(|seconds| (1..=u64::from(u32::MAX)).contains(&seconds))
        })
    {
        return Err(Error::InvalidArgument(
            "timeout must be a positive 32-bit integer in seconds".into(),
        ));
    }
    let agent = pending.conversation.as_str();
    let turn = pending.turn;
    match queued.tool_call.name.as_str() {
        "update_memory" => memory::prepare(pending, queued).await?,
        "read_output" => {
            output::prepare(&pending.session, agent, turn, &mut queued.tool_call.args)?
        }
        "search_output" => {
            output::prepare_search(&pending.session, agent, turn, &mut queued.tool_call.args)?
        }
        "save_value" => {
            values::prepare_save(&pending.session, agent, turn, &queued.tool_call.args)?
        }
        "delegate" => {
            agents::prepare_delegation(&pending.session, agent, turn, &mut queued.tool_call.args)?
        }
        "send_message" => {
            values::prepare_handoff(&pending.session, agent, turn, &mut queued.tool_call.args)?
        }
        _ => {}
    }
    Ok(ToolPreparation {
        source: pending.input_source.clone(),
        workspace: action_workspace(&pending.workspace, &queued.tool_call).to_owned(),
        args: queued.tool_call.args.clone(),
    })
}

fn record_preparation(
    pending: &TurnState,
    call: &ToolCall,
    preparation: &ToolPreparation,
) -> Result<()> {
    let workspace = serde_json::to_value(&preparation.workspace)?;
    let agent = pending.conversation.as_str();
    let mut record = serde_json::json!({
        "kind":crate::event::tool::PREPARED, "ts":now_timestamp()?, "agent":agent,
        "turn":pending.turn, "tool_call_id":call.id,
        "source":preparation.source, "workspace":workspace, "args":preparation.args,
    });
    if let Some(binding) = pending
        .session
        .inner
        .tool_adapters
        .get(&call.name)
        .and_then(|registered| registered.spec.binding.as_ref())
    {
        record["binding"] = serde_json::to_value(binding)?;
    }
    pending.session.commit_tool_facts(
        agent,
        pending.execution,
        pending.turn,
        [EventPayload::Unknown(record)],
    )
}

fn start_inline(pending: &mut TurnState, queued: &mut QueuedToolCall) {
    pending.publish(UiEvent::ToolStart {
        id: queued.tool_call.id.clone(),
        tool: queued.tool_call.name.clone(),
        summary: std::mem::take(&mut queued.display_summary),
        kind: ToolKind::Simple,
    });
}

fn finish_inline(
    pending: &mut TurnState,
    mut queued: QueuedToolCall,
    result: ToolResultEnvelope,
) -> Result<()> {
    start_inline(pending, &mut queued);
    record_inline_result(pending, &queued, result)
}

fn record_inline_result(
    pending: &mut TurnState,
    queued: &QueuedToolCall,
    mut result: ToolResultEnvelope,
) -> Result<()> {
    // Errors can contain arbitrary host diagnostics, including control characters.
    let limit = pending.session.inner.options.limits.max_preview_bytes;
    if result.status == "error" && result.model_content.len() > limit {
        result
            .model_content
            .truncate(result.model_content.floor_char_boundary(limit));
        result.truncated = true;
    }
    let structured = append_tool_result(
        &pending.session,
        pending.conversation.as_str(),
        pending.execution,
        pending.turn,
        &queued.tool_call.id,
        &result,
        false,
    )?;
    pending.record_inline_tool(&queued.tool_call.name, &result.status);
    // An unsuccessful direct action cannot produce the promised reply.
    // Stop instead of asking the Harness to choose again on identical input.
    let failure = queued.origin.interrupts(&result.status).then(|| {
        Error::InvalidArgument(format!(
            "{} failed: {}. {}",
            queued.tool_call.name, result.summary, result.model_content
        ))
    });
    pending.publish(UiEvent::ToolEnd {
        id: queued.tool_call.id.clone(),
        status: result.status,
        summary: result.summary,
        model_content: Some(result.model_content),
        result: structured,
    });
    failure.map_or(Ok(()), Err)
}

pub(super) fn schema(definition: &ToolDefinition) -> ToolSchema {
    ToolSchema {
        name: definition.name.clone(),
        description: definition.description.clone(),
        input_schema: definition.input_schema.clone(),
    }
}

fn definition(name: &str, description: &str, input_schema: serde_json::Value) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: description.into(),
        input_schema,
        read_only: name == "list_agents",
        risk: "session".into(),
    }
}
fn required<'a>(args: &'a serde_json::Value, field: &str) -> Result<&'a str> {
    args[field]
        .as_str()
        .ok_or_else(|| Error::InvalidArgument(format!("missing tool argument '{field}'")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::InputSource;
    use serde_json::json;

    #[test]
    fn prepared_action_is_bound_to_its_source_workspace_and_arguments() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        let call = ToolCall {
            name: "write_file".into(),
            id: "write".into(),
            args: json!({"path":"notes.txt","content":"original"}),
            index: 0,
        };
        let prepared = ToolPreparation {
            source: InputSource::User,
            workspace: root.to_owned(),
            args: call.args.clone(),
        };
        let check = |source: &InputSource, workspace: &Path| {
            preparation_rejection(&prepared, &call, source, workspace)
        };
        assert_eq!(check(&InputSource::User, root), None);
        assert_eq!(
            check(&InputSource::Host("automated".into()), root),
            Some("input source changed after preparation")
        );
        assert_eq!(
            check(&InputSource::User, &root.join("other")),
            Some("workspace changed after preparation")
        );
        let mut changed_call = call.clone();
        changed_call.args["content"] = json!("replacement");
        assert!(
            preparation_rejection(&prepared, &changed_call, &InputSource::User, root).is_some()
        );
    }

    #[test]
    fn prepared_command_rechecks_its_own_directory_before_authorization() {
        let workspace = tempfile::tempdir().unwrap();
        let cwd = workspace.path().canonicalize().unwrap().join("work");
        std::fs::create_dir(&cwd).unwrap();
        let definition = definition("run_command", "command", json!({}));
        let call = ToolCall {
            name: definition.name.clone(),
            id: "command".into(),
            args: json!({"cwd":cwd,"program":"example"}),
            index: 0,
        };
        let prepared = ToolPreparation {
            source: InputSource::User,
            workspace: cwd.clone(),
            args: call.args.clone(),
        };
        let check =
            || preparation_rejection(&prepared, &call, &InputSource::User, workspace.path());
        assert_eq!(check(), None);
        std::fs::remove_dir(&cwd).unwrap();
        assert_eq!(check(), Some("command directory changed after preparation"));
    }
}
