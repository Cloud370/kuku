mod console;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Notify, OwnedSemaphorePermit, oneshot};

use crate::event::EventPayload;
use crate::permission::{
    ActionAuthorization, DispatchAccess, ToolAuthorization, ToolAuthorizer, authorize_action,
};
use crate::session::runtime::ScriptOwner;
use crate::tool::builtin::common::{ExecutorObservation, changed_file_target, prepare_file_target};
use crate::tool::run_js::{
    self, ScriptCall, ScriptExecution, ScriptFuture, ScriptHost, ScriptOperation, WorkspaceActions,
};
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Error, Result};

use super::helpers::{display_summary, now_timestamp, permission_candidate};
use super::job_slots::{ForegroundJob, JobExecution};
use super::types::{
    ExecSlot, PermissionRequest, QueuedToolCall, SlotEvent, ToolKind, TurnState, WorkspaceAccess,
};

pub(super) fn spawn(
    pending: &TurnState,
    queued: &QueuedToolCall,
    (job, completion): (Box<ForegroundJob>, oneshot::Sender<SlotEvent>),
) -> ExecSlot {
    let (session, execution_id) = (pending.session.clone(), pending.execution);
    let limits = pending
        .session
        .inner
        .options
        .limits
        .workspace_script
        .clone();
    let host_capacity = session.workspace_execution_host();
    let job_execution = job.execution();
    let host = Arc::new(WorkspaceHost {
        console: console::ScriptConsole::new(
            job.output_id.clone(),
            job_execution.output_activity.clone(),
            limits.result_bytes,
        ),
        job: job_execution.clone(),
        owner: Arc::new(ScriptOwner {
            agent: pending.conversation.clone(),
            turn: pending.turn,
            tool_call_id: queued.tool_call.id.clone(),
            skill_names: pending
                .skill_registry
                .as_ref()
                .map_or_else(Vec::new, |registry| registry.names().to_vec()),
            detached: job.detached_flag(),
            steered: job_execution.steered.clone(),
            stop: job.stop_handle(),
            execution_id,
        }),
        host_result_limit: limits.host_bytes / 2,
        actions: WorkspaceActions {
            session,
            agent: pending.conversation.as_str().into(),
            original_turn: pending.turn,
            tool_call_id: queued.tool_call.id.clone(),
            workspace: pending.workspace.clone(),
            preview_bytes: pending.session.inner.options.limits.max_preview_bytes,
            io_limits: pending.session.inner.options.limits.workspace_io,
            max_command_seconds: pending.session.inner.options.limits.max_command_seconds,
            max_command_memory_bytes: pending
                .session
                .inner
                .options
                .limits
                .max_command_memory_bytes,
        },
        home: pending.kuku_home.clone(),
        source: pending.input_source.clone(),
        authority: pending.session.inner.options.authorizer.clone(),
        methods: selected_methods(pending),
    });
    let code = queued.tool_call.args["code"].as_str().map(str::to_owned);
    let cancel = Arc::new(Notify::new());
    let stop = cancel.clone();
    tokio::spawn(async move {
        let outcome = match code {
            Some(code) => {
                let script_stop = stop.clone();
                job_execution
                    .run(&stop, async move {
                        let mut outcome =
                            run_js::execute(code, host.clone(), limits, host_capacity, script_stop)
                                .await;
                        host.console.finish(&mut outcome).await;
                        outcome
                    })
                    .await
            }
            None => ToolResultEnvelope::error(
                "missing script code",
                "run_js requires a JavaScript function body in code",
            ),
        };
        job_execution.finish_observation();
        let _ = completion.send(SlotEvent::Done(outcome));
    });
    ExecSlot {
        tool_call_id: queued.tool_call.id.clone(),
        conversation: pending.conversation.clone(),
        kind: ToolKind::Simple,
        workspace_access: WorkspaceAccess::Exclusive,
        label: queued.display_summary.clone(),
        cancel,
        stop_source: None,
        job: Some(job),
    }
}

