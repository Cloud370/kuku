use std::future::{Future, pending};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::Result;
use crate::session::runtime::{JobRequest, ToolIoObserver};
use crate::tool::{ToolFaults, ToolResultEnvelope};

use super::runtime_tools;
use super::types::{PendingRun, QueuedToolCall, Run, RunState, SlotEvent, UiEvent};

const BACKGROUND_OBSERVATION: Duration = Duration::from_secs(1);
const DEFAULT_LIFETIME_SECONDS: u64 = 300;
const CLEANUP_GRACE: Duration = Duration::from_secs(8);

pub(super) struct ForegroundJob {
    tool: String,
    command: Option<crate::execution::CommandInvocation>,
    pub(super) output_id: Arc<std::sync::OnceLock<String>>,
    background: bool,
    started: Instant,
    observation: Duration,
    execution: JobExecution,
    completion: Option<oneshot::Receiver<SlotEvent>>,
    detached: Arc<AtomicBool>,
}

#[derive(Clone)]
pub(super) struct JobExecution {
    admitted: watch::Sender<Option<Instant>>,
    admit_by: Instant,
    finish_by: Instant,
    stop: Arc<std::sync::OnceLock<crate::StopSource>>,
    observer: Option<Arc<ToolIoObserver>>,
    pub(super) steered: Arc<AtomicBool>,
    pub(super) output_activity: Arc<crate::tool::builtin::run_command::output::OutputActivity>,
}

impl JobExecution {
    pub(super) fn admitted(&self) {
        self.admitted.send_replace(Some(Instant::now()));
        if let Some(observer) = &self.observer {
            observer.executing();
        }
    }

    pub(super) fn waiting_for_capacity(&self) {
        if let Some(observer) = &self.observer {
            observer.waiting_for_capacity();
        }
    }

    pub(super) fn waiting_for_worker(&self) {
        if let Some(observer) = &self.observer {
            observer.waiting_for_worker();
        }
    }

    pub(super) async fn command_capacity(
        &self,
        capacity: Arc<Semaphore>,
    ) -> Option<OwnedSemaphorePermit> {
        ToolIoObserver::acquire(self.observer.as_deref(), capacity).await
    }

    pub(super) fn finish_observation(&self) {
        if let Some(observer) = &self.observer {
            observer.finish();
        }
    }

    pub(super) fn can_start(&self) -> bool {
        Instant::now() < self.admit_by
    }

    pub(super) fn admission_deadline(&self) -> Instant {
        self.admit_by
    }

    pub(super) async fn run(
        &self,
        cancel: &Notify,
        work: impl Future<Output = ToolResultEnvelope> + Send + 'static,
    ) -> ToolResultEnvelope {
        let mut task = tokio::spawn(work);
        let mut admission = self.admitted.subscribe();
        let expired = async {
            let before_start = tokio::select! {
                biased;
                _ = async { admission.wait_for(Option::is_some).await.is_ok() } => false,
                _ = sleep_until(self.admit_by) => true,
            };
            if !before_start {
                sleep_until(self.finish_by).await;
            }
            before_start
        };
        let before_start = tokio::select! {
            biased;
            result = &mut task => return result.unwrap_or_else(lost_execution),
            before_start = expired => before_start,
        };
        let deadline_requested_stop = self.stop.set(crate::StopSource::Timeout).is_ok();
        cancel.notify_one();
        if let Some(observer) = &self.observer {
            observer.confirming_after_timeout();
        }
        let mut result = match timeout(CLEANUP_GRACE, &mut task).await {
            Ok(result) => result.unwrap_or_else(lost_execution),
            Err(_) => {
                task.abort();
                let mut result = ToolResultEnvelope::error(
                    "tool deadline expired before cleanup was confirmed",
                    "the original operation may have side effects; inspect its outcome before retrying",
                );
                result.faults.cleanup_incomplete = true;
                result.structured =
                    Some(serde_json::json!({"kind":"error","cleanup_incomplete":true}));
                return result;
            }
        };
        if deadline_requested_stop
            && result.status == "cancelled"
            && !result.faults.cleanup_incomplete
        {
            let summary = if before_start && self.admitted.borrow().is_none() {
                "tool admission timed out before execution started"
            } else {
                "tool execution timed out"
            };
            result.status = "error".into();
            result.summary = summary.into();
            result.model_content = format!("{summary}\n{}", result.model_content);
            mark_timeout(&mut result);
        }
        result
    }
}

