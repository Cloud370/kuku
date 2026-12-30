use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::{Arc, mpsc as thread_channel};
use std::thread;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Notify, Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;

use crate::session::runtime::WorkspaceWorkerPermit;
use crate::tool::builtin::common::ExecutorObservation;
use crate::tool::{ToolDefinition, ToolFaults, ToolResultEnvelope};
use crate::{OutputReference, WorkspaceExecutionHost};

use super::host::{ActionCounts, bound_action_facts, bounded_json, cap_str};
use super::recovery::command_program;
use super::vm::{self, BufferedResponse, Reply, Request};
use super::{
    ScriptExecution, ScriptHost, ScriptOperation, WorkspaceScriptActionStatus,
    WorkspaceScriptFacts, WorkspaceScriptResultKind, append_recovery_evidence,
};

const HOST_CLEANUP_TIMEOUT: Duration = Duration::from_secs(5);
const NATIVE_STACK_HEADROOM: usize = 2 * 1024 * 1024;
const MAX_HOST_MESSAGE_BYTES: usize = 2048;

pub(crate) async fn execute(
    code: String,
    host: Arc<dyn ScriptHost>,
    execution: Arc<ScriptExecution>,
    host_capacity: WorkspaceExecutionHost,
    cancellation: Arc<Notify>,
) -> ToolResultEnvelope {
    let limits = &execution.limits;
    if let Err(error) = limits.validate() {
        return ToolResultEnvelope::error("invalid run_js limits", error);
    }
    if code.trim().is_empty() || code.len() > limits.source_bytes {
        return ToolResultEnvelope::error(
            "invalid run_js input",
            format!("code must contain 1–{} UTF-8 bytes", limits.source_bytes),
        );
    }
    let cancelling = cancellation.notified();
    tokio::pin!(cancelling);
    host.waiting_for_capacity();
    let admission = tokio::select! {
        biased;
        _ = &mut cancelling => return result(Finish::Cancelled, &execution, false),
        permit = host_capacity.acquire_worker() => permit,
    };
    let permit = match admission {
        Ok(permit) => permit,
        Err(error) => return result(Finish::Blocked(error.to_string()), &execution, false),
    };
    let _stop_on_drop = StopOnDrop(execution.clone());
    let methods = host.methods();
    let can_read_output = methods
        .iter()
        .any(|method| method.name == ScriptOperation::ReadOutput.name());
    host.waiting_for_worker();
    if !host.can_start() {
        return ToolResultEnvelope::admission_timeout();
    }
    let worker = match Worker::start(code, methods, execution.clone(), permit, host.clone()) {
        Ok(worker) => worker,
        Err(error) => {
            return result(
                Finish::Failed(format!("could not start run_js worker: {error}")),
                &execution,
                false,
            );
        }
    };
    host.started();
    let finish = worker
        .drive(host.clone(), execution.clone(), cancelling.as_mut())
        .await;
    let finish = if let Finish::RetainReturn(json) = finish {
        let max_bytes = execution.limits.result_bytes;
        let error = if json.len() > max_bytes {
            format!("script result exceeds {max_bytes} bytes")
        } else {
            "script result cannot be represented as inline JSON".into()
        };
        let retained = tokio::select! {
            biased;
            _ = &mut cancelling => return result(Finish::Cancelled, &execution, can_read_output),
            retained = host.retain_return(json) => retained,
        };
        match retained {
            Ok(Some(output)) => Finish::RetainedReturn(output),
            Ok(None) => Finish::Failed(format!(
                "{error}; return a small value or retain derived output"
            )),
            Err(failure) => Finish::Failed(format!("{error}; could not retain it: {failure}")),
        }
    } else {
        finish
    };
    result(finish, &execution, can_read_output)
}

struct Worker {
    requests: mpsc::Receiver<Request>,
    replies: thread_channel::Sender<Reply>,
    finished: oneshot::Receiver<Result<Value, vm::Failure>>,
}

