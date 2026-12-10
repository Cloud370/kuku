use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{Notify, mpsc, oneshot};

use crate::event::StoredEvent;
use crate::session::runtime::{JobControl, ToolIoObserver};
use crate::tool::ToolResultEnvelope;

use super::job_slots::ForegroundJob;
use super::types::{
    ExecSlot, PendingRun, QueuedToolCall, SlotEvent, ToolEvent, ToolKind, WorkspaceAccess,
};

pub(crate) fn workspace_access(tool_name: &str) -> WorkspaceAccess {
    match tool_name {
        "read_file" | "stat_file" | "find_files" | "search_text" | "view_image" => {
            WorkspaceAccess::Read
        }
        "run_js" | "remove_file" | "edit_file" | "write_file" | "remember_memory"
        | "forget_memory" | "run_command" => WorkspaceAccess::Exclusive,
        _ => WorkspaceAccess::Independent,
    }
}

pub(crate) fn query_workspace_access(tool_name: &str) -> WorkspaceAccess {
    match tool_name {
        "find_files" | "search_text" => WorkspaceAccess::Independent,
        _ => workspace_access(tool_name),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "the slot receives explicit execution inputs and ownership handles"
)]
pub(crate) fn spawn_simple_slot(
    tool_call_id: String,
    conversation: Option<crate::conversation::address::ConversationAddress>,
    tool_name: String,
    args: serde_json::Value,
    summary: String,
    workspace: PathBuf,
    kuku_home: PathBuf,
    prior_events: Vec<StoredEvent>,
    event_tx: mpsc::Sender<(String, SlotEvent)>,
    config: std::sync::Arc<crate::config::Config>,
    catalog: crate::prompt::PromptCatalog,
    events_path: PathBuf,
    capacity: crate::WorkspaceExecutionHost,
    workspace_access: WorkspaceAccess,
    limits: crate::RuntimeLimits,
    io_observer: Option<Arc<ToolIoObserver>>,
) -> ExecSlot {
    let cancel = Arc::new(Notify::new());
    let cancel_clone = cancel.clone();
    let tc_id = tool_call_id.clone();
    let dispatch_tool_call_id = tool_call_id.clone();
    let dispatch_conversation = conversation
        .clone()
        .unwrap_or(crate::conversation::address::ConversationAddress::MAIN);

    tokio::spawn(async move {
        let result = if crate::tool::dispatch::is_workspace_file(&tool_name)
            || tool_name == "query_session"
        {
            SlotEvent::Done(
                run_workspace_io(
                    capacity.workspace_io(),
                    io_observer,
                    &cancel_clone,
                    limits.workspace_io,
                    move |cancelled| {
                        if tool_name == "query_session" {
                            return crate::tool::builtin::query_session(
                                &args,
                                &events_path,
                                limits.workspace_io,
                                cancelled,
                            );
                        }
                        crate::tool::dispatch::dispatch_workspace_file(
                            &tool_name,
                            &args,
                            crate::tool::builtin::common::FileScope::Prepared(&workspace),
                            &dispatch_conversation,
                            &prior_events,
                            0,
                            Some(&dispatch_tool_call_id),
                            &limits,
                            cancelled,
                        )
                        .expect("a known workspace file operation")
                    },
                )
                .await,
            )
        } else {
            tokio::select! {
                biased;
                _ = cancel_clone.notified() => cancelled_slot("cancelled"),
                r = crate::tool::dispatch::dispatch(
                    &tool_name,&args,&workspace,&kuku_home,&dispatch_conversation,&prior_events,
                    0,Some(&dispatch_tool_call_id),&config,&catalog,&events_path,&limits,&capacity,
                ) => SlotEvent::Done(r),
            }
        };
        let _ = event_tx.send((tc_id, result)).await;
    });

    ExecSlot {
        tool_call_id,
        conversation,
        kind: ToolKind::Simple,
        workspace_access,
        label: summary,
        cancel,
        job: None,
    }
}

