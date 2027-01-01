use std::ops::ControlFlow::{self, Break, Continue};

use tokio::sync::watch;

use crate::StopSource;
use crate::error::{Error, Result};
use crate::event::PartialReply;
use crate::tool::ToolFaults;

use super::job_slots::SlotProgress;
use super::types::{
    PermissionRequest, QueuedToolCall, SlotEvent, StepOutcome, TurnState, TurnWorker, UiEvent,
    WorkerPhase,
};

mod queued_calls;
mod stream;
#[cfg(test)]
mod tests;

#[derive(Debug)]
pub(crate) enum WorkerExit {
    Completed(crate::TurnOutput),
    Paused,
    Permission(crate::PermissionRequest),
    Cancelled,
}

/// A top-level approval releases the worker, but the same submitted batch
/// continues on reply. Keep its wait signals separate from the approval grant.
#[derive(Debug, Default)]
pub(crate) struct PausedJobWaits {
    feedback_before_wait: bool,
    controls: Option<super::batch::JobControls>,
}

#[derive(Debug)]
pub(crate) enum DriveFailure {
    Execution(Error),
    PartialReply(Error, PartialReply),
    Cleanup(Error),
}

impl DriveFailure {
    fn into_error(self) -> Error {
        match self {
            Self::Execution(error) | Self::Cleanup(error) | Self::PartialReply(error, _) => error,
        }
    }
}

impl From<Error> for DriveFailure {
    fn from(error: Error) -> Self {
        Self::Execution(error)
    }
}

enum SlotWait {
    Next,
    Drain,
}

impl super::batch::ToolBatch {
    fn stop_slots(&mut self, source: StopSource) {
        for slot in self.slots.values_mut() {
            slot.request_stop(source);
        }
    }

    // An inline write can still commit after a stop. Notify its peers promptly,
    // then keep polling the same operation until its actual result is available.
    pub(super) async fn await_inline<T>(
        &mut self,
        mut stop: watch::Receiver<Option<StopSource>>,
        operation: impl Future<Output = T>,
    ) -> T {
        if self.slots.is_empty() {
            return operation.await;
        }
        tokio::pin!(operation);
        tokio::select! {
            biased;
            source = stop.wait_for(Option::is_some) => {
                self.stop_slots(source.ok().and_then(|source| *source).unwrap_or(StopSource::Unknown));
            }
            result = &mut operation => return result,
        }
        operation.await
    }
}

impl TurnState {
    pub(super) fn publish(&mut self, event: UiEvent) {
        let address = self.conversation.as_str();
        let log = match &event {
            UiEvent::Log { record } => Some(record.clone()),
            _ => None,
        };
        self.session
            .publish(address, self.execution, self.turn, event);
        if let Some(record) = log {
            let _ = self.runtime_log_writer.push(record);
        }
    }

    fn record_faults(&self, address: &str, faults: ToolFaults) -> Result<()> {
        let output_failure = faults
            .output_persistence_failed
            .then(|| self.session.remember_foreground_output_failure(address));
        if faults.cleanup_incomplete {
            return Err(self.session.note_cleanup_failure(
                address,
                format!(
                    "agent '{address}' tool cleanup did not finish. Owned resources may remain"
                ),
            ));
        }
        output_failure.map_or(Ok(()), Err)
    }
}

impl TurnWorker {
    pub(crate) fn take_job_waits(&mut self) -> PausedJobWaits {
        debug_assert!(self.batch.slots.is_empty());
        PausedJobWaits {
            feedback_before_wait: std::mem::take(&mut self.work.feedback_before_wait),
            controls: self.batch.job_controls.take(),
        }
    }

    pub(crate) fn restore_job_waits(&mut self, waits: PausedJobWaits) {
        self.work.feedback_before_wait |= waits.feedback_before_wait;
        self.batch.job_controls = waits.controls;
    }

    pub(crate) async fn drive(&mut self) -> std::result::Result<WorkerExit, DriveFailure> {
        let mut cancel = self.work.stop.clone();
        let outcome = loop {
            if matches!(self.phase, WorkerPhase::Finished) {
                break Err(Error::InvalidEventStream(format!(
                    "agent '{}' execution ended without a durable completion",
                    self.work.conversation.as_str()
                ))
                .into());
            }
            let progress = self.advance(&mut cancel).await;
            match progress {
                Ok(Continue(())) => {}
                Ok(Break(WorkerExit::Cancelled)) => break Ok(WorkerExit::Cancelled),
                Ok(Break(exit)) => return Ok(exit),
                Err(DriveFailure::Execution(Error::ExecutionNotActive(id)))
                    if id == self.work.execution =>
                {
                    break Ok(WorkerExit::Cancelled);
                }
                Err(failure) => break Err(failure),
            }
        };

        let source = (*cancel.borrow()).unwrap_or(StopSource::Unknown);
        self.cleanup(source).await.map_err(DriveFailure::Cleanup)?;
        outcome
    }