pub(super) fn method_hint(pending: &TurnState, name: &str) -> Option<String> {
    super::run::find_tool_definition(pending, "run_js")?;
    selected_methods(pending)
        .iter()
        .any(|method| method.name == name)
        .then(|| format!("Use run_js and call tools.{name}(args) inside the JavaScript code."))
}

fn selected_methods(pending: &TurnState) -> Vec<ToolDefinition> {
    run_js::method_definitions(|op| {
        let definition = super::run::find_tool_definition(pending, op.name())?;
        Some(if op == ScriptOperation::ReadOutput {
            super::runtime_tools::output::definition_local()
        } else {
            definition.clone()
        })
    })
}

struct WorkspaceHost {
    console: console::ScriptConsole,
    job: JobExecution,
    owner: Arc<ScriptOwner>,
    actions: WorkspaceActions,
    host_result_limit: usize,
    methods: Vec<ToolDefinition>,
    home: PathBuf,
    source: crate::InputSource,
    authority: Arc<dyn ToolAuthorizer>,
}

impl ScriptHost for WorkspaceHost {
    fn console_write(&self, text: String, truncated: bool) -> Result<()> {
        self.console.append(&self.actions, text, truncated)
    }

    fn waiting_for_capacity(&self) {
        self.job.waiting_for_capacity();
    }

    fn waiting_for_worker(&self) {
        self.job.waiting_for_worker();
    }
    fn can_start(&self) -> bool {
        self.job.can_start()
    }

    fn started(&self) {
        self.job.admitted();
    }
    fn output_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(self.actions.io_limits.output_timeout_ms.get())
    }
    fn methods(&self) -> Vec<ToolDefinition> {
        self.methods.clone()
    }

    fn retain_return(
        &self,
        json: String,
    ) -> ScriptFuture<'_, Result<Option<crate::OutputReference>>> {
        Box::pin(async move { self.actions.retain_script_return(json).await.map(Some) })
    }

    fn dispatch(
        &self,
        call: ScriptCall,
        execution: Arc<ScriptExecution>,
        permit: OwnedSemaphorePermit,
    ) -> ScriptFuture<'_, ToolResultEnvelope> {
        Box::pin(async move {
            self.perform(call, execution, permit)
                .await
                .unwrap_or_else(|error| {
                    ToolResultEnvelope::error("workspace action failed", error.to_string())
                })
        })
    }
}
impl WorkspaceHost {
    fn can_dispatch(&self, execution: &ScriptExecution) -> Result<bool> {
        if execution.is_cancelled() {
            return Ok(false);
        }
        if self.actions.session.script_can_dispatch(&self.owner)? {
            return Ok(true);
        }
        if self.owner.steered.load(Ordering::Acquire) {
            execution.stop_for_new_input();
        } else {
            execution.stop();
        }
        Ok(false)
    }

