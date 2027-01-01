use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{Notify, mpsc, oneshot};

use crate::conversation::address::ConversationAddress;
use crate::event::StoredEvent;
use crate::session::runtime::{JobControl, ToolIoObserver};
use crate::tool::ToolResultEnvelope;
use crate::tool::builtin::run_command::CommandCapture;

use super::job_slots::ForegroundJob;
use super::types::{
    ExecSlot, QueuedToolCall, SlotEvent, ToolEvent, ToolKind, TurnState, WorkspaceAccess,
};

pub(super) fn workspace_access(tool_name: &str) -> WorkspaceAccess {
    match tool_name {
        "read_file" | "stat_file" | "find_files" | "search_text" | "view_image" => {
            WorkspaceAccess::Read
        }
        "run_js" | "remove_file" | "edit_file" | "write_file" | "run_command" | "update_memory" => {
            WorkspaceAccess::Exclusive
        }
        _ => WorkspaceAccess::Independent,
    }
}

pub(super) struct WorkspaceSlot {
    pub(super) current_input: Option<u64>,
    pub(super) conversation: ConversationAddress,
    pub(super) workspace: PathBuf,
    pub(super) events_path: PathBuf,
    pub(super) prior_events: Vec<StoredEvent>,
    pub(super) capacity: crate::WorkspaceExecutionHost,
    pub(super) limits: crate::RuntimeLimits,
    pub(super) io_observer: Option<Arc<ToolIoObserver>>,
}

pub(super) fn spawn_workspace_slot(
    queued: &QueuedToolCall,
    event_tx: mpsc::Sender<(String, SlotEvent)>,
    slot: WorkspaceSlot,
) -> ExecSlot {
    let cancel = Arc::new(Notify::new());
    let stop = cancel.clone();
    let call = queued.tool_call.clone();
    let history_before = queued.history_before;
    let conversation = slot.conversation.clone();
    tokio::spawn(async move {
        let id = call.id.clone();
        let result = run_workspace_io(
            slot.capacity.workspace_io(),
            slot.io_observer,
            &stop,
            slot.limits.workspace_io,
            move |cancelled| {
                if call.name == "query_session" {
                    return crate::tool::builtin::query_session(
                        &call.args,
                        &slot.events_path,
                        slot.conversation.as_str(),
                        history_before,
                        slot.current_input,
                        slot.limits.workspace_io,
                        cancelled,
                    );
                }
                crate::tool::dispatch::dispatch_workspace_file(
                    &call.name,
                    &call.args,
                    crate::tool::builtin::common::FileScope::Prepared(&slot.workspace),
                    &slot.conversation,
                    &slot.prior_events,
                    0,
                    Some(&call.id),
                    &slot.limits,
                    cancelled,
                )
                .unwrap_or_else(|| {
                    ToolResultEnvelope::error(
                        "unknown tool",
                        format!("unknown tool: {}", call.name),
                    )
                })
            },
        )
        .await;
        let _ = event_tx.send((id, SlotEvent::Done(result))).await;
    });
    ExecSlot {
        tool_call_id: queued.tool_call.id.clone(),
        conversation,
        kind: ToolKind::Simple,
        workspace_access: workspace_access(&queued.tool_call.name),
        label: queued.display_summary.clone(),
        cancel,
        stop_source: None,
        job: None,
    }
}

// Capacity and the blocking pool share one queue budget. Script policy checks
// and the dispatch receipt between those waits are not time spent in either queue.
pub(super) struct WorkspaceIo {
    permit: tokio::sync::OwnedSemaphorePermit,
    queue_remaining: std::time::Duration,
}

impl WorkspaceIo {
    pub(super) async fn acquire(
        capacity: Arc<tokio::sync::Semaphore>,
        observer: Option<&ToolIoObserver>,
        limits: crate::WorkspaceIoLimits,
    ) -> Result<Self, ToolResultEnvelope> {
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_millis(limits.queue_timeout_ms.get());
        let permit = tokio::time::timeout_at(deadline, ToolIoObserver::acquire(observer, capacity))
            .await
            .map_err(|_| workspace_queue_timeout())?
            .ok_or_else(|| {
                ToolResultEnvelope::error(
                    "workspace I/O capacity closed",
                    "The operation did not start.",
                )
            })?;
        let queue_remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if queue_remaining.is_zero() {
            return Err(workspace_queue_timeout());
        }
        Ok(Self {
            permit,
            queue_remaining,
        })
    }
}