fn mark_timeout(result: &mut ToolResultEnvelope) {
    let facts = result
        .structured
        .get_or_insert_with(|| serde_json::json!({"kind":"error"}));
    if let Some(facts) = facts.as_object_mut() {
        facts.insert("timed_out".into(), serde_json::Value::Bool(true));
        if facts
            .get("kind")
            .is_some_and(|kind| kind == "command_result")
        {
            facts.insert("termination".into(), serde_json::json!("timed_out"));
            facts.insert("cancelled".into(), serde_json::Value::Bool(false));
        }
    }
}

fn lost_execution(error: tokio::task::JoinError) -> ToolResultEnvelope {
    ToolResultEnvelope::output_failure(
        "tool worker stopped before reporting its outcome",
        error.to_string(),
        "tool_worker_lost",
        true,
    )
}

impl ForegroundJob {
    pub(super) fn start(
        pending: &PendingRun,
        queued: &QueuedToolCall,
        output_id: Option<String>,
    ) -> (Box<Self>, oneshot::Sender<SlotEvent>) {
        let (sender, receiver) = oneshot::channel();
        let background = queued.tool_call.args["background"] == true;
        let observation = if background {
            BACKGROUND_OBSERVATION
        } else {
            Duration::from_millis(pending.query.runtime_limits.job_foreground_wait_ms)
        };
        let started = Instant::now();
        let limits = &pending.query.runtime_limits;
        let lifetime_seconds = queued.tool_call.args["timeout"]
            .as_u64()
            .unwrap_or(DEFAULT_LIFETIME_SECONDS)
            .min(u64::from(limits.max_job_seconds.get()));
        let lifetime = Duration::from_secs(lifetime_seconds);
        let admission = Duration::from_millis(limits.job_admission_timeout_ms.get()).min(lifetime);
        let job = Self {
            tool: queued.tool_call.name.clone(),
            command: if queued.tool_call.name == "run_command" {
                crate::tool::builtin::run_command::job_invocation(&queued.tool_call.args)
            } else {
                None
            },
            output_id: Arc::new(
                output_id.map_or_else(std::sync::OnceLock::new, std::sync::OnceLock::from),
            ),
            background,
            started,
            observation,
            execution: JobExecution {
                admitted: watch::channel(None).0,
                admit_by: started + admission,
                finish_by: started + lifetime,
                stop: Default::default(),
                steered: Arc::new(AtomicBool::new(false)),
                output_activity: Arc::default(),
                observer: runtime_tools::tool_io_observer(pending, &queued.tool_call.id),
            },
            completion: Some(receiver),
            detached: Arc::new(AtomicBool::new(false)),
        };
        (Box::new(job), sender)
    }

    pub(super) fn detached_flag(&self) -> Arc<AtomicBool> {
        self.detached.clone()
    }

    pub(super) fn stop_source(&self) -> Option<crate::StopSource> {
        self.execution.stop.get().copied()
    }

    pub(super) fn stop_handle(&self) -> Arc<std::sync::OnceLock<crate::StopSource>> {
        self.execution.stop.clone()
    }

    pub(super) fn execution(&self) -> JobExecution {
        self.execution.clone()
    }
}

enum SlotProgress {
    Event(String, SlotEvent),
    Promote(String),
    Input,
    Cancel,
}

impl Run {
    pub(super) fn holds_job(&self) -> bool {
        matches!(&self.state, RunState::Pending(pending) if pending.waiting_for_job_input.is_some())
    }