    async fn perform(
        &self,
        call: ScriptCall,
        execution: Arc<ScriptExecution>,
        mut permit: OwnedSemaphorePermit,
    ) -> Result<ToolResultEnvelope> {
        if !self.can_dispatch(&execution)? {
            return Ok(ToolResultEnvelope::cancelled(
                "run_js stopped before dispatch",
            ));
        }
        let name = call.op.name();
        let Some(definition) = self.methods.iter().find(|method| method.name == name) else {
            return Ok(ToolResultEnvelope::blocked(
                "tool unavailable to this Agent",
                name,
            ));
        };
        if !definition.read_only
            && let Some(job_id) = self
                .actions
                .session
                .job_needing_review(&self.actions.agent)?
        {
            return Ok(super::runtime_tools::job_review_blocked(&job_id));
        }
        let id = format!("{}/{}", self.owner.tool_call_id, call.id);
        let mut args = call.args.clone();
        if call.op == ScriptOperation::ReadOutput {
            super::runtime_tools::output::prepare_local(
                &self.actions.session,
                &self.actions.agent,
                self.owner.turn,
                &mut args,
            )?;
        }
        if call.op == ScriptOperation::SearchOutput {
            super::runtime_tools::output::prepare_search(
                &self.actions.session,
                &self.actions.agent,
                self.owner.turn,
                &mut args,
            )?;
        }
        if call.op == ScriptOperation::SaveValue {
            super::runtime_tools::values::prepare_save(
                &self.actions.session,
                &self.actions.agent,
                self.owner.turn,
                &args,
            )?;
        }
        let workspace = if call.op == ScriptOperation::RunCommand {
            match crate::tool::builtin::run_command::prepare_command_args(
                &mut args,
                &self.actions.workspace,
                definition,
            ) {
                Ok(cwd) => cwd,
                Err(result) => return Ok(result),
            }
        } else {
            if let Err(result) =
                prepare_file_target(name, &mut args, &self.actions.workspace, &self.home)
            {
                return Ok(result);
            }
            self.actions.workspace.clone()
        };
        let target = action_target(call.op, &args)?;
        let schema = super::runtime_tools::schema(definition);
        let action = ToolAuthorization {
            session_id: self.actions.session.id().into(),
            agent: self.actions.agent.clone(),
            source: self.source.clone(),
            tool_call_id: id,
            tool: schema,
            args,
            workspace,
        };
        let decision = authorize_action(
            self.actions.session.permission_mode(),
            definition.read_only,
            self.authority.as_ref(),
            &action,
        )?;
        if !self.can_dispatch(&execution)? {
            return Ok(ToolResultEnvelope::cancelled(
                "run_js stopped before dispatch",
            ));
        }
        let receipt = ScriptReceipt {
            id: &action.tool_call_id,
            definition,
            target,
            owner: &self.owner,
        };
        let approved = match decision {
            ActionAuthorization::Allow => false,
            ActionAuthorization::Deny { source, reason } => {
                self.record(
                    &receipt,
                    "blocked",
                    json!({"source":source, "reason":reason}),
                )?;
                return Ok(ToolResultEnvelope::blocked(
                    reason,
                    format!("{name} was not dispatched because {reason}."),
                ));
            }
            ActionAuthorization::Defer { source } => {
                drop(permit);
                let allowed = self
                    .approve(&action, source, &definition.risk, &execution)
                    .await?;
                if !self.can_dispatch(&execution)? {
                    return Ok(ToolResultEnvelope::cancelled(
                        "run_js stopped before dispatch",
                    ));
                }
                if !allowed {
                    self.record(
                        &receipt,
                        "blocked",
                        json!({"source":source, "reason":"approval denied"}),
                    )?;
                    return Ok(ToolResultEnvelope::blocked(
                        "workspace action denied",
                        "the prepared operation was not dispatched",
                    ));
                }
                let Some(resumed_permit) = execution.operation_permit(call.op).await else {
                    return Ok(ToolResultEnvelope::cancelled(
                        "run_js stopped before dispatch",
                    ));
                };
                permit = resumed_permit;
                let current = authorize_action(
                    self.actions.session.permission_mode(),
                    definition.read_only,
                    self.authority.as_ref(),
                    &action,
                )?;
                if !self.can_dispatch(&execution)? {
                    return Ok(ToolResultEnvelope::cancelled(
                        "run_js stopped before dispatch",
                    ));
                }
                if let Some(reason) = current.rejection_after_approval(source) {
                    self.record(
                        &receipt,
                        "blocked",
                        json!({"source":"active_policy", "reason":reason}),
                    )?;
                    return Ok(ToolResultEnvelope::blocked(
                        reason,
                        "the approved operation no longer satisfies the active policy",
                    ));
                }
                true
            }
        };
        let supplied_full_write = call.op == ScriptOperation::WriteFile
            && call.args["content"]
                .as_str()
                .is_some_and(|content| action.args["content"].as_str() == Some(content));
        let result = self
            .execute_authorized(
                &call,
                action.args,
                execution.clone(),
                &receipt,
                approved,
                permit,
            )
            .await?;
        if supplied_full_write {
            if let Some(observation) = ExecutorObservation::committed_write(&result) {
                execution.stage_observation(&call.id, observation);
            }
        }
        Ok(result)
    }