// Claiming this gate is the last step before entering filesystem code. Once
// claimed by the worker, its actual result settles the operation.
async fn run_workspace_io(
    capacity: Arc<tokio::sync::Semaphore>,
    observer: Option<Arc<ToolIoObserver>>,
    cancel: &Notify,
    limits: crate::WorkspaceIoLimits,
    operation: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> ToolResultEnvelope + Send + 'static,
) -> ToolResultEnvelope {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::time::{Instant, sleep_until, timeout_at};

    let deadline = Instant::now() + Duration::from_millis(limits.queue_timeout_ms.get());
    let cancellation = cancel.notified();
    tokio::pin!(cancellation);
    let permit = tokio::select! {
        biased;
        _ = &mut cancellation => return ToolResultEnvelope::cancelled("workspace I/O cancelled before it started"),
        permit = timeout_at(deadline, ToolIoObserver::acquire(observer.as_deref(), capacity)) => match permit {
            Ok(Some(permit)) => permit,
            Ok(None) => return ToolResultEnvelope::error("workspace I/O capacity closed", "The operation did not start."),
            Err(_) => return workspace_queue_timeout(),
        }
    };
    let claimed = Arc::new(AtomicBool::new(false));
    let stopped = Arc::new(AtomicBool::new(false));
    let (claim, check) = (claimed.clone(), stopped.clone());
    let (started, mut worker_started) = oneshot::channel();
    let mut work = ToolIoObserver::spawn(observer.clone(), permit, move |observer| {
        if Instant::now() >= deadline || claim.swap(true, Ordering::AcqRel) {
            return workspace_queue_timeout();
        }
        if let Some(observer) = observer {
            observer.executing();
        }
        let finish_by = Instant::now() + Duration::from_millis(limits.file_timeout_ms.get());
        let _ = started.send(finish_by);
        let result = operation(&|| check.load(Ordering::Acquire) || Instant::now() >= finish_by);
        if result.status == "cancelled"
            && Instant::now() >= finish_by
            && !check.load(Ordering::Acquire)
        {
            return ToolResultEnvelope::error(
                "workspace I/O timed out",
                "The worker confirmed cancellation.",
            );
        }
        result
    });
    let mut waiting_for_start = true;
    let mut observed_start = false;
    let mut finish_by = None;
    let result = loop {
        tokio::select! {
            biased;
            outcome = &mut work => break outcome,
            _ = &mut cancellation => {
                stopped.store(true, Ordering::Release);
                if !claimed.swap(true, Ordering::AcqRel) {
                    work.abort();
                    return ToolResultEnvelope::cancelled("workspace I/O cancelled before it started");
                }
                break work.await;
            }
            _ = sleep_until(deadline), if waiting_for_start => {
                waiting_for_start = false;
                if !claimed.swap(true, Ordering::AcqRel) {
                    work.abort();
                    return workspace_queue_timeout();
                }
            }
            started = &mut worker_started, if !observed_start => {
                observed_start = true;
                waiting_for_start = false;
                finish_by = started.ok();
            }
            _ = async { sleep_until(finish_by.expect("operation has a deadline")).await }, if finish_by.is_some() => {
                finish_by = None;
                if let Some(observer) = &observer {
                    observer.confirming_after_timeout();
                }
            }
        }
    };
    result.unwrap_or_else(|error| {
        ToolResultEnvelope::error("workspace I/O worker failed", error.to_string())
    })
}