    async fn advance(
        &mut self,
        cancel: &mut watch::Receiver<Option<StopSource>>,
    ) -> std::result::Result<ControlFlow<WorkerExit>, DriveFailure> {
        if cancel.borrow().is_some() {
            return Ok(Break(WorkerExit::Cancelled));
        }
        let waiting = (self.job_wait_required() || !self.batch.slots.is_empty())
            && !self.prepare_queued_call();
        if !waiting && matches!(self.phase, WorkerPhase::Ready) {
            if let Some((_, request)) = self.pending_approval()? {
                return Ok(Break(WorkerExit::Permission(request.clone())));
            }
            if let Some(call) = self.batch.queue.pop_front() {
                // Inline work observes cancellation while retaining ownership
                // of its dispatched result through the journal barrier.
                super::runtime_tools::advance(&mut self.work, call, &mut self.batch, None).await?;
                return Ok(Continue(()));
            }
        }
        tokio::select! {
            biased;
            _ = cancel.wait_for(Option::is_some) => Ok(Break(WorkerExit::Cancelled)),
            progress = self.poll_progress(waiting) => progress,
        }
    }

    async fn poll_progress(
        &mut self,
        waiting: bool,
    ) -> std::result::Result<ControlFlow<WorkerExit>, DriveFailure> {
        if waiting {
            self.drive_slots(SlotWait::Next).await?;
            return Ok(Continue(()));
        }
        if let WorkerPhase::Streaming(streaming) = &mut self.phase {
            let progress = Self::poll_stream_chunk(&mut self.work, streaming).await?;
            if let Some(event) = progress {
                self.work.publish(event);
                return Ok(Continue(()));
            }
        }

        let step = match std::mem::replace(&mut self.phase, WorkerPhase::Finished) {
            WorkerPhase::Ready => Box::pin(super::step::decide(&mut self.work, None)).await?,
            WorkerPhase::Streaming(streaming) => {
                super::step::finish_streaming(&mut self.work, *streaming).await?
            }
            WorkerPhase::Finished => unreachable!("checked before advancing"),
        };
        match step {
            StepOutcome::Batch(queue) => {
                debug_assert!(self.batch.slots.is_empty() && self.batch.queue.is_empty());
                self.batch.queue = queue;
                self.batch.job_controls = None;
                self.phase = WorkerPhase::Ready;
            }
            StepOutcome::Ready => self.phase = WorkerPhase::Ready,
            StepOutcome::Streaming(streaming) => self.phase = WorkerPhase::Streaming(streaming),
            StepOutcome::Paused => return Ok(Break(WorkerExit::Paused)),
            StepOutcome::Cancelled => return Ok(Break(WorkerExit::Cancelled)),
            StepOutcome::Done(output) => return Ok(Break(WorkerExit::Completed(output))),
        }
        Ok(Continue(()))
    }

    // The same slot owner consumes each completion during execution and shutdown.
    // Only the running worker can admit more calls or promote foreground work.
    async fn drive_slots(&mut self, wait: SlotWait) -> std::result::Result<(), DriveFailure> {
        let mut completion = Ok(());
        loop {
            let progress = self.wait_for_slot(self.job_wait_required()).await?;
            match progress {
                SlotProgress::Input => self.batch.waiting_for_job_input = None,
                SlotProgress::Promote(id) => {
                    let event = self.promote_job(&id)?;
                    self.work.publish(event);
                }
                SlotProgress::Event(id, event) => {
                    // Late output from a slot transferred to a Job no longer belongs here.
                    if self.batch.slots.contains_key(&id) {
                        completion = completion.and(self.slot_event(id, event));
                    }
                }
            }
            if matches!(wait, SlotWait::Next) || self.batch.slots.is_empty() {
                return completion.map_err(DriveFailure::Cleanup);
            }
        }
    }

