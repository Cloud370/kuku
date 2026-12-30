use std::future::{Future, pending};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout};

use crate::Result;
use crate::session::runtime::{JobRequest, ToolIoObserver};
use crate::tool::ToolResultEnvelope;

use super::runtime_tools;
use super::types::{QueuedToolCall, SlotEvent, TurnState, TurnWorker, UiEvent, WorkerPhase};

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
    observer: Arc<ToolIoObserver>,
    pub(super) steered: Arc<AtomicBool>,
    pub(super) output_activity: Arc<crate::tool::builtin::run_command::output::OutputActivity>,
}

impl JobExecution {
    pub(super) fn admitted(&self) {
        self.admitted.send_replace(Some(Instant::now()));
        self.observer.executing();
    }

    pub(super) fn waiting_for_capacity(&self) {
        self.observer.waiting_for_capacity();
    }

    pub(super) fn waiting_for_worker(&self) {
        self.observer.waiting_for_worker();
    }

    pub(super) async fn command_capacity(
        &self,
        capacity: Arc<Semaphore>,
    ) -> Option<OwnedSemaphorePermit> {
        ToolIoObserver::acquire(Some(&self.observer), capacity).await
    }

    pub(super) fn finish_observation(&self) {
        self.observer.finish();
    }

    pub(super) fn can_start(&self) -> bool {
        if Instant::now() < self.admit_by {
            return true;
        }
        let _ = self.stop.set(crate::StopSource::Timeout);
        false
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
        self.observer.confirming_after_timeout();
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
        pending: &TurnState,
        queued: &QueuedToolCall,
        output_id: Option<String>,
    ) -> (Box<Self>, oneshot::Sender<SlotEvent>) {
        let (sender, receiver) = oneshot::channel();
        let background = queued.tool_call.args["background"] == true;
        let observation = if background {
            BACKGROUND_OBSERVATION
        } else {
            Duration::from_millis(pending.session.inner.options.limits.job_foreground_wait_ms)
        };
        let started = Instant::now();
        let limits = &pending.session.inner.options.limits;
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

pub(super) enum SlotProgress {
    Event(String, SlotEvent),
    Promote(String),
    Input,
}

impl TurnWorker {
    pub(super) fn job_wait_required(&self) -> bool {
        matches!(self.phase, WorkerPhase::Ready) && self.batch.waiting_for_job_input.is_some()
    }

    pub(super) async fn wait_for_slot(&mut self, wait_for_input: bool) -> Result<SlotProgress> {
        let has_active_slot = !self.batch.slots.is_empty();
        let foreground = self.batch.slots.values_mut().find_map(|slot| {
            slot.job
                .as_mut()
                .map(|job| (slot.tool_call_id.clone(), job))
        });
        let boundary = match &self.phase {
            WorkerPhase::Ready if wait_for_input || foreground.is_some() => Some((
                self.work.session.clone(),
                self.work.conversation.as_str(),
                self.work
                    .skill_registry
                    .as_ref()
                    .map_or(&[][..], |registry| registry.names()),
                self.batch.waiting_for_job_input.as_deref(),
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
            event = self.batch.slot_event_rx.recv(), if has_active_slot => match event {
                Some((id, event)) => SlotProgress::Event(id, event),
                None => return Err(crate::Error::InvalidEventStream(
                    "tool event channel closed with active calls".into(),
                )),
            },
            outcome = async {
                let Some((id, completion)) = &mut receiver else { return pending().await };
                SlotProgress::Event(id.clone(), completion.await.unwrap_or_else(|_| worker_exited()))
            } => outcome,
        };
        Ok(progress)
    }

    pub(super) fn promote_job(&mut self, id: &str) -> Result<UiEvent> {
        debug_assert!(matches!(self.phase, WorkerPhase::Ready));
        let pending = &mut self.work;
        let slot = self
            .batch
            .slots
            .get_mut(id)
            .expect("running tool slot exists");
        let job = slot.job.as_mut().expect("slot supports Job promotion");
        let (session, execution_id) = (pending.session.clone(), pending.execution);
        let (_, handle) = session.detach_job(
            JobRequest {
                agent: pending.conversation.as_str().to_owned(),
                execution_id,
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
        self.batch.waiting_for_job_input =
            session.foreground_job_id(pending.conversation.as_str(), pending.turn);
        self.batch.slots.remove(id);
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