impl Worker {
    fn start(
        code: String,
        methods: Vec<ToolDefinition>,
        execution: Arc<ScriptExecution>,
        permit: WorkspaceWorkerPermit,
        host: Arc<dyn ScriptHost>,
    ) -> std::io::Result<Self> {
        let (request_tx, requests) = mpsc::channel(execution.limits.queued_operations);
        let (replies, reply_rx) = thread_channel::channel();
        let (finish_tx, finished) = oneshot::channel();
        let native_stack = NATIVE_STACK_HEADROOM + execution.limits.stack_bytes;
        let _worker = thread::Builder::new()
            .name("kuku-workspace-script".into())
            .stack_size(native_stack)
            .spawn(move || {
                let outcome = vm::run(code, methods, execution, request_tx, reply_rx, host);
                drop(permit);
                let _ = finish_tx.send(outcome);
            })?;
        Ok(Self {
            requests,
            replies,
            finished,
        })
    }

    async fn drive(
        mut self,
        host: Arc<dyn ScriptHost>,
        execution: Arc<ScriptExecution>,
        mut cancellation: Pin<&mut impl Future<Output = ()>>,
    ) -> Finish {
        let response_capacity = Arc::new(Semaphore::new(execution.limits.host_bytes));
        let mut actions = JoinSet::new();
        let mut requests_open = true;
        let mut worker_finished = false;
        let finish = loop {
            tokio::select! {
                biased;
                _ = &mut cancellation => break Finish::Cancelled,
                _ = execution.cancelled() => break Finish::HostStopped,
                outcome = &mut self.finished => {
                    worker_finished = true;
                    break vm_finish(outcome);
                }
                Some(reply) = actions.join_next(), if !actions.is_empty() => {
                    match reply {
                        Ok(reply) => {
                            let _ = self.replies.send(reply);
                        }
                        Err(error) => {
                            execution.cleanup_incomplete.store(true, Ordering::Release);
                            break Finish::Failed(format!("workspace host operation failed: {error}"));
                        }
                    }
                }
                request = self.requests.recv(), if requests_open && actions.len() < execution.limits.active_operations => {
                    if let Some(request) = request {
                        actions.spawn(dispatch(request, host.clone(), execution.clone(), response_capacity.clone()));
                    } else {
                        requests_open = false;
                    }
                }
            }
        };
        // Record the VM deadline before cancelling pending host actions and
        // finalizing console output. A later Job cancellation may race both.
        if matches!(finish, Finish::TimedOut) {
            host.timed_out();
        }
        execution.stop();
        drop(self.requests);
        drop(self.replies);
        let cleanup = async {
            if !worker_finished {
                let _ = (&mut self.finished).await;
            }
            while let Some(outcome) = actions.join_next().await {
                if outcome.is_err() {
                    execution.cleanup_incomplete.store(true, Ordering::Release);
                }
            }
        };
        if tokio::time::timeout(HOST_CLEANUP_TIMEOUT, cleanup)
            .await
            .is_err()
        {
            execution.cleanup_incomplete.store(true, Ordering::Release);
            actions.abort_all();
        }
        finish
    }
}

#[derive(Serialize)]
struct HostReply<'a> {
    status: &'a str,
    truncated: bool,
    result: Option<&'a Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

enum Finish {
    Returned(Value),
    RetainReturn(String),
    RetainedReturn(OutputReference),
    Failed(String),
    Blocked(String),
    Cancelled,
    TimedOut,
    HostStopped,
}

struct StopOnDrop(Arc<ScriptExecution>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.stop();
    }
}

// A rounded identifier can point to a different record, even when it
// passes the remote schema. Check the serialized payload before authorization.
pub(crate) fn contains_unsafe_integer(value: &Value) -> bool {
    match value {
        Value::Number(n) => n
            .as_f64()
            .is_some_and(|n| n.abs() > super::MAX_SAFE_INTEGER as f64),
        Value::Array(values) => values.iter().any(contains_unsafe_integer),
        Value::Object(fields) => fields.values().any(contains_unsafe_integer),
        _ => false,
    }
}