fn workspace_queue_timeout() -> ToolResultEnvelope {
    ToolResultEnvelope::error(
        "workspace I/O queue timed out",
        "The operation did not start.",
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "the command slot receives explicit execution and cancellation inputs"
)]
pub(super) fn spawn_command_slot(
    tool_call_id: String,
    conversation: Option<crate::conversation::address::ConversationAddress>,
    args: serde_json::Value,
    summary: String,
    workspace: PathBuf,
    event_tx: mpsc::Sender<(String, SlotEvent)>,
    output: Option<RetainedOutputSpec>,
    capacity: crate::WorkspaceExecutionHost,
    job: Option<(Box<ForegroundJob>, oneshot::Sender<SlotEvent>)>,
) -> ExecSlot {
    let cancel = Arc::new(Notify::new());
    let cancel_cmd = cancel.clone();
    let tc_id = tool_call_id.clone();
    let (job, completion) = job.unzip();
    let detached = job.as_ref().map(|job| job.detached_flag());

    let execution = job.as_ref().map(|job| job.execution());
    let worker_execution = execution.clone();
    let fwd_tc_id = tc_id.clone();
    let fwd_event_tx = event_tx.clone();

    tokio::spawn(async move {
        let monitor_cancel = cancel_cmd.clone();
        let work = async move {
            let operations = capacity.operations();
            let _permit = tokio::select! {
                biased;
                _=cancel_cmd.notified()=>return ToolResultEnvelope::cancelled("command cancelled before dispatch"),
                permit=async {
                    match &worker_execution {
                        Some(execution) => execution.command_capacity(operations).await,
                        None => operations.acquire_owned().await.ok(),
                    }
                }=>permit.expect("host capacity remains open"),
            };
            if let Some(execution) = &worker_execution {
                execution.waiting_for_worker();
            }
            if let Some(blocked) =
                crate::tool::builtin::run_command::changed_command_directory(&args)
            {
                return blocked;
            }
            let (tool_tx, mut tool_rx) = mpsc::channel::<crate::tool::builtin::CommandEvent>(64);

            let forward_handle = tokio::spawn(async move {
                while let Some(ce) = tool_rx.recv().await {
                    if detached
                        .as_ref()
                        .is_some_and(|detached| detached.load(std::sync::atomic::Ordering::Acquire))
                    {
                        break;
                    }
                    let te = match ce {
                        crate::tool::builtin::CommandEvent::Stdout(text) => {
                            ToolEvent::Stdout { text }
                        }
                        crate::tool::builtin::CommandEvent::Stderr(text) => {
                            ToolEvent::Stderr { text }
                        }
                    };
                    let _ = fwd_event_tx.try_send((fwd_tc_id.clone(), SlotEvent::Output(te)));
                }
            });

            let r = match output {
                Some(mut output) => {
                    use crate::tool::builtin::run_command::{
                        CommandCapture, CommandCwd, run_command_to,
                    };

                    let notify_started = || {
                        if let Some(execution) = &worker_execution {
                            execution.admitted();
                        }
                    };
                    let capture = CommandCapture::model(
                        &output.dir,
                        &output.id,
                        output.limits,
                        output.access,
                    )
                    .with_process_limits(
                        output.max_command_seconds,
                        output.max_command_memory_bytes,
                    );
                    let capture = if let Some(execution) = &worker_execution {
                        if !execution.can_start() {
                            return ToolResultEnvelope::admission_timeout();
                        }
                        capture.with_admission(
                            execution.admission_deadline(),
                            &notify_started,
                            execution.output_activity.clone(),
                        )
                    } else {
                        capture
                    };
                    let result = run_command_to(
                        &args,
                        CommandCwd::prepared(&workspace),
                        Some(tool_tx),
                        Some(cancel_cmd),
                        capture,
                    )
                    .await;
                    if result
                        .structured
                        .as_ref()
                        .is_some_and(|facts| facts["output_ref"].is_object())
                    {
                        output.retention.keep();
                    }
                    result
                }
                None => {
                    crate::tool::builtin::run_command::run_prepared_command(
                        &args,
                        &workspace,
                        Some(tool_tx),
                        Some(cancel_cmd),
                    )
                    .await
                }
            };
            let _ = forward_handle.await;
            r
        };
        let result = SlotEvent::Done(match execution {
            Some(execution) => {
                let result = execution.run(&monitor_cancel, work).await;
                execution.finish_observation();
                result
            }
            None => work.await,
        });
        if let Some(completion) = completion {
            let _ = completion.send(result);
        } else {
            let _ = event_tx.send((tc_id, result)).await;
        }
    });

    ExecSlot {
        tool_call_id,
        conversation,
        kind: ToolKind::Command { pid: None },
        workspace_access: WorkspaceAccess::Exclusive,
        label: summary,
        cancel,
        job,
    }
}