    async fn approve(
        &self,
        action: &ToolAuthorization,
        source: &str,
        risk: &str,
        execution: &ScriptExecution,
    ) -> Result<bool> {
        let request = PermissionRequest {
            id: format!(
                "script:{}:{}:{}",
                self.actions.agent, self.owner.turn, action.tool_call_id
            ),
            tool_call_id: self.owner.tool_call_id.clone(),
            turn: self.owner.turn,
            conversation: self.owner.agent.clone(),
            tool: action.tool.name.clone(),
            risk: risk.into(),
            summary: display_summary(&action.tool.name, &action.args, Some(256)),
            candidate: permission_candidate(&action.tool.name, &action.args),
            source: source.into(),
            workspace: Some(action.workspace.clone()),
            arguments: Some(action.args.clone()),
        };
        let id = request.id.clone();
        let session = &self.actions.session;
        tokio::select! {
            biased;
            _ = execution.cancelled() => {
                session.end_script_permission(&id, "the script stopped before the operation was approved")?;
                Ok(false)
            }
            reply = session.request_script_permission(request, &self.owner) => reply,
        }
    }

    async fn execute_authorized(
        &self,
        call: &ScriptCall,
        args: Value,
        execution: Arc<ScriptExecution>,
        receipt: &ScriptReceipt<'_>,
        approved: bool,
        permit: OwnedSemaphorePermit,
    ) -> Result<ToolResultEnvelope> {
        let local_id = &call.id;
        let operation = call.op;
        let name = operation.name();
        if execution.is_cancelled() {
            return Ok(ToolResultEnvelope::cancelled(
                "stopped before prepared action dispatch",
            ));
        }
        if let Some(blocked) = changed_file_target(name, &args, &self.actions.workspace, &self.home)
        {
            return Ok(blocked);
        }
        if operation == ScriptOperation::RunCommand {
            if let Some(blocked) =
                crate::tool::builtin::run_command::changed_command_directory(&args)
            {
                return Ok(blocked);
            }
        }
        let (access, dispatch) = if receipt.definition.read_only {
            (DispatchAccess::Read, None)
        } else {
            let access = if approved {
                DispatchAccess::ApprovedWrite
            } else {
                DispatchAccess::Write
            };
            let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&args)?));
            (
                access,
                Some(receipt.event("dispatched", json!({"args_sha256":hash}))?),
            )
        };
        match self
            .actions
            .session
            .mark_script_action_dispatched(receipt.owner, access, dispatch)
        {
            Ok(true) => {}
            Ok(false) => {
                if self.owner.steered.load(Ordering::Acquire) {
                    execution.stop_for_new_input();
                }
                return Ok(ToolResultEnvelope::cancelled(
                    "stopped before prepared action dispatch",
                ));
            }
            Err(Error::JobCleanupReviewRequired(job_id)) => {
                return Ok(super::runtime_tools::job_review_blocked(&job_id));
            }
            Err(Error::InvalidArgument(reason)) => {
                self.record(
                    receipt,
                    "blocked",
                    json!({"source":"active_policy", "reason":reason}),
                )?;
                return Ok(ToolResultEnvelope::blocked(
                    reason,
                    "the prepared operation was not dispatched",
                ));
            }
            Err(error) => return Err(error),
        }
        let result = match operation {
            ScriptOperation::ReadOutput => {
                let session = self.actions.session.clone();
                let agent = self.actions.agent.clone();
                let limit = self.host_result_limit;
                super::runtime_tools::output::read_on_worker(
                    None,
                    permit,
                    call.output_deadline.expect("output lookup deadline"),
                    move || {
                        super::runtime_tools::output::execute_local(&session, &agent, &args, limit)
                    },
                )
                .await
            }
            ScriptOperation::SearchOutput => {
                let session = self.actions.session.clone();
                let agent = self.actions.agent.clone();
                let limit = self.host_result_limit;
                let deadline = call.output_deadline.expect("output lookup deadline");
                super::runtime_tools::output::read_on_worker(None, permit, deadline, move || {
                    super::runtime_tools::output::execute_search(
                        &session,
                        &agent,
                        &args,
                        limit,
                        || execution.is_cancelled() || tokio::time::Instant::now() >= deadline,
                    )
                })
                .await
            }
            ScriptOperation::SaveValue => {
                Box::pin(super::runtime_tools::values::save(
                    &self.actions.session,
                    &self.actions.agent,
                    &args,
                ))
                .await
            }
            ScriptOperation::ListValues => super::runtime_tools::values::list(
                &self.actions.session,
                &self.actions.agent,
                &args,
            ),
            _ => {
                self.actions
                    .execute(operation, local_id, args, execution)
                    .await
            }
        };
        let result = result.unwrap_or_else(|e| {
            ToolResultEnvelope::error("workspace action failed", e.to_string())
        });
        if !receipt.definition.read_only {
            let mut facts = json!({"truncated":result.truncated,"cleanup_incomplete":result.faults.cleanup_incomplete});
            if let Some(detail) = &result.structured {
                if operation == ScriptOperation::SaveValue {
                    if let Some(reference) = detail.get("reference") {
                        facts["output_ref"] = reference.clone();
                    }
                }
                if detail.get("commit_state").is_some() {
                    facts["mutation"] = detail["kind"].clone();
                }
                for key in [
                    "commit_state",
                    "content_hash_before",
                    "content_hash_after",
                    "bytes_written",
                    "bytes_removed",
                    "exit_code",
                    "termination",
                    "output_ref",
                    "capture_complete",
                    "quota_truncated",
                ] {
                    if let Some(fact) = detail.get(key) {
                        facts[key] = fact.clone();
                    }
                }
            }
            if let Err(err) = self.record(receipt, &result.status, facts) {
                return Ok(ToolResultEnvelope::output_failure(
                    "action receipt could not be saved",
                    err.to_string(),
                    "workspace_receipt_failed",
                    result.faults.cleanup_incomplete,
                ));
            }
        }
        Ok(result)
    }

    fn record(&self, receipt: &ScriptReceipt<'_>, status: &str, facts: Value) -> Result<()> {
        self.actions
            .session
            .commit_script_action(receipt.owner, receipt.event(status, facts)?)
    }
}