async fn dispatch(
    request: Request,
    host: Arc<dyn ScriptHost>,
    execution: Arc<ScriptExecution>,
    response_capacity: Arc<Semaphore>,
) -> Reply {
    let args = serde_json::from_slice::<Value>(&request.json);
    drop(request.json);
    let response = match args {
        Ok(ref args)
            if matches!(request.op, ScriptOperation::External(_))
                && contains_unsafe_integer(args) =>
        {
            Err(
                "Number outside JavaScript's safe integer range. Pass the original digits as a string if the tool accepts one, or call the tool directly.",
            )
        }
        Ok(ref args)
            if request.expected_version.as_deref().is_some_and(|version| {
                args.get("expected_version").and_then(Value::as_str) != Some(version)
            }) =>
        {
            Err(
                "expected_version changed during JSON serialization. Pass a plain object with expected_version set to the file's content_hash.",
            )
        }
        Ok(args) if args.is_object() => {
            let result = execution
                .call(host.as_ref(), request.ordinal, request.op.clone(), args)
                .await;
            let observation = execution.take_observation(request.ordinal);
            buffer_response(
                result,
                request.op,
                observation,
                &execution,
                response_capacity,
            )
            .await
        }
        Ok(_) | Err(_) => Err("workspace host request must be a JSON object within nesting bounds"),
    };
    Reply {
        ordinal: request.ordinal,
        response,
    }
}

async fn buffer_response(
    mut envelope: ToolResultEnvelope,
    op: ScriptOperation,
    observation: Option<ExecutorObservation>,
    execution: &ScriptExecution,
    capacity: Arc<Semaphore>,
) -> Result<BufferedResponse, &'static str> {
    if execution.is_cancelled() {
        return Err("run_js has stopped");
    }
    if op == ScriptOperation::RunCommand {
        let launch_program = envelope
            .structured
            .as_ref()
            .filter(|facts| {
                matches!(
                    facts["termination"].as_str(),
                    Some("program_missing" | "start_failed")
                )
            })
            .and_then(command_program)
            .map(str::to_owned);
        if let Some(Value::Object(facts)) = &mut envelope.structured {
            facts.retain(|key, _| {
                matches!(
                    key.as_str(),
                    "exit_code"
                        | "duration_ms"
                        | "termination"
                        | "signal"
                        | "output_ref"
                        | "capture_complete"
                        | "stdout_bytes"
                        | "stderr_bytes"
                        | "inline_pipes"
                )
            });
            if let Some(program) = launch_program {
                facts.insert("program".into(), Value::String(program));
            }
        }
    } else if matches!(op, ScriptOperation::External(_))
        && let Some(Value::Object(facts)) = &mut envelope.structured
    {
        // The receipt already holds the full capture. Select the adapter's
        // payload range without interpreting any fields inside its data.
        if let Some(reference) = facts.remove("data_ref") {
            facts.insert("output_ref".into(), reference);
        }
        facts.retain(|key, _| {
            matches!(
                key.as_str(),
                "data" | "output_ref" | "capture_complete" | "hint"
            )
        });
    }
    let observation = observation.filter(|_| envelope.status == "ok");
    let error = (envelope.status != "ok").then_some({
        if envelope.model_content.is_empty() {
            envelope.summary.as_str()
        } else {
            envelope.model_content.as_str()
        }
    });
    let mut response = HostReply {
        status: &envelope.status,
        truncated: envelope.truncated,
        result: envelope.structured.as_ref(),
        error,
    };
    let limit = execution.limits.host_bytes;
    let json = match bounded_json(&response, limit) {
        Ok(json) => json,
        Err(_) if op == ScriptOperation::ReadFile && error.is_none() => {
            return Err(
                "File exceeds the host reply limit. Use tools.read_file({path, stream:true}) or request fewer lines with start_line and limit.",
            );
        }
        Err(_) => {
            // Leave room for the result and reference even if every error
            // byte needs a six-byte JSON escape.
            let message_bytes = MAX_HOST_MESSAGE_BYTES.min(limit / 24);
            response.error = error.map(|message| cap_str(message, message_bytes));
            bounded_json(&response, limit).map_err(
                |_| "workspace host response exceeds its byte limit; read a smaller range or page",
            )?
        }
    };
    drop(envelope);
    let bytes = u32::try_from(json.len()).expect("validated host reply byte limit");
    let _capacity = tokio::select! {
        biased;
        _ = execution.cancelled() => return Err("run_js has stopped"),
        permit = capacity.acquire_many_owned(bytes) => permit.map_err(|_| "workspace response queue is closed")?,
    };
    Ok(BufferedResponse {
        json,
        observation,
        _capacity,
    })
}