    fn slot_event(&mut self, id: String, event: SlotEvent) -> Result<()> {
        let address = self.work.conversation.as_str();
        let job_control = matches!(event, SlotEvent::JobControlDone(_));
        let mut faults = Ok(());
        let event = match event {
            SlotEvent::Output(event) => UiEvent::ToolOutput { id, event },
            SlotEvent::Done(mut envelope) | SlotEvent::JobControlDone(mut envelope) => {
                let slot = self
                    .batch
                    .slots
                    .remove(&id)
                    .expect("the worker owns this slot");
                let source = slot
                    .stop_source
                    .or_else(|| slot.job.as_ref()?.stop_source());
                envelope.record_stop(source);
                if envelope.status == "error" {
                    self.work.tools.errors += 1;
                }
                let persisted = super::tool_exec::write_tool_result(
                    &self.work.session,
                    address,
                    self.work.execution,
                    self.work.turn,
                    &slot,
                    &envelope,
                    job_control,
                );
                // Keep cleanup evidence on journal failure, but never attribute an
                // expired worker's faults to the execution that replaced it.
                if !matches!(&persisted, Err(Error::ExecutionNotActive(_))) {
                    faults = self.work.record_faults(address, envelope.faults);
                }
                UiEvent::ToolEnd {
                    id,
                    status: envelope.status,
                    summary: envelope.summary,
                    model_content: (!envelope.model_content.is_empty())
                        .then_some(envelope.model_content),
                    result: persisted?,
                }
            }
        };
        self.work.publish(event);
        faults
    }

    pub(crate) async fn cleanup(&mut self, source: StopSource) -> Result<()> {
        self.batch.stop_slots(source);
        // Vacate the execution before draining slots. A stopped foreground job must
        // finish under its current owner and cannot be promoted while draining.
        self.work.flush_runtime_logs();
        self.phase = WorkerPhase::Finished;
        let accounting = self.work.settle_abandoned_attempt();
        let drained = if self.batch.slots.is_empty() {
            Ok(())
        } else {
            self.drive_slots(SlotWait::Drain)
                .await
                .map_err(DriveFailure::into_error)
        };
        // A failed slot still leaves undispatched siblings to settle. Only
        // queue membership proves we can cancel without guessing an outcome.
        self.cancel_queued(source).and(drained).and(accounting)
    }

    pub(crate) async fn reply_permission(
        &mut self,
        request_id: &str,
        reply: crate::permission::PermissionReply,
    ) -> Result<()> {
        self.pending_approval()?
            .filter(|(_, request)| request.id == request_id)
            .ok_or_else(|| Error::PermissionRequestNotPending(request_id.to_owned()))?;

        let work = &self.work;
        work.session
            .require_turn(work.conversation.as_str(), work.execution, work.turn)?;
        self.phase = WorkerPhase::Finished;
        let mut queued = self
            .batch
            .queue
            .pop_front()
            .expect("validated the queued action");
        if let Some(reason) = reply.denial_reason() {
            super::runtime_tools::deny(&mut self.work, queued, "host", reason)?;
        } else {
            let grant = queued
                .approval
                .take()
                .expect("validated the permission request");
            super::runtime_tools::advance(&mut self.work, queued, &mut self.batch, Some(&grant))
                .await?;
        }
        self.phase = WorkerPhase::Ready;
        Ok(())
    }

    fn pending_approval(&self) -> Result<Option<(&QueuedToolCall, &PermissionRequest)>> {
        let Some(call) = self.batch.queue.front() else {
            return Ok(None);
        };
        let Some(request) = call.approval.as_deref() else {
            return Ok(None);
        };
        if request.turn != self.work.turn
            || request.conversation != self.work.conversation
            || request.tool_call_id != call.tool_call.id
        {
            return Err(Error::InvalidEventStream(format!(
                "pending permission {} expects tool call {}, but queued tool call is {} in Turn {}",
                request.id, request.tool_call_id, call.tool_call.id, self.work.turn
            )));
        }
        Ok(Some((call, request)))
    }

    fn cancel_queued(&mut self, source: StopSource) -> Result<()> {
        if self.batch.queue.is_empty() {
            return Ok(());
        }
        let permission = self.pending_approval()?.map(|(call, _)| &call.tool_call.id);
        let calls = self.batch.queue.iter().map(|call| {
            let reason = if Some(&call.tool_call.id) == permission {
                "permission request cancelled"
            } else {
                "pending action cancelled before dispatch"
            };
            (call.tool_call.id.as_str(), reason)
        });
        self.work.session.cancel_queued_tools(
            self.work.conversation.as_str(),
            self.work.execution,
            self.work.turn,
            source,
            calls,
        )?;
        self.batch.queue.clear();
        Ok(())
    }
}

pub(super) fn find_tool_definition<'a>(
    pending: &'a TurnState,
    name: &str,
) -> Option<&'a crate::tool::ToolDefinition> {
    pending
        .resolved
        .registry
        .iter()
        .find(|tool| tool.name == name)
}