pub(crate) struct SlotDispatchArgs {
    pub(crate) io_observer: Option<Arc<ToolIoObserver>>,
    pub(crate) capacity: crate::WorkspaceExecutionHost,
    pub(crate) workspace_access: WorkspaceAccess,
    pub(crate) limits: crate::RuntimeLimits,
    pub(crate) output: Option<RetainedOutputSpec>,
    pub(crate) tool_name: String,
    pub(crate) tool_id: String,
    pub(crate) conversation: Option<crate::conversation::address::ConversationAddress>,
    pub(crate) args: serde_json::Value,
    pub(crate) summary: String,
    pub(crate) workspace: PathBuf,
    pub(crate) kuku_home: PathBuf,
    pub(crate) prior_events: Vec<StoredEvent>,
    pub(crate) event_tx: mpsc::Sender<(String, SlotEvent)>,
    pub(crate) config: std::sync::Arc<crate::config::Config>,
    pub(crate) catalog: crate::prompt::PromptCatalog,
    pub(crate) events_path: PathBuf,
}

pub(super) fn spawn_job_control(
    session: crate::Session,
    pending: &mut PendingRun,
    queued: &QueuedToolCall,
    control: JobControl,
    event_tx: mpsc::Sender<(String, SlotEvent)>,
) -> ExecSlot {
    let cancel = Arc::new(Notify::new());
    let stop = cancel.clone();
    let id = queued.tool_call.id.clone();
    let args = queued.tool_call.args.clone();
    let owner = pending.conversation.as_str().to_owned();
    let feedback =
        matches!(control, JobControl::Wait) && std::mem::take(&mut pending.feedback_before_wait);
    let skills = pending
        .skill_registry
        .as_ref()
        .map_or_else(Vec::new, |registry| registry.names().to_vec());
    tokio::spawn(async move {
        let result = super::runtime_tools::jobs::control(
            session, owner, args, stop, control, skills, feedback,
        )
        .await;
        let event = if result
            .structured
            .as_ref()
            .is_some_and(JobControl::is_result)
        {
            SlotEvent::JobControlDone(result)
        } else {
            SlotEvent::Done(result)
        };
        let _ = event_tx.send((id, event)).await;
    });
    ExecSlot {
        tool_call_id: queued.tool_call.id.clone(),
        conversation: Some(pending.conversation.clone()),
        kind: ToolKind::Simple,
        workspace_access: WorkspaceAccess::Independent,
        label: queued.display_summary.clone(),
        cancel,
        job: None,
    }
}

pub(crate) struct RetainedOutputSpec {
    pub(crate) dir: PathBuf,
    pub(crate) id: String,
    pub(crate) limits: crate::tool::builtin::run_command::output::OutputLimits,
    pub(crate) access: crate::tool::builtin::run_command::ModelOutputAccess,
    pub(crate) max_command_seconds: Option<std::num::NonZeroU32>,
    pub(crate) max_command_memory_bytes: Option<std::num::NonZeroU64>,
    pub(crate) retention: crate::session::runtime::OutputReservation,
}

pub(crate) fn dispatch_tool_slot(args: SlotDispatchArgs) -> (ExecSlot, ToolKind) {
    if args.tool_name == "run_command" {
        let slot = spawn_command_slot(
            args.tool_id,
            args.conversation,
            args.args,
            args.summary,
            args.workspace,
            args.event_tx,
            args.output,
            args.capacity,
            None,
        );
        (slot, ToolKind::Command { pid: None })
    } else if args.tool_name == "fetch_url" {
        (spawn_fetch_slot(args), ToolKind::Simple)
    } else {
        let slot = spawn_simple_slot(
            args.tool_id,
            args.conversation,
            args.tool_name,
            args.args,
            args.summary,
            args.workspace,
            args.kuku_home,
            args.prior_events,
            args.event_tx,
            args.config,
            args.catalog,
            args.events_path,
            args.capacity,
            args.workspace_access,
            args.limits,
            args.io_observer,
        );
        (slot, ToolKind::Simple)
    }
}