fn vm_finish(result: Result<Result<Value, vm::Failure>, oneshot::error::RecvError>) -> Finish {
    match result {
        Ok(Ok(value)) => Finish::Returned(value),
        Ok(Err(vm::Failure::Error(error))) => Finish::Failed(error),
        Ok(Err(vm::Failure::RetainReturn(json))) => Finish::RetainReturn(json),
        Ok(Err(vm::Failure::TimedOut)) => Finish::TimedOut,
        Ok(Err(vm::Failure::Stopped)) => Finish::HostStopped,
        Err(_) => Finish::Failed("run_js worker exited before returning a result".into()),
    }
}

impl ScriptExecution {
    fn script_facts(&self) -> (WorkspaceScriptFacts, ActionCounts) {
        let (actions, counts) = self.facts();
        let facts = WorkspaceScriptFacts {
            kind: WorkspaceScriptResultKind::WorkspaceScriptResult,
            value: Value::Null,
            output_ref: None,
            console_output_ref: None,
            console_capture_truncated: false,
            actions,
            timed_out: false,
            cleanup_incomplete: self.cleanup_incomplete.load(Ordering::Acquire),
            not_dispatched: self
                .accepted
                .load(Ordering::Acquire)
                .saturating_sub(counts.dispatched),
        };
        (facts, counts)
    }

    fn structured(&self, mut facts: WorkspaceScriptFacts) -> Value {
        let directories = self.instruction_dirs();
        bound_action_facts(&mut facts.actions);
        facts
            .into_structured(directories)
            .expect("script facts serialize to JSON")
    }

    /// The Job supervisor can lose the whole worker result on abort or panic.
    /// Preserve its failure and attach only actions already observed by the host.
    pub(crate) fn preserve_interrupted_actions(&self, outcome: &mut ToolResultEnvelope) {
        if !outcome.faults.cleanup_incomplete {
            return;
        }
        let Some(error) = outcome.structured.as_ref() else {
            return;
        };
        let Some(kind @ ("error" | "tool_worker_lost")) = error["kind"].as_str() else {
            return;
        };
        // Aborting a task does not wait for it to drop its cancellation guard.
        self.stop();
        let (mut facts, _) = self.script_facts();
        if facts.actions.is_empty() {
            return;
        }
        facts.cleanup_incomplete = true;
        facts.timed_out = error["timed_out"] == true;
        outcome.faults.output_persistence_failed |= self.failed_persistence.load(Ordering::Acquire);
        append_recovery_evidence(&mut outcome.model_content, &facts.actions, false);
        let mut structured = self.structured(facts);
        if kind == "tool_worker_lost" {
            structured["reason_code"] = kind.into();
        }
        if outcome.faults.output_persistence_failed {
            structured["output_persistence_failed"] = true.into();
        }
        outcome.structured = Some(structured);
    }
}