async fn run_workspace_io(
    capacity: Arc<tokio::sync::Semaphore>,
    observer: Option<Arc<ToolIoObserver>>,
    cancel: &Notify,
    limits: crate::WorkspaceIoLimits,
    operation: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> ToolResultEnvelope + Send + 'static,
) -> ToolResultEnvelope {
    let cancellation = cancel.notified();
    tokio::pin!(cancellation);
    let io = tokio::select! {
        biased;
        _ = &mut cancellation => return ToolResultEnvelope::cancelled("workspace I/O cancelled before it started"),
        acquired = WorkspaceIo::acquire(capacity, observer.as_deref(), limits) => match acquired {
            Ok(io) => io,
            Err(result) => return result,
        }
    };
    run_file_worker(io, observer, cancellation, limits, operation).await
}

// Claiming this gate is the last step before entering filesystem code. Once
// claimed by the worker, its actual result settles the operation.
pub(super) async fn run_file_worker(
    io: WorkspaceIo,
    observer: Option<Arc<ToolIoObserver>>,
    cancellation: impl Future<Output = ()>,
    limits: crate::WorkspaceIoLimits,
    operation: impl FnOnce(&(dyn Fn() -> bool + Sync)) -> ToolResultEnvelope + Send + 'static,
) -> ToolResultEnvelope {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tokio::time::{Instant, sleep_until};

    let WorkspaceIo {
        permit,
        queue_remaining,
    } = io;
    let deadline = Instant::now() + queue_remaining;
    tokio::pin!(cancellation);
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

pub(super) fn spawn_command_slot(
    pending: &TurnState,
    queued: &QueuedToolCall,
    event_tx: mpsc::Sender<(String, SlotEvent)>,
    mut output: RetainedOutputSpec,
    capacity: crate::WorkspaceExecutionHost,
) -> ExecSlot {
    use crate::tool::builtin::run_command::run_command_to;

    let (job, completion) = ForegroundJob::start(pending, queued, Some(output.id.clone()));
    let execution = job.execution();
    let first_stop = job.stop_handle();
    let detached = job.detached_flag();
    let cancel = Arc::new(Notify::new());
    let stop = cancel.clone();
    let id = queued.tool_call.id.clone();
    let args = queued.tool_call.args.clone();
    let workspace = pending.workspace.clone();
    tokio::spawn(async move {
        let worker = execution.clone();
        let cancel_cmd = stop.clone();
        let work = async move {
            let _permit = tokio::select! {
                biased;
                _ = cancel_cmd.notified() => return ToolResultEnvelope::cancelled("command cancelled before dispatch"),
                permit = worker.command_capacity(capacity.operations()) => permit.expect("host capacity remains open"),
            };
            worker.waiting_for_worker();
            if let Some(blocked) =
                crate::tool::builtin::run_command::changed_command_directory(&args)
            {
                return blocked;
            }
            if !worker.can_start() {
                return ToolResultEnvelope::admission_timeout();
            }
            let (tool_tx, mut tool_rx) = mpsc::channel::<crate::tool::builtin::CommandEvent>(64);
            let forward_handle = tokio::spawn(async move {
                while let Some(event) = tool_rx.recv().await {
                    if detached.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    let event = match event {
                        crate::tool::builtin::CommandEvent::Stdout(text) => {
                            ToolEvent::Stdout { text }
                        }
                        crate::tool::builtin::CommandEvent::Stderr(text) => {
                            ToolEvent::Stderr { text }
                        }
                    };
                    let _ = event_tx.try_send((id.clone(), SlotEvent::Output(event)));
                }
            });

            let notify_started = || worker.admitted();
            let capture = output.command_capture(None).with_job(
                worker.admission_deadline(),
                &notify_started,
                worker.output_activity.clone(),
                &first_stop,
            );
            let result =
                run_command_to(&args, &workspace, Some(tool_tx), Some(cancel_cmd), capture).await;
            output.keep_if_referenced(&result);
            let _ = forward_handle.await;
            result
        };
        let result = execution.run(&stop, work).await;
        execution.finish_observation();
        let _ = completion.send(SlotEvent::Done(result));
    });

    ExecSlot {
        tool_call_id: queued.tool_call.id.clone(),
        conversation: pending.conversation.clone(),
        kind: ToolKind::Command { pid: None },
        workspace_access: WorkspaceAccess::Exclusive,
        label: queued.display_summary.clone(),
        cancel,
        stop_source: None,
        job: Some(job),
    }
}

pub(super) fn spawn_job_control(
    session: crate::Session,
    pending: &mut TurnState,
    queued: &QueuedToolCall,
    control: JobControl,
    batch: &mut super::batch::ToolBatch,
) -> ExecSlot {
    let cancel = Arc::new(Notify::new());
    let stop = cancel.clone();
    let id = queued.tool_call.id.clone();
    let args = queued.tool_call.args.clone();
    let owner = pending.conversation.as_str().to_owned();
    let event_tx = batch.slot_event_tx.clone();
    let controls = batch
        .job_controls
        .get_or_insert_with(|| super::batch::JobControls {
            snapshot_waits: false,
            completed: tokio::sync::watch::channel(None).0,
        });
    // A single blocking sibling would keep every snapshot from reaching the model.
    if matches!(control, JobControl::Wait) {
        controls.snapshot_waits |= std::mem::take(&mut pending.feedback_before_wait);
    }
    let controls = controls.clone();
    let skills = pending
        .skill_registry
        .as_ref()
        .map_or_else(Vec::new, |registry| registry.names().to_vec());
    tokio::spawn(async move {
        let result = super::runtime_tools::jobs::control(
            session, owner, args, stop, control, skills, controls,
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
        conversation: pending.conversation.clone(),
        kind: ToolKind::Simple,
        workspace_access: WorkspaceAccess::Independent,
        label: queued.display_summary.clone(),
        cancel,
        stop_source: None,
        job: None,
    }
}

pub(super) struct RetainedOutputSpec {
    pub(super) dir: PathBuf,
    pub(super) id: String,
    pub(super) limits: crate::tool::builtin::run_command::output::OutputLimits,
    pub(super) access: crate::tool::builtin::run_command::ModelOutputAccess,
    pub(super) max_command_seconds: Option<std::num::NonZeroU32>,
    pub(super) max_command_memory_bytes: Option<std::num::NonZeroU64>,
    pub(super) retention: crate::session::runtime::OutputReservation,
}

impl RetainedOutputSpec {
    pub(super) fn command_capture(&self, script_host_bytes: Option<usize>) -> CommandCapture<'_> {
        match script_host_bytes {
            Some(bytes) => CommandCapture::script(&self.dir, &self.id, self.limits, bytes),
            None => CommandCapture::model(&self.dir, &self.id, self.limits, self.access),
        }
        .with_process_limits(self.max_command_seconds, self.max_command_memory_bytes)
    }

    pub(super) fn keep_if_referenced(&mut self, result: &ToolResultEnvelope) {
        if result
            .structured
            .as_ref()
            .is_some_and(|facts| facts["output_ref"].is_object())
        {
            self.retention.keep();
        }
    }
}

pub(super) fn spawn_fetch_slot(
    pending: &TurnState,
    queued: &QueuedToolCall,
    event_tx: mpsc::Sender<(String, SlotEvent)>,
    mut output: RetainedOutputSpec,
    capacity: crate::WorkspaceExecutionHost,
) -> ExecSlot {
    let cancel = Arc::new(Notify::new());
    let fetch_cancel = cancel.clone();
    let id = queued.tool_call.id.clone();
    let args = queued.tool_call.args.clone();
    tokio::spawn(async move {
        let retention = crate::tool::builtin::FetchRetention {
            dir: &output.dir,
            id: &output.id,
            limits: output.limits,
            access: output.access,
        };
        let permit = tokio::select! {
            biased;
            _ = fetch_cancel.notified() => None,
            permit = capacity.operations().acquire_owned() => permit.ok(),
        };
        let result = if let Some(_permit) = permit {
            crate::tool::builtin::fetch_url(&args, retention, &fetch_cancel).await
        } else {
            ToolResultEnvelope::cancelled("download cancelled before execution")
        };
        output.keep_if_referenced(&result);
        let _ = event_tx.send((id, SlotEvent::Done(result))).await;
    });
    ExecSlot {
        tool_call_id: queued.tool_call.id.clone(),
        conversation: pending.conversation.clone(),
        kind: ToolKind::Simple,
        workspace_access: WorkspaceAccess::Independent,
        label: queued.display_summary.clone(),
        cancel,
        stop_source: None,
        job: None,
    }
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

        let held = host.workspace_io().acquire_owned().await.unwrap();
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

        // The blocking pool receives only the part not spent waiting for capacity.
        let limits = crate::WorkspaceIoLimits::default();
        let wait = std::time::Duration::from_millis(20);
        let (admitted, waited) = tokio::join!(
            biased;
            WorkspaceIo::acquire(host.workspace_io(), None, limits),
            async {
                let started = tokio::time::Instant::now();
                tokio::time::sleep(wait).await;
                let waited = started.elapsed();
                drop(held);
                waited
            }
        );
        let budget = std::time::Duration::from_millis(limits.queue_timeout_ms.get());
        assert!(admitted.unwrap().queue_remaining <= budget - waited);
    }

    #[tokio::test]
    async fn file_worker_holds_capacity_until_it_confirms_a_timeout() {
        let capacity = Arc::new(tokio::sync::Semaphore::new(1));
        let limits = crate::WorkspaceIoLimits {
            file_timeout_ms: std::num::NonZeroU64::new(20).unwrap(),
            ..Default::default()
        };
        let io = WorkspaceIo::acquire(capacity.clone(), None, limits)
            .await
            .unwrap();
        let (at_boundary, reached) = oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let task = tokio::spawn(run_file_worker(
            io,
            None,
            std::future::pending(),
            limits,
            move |cancelled| {
                std::thread::sleep(std::time::Duration::from_millis(40));
                assert!(cancelled());
                at_boundary.send(()).unwrap();
                held.recv_timeout(std::time::Duration::from_secs(3))
                    .unwrap();
                ToolResultEnvelope::cancelled("confirmed")
            },
        ));
        reached.await.unwrap();
        assert_eq!(0, capacity.available_permits());
        release.send(()).unwrap();
        assert_eq!("workspace I/O timed out", task.await.unwrap().summary);
        assert_eq!(1, capacity.available_permits());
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
        conversation: &str,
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
                conversation: conversation.to_owned(),
                tool_call_id: format!("read_{id}"),
                status: "ok".to_string(),
                summary: "read".to_string(),
                model_content: format!("{start_line}\t{raw_text}"),
                truncated: false,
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

    #[test]
    fn workspace_ordering_separates_reads_writes_and_independent_calls() {
        for tool_name in ["read_file", "stat_file", "find_files", "search_text"] {
            assert_eq!(
                workspace_access(tool_name),
                WorkspaceAccess::Read,
                "{tool_name}"
            );
        }
        for tool_name in ["edit_file", "write_file", "run_command"] {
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
    async fn workspace_slot_rejects_tools_without_a_workspace_handler() {
        let dir = tempfile::tempdir().unwrap();
        let (event_tx, mut event_rx) = mpsc::channel(1);
        let call = QueuedToolCall::new(
            crate::query::types::ToolCall {
                name: "unregistered".into(),
                id: "unknown".into(),
                args: serde_json::json!({}),
                index: 0,
            },
            "unknown".into(),
        );
        spawn_workspace_slot(
            &call,
            event_tx,
            WorkspaceSlot {
                current_input: None,
                conversation: ConversationAddress::MAIN,
                workspace: dir.path().to_owned(),
                events_path: dir.path().join("events.jsonl"),
                prior_events: Vec::new(),
                capacity: crate::WorkspaceExecutionHost::default(),
                limits: crate::RuntimeLimits::default(),
                io_observer: None,
            },
        );
        let (id, SlotEvent::Done(result)) = event_rx.recv().await.unwrap() else {
            panic!("expected an error result");
        };
        assert_eq!(id, "unknown");
        assert_eq!(result.status, "error");
        assert_eq!(result.summary, "unknown tool");
    }

    #[tokio::test]
    async fn workspace_slot_scopes_file_snapshot_to_active_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().canonicalize().unwrap();
        let path = workspace.join("visible.txt");
        let content = "alpha\nalpha\n";
        std::fs::write(&path, content).unwrap();
        let main_read = read_event(1, dir.path(), "main", content, 1);
        let review_read = read_event(2, dir.path(), "review", content, 2);
        let review = crate::conversation::address::ConversationAddress::parse("review").unwrap();
        let args = serde_json::json!({
            "path": "visible.txt",
            "old_text": "alpha",
            "new_text": "omega",
            "brief": "rename visible text"
        });
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(2);

        let spawn = |id: &str, prior_events| {
            spawn_workspace_slot(
                &QueuedToolCall::new(
                    crate::query::types::ToolCall {
                        id: id.into(),
                        name: "edit_file".into(),
                        args: args.clone(),
                        index: 0,
                    },
                    "edit".into(),
                ),
                event_tx.clone(),
                WorkspaceSlot {
                    current_input: None,
                    conversation: review.clone(),
                    workspace: workspace.clone(),
                    events_path: dir.path().join("events.jsonl"),
                    prior_events,
                    capacity: crate::WorkspaceExecutionHost::default(),
                    limits: crate::RuntimeLimits::default(),
                    io_observer: None,
                },
            )
        };

        spawn("edit_main_snapshot", vec![main_read.clone()]);
        let (_, denied) = event_rx.recv().await.unwrap();
        let SlotEvent::Done(result) = denied else {
            panic!("expected completed slot");
        };
        assert_eq!("error", result.status);
        assert_eq!(content, std::fs::read_to_string(&path).unwrap());

        spawn("edit_review_snapshot", vec![main_read, review_read]);
        let (_, allowed) = event_rx.recv().await.unwrap();
        let SlotEvent::Done(result) = allowed else {
            panic!("expected completed slot");
        };

        assert_eq!("ok", result.status);
        assert_eq!("alpha\nomega\n", std::fs::read_to_string(path).unwrap());
    }
}
