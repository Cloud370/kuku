mod console;

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use crate::adapter::RegisteredTool;
use crate::event::EventPayload;
use crate::permission::{ActionAuthorization, ToolAuthorization};
use crate::session::runtime::{ScriptOutputPins, ScriptOwner};
use crate::tool::builtin::common::{ExecutorObservation, changed_workspace_target};
use crate::tool::builtin::run_command::ModelOutputAccess;
use crate::tool::run_js::{
    self, ScriptCall, ScriptExecution, ScriptFuture, ScriptHost, ScriptOperation, WorkspaceActions,
};
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Error, Result};

use super::adapters::{self, PreparedAdapter};
use super::helpers::{display_summary, now_timestamp, permission_candidate};
use super::job_slots::{ForegroundJob, JobExecution};
use super::runtime_tools::{self, ActionContext, authorize_prepared, output};
use super::slots::{self, WorkspaceIo};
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
        receipts: run_js::ReceiptBudget::new(
            limits.host_bytes,
            session.inner.options.limits.max_preview_bytes,
        ),
        output_pins: ScriptOutputPins::default(),
        actions: WorkspaceActions {
            session,
            agent: pending.conversation.as_str().into(),
            original_turn: pending.turn,
            tool_call_id: queued.tool_call.id.clone(),
            workspace: pending.workspace.clone(),
            io_limits: pending.session.inner.options.limits.workspace_io,
        },
        home: pending.kuku_home.clone(),
        sources: pending.input_sources.clone(),
        methods: selected_methods(pending),
        registry: pending.resolved.registry.clone(),
    });
    let code = queued.tool_call.args["code"].as_str().map(str::to_owned);
    let cancel = Arc::new(Notify::new());
    let stop = cancel.clone();
    tokio::spawn(async move {
        let outcome = match code {
            Some(code) => {
                let script_stop = stop.clone();
                // The Job deadline can abort the worker even while it is
                // finalizing console output. Keep its host observations alive.
                let execution = Arc::new(ScriptExecution::new(limits));
                let worker = execution.clone();
                let mut outcome = job_execution
                    .run(&stop, async move {
                        let mut outcome =
                            run_js::execute(code, host.clone(), worker, host_capacity, script_stop)
                                .await;
                        let can_read = host
                            .methods
                            .iter()
                            .any(|method| method.name == "read_output");
                        host.console.finish(&mut outcome, can_read).await;
                        outcome
                    })
                    .await;
                execution.preserve_interrupted_actions(&mut outcome);
                outcome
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
        let definition = super::run::find_tool_definition(pending, op.tool_name())?;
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
    receipts: run_js::ReceiptBudget,
    output_pins: ScriptOutputPins,
    methods: Vec<ToolDefinition>,
    registry: Arc<[ToolDefinition]>,
    home: PathBuf,
    sources: Arc<[crate::InputSource]>,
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

    fn timed_out(&self) {
        let _ = self.owner.stop.set(crate::StopSource::Timeout);
    }

    fn methods(&self) -> Vec<ToolDefinition> {
        self.methods.clone()
    }

    fn external_method_names(&self) -> Vec<&str> {
        self.registry
            .iter()
            .filter(|tool| self.script_adapter(&tool.name).is_some())
            .map(|tool| tool.name.as_str())
            .collect()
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
    ) -> ScriptFuture<'_, ToolResultEnvelope> {
        Box::pin(async move {
            self.perform(call, execution).await.unwrap_or_else(|error| {
                ToolResultEnvelope::error("workspace action failed", error.to_string())
            })
        })
    }
}
impl WorkspaceHost {
    fn script_adapter(&self, name: &str) -> Option<&RegisteredTool> {
        self.actions
            .session
            .tool_adapters
            .get(name)
            .filter(|registered| registered.spec.scriptable && name != "call_tool")
    }

    fn can_dispatch(&self, execution: &ScriptExecution) -> Result<bool> {
        if execution.is_cancelled() {
            return Ok(false);
        }
        if self.actions.session.script_can_dispatch(&self.owner)? {
            return Ok(true);
        }
        if self.owner.stop.get() == Some(&crate::StopSource::NewInput) {
            execution.stop_for_new_input();
        } else {
            execution.stop();
        }
        Ok(false)
    }

    async fn perform(
        &self,
        mut call: ScriptCall,
        execution: Arc<ScriptExecution>,
    ) -> Result<ToolResultEnvelope> {
        if !self.can_dispatch(&execution)? {
            return Ok(ToolResultEnvelope::cancelled(
                "run_js stopped before dispatch",
            ));
        }
        let name = call.op.tool_name();
        let (methods, adapter) = match &call.op {
            ScriptOperation::External(name) => {
                let Some(registered) = self.script_adapter(name) else {
                    return Ok(ToolResultEnvelope::blocked(
                        "tool unavailable to this Agent",
                        name,
                    ));
                };
                (self.registry.as_ref(), Some(registered))
            }
            _ => (self.methods.as_slice(), None),
        };
        let Some(definition) = methods.iter().find(|method| method.name == name) else {
            return Ok(ToolResultEnvelope::blocked(
                "tool unavailable to this Agent",
                name,
            ));
        };
        if !self
            .actions
            .session
            .can_run_during_job_review(name, definition.read_only)
            && let Some(job_id) = self
                .actions
                .session
                .job_needing_review(&self.actions.agent)?
        {
            return Ok(runtime_tools::job_review_blocked(&job_id));
        }
        let id = format!("{}/{}", self.owner.tool_call_id, call.id);
        // Only writes need to compare the submitted contents with the prepared ones.
        let mut args = if call.op == ScriptOperation::WriteFile {
            call.args.clone()
        } else {
            call.args.take()
        };
        let session = &self.actions.session;
        let context = ActionContext {
            session,
            agent: &self.actions.agent,
            turn: self.owner.turn,
            workspace: &self.actions.workspace,
            home: &self.home,
            view: adapters::View::Script {
                inline_bytes: self.host_result_limit,
            },
        };
        let (workspace, output_pin) = match context.prepare(definition, &mut args) {
            Ok(prepared) => prepared,
            Err(result) => return Ok(result),
        };
        let target = action_target(&call.op, &args)?;
        let action = runtime_tools::tool_authorization(
            session,
            &self.actions.agent,
            id,
            definition,
            self.sources.clone(),
            workspace,
            args,
        );
        let receipt = ScriptReceipt {
            id: action.tool_call_id.clone(),
            definition,
            adapter,
            target,
            owner: &self.owner,
        };
        if let Some(blocked) = self.changed_binding(&receipt, &action.args)? {
            return Ok(blocked);
        }
        let decision = authorize_prepared(session, definition, &action)?;
        if !self.can_dispatch(&execution)? {
            return Ok(ToolResultEnvelope::cancelled(
                "run_js stopped before dispatch",
            ));
        }
        let approval = match decision {
            ActionAuthorization::Allow => None,
            ActionAuthorization::Deny { source, reason } => {
                self.blocked(
                    &receipt,
                    &action.args,
                    json!({"source":source, "reason":reason}),
                )?;
                return Ok(ToolResultEnvelope::blocked(
                    reason,
                    format!("{name} was not dispatched because {reason}."),
                ));
            }
            ActionAuthorization::Defer { source } => {
                let allowed = self
                    .approve(&action, source, &definition.risk, &execution)
                    .await?;
                if !self.can_dispatch(&execution)? {
                    return Ok(ToolResultEnvelope::cancelled(
                        "run_js stopped before dispatch",
                    ));
                }
                if !allowed {
                    self.blocked(
                        &receipt,
                        &action.args,
                        json!({"source":source, "reason":"approval denied"}),
                    )?;
                    return Ok(ToolResultEnvelope::blocked(
                        "workspace action denied",
                        "the prepared operation was not dispatched",
                    ));
                }
                Some(source)
            }
        };

        // Wait for capacity only after approval. Keep the final dispatch barrier
        // after the wait so a stop or a new input can still prevent a write.
        let host = session.workspace_execution_host();
        let (file_io, _permit) = match call.op {
            ScriptOperation::ReadOutput | ScriptOperation::SearchOutput => (None, None),
            _ if crate::tool::dispatch::is_workspace_file(name) => {
                let io = tokio::select! {
                    biased;
                    _ = execution.cancelled() => return Ok(ToolResultEnvelope::cancelled("run_js stopped before dispatch")),
                    admitted = WorkspaceIo::acquire(host.workspace_io(), None, self.actions.io_limits) => match admitted {
                        Ok(io) => io,
                        Err(result) => return Ok(result),
                    },
                };
                (Some(io), None)
            }
            _ => {
                let permit = tokio::select! {
                    biased;
                    _ = execution.cancelled() => return Ok(ToolResultEnvelope::cancelled("run_js stopped before dispatch")),
                    permit = host.operations().acquire_owned() => permit.expect("host capacity remains open"),
                };
                (None, Some(permit))
            }
        };
        if !self.can_dispatch(&execution)? {
            return Ok(ToolResultEnvelope::cancelled(
                "run_js stopped before dispatch",
            ));
        }
        if let Some(source) = approval {
            if let Some(blocked) = self.changed_binding(&receipt, &action.args)? {
                return Ok(blocked);
            }
            let current = authorize_prepared(session, definition, &action)?;
            if !self.can_dispatch(&execution)? {
                return Ok(ToolResultEnvelope::cancelled(
                    "run_js stopped before dispatch",
                ));
            }
            if let Some(reason) = current.rejection_after_approval(source) {
                self.blocked(
                    &receipt,
                    &action.args,
                    json!({"source":"active_policy", "reason":reason}),
                )?;
                return Ok(ToolResultEnvelope::blocked(
                    reason,
                    "the approved operation no longer satisfies the active policy",
                ));
            }
        }
        let supplied_full_write = call.op == ScriptOperation::WriteFile
            && call.args["content"]
                .as_str()
                .is_some_and(|content| action.args["content"].as_str() == Some(content));
        let result = self
            .execute_authorized(
                &call,
                action,
                execution.clone(),
                &receipt,
                approval.is_some(),
                file_io,
            )
            .await?;
        // A successful save is now protected by its binding. Only successful
        // reads need to retain their source for subsequent script pages.
        if let Some(pin) = output_pin
            && result.status == "ok"
            && matches!(
                call.op,
                ScriptOperation::ReadOutput | ScriptOperation::SearchOutput
            )
        {
            session.retain_script_read(
                &self.actions.agent,
                self.owner.turn,
                &self.output_pins,
                pin,
            )?;
        }
        if supplied_full_write {
            if let Some(observation) = ExecutorObservation::committed_write(&result) {
                execution.stage_observation(&call.id, observation);
            }
        }
        execution.observe_file(
            &call,
            &result,
            &self.actions.workspace,
            receipt.target.as_deref(),
        );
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
            binding: action.binding.clone(),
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
        action: ToolAuthorization,
        execution: Arc<ScriptExecution>,
        receipt: &ScriptReceipt<'_>,
        approved: bool,
        file_io: Option<WorkspaceIo>,
    ) -> Result<ToolResultEnvelope> {
        let local_id = &call.id;
        let operation = &call.op;
        let name = operation.tool_name();
        let mut command = None;
        let mut prepared = None;
        if receipt.adapter.is_some() || *operation == ScriptOperation::RunCommand {
            let available = |name: &str| self.methods.iter().any(|method| method.name == name);
            let access = if available("read_output") {
                ModelOutputAccess::Script {
                    search: available("search_output"),
                }
            } else {
                ModelOutputAccess::Unavailable
            };
            let output = match adapters::reserve_output(
                &self.actions.session,
                &self.actions.agent,
                self.owner.turn,
                &self.owner.tool_call_id,
                access,
            ) {
                Ok(output) => output,
                Err(error) => return Ok(runtime_tools::output_reservation_error(error)),
            };
            if let Some(registered) = receipt.adapter {
                prepared = Some(
                    PreparedAdapter::new(
                        registered,
                        output,
                        self.actions.session.inner.options.limits.clone(),
                    )
                    .await?,
                );
            } else {
                command = Some(output);
            }
        }
        if execution.is_cancelled() {
            return Ok(ToolResultEnvelope::cancelled(
                "stopped before prepared action dispatch",
            ));
        }
        // Authorization and output admission both run outside the dispatch lock.
        if let Some(blocked) = self.changed_binding(receipt, &action.args)? {
            return Ok(blocked);
        }
        if receipt.adapter.is_none()
            && let Some(blocked) =
                changed_workspace_target(name, &action.args, &self.actions.workspace, &self.home)
        {
            return Ok(blocked);
        }
        let access = runtime_tools::dispatch_access(receipt.definition, approved);
        let dispatch = if receipt.needs_record() {
            Some(receipt.event("dispatched", self.receipts.dispatch(&action.args)?)?)
        } else {
            None
        };
        match self
            .actions
            .session
            .mark_script_action_dispatched(receipt.owner, access, dispatch)
        {
            Ok(true) => {}
            Ok(false) => {
                if self.owner.stop.get() == Some(&crate::StopSource::NewInput) {
                    execution.stop_for_new_input();
                }
                return Ok(ToolResultEnvelope::cancelled(
                    "stopped before prepared action dispatch",
                ));
            }
            Err(Error::JobCleanupReviewRequired(job_id)) => {
                return Ok(runtime_tools::job_review_blocked(&job_id));
            }
            Err(Error::InvalidArgument(reason)) => {
                self.blocked(
                    receipt,
                    &action.args,
                    json!({"source":"active_policy", "reason":reason}),
                )?;
                return Ok(ToolResultEnvelope::blocked(
                    reason,
                    "the prepared operation was not dispatched",
                ));
            }
            Err(error) => return Err(error),
        }
        let read_details =
            (!receipt.needs_record()).then(|| self.receipts.read_arguments(&action.args));
        let result = match operation {
            ScriptOperation::External(_) => Ok(prepared
                .expect("prepared script adapter")
                .execute(
                    action,
                    execution.cancelled(),
                    adapters::View::Script {
                        inline_bytes: self.host_result_limit,
                    },
                )
                .await),
            ScriptOperation::ToolSearch => Ok(super::discovery::search_script(
                &self.actions.session,
                &self.registry,
                &self.methods,
                &action.args,
            )),
            ScriptOperation::ReadOutput | ScriptOperation::SearchOutput => {
                output::execute_tool(
                    self.actions.session.clone(),
                    &self.actions.agent,
                    name,
                    action.args,
                    output::Reader::Script(execution.clone()),
                )
                .await
            }
            ScriptOperation::RunCommand => {
                use crate::tool::builtin::run_command::run_command_to;

                let mut output = command.expect("reserved command output");
                let capture = output.command_capture(Some(
                    self.actions
                        .session
                        .inner
                        .options
                        .limits
                        .workspace_script
                        .host_bytes,
                ));
                let result = run_command_to(
                    &action.args,
                    &self.actions.workspace,
                    None,
                    Some(execution.cancellation()),
                    capture,
                )
                .await;
                output.keep_if_referenced(&result);
                Ok(result)
            }
            ScriptOperation::SaveValue => {
                Box::pin(super::runtime_tools::values::save(
                    &self.actions.session,
                    &self.actions.agent,
                    &action.args,
                ))
                .await
            }
            ScriptOperation::ListValues => super::runtime_tools::values::list(
                &self.actions.session,
                &self.actions.agent,
                &action.args,
            ),
            ScriptOperation::CreateOutput
            | ScriptOperation::AppendOutput
            | ScriptOperation::FinishOutput => {
                self.actions
                    .derived_output(operation, &action.args, &execution)
                    .await
            }
            _ => {
                let work = self.actions.file_operation(
                    operation.clone(),
                    local_id.clone(),
                    action.args,
                    execution.clone(),
                );
                Ok(slots::run_file_worker(
                    file_io.expect("admitted file operation"),
                    None,
                    execution.cancelled(),
                    self.actions.io_limits,
                    work,
                )
                .await)
            }
        };
        let mut result = result.unwrap_or_else(|e| {
            ToolResultEnvelope::error("workspace action failed", e.to_string())
        });
        if let Some(mut details) = read_details {
            self.receipts.read_preview(operation, &result, &mut details);
            execution.observe_read(call, details);
        } else {
            let mut facts = json!({"truncated":result.truncated,"cleanup_incomplete":result.faults.cleanup_incomplete});
            if let Some(detail) = &result.structured {
                if *operation == ScriptOperation::RunCommand {
                    run_js::add_process_observations(&mut facts, detail);
                }
                if *operation == ScriptOperation::SaveValue {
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
                    "created",
                    "exit_code",
                    "termination",
                    "output_ref",
                    "capture_complete",
                    "quota_truncated",
                    "outcome_unknown",
                    "output_persistence_failed",
                ] {
                    if let Some(fact) = detail.get(key) {
                        facts[key] = fact.clone();
                    }
                }
            }
            self.receipts.outcome(&result, &mut facts);
            if *operation == ScriptOperation::EditFile {
                self.receipts.take_edit(&mut result, &mut facts);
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

    fn changed_binding(
        &self,
        receipt: &ScriptReceipt<'_>,
        args: &Value,
    ) -> Result<Option<ToolResultEnvelope>> {
        if receipt
            .adapter
            .is_some_and(|registered| !adapters::binding_matches(registered))
        {
            self.blocked(receipt, args, json!({"reason":"host tool binding changed"}))?;
            return Ok(Some(ToolResultEnvelope::blocked(
                "host tool binding changed",
                "The selected tool or its account changed before dispatch.",
            )));
        }
        Ok(None)
    }

    fn blocked(&self, receipt: &ScriptReceipt<'_>, args: &Value, mut facts: Value) -> Result<()> {
        self.receipts.blocked(args, &mut facts);
        self.record(receipt, "blocked", facts)
    }

    fn record(&self, receipt: &ScriptReceipt<'_>, status: &str, facts: Value) -> Result<()> {
        self.actions
            .session
            .commit_script_action(receipt.owner, receipt.event(status, facts)?)
    }
}

struct ScriptReceipt<'a> {
    owner: &'a ScriptOwner,
    id: String,
    definition: &'a ToolDefinition,
    adapter: Option<&'a RegisteredTool>,
    target: Option<String>,
}

impl ScriptReceipt<'_> {
    fn needs_record(&self) -> bool {
        !self.definition.read_only || self.adapter.is_some()
    }

    fn event(&self, status: &str, mut facts: Value) -> Result<EventPayload> {
        if let Some(binding) = self.adapter.and_then(|tool| tool.spec.binding.as_ref()) {
            facts["binding"] = json!(binding);
        }
        let mut event = json!({
            "kind":"workspace.action","ts":now_timestamp()?,"agent":self.owner.agent.as_str(),
            "turn":self.owner.turn,"tool_call_id":self.owner.tool_call_id,"action_id":self.id,
            "tool":self.definition.name,"target":self.target,"status":status
        });
        event["facts"] = facts;
        Ok(EventPayload::Unknown(event))
    }
}

// Bind the receipt to the actual selector before asking for permission. In
// particular, draft output IDs otherwise reach the executor only after dispatch.
fn action_target(operation: &ScriptOperation, args: &Value) -> Result<Option<String>> {
    use ScriptOperation as Op;
    let field = match operation {
        Op::RunCommand | Op::CreateOutput | Op::ListValues | Op::ToolSearch | Op::External(_) => {
            return Ok(None);
        }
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
        Error::InvalidArgument(format!(
            "{} requires a string {field}",
            operation.tool_name()
        ))
    })?;
    Ok(Some(target.into()))
}