fn result(
    finish: Finish,
    execution: &ScriptExecution,
    can_read_output: bool,
) -> ToolResultEnvelope {
    let (mut facts, counts) = execution.script_facts();
    let dispatched = counts.dispatched;
    let not_dispatched = facts.not_dispatched;
    let failures = facts
        .actions
        .iter()
        .filter(|action| {
            action.status != WorkspaceScriptActionStatus::Ok
                || action.result["exit_code"]
                    .as_i64()
                    .is_some_and(|code| code != 0)
        })
        .count();
    let faults = ToolFaults {
        output_persistence_failed: execution.failed_persistence.load(Ordering::Acquire),
        cleanup_incomplete: facts.cleanup_incomplete,
    };
    facts.timed_out = matches!(finish, Finish::TimedOut);
    let outcome = match finish {
        Finish::Returned(value) => {
            let model_content = serde_json::to_string(&value).expect("script result is JSON");
            ToolResultEnvelope::ok(
                format!(
                    "run_js returned after {dispatched} host actions ({failures} unsuccessful)"
                ),
                model_content,
                value,
            )
        }
        Finish::RetainedReturn(output) => {
            let hint = if can_read_output {
                if output.bytes <= super::MAX_OUTPUT_TEXT_BYTES as u64 {
                    "In run_js, use await (await tools.read_output({id})).json() and return only the fields you need. For a byte range, use read_output({id, offset, limit})."
                } else {
                    "Use read_output({id, offset, limit}) for a range, or iterate (await tools.read_output({id})).chunks() in run_js."
                }
            } else {
                "The complete JSON is available to the Session owner."
            };
            let model_content = serde_json::json!({"output_ref":output,"hint":hint}).to_string();
            facts.output_ref = Some(output);
            ToolResultEnvelope::ok(
                format!(
                    "run_js saved its JSON return after {dispatched} host actions ({failures} unsuccessful)"
                ),
                model_content,
                Value::Null,
            )
        }
        Finish::RetainReturn(_) => {
            unreachable!("retention is settled before the result")
        }
        Finish::Failed(error) => ToolResultEnvelope::error("run_js failed", error),
        Finish::Blocked(error) => ToolResultEnvelope::blocked("run_js capacity unavailable", error),
        Finish::Cancelled | Finish::HostStopped if execution.stopped_for_new_input() => {
            let mut result = ToolResultEnvelope::cancelled("run_js cancelled after new input");
            result.model_content = format!(
                "run_js was cancelled because new input arrived. Host actions completed: {}. Cancelled: {}. Skipped before dispatch: {not_dispatched}.",
                counts.completed, counts.cancelled
            );
            result
        }
        Finish::HostStopped
            if facts
                .actions
                .iter()
                .any(|action| action.status == WorkspaceScriptActionStatus::Unknown) =>
        {
            ToolResultEnvelope::error(
                "run_js stopped after an unconfirmed host action",
                "Inspect the action's outcome before retrying. The script stopped without dispatching further work.",
            )
        }
        Finish::Cancelled | Finish::HostStopped => ToolResultEnvelope::cancelled("run_js stopped"),
        Finish::TimedOut => ToolResultEnvelope::error(
            "run_js timed out",
            format!(
                "run_js exhausted its {} ms JavaScript execution budget",
                execution.limits.timeout_ms
            ),
        ),
    };
    let mut result = outcome;
    if result.status == "ok" {
        facts.value = result.structured.take().unwrap_or(Value::Null);
    }
    if faults.output_persistence_failed {
        result.status = "error".into();
        result.summary = "run_js output persistence failed".into();
        result.model_content = "A host action could not persist its output.".into();
    }
    if faults.cleanup_incomplete {
        result.status = "error".into();
        result.summary = "run_js cleanup incomplete".into();
        result
            .model_content
            .push_str("\nrun_js cleanup could not be confirmed.");
    }
    if result.status != "ok" && dispatched != 0 {
        result.model_content.push_str(&format!("\nHost action results observed: {dispatched} requested actions ({failures} unsuccessful)."));
        append_recovery_evidence(&mut result.model_content, &facts.actions, can_read_output);
    }
    result.faults = faults;
    result.structured = Some(execution.structured(facts));
    result
}