struct ScriptReceipt<'a> {
    owner: &'a ScriptOwner,
    id: &'a str,
    definition: &'a ToolDefinition,
    target: Option<String>,
}

impl ScriptReceipt<'_> {
    fn event(&self, status: &str, facts: Value) -> Result<EventPayload> {
        Ok(EventPayload::Unknown(json!({
            "kind":"workspace.action","ts":now_timestamp()?,"agent":self.owner.agent.as_str(),
            "turn":self.owner.turn,"tool_call_id":self.owner.tool_call_id,"action_id":self.id,
            "tool":self.definition.name,"target":self.target,"status":status,"facts":facts
        })))
    }
}

// Bind the receipt to the actual selector before asking for permission. In
// particular, draft output IDs otherwise reach the executor only after dispatch.
fn action_target(operation: ScriptOperation, args: &Value) -> Result<Option<String>> {
    use ScriptOperation as Op;
    let field = match operation {
        Op::RunCommand | Op::CreateOutput | Op::ListValues => return Ok(None),
        Op::AppendOutput if !args["text"].is_string() => {
            return Err(Error::InvalidArgument(
                "append_output requires string text".into(),
            ));
        }
        Op::AppendOutput | Op::FinishOutput | Op::ReadOutput | Op::SearchOutput => "id",
        Op::SaveValue => "name",
        Op::FindFiles
        | Op::SearchText
        | Op::ReadFile
        | Op::StatFile
        | Op::WriteFile
        | Op::EditFile
        | Op::RemoveFile => "path",
    };
    let target = args[field].as_str().ok_or_else(|| {
        Error::InvalidArgument(format!("{} requires a string {field}", operation.name()))
    })?;
    Ok(Some(target.into()))
}