fn spawn_fetch_slot(args: SlotDispatchArgs) -> ExecSlot {
    let SlotDispatchArgs {
        output,
        tool_id,
        conversation,
        args,
        summary,
        workspace,
        event_tx,
        capacity,
        ..
    } = args;
    let cancel = Arc::new(Notify::new());
    let fetch_cancel = cancel.clone();
    let finished_id = tool_id.clone();
    tokio::spawn(async move {
        let retention = output
            .as_ref()
            .map(|output| crate::tool::builtin::FetchRetention {
                dir: &output.dir,
                id: &output.id,
                limits: output.limits,
                access: output.access,
            });
        let permit = tokio::select! {
            biased;
            _ = fetch_cancel.notified() => None,
            permit = capacity.operations().acquire_owned() => permit.ok(),
        };
        let result = if let Some(_permit) = permit {
            crate::tool::builtin::fetch_url(&args, &workspace, retention, &fetch_cancel).await
        } else {
            ToolResultEnvelope::cancelled("download cancelled before execution")
        };
        if let Some(mut output) = output {
            if result
                .structured
                .as_ref()
                .is_some_and(|facts| facts["output_ref"].is_object())
            {
                output.retention.keep();
            }
        }
        let _ = event_tx.send((finished_id, SlotEvent::Done(result))).await;
    });
    ExecSlot {
        tool_call_id: tool_id,
        conversation,
        kind: ToolKind::Simple,
        workspace_access: WorkspaceAccess::Independent,
        label: summary,
        cancel,
        job: None,
    }
}