    pub(super) async fn poll_tool(
        &mut self,
        wait_for_input: bool,
    ) -> Result<Option<(UiEvent, ToolFaults)>> {
        match self.wait_for_slot(wait_for_input).await? {
            SlotProgress::Event(id, event) if self.slots.contains_key(&id) => {
                self.on_slot_event(&id, event)
            }
            SlotProgress::Event(..) => Ok(None),
            SlotProgress::Promote(id) => self
                .promote_job(&id)
                .map(|event| Some((event, ToolFaults::default()))),
            SlotProgress::Input => {
                if let RunState::Pending(pending) = &mut self.state {
                    pending.waiting_for_job_input = None;
                }
                Ok(None)
            }
            SlotProgress::Cancel => {
                self.cancel();
                Ok(None)
            }
        }
    }

    fn on_slot_event(
        &mut self,
        id: &str,
        event: SlotEvent,
    ) -> Result<Option<(UiEvent, ToolFaults)>> {
        let job_control = matches!(&event, SlotEvent::JobControlDone(_));
        let event = match event {
            SlotEvent::Output(event) => UiEvent::ToolOutput {
                id: id.into(),
                event,
            },
            SlotEvent::Done(result) | SlotEvent::JobControlDone(result) => {
                let faults = result.faults;
                let event = self.finish_slot(id, result, job_control)?;
                if faults.output_persistence_failed || faults.cleanup_incomplete {
                    self.cancel_with_source(crate::StopSource::Unknown);
                }
                return Ok(Some((event, faults)));
            }
        };
        Ok(Some((event, ToolFaults::default())))
    }

    pub(super) fn job_wait_required(&self) -> bool {
        matches!(&self.state, RunState::Pending(pending) if pending.waiting_for_job_input.is_some())
    }

    async fn wait_for_slot(&mut self, wait_for_input: bool) -> Result<SlotProgress> {
        let has_active_slot = !self.slots.is_empty();
        let foreground = self.slots.values_mut().find_map(|slot| {
            slot.job
                .as_mut()
                .map(|job| (slot.tool_call_id.clone(), job))
        });
        let boundary = match &self.state {
            RunState::Pending(pending) if wait_for_input || foreground.is_some() => Some((
                runtime_tools::runtime_session(pending)?,
                pending.conversation.as_str(),
                pending
                    .skill_registry
                    .as_ref()
                    .map_or(&[][..], |registry| registry.names()),
                pending.waiting_for_job_input.as_deref(),
            )),
            _ => None,
        };
        let promotion = foreground.as_ref().map(|(_, job)| {
            (
                job.execution.admitted.subscribe(),
                job.observation,
                (!job.background).then(|| job.execution.steered.clone()),
            )
        });
        let mut receiver = foreground.map(|(id, job)| {
            (
                id,
                job.completion.as_mut().expect("foreground owns completion"),
            )
        });
        let progress = tokio::select! {
            biased;
            _ = self.cancel_token.notified() => SlotProgress::Cancel,
            input = async {
                let Some((session, agent, skills, Some(job_id))) = &boundary else { return pending().await };
                session.wait_for_job_input(agent, skills, job_id).await
            } => {
                input?;
                SlotProgress::Input
            }
            trigger = async {
                if let Some((mut admitted, observation, steered)) = promotion {
                    let started = *admitted.wait_for(Option::is_some).await.expect("job owns admission");
                    let expires = started.expect("job was admitted") + observation;
                    let Some((session, agent, skills, _)) = &boundary else { return pending().await };
                    tokio::select! {
                        _ = sleep_until(expires) => Ok::<(), crate::Error>(()),
                        input = session.wait_for_step_input(agent, skills, crate::session::runtime::StepWait::Foreground) => {
                            input?;
                            if let Some(steered) = steered {
                                steered.store(true, Ordering::Release);
                            }
                            Ok(())
                        }
                    }
                } else {
                    pending().await
                }
            } => { trigger?; ready_or_promote(receiver) },
            event = self.slot_event_rx.recv(), if has_active_slot => match event {
                Some((id, event)) => SlotProgress::Event(id, event),
                None => SlotProgress::Cancel,
            },
            outcome = async {
                let Some((id, completion)) = &mut receiver else { return pending().await };
                SlotProgress::Event(id.clone(), completion.await.unwrap_or_else(|_| worker_exited()))
            } => outcome,
        };
        Ok(progress)
    }