fn cancelled_slot(summary: impl Into<String>) -> SlotEvent {
    SlotEvent::Done(ToolResultEnvelope {
        structured: None,
        ..ToolResultEnvelope::cancelled(summary)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn workspace_io_uses_its_own_capacity_and_returns_a_safe_queue_timeout() {
        let host = crate::WorkspaceExecutionHost::new(1, 1).unwrap();
        let _command = host.operations().acquire_owned().await.unwrap();
        let cancel = Notify::new();
        let outcome = run_workspace_io(
            host.workspace_io(),
            None,
            &cancel,
            crate::WorkspaceIoLimits::default(),
            |_| ToolResultEnvelope::ok("fixture I/O ran", "", serde_json::Value::Null),
        )
        .await;
        assert_eq!(outcome.status, "ok");

        let _io = host.workspace_io().acquire_owned().await.unwrap();
        let outcome = run_workspace_io(
            host.workspace_io(),
            None,
            &cancel,
            crate::WorkspaceIoLimits {
                queue_timeout_ms: std::num::NonZeroU64::new(20).unwrap(),
                ..Default::default()
            },
            |_| panic!("an expired write must not enter the filesystem"),
        )
        .await;
        assert_eq!(outcome.summary, "workspace I/O queue timed out");
    }

    #[test]
    fn queued_file_worker_cannot_start_after_its_deadline() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (release, held) = std::sync::mpsc::channel();
            let worker = tokio::task::spawn_blocking(move || held.recv().unwrap());
            let capacity = Arc::new(tokio::sync::Semaphore::new(1));
            let ran = Arc::new(AtomicBool::new(false));
            let entered = ran.clone();
            let outcome = run_workspace_io(
                capacity.clone(),
                None,
                &Notify::new(),
                crate::WorkspaceIoLimits {
                    queue_timeout_ms: std::num::NonZeroU64::new(20).unwrap(),
                    ..Default::default()
                },
                move |_| {
                    entered.store(true, Ordering::Release);
                    ToolResultEnvelope::ok("unexpected I/O", "", serde_json::Value::Null)
                },
            )
            .await;
            release.send(()).unwrap();
            worker.await.unwrap();
            let _permit = tokio::time::timeout(Duration::from_secs(2), capacity.acquire_owned())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(outcome.summary, "workspace I/O queue timed out");
            assert!(!ran.load(Ordering::Acquire));
        });
    }

    fn read_event(
        id: u64,
        dir: &std::path::Path,
        conversation: Option<&str>,
        content: &str,
        start_line: usize,
    ) -> StoredEvent {
        use sha2::{Digest, Sha256};

        let canonical = dir.join("visible.txt").canonicalize().unwrap();
        let raw_text = content.lines().nth(start_line - 1).unwrap();
        StoredEvent {
            id,
            payload: crate::event::EventPayload::ToolResult {
                turn: 1,
                ts: "ts".to_string(),
                conversation: conversation.map(str::to_string),
                tool_call_id: format!("read_{id}"),
                status: "ok".to_string(),
                summary: "read".to_string(),
                model_content: format!("{start_line}\t{raw_text}"),
                truncated: false,
                files_read: Vec::new(),
                files_changed: Vec::new(),
                commands_run: Vec::new(),
                memory_changed: None,
                structured: Some(serde_json::json!({
                    "kind": "file_content",
                    "canonical_path": canonical.to_string_lossy(),
                    "content_hash": format!("sha256:{:x}", Sha256::digest(content.as_bytes())),
                    "raw_text": raw_text,
                    "read_event_id": id,
                    "start_line": start_line,
                    "line_count": 1,
                    "total_lines": content.lines().count(),
                    "is_full_file_snapshot": false,
                    "cached": false,
                })),
            },
        }
    }

    fn test_config() -> std::sync::Arc<crate::config::Config> {
        std::sync::Arc::new(crate::config::test_config())
    }

    #[test]
    fn workspace_ordering_separates_reads_writes_and_independent_calls() {
        for tool_name in ["read_file", "stat_file", "find_files", "search_text"] {
            assert_eq!(
                workspace_access(tool_name),
                WorkspaceAccess::Read,
                "{tool_name}"
            );
        }
        for tool_name in [
            "edit_file",
            "write_file",
            "remember_memory",
            "forget_memory",
            "run_command",
        ] {
            assert_eq!(
                workspace_access(tool_name),
                WorkspaceAccess::Exclusive,
                "{tool_name}"
            );
        }
        for tool_name in ["fetch_url", "query_session"] {
            assert_eq!(
                workspace_access(tool_name),
                WorkspaceAccess::Independent,
                "{tool_name}"
            );
        }
    }

    #[tokio::test]
    async fn simple_slot_scopes_file_snapshot_to_active_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let path = workspace.join("visible.txt");
        let content = "alpha\nalpha\n";
        std::fs::write(&path, content).unwrap();
        let main_read = read_event(1, dir.path(), None, content, 1);
        let review_read = read_event(2, dir.path(), Some("review"), content, 2);
        let review = crate::conversation::address::ConversationAddress::parse("review").unwrap();
        let args = serde_json::json!({
            "path": "visible.txt",
            "old_text": "alpha",
            "new_text": "omega",
            "brief": "rename visible text"
        });
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(2);

        spawn_simple_slot(
            "edit_main_snapshot".to_string(),
            Some(review.clone()),
            "edit_file".to_string(),
            args.clone(),
            "edit".to_string(),
            workspace.clone(),
            dir.path().to_path_buf(),
            vec![main_read.clone()],
            event_tx.clone(),
            test_config(),
            crate::prompt::builtin_prompt_catalog(),
            dir.path().join("events.jsonl"),
            crate::WorkspaceExecutionHost::default(),
            WorkspaceAccess::Exclusive,
            crate::RuntimeLimits::default(),
            None,
        );
        let (_, denied) = event_rx.recv().await.unwrap();
        let SlotEvent::Done(result) = denied else {
            panic!("expected completed slot");
        };
        assert_eq!("error", result.status);
        assert_eq!(content, std::fs::read_to_string(&path).unwrap());

        spawn_simple_slot(
            "edit_review_snapshot".to_string(),
            Some(review),
            "edit_file".to_string(),
            args,
            "edit".to_string(),
            workspace,
            dir.path().to_path_buf(),
            vec![main_read, review_read],
            event_tx,
            test_config(),
            crate::prompt::builtin_prompt_catalog(),
            dir.path().join("events.jsonl"),
            crate::WorkspaceExecutionHost::default(),
            WorkspaceAccess::Exclusive,
            crate::RuntimeLimits::default(),
            None,
        );
        let (_, allowed) = event_rx.recv().await.unwrap();
        let SlotEvent::Done(result) = allowed else {
            panic!("expected completed slot");
        };

        assert_eq!("ok", result.status);
        assert_eq!("alpha\nomega\n", std::fs::read_to_string(path).unwrap());
    }
}