    fn promote_job(&mut self, id: &str) -> Result<UiEvent> {
        let RunState::Pending(pending) = &mut self.state else {
            unreachable!("Job promotion occurs at a pending tool boundary");
        };
        let slot = self.slots.get_mut(id).expect("running tool slot exists");
        let job = slot.job.as_mut().expect("slot supports Job promotion");
        let session = runtime_tools::runtime_session(pending)?;
        let (job_id, handle) = session.detach_job(
            JobRequest {
                agent: pending.conversation.as_str().to_owned(),
                execution_id: pending
                    .query
                    .runtime_execution
                    .expect("Session query has execution identity"),
                turn: pending.turn,
                tool_call_id: id.to_owned(),
                tool: job.tool.clone(),
                command: job.command.take(),
                output_id: job.output_id.clone(),
                output_activity: job.execution.output_activity.clone(),
                summary: slot.label.clone(),
                started: job.started,
                lifetime_ms: job
                    .execution
                    .finish_by
                    .duration_since(job.started)
                    .as_millis() as u64,
                stop: job.stop_handle(),
                blocks_next_step: !job.background,
            },
            slot.cancel.clone(),
            pending
                .skill_registry
                .as_ref()
                .map_or(&[], |registry| registry.names()),
            |steered| {
                if steered {
                    job.execution.steered.store(true, Ordering::Release);
                }
                job.detached.store(true, Ordering::Release);
                let receiver = job.completion.take().expect("foreground owns completion");
                async move {
                    match receiver.await.unwrap_or_else(|_| worker_exited()) {
                        SlotEvent::Done(result) => result,
                        SlotEvent::Output(_) | SlotEvent::JobControlDone(_) => {
                            unreachable!("unexpected Job completion event")
                        }
                    }
                }
            },
        )?;
        job.execution.finish_observation();
        if !job.background {
            pending.waiting_for_job_input = Some(job_id);
        }
        self.slots.remove(id);
        Ok(UiEvent::ToolEnd {
            id: id.into(),
            status: handle.status,
            summary: handle.summary,
            model_content: Some(handle.model_content),
            result: handle.structured,
        })
    }
}

fn ready_or_promote(receiver: Option<(String, &mut oneshot::Receiver<SlotEvent>)>) -> SlotProgress {
    let Some((id, receiver)) = receiver else {
        return SlotProgress::Input;
    };
    match receiver.try_recv() {
        Ok(event) => SlotProgress::Event(id, event),
        Err(oneshot::error::TryRecvError::Empty) => SlotProgress::Promote(id),
        Err(oneshot::error::TryRecvError::Closed) => SlotProgress::Event(id, worker_exited()),
    }
}

fn worker_exited() -> SlotEvent {
    SlotEvent::Done(ToolResultEnvelope::output_failure(
        "tool worker stopped before reporting its outcome",
        "execution and output could not be confirmed",
        "tool_worker_lost",
        true,
    ))
}

#[cfg(test)]
mod tests {
    use super::{SlotEvent, SlotProgress, ToolResultEnvelope, ready_or_promote};

    #[test]
    fn ready_foreground_result_wins_at_the_promotion_boundary() {
        let (sender, mut receiver) = tokio::sync::oneshot::channel();
        assert!(matches!(
            ready_or_promote(Some(("tool".into(), &mut receiver))),
            SlotProgress::Promote(id) if id == "tool"
        ));
        let result = ToolResultEnvelope::error("command failed", "exit 1");
        sender.send(SlotEvent::Done(result.clone())).unwrap();
        assert!(matches!(
            ready_or_promote(Some(("tool".into(), &mut receiver))),
            SlotProgress::Event(id, SlotEvent::Done(finished)) if id == "tool" && finished == result
        ));
    }
}
