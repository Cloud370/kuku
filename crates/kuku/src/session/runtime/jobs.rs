use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use tokio::sync::{Notify, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::event::tool::{ToolFact, ToolPhase};
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::execution::InstructionDirs;
use crate::tool::builtin::run_command::output::OutputActivity;
use crate::tool::{ToolFaults, ToolResultEnvelope};
use crate::{Error, Result};

use super::controls::command;
use super::record::{Record, State, timestamp};
use super::{
    Activation, CleanupOutcome, Input, InputSource, InputTiming, JobPage, JobResult, JobSnapshot,
    JobStatus, Session, ensure_open, load_state,
};

pub(super) const JOB_DELIVERY_PREFIX: &str = "job-completion:";
const MAX_JOB_SUMMARY_BYTES: usize = 1024;
const RECENT_JOB_COUNT: usize = 64;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) enum JobControl {
    Wait,
    Cancel,
}

impl JobControl {
    pub(crate) fn for_tool(name: &str) -> Option<Self> {
        match name {
            "wait_job" => Some(Self::Wait),
            "cancel_job" => Some(Self::Cancel),
            _ => None,
        }
    }

    pub(crate) fn result_kind(self) -> &'static str {
        match self {
            Self::Wait => "job_wait_result",
            Self::Cancel => "job_cancel_result",
        }
    }

    pub(crate) fn is_result(data: &serde_json::Value) -> bool {
        [Self::Wait, Self::Cancel]
            .into_iter()
            .any(|control| data["kind"] == control.result_kind())
    }
}

pub(crate) struct JobObservation {
    pub(crate) snapshot: JobSnapshot,
    pub(crate) delivery: Option<Box<Input>>,
}

pub(crate) struct JobRequest {
    pub(crate) agent: String,
    pub(crate) execution_id: u64,
    pub(crate) turn: u64,
    pub(crate) tool_call_id: String,
    pub(crate) tool: String,
    pub(crate) command: Option<crate::execution::CommandInvocation>,
    pub(crate) output_id: Arc<std::sync::OnceLock<String>>,
    pub(crate) output_activity: Arc<OutputActivity>,
    pub(crate) summary: String,
    pub(crate) started: Instant,
    pub(crate) lifetime_ms: u64,
    pub(crate) stop: Arc<std::sync::OnceLock<crate::StopSource>>,
    pub(crate) blocks_next_step: bool,
}

pub(super) struct JobWorker {
    pub(super) agent: String,
    cancel: Arc<Notify>,
    stop: Arc<std::sync::OnceLock<crate::StopSource>>,
    done: watch::Receiver<CleanupOutcome>,
    pub(super) join: JoinHandle<Result<()>>,
}

impl JobWorker {
    pub(super) fn cancel(&self, source: crate::StopSource) {
        let _ = self.stop.set(source);
        self.cancel.notify_one();
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct JobIndex {
    sequence: u64,
    agents: HashMap<String, AgentJobs>,
    #[serde(skip)]
    active_since: HashMap<u64, (Instant, Arc<OutputActivity>)>,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct AgentJobs {
    running: BTreeSet<u64>,
    jobs: BTreeMap<u64, JobSnapshot>,
    // An automatic promotion can outlive the Turn worker that requested it.
    // Reopening settles live Jobs, so the wait belongs only to this Session.
    #[serde(skip)]
    foreground: Option<u64>,
}

impl AgentJobs {
    fn release_foreground(&mut self, sequence: u64) {
        if self.foreground == Some(sequence) {
            self.foreground = None;
        }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub(super) struct JobReplay {
    #[serde(with = "crate::event::checkpoint_map")]
    calls: HashMap<(String, u64, String), JobCall>,
}

#[derive(serde::Serialize, serde::Deserialize)]
enum JobCall {
    Execution {
        tool: String,
        dispatched: bool,
    },
    Control {
        control: JobControl,
        job_id: Option<String>,
        dispatched: bool,
    },
}

impl JobCall {
    fn interruption_reason(&self, jobs: &JobIndex, agent: &str) -> Option<&'static str> {
        let Self::Control {
            control,
            job_id,
            dispatched: true,
        } = self
        else {
            return None;
        };
        match control {
            JobControl::Wait => Some("Job observation ended when the service stopped"),
            JobControl::Cancel => {
                // Reopen settles every known Job before pairing interrupted
                // controls. Unconfirmed cleanup remains a separate Job review.
                jobs.get(agent, job_id.as_deref()?).ok()?;
                Some("Job cancellation response was interrupted; inspect the Job's durable result")
            }
        }
    }
}

pub(super) struct JobCompletion<'a> {
    pub(super) event_id: u64,
    pub(super) agent: &'a str,
    pub(super) job_id: &'a str,
    pub(super) result: &'a JobResult,
    pub(super) status: JobStatus,
    pub(super) elapsed_ms: Option<u64>,
}

impl JobReplay {
    pub(super) fn observe(&mut self, state: &mut State, event: &StoredEvent) -> Result<()> {
        match &event.payload {
            EventPayload::ToolCall {
                turn,
                conversation: agent,
                tool_call_id,
                tool,
                ..
            } => {
                let call = match tool.as_str() {
                    "run_command" | "run_js" => JobCall::Execution {
                        tool: tool.clone(),
                        dispatched: false,
                    },
                    name => {
                        let Some(control) = JobControl::for_tool(name) else {
                            return Ok(());
                        };
                        JobCall::Control {
                            control,
                            job_id: None,
                            dispatched: false,
                        }
                    }
                };
                self.calls
                    .insert((agent.clone(), *turn, tool_call_id.clone()), call);
            }
            EventPayload::Unknown(data)
                if !self.calls.is_empty()
                    && let Some(fact) = ToolFact::read(data)
                    && let Some(id) = fact.call_id() =>
            {
                let Some(call) = self
                    .calls
                    .get_mut(&(fact.agent.into(), fact.turn, id.into()))
                else {
                    return Ok(());
                };
                if matches!(fact.phase, ToolPhase::Dispatched { .. }) {
                    match call {
                        JobCall::Execution { dispatched, .. }
                        | JobCall::Control { dispatched, .. } => {
                            *dispatched = true;
                        }
                    }
                } else if let JobCall::Control { job_id, .. } = call {
                    *job_id = data["args"]["job_id"].as_str().map(str::to_owned);
                }
            }
            EventPayload::ToolResult {
                turn,
                conversation: agent,
                tool_call_id,
                status,
                structured,
                ..
            } => {
                let call = self
                    .calls
                    .remove(&(agent.clone(), *turn, tool_call_id.clone()));
                if let (Some(data), Some(call)) = (structured, call) {
                    if status == "ok" {
                        self.observe_result(state, event, agent, *turn, data, call)?;
                    }
                }
            }
            payload => {
                if let Some((owner, turn)) = payload.terminal_turn() {
                    self.calls
                        .retain(|(agent, call_turn, _), _| agent != owner || *call_turn != turn);
                }
            }
        }
        Ok(())
    }

    pub(super) fn can_settle_control(
        &self,
        jobs: &JobIndex,
        agent: &str,
        turn: u64,
        id: &str,
    ) -> bool {
        self.calls
            .get(&(agent.into(), turn, id.into()))
            .and_then(|call| call.interruption_reason(jobs, agent))
            .is_some()
    }

    pub(super) fn settle_unanswered_controls(self, session: &Session) -> Result<()> {
        let mut state = session.inner.state.lock().unwrap();
        let mut calls = self.calls.into_iter().collect::<Vec<_>>();
        calls.sort_unstable_by(|(key, _), (other, _)| key.cmp(other));
        for ((agent, turn, id), call) in calls {
            let Some(reason) = call.interruption_reason(&state.jobs, &agent) else {
                continue;
            };
            session.append_execution_fact(
                &mut state,
                super::controls::cancelled_tool_result(
                    &agent,
                    turn,
                    &id,
                    ToolResultEnvelope::cancelled(reason),
                    None,
                )?,
            )?;
        }
        Ok(())
    }

    fn observe_result(
        &self,
        state: &mut State,
        event: &StoredEvent,
        agent: &str,
        turn: u64,
        data: &serde_json::Value,
        call: JobCall,
    ) -> Result<()> {
        match call {
            JobCall::Execution { tool, dispatched } => {
                if dispatched && data["kind"] == "job" && data["tool"] == tool {
                    state.jobs.register(event)?;
                }
            }
            JobCall::Control {
                control,
                job_id,
                dispatched,
            } => {
                if let Some(id) = job_id {
                    if dispatched && data["kind"] == control.result_kind() && data["id"] == id {
                        state.acknowledge_job_result(agent, &id, turn)?;
                    }
                }
            }
        }
        Ok(())
    }
}

impl Session {
    /// Return whether any Session-owned Job is still active.
    pub fn has_active_jobs(&self) -> bool {
        self.inner.state.lock().unwrap().jobs.has_active()
    }

    /// List each active Job's owning Agent and Job identity.
    pub fn running_jobs(&self) -> Vec<(String, String)> {
        self.inner
            .state
            .lock()
            .unwrap()
            .jobs
            .running()
            .map(|job| (job.agent.clone(), job.id.clone()))
            .collect()
    }

    /// Query the trusted host's Session view. Specify an Agent to restrict the result.
    /// Pass the returned cursor to page through older settled Jobs.
    pub fn jobs(&self, agent: Option<&str>, before: Option<u64>) -> Result<JobPage> {
        self.inner.state.lock().unwrap().host_jobs(agent, before)
    }

    pub(crate) fn jobs_before(
        &self,
        agent: &str,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<JobSnapshot>> {
        let state = self.inner.state.lock().unwrap();
        state.agent(agent)?;
        let mut page = state.jobs.page(agent, before, limit);
        for job in &mut page {
            job.command = None;
        }
        Ok(page)
    }

    /// Read only the terminal facts for scripts whose notifications were actually
    /// delivered. The journal read must not hold the Session lock.
    pub(crate) fn include_delivered_scripts(
        &self,
        agent: &str,
        jobs: &[(u64, String)],
        workspace: &Path,
        dirs: &mut InstructionDirs,
    ) -> Result<()> {
        let scripts: Vec<_> = {
            let state = self.inner.state.lock().unwrap();
            jobs.iter()
                .filter_map(|(at, id)| {
                    let job = state.jobs.get(agent, id).ok()?;
                    (job.tool == "run_js" && job.finished_at.is_some()).then(|| (*at, job.clone()))
                })
                .take(InstructionDirs::MAX_DIRECTORIES + 1)
                .collect()
        };
        dirs.omitted |= scripts.len() > InstructionDirs::MAX_DIRECTORIES;
        for (at, job) in scripts.into_iter().take(InstructionDirs::MAX_DIRECTORIES) {
            let snapshot = hydrate_job(self.events_path(), job)?.snapshot;
            if let Some(mut result) = snapshot.result
                && let Some(script) = result.take_instruction_dirs()
            {
                dirs.merge_script(&script, workspace, at);
            }
        }
        Ok(())
    }

    /// Read one Job's status and terminal facts for its owning Agent.
    pub fn job(&self, agent: &str, job_id: &str) -> Result<JobSnapshot> {
        Ok(self.observe_job(agent, job_id)?.snapshot)
    }

    /// Query a closed Session without acquiring its runtime lease.
    pub fn read_jobs(
        events_path: &Path,
        agent: Option<&str>,
        before: Option<u64>,
    ) -> Result<JobPage> {
        let (state, _) = load_state(events_path)?;
        let mut page = state.host_jobs(agent, before)?;
        page.jobs = page.jobs.into_iter().map(offline_snapshot).collect();
        Ok(page)
    }

    /// Read one offline Job, marking a missing terminal outcome as interrupted.
    pub fn read_job(events_path: &Path, agent: &str, job_id: &str) -> Result<JobSnapshot> {
        let (state, _) = load_state(events_path)?;
        state.agent(agent)?;
        let snapshot = state.jobs.get(agent, job_id)?.clone();
        Ok(hydrate_job(events_path, offline_snapshot(snapshot))?.snapshot)
    }

    /// A small as-of snapshot for a model request while other work is running.
    pub(crate) fn work_timing(&self, agent: &str) -> Result<Option<serde_json::Value>> {
        let state = self.inner.state.lock().unwrap();
        let Some(jobs) = state
            .jobs
            .agents
            .get(agent)
            .filter(|jobs| !jobs.running.is_empty())
        else {
            return Ok(None);
        };
        let active = jobs
            .running
            .iter()
            .rev()
            .take(8)
            .map(|sequence| {
                let job = state.jobs.observe_snapshot(&jobs.jobs[sequence]);
                serde_json::json!({"job_id":job.id, "tool":job.tool, "status":job.status,
                "elapsed_ms":job.elapsed_ms, "last_output_age_ms":job.last_output_age_ms,
                "output_bytes":job.output_bytes, "output_id":job.output_id})
            })
            .collect::<Vec<_>>();
        let mut facts =
            serde_json::json!({"running_jobs":active, "running_count":jobs.running.len()});
        let now = (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64;
        let inputs = &state.agent(agent)?.accepted;
        if let Some(received) = inputs
            .iter()
            .rev()
            .find(|d| matches!(d.input.source, InputSource::User | InputSource::Host(_)))
            .and_then(|d| d.received_ms)
        {
            facts["latest_user_input_age_ms"] = now.saturating_sub(received).max(0).into();
        }
        if let Some(delivery) = inputs.last() {
            facts["latest_input_source"] = serde_json::to_value(&delivery.input.source)?;
            if let Some(received) = delivery.received_ms {
                facts["latest_input_age_ms"] = now.saturating_sub(received).max(0).into();
            }
        }
        Ok(Some(facts))
    }

    /// Wait for a Job's terminal state without changing its lifetime.
    pub async fn wait_job(&self, agent: &str, job_id: &str) -> Result<JobSnapshot> {
        Ok(self.wait_job_observation(agent, job_id).await?.snapshot)
    }

    pub(crate) async fn wait_job_observation(
        &self,
        agent: &str,
        job_id: &str,
    ) -> Result<JobObservation> {
        if let Some(done) = self.job_settlement(agent, job_id)?
            && let Err(error) = await_job_cleanup(done).await
        {
            return self.wait_outcome(agent, job_id)?.ok_or(error);
        }
        if let Some(outcome) = self.wait_outcome(agent, job_id)? {
            return Ok(outcome);
        }
        // Shutdown owns the workers after removing them from the live map.
        let closing = self.inner.close_result.lock().unwrap().clone();
        if let Some(mut closing) = closing {
            let _ = closing.wait_for(Option::is_some).await;
        }
        self.wait_outcome(agent, job_id)?
            .ok_or_else(|| interrupted_job(job_id))
    }

    fn job_settlement(
        &self,
        agent: &str,
        job_id: &str,
    ) -> Result<Option<watch::Receiver<CleanupOutcome>>> {
        let state = self.inner.state.lock().unwrap();
        state.agent(agent)?;
        if state.jobs.get(agent, job_id)?.status != JobStatus::Running {
            return Ok(None);
        }
        let worker = self
            .inner
            .job_workers
            .lock()
            .unwrap()
            .get(job_id)
            .map(|worker| worker.done.clone());
        if worker.is_none() && !state.closing {
            self.ensure_journal_healthy()?;
            return Err(interrupted_job(job_id));
        }
        Ok(worker)
    }

    /// Request cancellation of one owned Job and await its terminal cleanup.
    pub async fn cancel_job(
        &self,
        agent: &str,
        job_id: &str,
        requester: crate::StopRequester,
    ) -> Result<JobSnapshot> {
        Ok(self
            .cancel_job_observation(agent, job_id, requester.into())
            .await?
            .snapshot)
    }

    pub(crate) async fn cancel_job_observation(
        &self,
        agent: &str,
        job_id: &str,
        source: crate::StopSource,
    ) -> Result<JobObservation> {
        let done = {
            let state = self.inner.state.lock().unwrap();
            state.agent(agent)?;
            if state.jobs.get(agent, job_id)?.status == JobStatus::Running {
                ensure_open(&state)?;
                let workers = self.inner.job_workers.lock().unwrap();
                let worker = workers.get(job_id).ok_or_else(|| {
                    Error::InvalidEventStream(format!("job '{job_id}' has no live worker"))
                })?;
                worker.cancel(source);
                Some(worker.done.clone())
            } else {
                None
            }
        };
        if let Some(done) = done
            && let Err(error) = await_job_cleanup(done).await
        {
            let observed = self.observe_job(agent, job_id)?;
            if observed.snapshot.finished_at.is_some() {
                return Ok(observed);
            }
            return Err(error);
        }
        self.observe_job(agent, job_id)
    }

    /// Acknowledge the known uncertainty of the selected Job, permitting new work.
    /// The original Job and its cleanup evidence remain in the journal.
    pub fn review_job_cleanup(
        &self,
        command_id: &str,
        address: &str,
        job_id: &str,
    ) -> Result<super::Receipt> {
        let command = command(
            command_id,
            address,
            &("review_job_cleanup", address, job_id),
        )?;
        let mut state = self.inner.state.lock().unwrap();
        ensure_open(&state)?;
        if let Some(receipt) = state.retry(command_id, &command.fingerprint)? {
            return Ok(receipt);
        }
        let agent = state.agent(address)?;
        if agent.snapshot.job_needing_review() != Some(job_id) {
            return Err(Error::InvalidArgument(format!(
                "job '{job_id}' is not the current cleanup review"
            )));
        }
        self.commit(
            &mut state,
            Record::JobCleanupReviewed {
                command,
                address: address.into(),
                job_id: job_id.into(),
            },
        )?;
        if state
            .agent(address)?
            .snapshot
            .job_needing_review()
            .is_none()
        {
            self.schedule_locked(&mut state, address)?;
        }
        Ok(state.commands[command_id].1.clone())
    }

    pub(crate) fn job_needing_review(&self, address: &str) -> Result<Option<String>> {
        let state = self.inner.state.lock().unwrap();
        self.ensure_journal_healthy()?;
        Ok(state
            .agent(address)?
            .snapshot
            .job_needing_review()
            .map(str::to_owned))
    }

    pub(crate) fn active_jobs(&self, agent: &str) -> usize {
        self.inner.state.lock().unwrap().jobs.running_count(agent)
    }

    pub(crate) fn foreground_job_id(&self, agent: &str, turn: u64) -> Option<String> {
        let state = self.inner.state.lock().unwrap();
        state.jobs.foreground(agent, turn).map(|job| job.id.clone())
    }

    pub(crate) async fn wait_for_job_input(
        &self,
        agent: &str,
        skill_names: &[String],
        job_id: &str,
    ) -> Result<()> {
        let Some(done) = self.job_settlement(agent, job_id)? else {
            return Ok(());
        };
        tokio::select! {
            biased;
            result = await_job_cleanup(done) => {
                if let Err(error) = result && self.wait_outcome(agent, job_id)?.is_none() {
                    return Err(error);
                }
                Ok(())
            },
            input = self.wait_for_step_input(agent, skill_names, super::StepWait::Foreground) => {
                input?;
                // Steering releases this wait even if the Job keeps running.
                let mut state = self.inner.state.lock().unwrap();
                if let Some(jobs) = state.jobs.agents.get_mut(agent)
                    && let Some(sequence) = job_sequence(job_id)
                {
                    jobs.release_foreground(sequence);
                }
                Ok(())
            }
        }
    }

    pub(crate) fn detach_job<F>(
        &self,
        request: JobRequest,
        cancel: Arc<Notify>,
        skills: &[String],
        completion: impl FnOnce(bool) -> F,
    ) -> Result<(String, ToolResultEnvelope)>
    where
        F: Future<Output = ToolResultEnvelope> + Send + 'static,
    {
        let mut state = self.inner.state.lock().unwrap();
        let agent =
            self.executing_turn(&state, &request.agent, request.execution_id, request.turn)?;
        let steered = request.blocks_next_step
            && agent
                .admissible_step_input(skills, super::StepWait::Foreground)
                .is_some();
        let envelope = self.register_job(&mut state, &request)?;
        let id = job_id(state.jobs.sequence);
        let worker_id = id.clone();
        let worker_agent = request.agent.clone();
        let session = self.clone();
        let started = request.started;
        let (complete, done) = watch::channel(None);
        let completion = completion(steered);
        let stop = request.stop.clone();
        let join = tokio::spawn(async move {
            let outcome = match tokio::spawn(completion).await {
                Ok(outcome) => outcome,
                Err(error) => {
                    unconfirmed_result(format!("Job worker ended before confirmation: {error}"))
                }
            };
            let result = session.finish_job(
                &worker_agent,
                &worker_id,
                outcome,
                elapsed_ms(started),
                &stop,
            );
            let _ = complete.send(Some(
                result.as_ref().map(|_| ()).map_err(ToString::to_string),
            ));
            result
        });
        let mut workers = self.inner.job_workers.lock().unwrap();
        workers.retain(|_, worker| !worker.join.is_finished());
        workers.insert(
            id.clone(),
            JobWorker {
                agent: request.agent,
                cancel,
                stop: request.stop,
                done,
                join,
            },
        );
        Ok((id, envelope))
    }

    pub(super) fn recover_jobs(
        &self,
        scripts: &mut super::script_permissions::InterruptedScripts,
    ) -> Result<()> {
        let jobs = self.inner.state.lock().unwrap().jobs.unsettled();
        for job in jobs {
            let summary = "Job interrupted before a durable terminal outcome; inspect side effects before rerunning";
            let mut evidence = String::new();
            let mut result = JobResult {
                stop_source: Some(crate::StopSource::Unknown),
                status: "interrupted".into(),
                summary: summary.into(),
                structured: None,
                truncated: false,
                output_persistence_failed: false,
                cleanup_incomplete: true,
            };
            scripts.recover_job(&job, &mut result, &mut evidence)?;
            let delivery = self.job_delivery(
                &job,
                JobStatus::Interrupted,
                &mut result,
                evidence.trim_start(),
                None,
            );
            self.commit(
                &mut self.inner.state.lock().unwrap(),
                Record::JobFinished {
                    job_id: job.id,
                    agent: job.agent,
                    turn: job.turn,
                    result,
                    status: JobStatus::Interrupted,
                    elapsed_ms: None,
                    delivery: Box::new(delivery),
                },
            )?;
        }
        Ok(())
    }

    pub(super) fn cancel_owned_jobs(
        &self,
        jobs: &JobIndex,
        agent: &str,
        source: crate::StopSource,
    ) -> BTreeMap<String, watch::Receiver<CleanupOutcome>> {
        self.inner
            .job_workers
            .lock()
            .unwrap()
            .iter()
            .filter(|(id, worker)| {
                worker.agent == agent
                    && jobs
                        .get(agent, id)
                        .is_ok_and(|job| job.status == JobStatus::Running)
            })
            .map(|(id, worker)| {
                worker.cancel(source);
                (id.clone(), worker.done.clone())
            })
            .collect()
    }

    pub(crate) fn publish_script_output(
        &self,
        agent: &str,
        turn: u64,
        call: &str,
        output: &std::sync::OnceLock<String>,
        id: &str,
    ) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        // Publication and promotion use the same state lock so either the handle
        // or a later attachment records the ID, even at the observation boundary.
        if let Some(job_id) = state.jobs.agents.get(agent).and_then(|jobs| {
            jobs.running
                .iter()
                .map(|seq| &jobs.jobs[seq])
                .find(|job| job.turn == turn && job.tool_call_id == call)
                .map(|job| job.id.clone())
        }) {
            self.commit(
                &mut state,
                Record::JobOutputPublished {
                    agent: agent.into(),
                    job_id,
                    output_id: id.into(),
                },
            )?;
        }
        let _ = output.set(id.into());
        Ok(())
    }

    fn register_job(&self, state: &mut State, request: &JobRequest) -> Result<ToolResultEnvelope> {
        let sequence = state
            .jobs
            .sequence
            .checked_add(1)
            .ok_or_else(|| Error::InvalidEventStream("Job identities exhausted".into()))?;
        let id = job_id(sequence);
        let title = bounded(&request.summary, MAX_JOB_SUMMARY_BYTES);
        let summary = format!("{id} running: {title}");
        let mut facts = json!({
            "kind": "job",
            "job_id": id,
            "status": JobStatus::Running,
            "on_session_close": "cancel",
            "tool": request.tool,
            "title": title,
            "elapsed_ms": elapsed_ms(request.started),
            "timeout_ms": request.lifetime_ms,
            "output_id": request.output_id.get(),
        });
        let mut model_view = facts.clone();
        model_view["completion_delivery"] = json!("automatic");
        // Keep display facts separate from the provider receipt.
        if let Some(command) = &request.command {
            facts["command"] = serde_json::to_value(command)?;
        }
        if request.blocks_next_step {
            facts["blocks_next_step"] = json!(true);
        }
        let envelope = ToolResultEnvelope::ok(&summary, serde_json::to_string(&model_view)?, facts);
        let event = self.append_execution_fact(
            state,
            EventPayload::ToolResult {
                turn: request.turn,
                ts: timestamp()?,
                conversation: request.agent.clone(),
                tool_call_id: request.tool_call_id.clone(),
                status: envelope.status.clone(),
                summary,
                model_content: envelope.model_content.clone(),
                truncated: false,
                structured: envelope.structured.clone(),
            },
        )?;
        state.jobs.register(&event)?;
        state
            .jobs
            .active_since
            .insert(sequence, (request.started, request.output_activity.clone()));
        Ok(envelope)
    }

    fn finish_job(
        &self,
        agent: &str,
        job_id: &str,
        outcome: ToolResultEnvelope,
        elapsed_ms: u64,
        stop: &std::sync::OnceLock<crate::StopSource>,
    ) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        let job = state.jobs.get(agent, job_id)?;
        let status = JobStatus::for_result(&outcome);
        let mut result = JobResult {
            stop_source: outcome.stop_source(stop.get().copied()),
            status: outcome.status,
            summary: outcome.summary,
            structured: outcome.structured,
            truncated: outcome.truncated,
            output_persistence_failed: outcome.faults.output_persistence_failed,
            cleanup_incomplete: outcome.faults.cleanup_incomplete,
        };
        let delivery = self.job_delivery(
            job,
            status,
            &mut result,
            &outcome.model_content,
            Some(elapsed_ms),
        );
        let turn = job.turn;
        let event = self.commit(
            &mut state,
            Record::JobFinished {
                job_id: job_id.into(),
                agent: agent.into(),
                turn,
                result,
                status,
                elapsed_ms: Some(elapsed_ms),
                delivery: Box::new(delivery),
            },
        )?;
        self.activate_background_result(&mut state, agent, event)
    }

    fn job_delivery(
        &self,
        job: &JobSnapshot,
        status: JobStatus,
        result: &mut JobResult,
        model_content: &str,
        elapsed_ms: Option<u64>,
    ) -> Input {
        let mut text = format!(
            "Job {} ({}): {status:?}. {}",
            job.id, job.tool, result.summary
        );
        if let Some(source) = result.stop_source {
            text.push_str(&format!("\nStop source: {}.", source.as_str()));
        }
        if result.cleanup_incomplete {
            text.push_str("\nCleanup unconfirmed. Inspect side effects before retrying.");
        }
        if let Some(ms) = elapsed_ms {
            text.push_str(&format!("\nElapsed {ms} ms."));
        }
        let body = model_content
            .strip_prefix(result.summary.as_str())
            .and_then(|rest| {
                rest.strip_prefix('\n')
                    .or_else(|| rest.is_empty().then_some(rest))
            })
            .unwrap_or(model_content);
        if !body.is_empty() {
            text.push('\n');
            text.push_str(body);
        }
        let limit = self
            .inner
            .options
            .limits
            .max_input_bytes
            .min(self.inner.options.limits.max_preview_bytes);
        if text.len() > limit {
            result.truncated = true;
            let suffix = bounded("\n\nJob preview truncated.", limit);
            let budget = limit - suffix.len();
            text.truncate(text.floor_char_boundary(budget));
            if result.output_persistence_failed
                && let Some(data) = &result.structured
            {
                let mut header = format!("Job {} ({}): {status:?}.", job.id, job.tool);
                if let Some(source) = result.stop_source {
                    header.push_str(&format!("\nStop source: {}.", source.as_str()));
                }
                if result.cleanup_incomplete {
                    header.push_str("\nCleanup unconfirmed.");
                }
                if let Some(rows) = crate::tool::run_js::command_failure_evidence(
                    &job.tool,
                    data,
                    budget.saturating_sub(header.len() + 1),
                ) && !rows.lines().all(|row| text.lines().any(|line| line == row))
                {
                    text = format!("{header}\n{rows}");
                }
            }
            text.push_str(suffix);
        }
        Input {
            command_id: format!("{JOB_DELIVERY_PREFIX}{}", job.id),
            source: InputSource::Job(job.id.clone()),
            channel: None,
            target: job.agent.clone(),
            text,
            activation: Activation::Wake,
            correlation: Some(job.id.clone()),
            timing: InputTiming::NextStep,
            bootstrap_skill: None,
            images: Vec::new(),
        }
    }

    fn observe_job(&self, agent: &str, job_id: &str) -> Result<JobObservation> {
        let snapshot = {
            let state = self.inner.state.lock().unwrap();
            state.agent(agent)?;
            state.jobs.observe_snapshot(state.jobs.get(agent, job_id)?)
        };
        hydrate_job(self.events_path(), snapshot)
    }

    fn wait_outcome(&self, agent: &str, job_id: &str) -> Result<Option<JobObservation>> {
        let (snapshot, closed) = {
            let state = self.inner.state.lock().unwrap();
            state.agent(agent)?;
            (state.jobs.get(agent, job_id)?.clone(), state.closed)
        };
        if snapshot.status != JobStatus::Running {
            return hydrate_job(self.events_path(), snapshot).map(Some);
        }
        self.ensure_journal_healthy()?;
        if closed {
            return Err(interrupted_job(job_id));
        }
        Ok(None)
    }
}

impl State {
    fn host_jobs(&self, agent: Option<&str>, before: Option<u64>) -> Result<JobPage> {
        if let Some(agent) = agent {
            self.agent(agent)?;
        }
        if before == Some(0) {
            return Err(Error::InvalidArgument(
                "before must be a positive Job cursor".into(),
            ));
        }
        Ok(self.jobs.summaries(agent, before))
    }

    pub(super) fn validate_job_control_result(
        &self,
        payload: &EventPayload,
    ) -> Result<(String, String)> {
        let EventPayload::ToolResult {
            conversation: agent,
            status,
            structured: Some(data),
            ..
        } = payload
        else {
            return Err(Error::InvalidEventStream(
                "invalid Job control result".into(),
            ));
        };
        let id = data["id"]
            .as_str()
            .filter(|_| status == "ok" && JobControl::is_result(data))
            .ok_or_else(|| Error::InvalidEventStream("invalid Job control identity".into()))?;
        if self.jobs.get(agent, id)?.status == JobStatus::Running {
            return Err(Error::InvalidEventStream(format!(
                "Job '{id}' returned before completion"
            )));
        }
        Ok((agent.clone(), id.to_owned()))
    }
}

impl JobIndex {
    pub(super) fn attach_output(&mut self, agent: &str, id: &str, output: String) -> Result<()> {
        let job = job_sequence(id)
            .and_then(|seq| self.agents.get_mut(agent)?.jobs.get_mut(&seq))
            .filter(|job| {
                job.status == JobStatus::Running && job.tool == "run_js" && job.output_id.is_none()
            })
            .ok_or_else(|| {
                Error::InvalidEventStream(format!("invalid Job output attachment for '{id}'"))
            })?;
        job.output_id = Some(output);
        Ok(())
    }

    pub(super) fn running_count(&self, agent: &str) -> usize {
        self.agents.get(agent).map_or(0, |jobs| jobs.running.len())
    }

    pub(super) fn foreground(&self, agent: &str, turn: u64) -> Option<&JobSnapshot> {
        let jobs = self.agents.get(agent)?;
        jobs.jobs
            .get(&jobs.foreground?)
            .filter(|job| job.turn == turn)
    }

    fn register(&mut self, event: &StoredEvent) -> Result<()> {
        let EventPayload::ToolResult {
            turn,
            conversation: agent,
            tool_call_id,
            summary,
            structured: Some(data),
            ..
        } = &event.payload
        else {
            return Ok(());
        };
        if data["kind"] != "job" {
            return Ok(());
        }
        let invalid =
            || Error::InvalidEventStream(format!("invalid Job registration at event {}", event.id));
        let id = data["job_id"].as_str().ok_or_else(invalid)?;
        let sequence = job_sequence(id).ok_or_else(invalid)?;
        let tool = data["tool"].as_str().ok_or_else(invalid)?;
        if self.sequence.checked_add(1) != Some(sequence) {
            return Err(invalid());
        }
        self.sequence = sequence;
        let agent_jobs = self.agents.entry(agent.clone()).or_default();
        agent_jobs.running.insert(sequence);
        if data["blocks_next_step"] == true {
            agent_jobs.foreground = Some(sequence);
        }
        agent_jobs.jobs.insert(
            sequence,
            JobSnapshot {
                id: id.into(),
                agent: agent.clone(),
                turn: *turn,
                tool_call_id: tool_call_id.clone(),
                tool: tool.into(),
                status: JobStatus::Running,
                command: data
                    .get("command")
                    .map(|v| serde_json::from_value(v.clone()))
                    .transpose()?,
                title: bounded(
                    data["title"].as_str().unwrap_or(tool),
                    MAX_JOB_SUMMARY_BYTES,
                )
                .into(),
                summary: bounded(summary, MAX_JOB_SUMMARY_BYTES).into(),
                elapsed_ms: None,
                output_bytes: None,
                last_output_age_ms: None,
                timeout_ms: data["timeout_ms"].as_u64(),
                output_id: data["output_id"].as_str().map(str::to_owned),
                started_at: event.id,
                finished_at: None,
                result: None,
            },
        );
        Ok(())
    }

    pub(super) fn finish(&mut self, completion: JobCompletion<'_>) -> Result<()> {
        let error = || {
            Error::InvalidEventStream(format!(
                "invalid terminal event for job '{}'",
                completion.job_id
            ))
        };
        let jobs = self.agents.get_mut(completion.agent).ok_or_else(error)?;
        let sequence = job_sequence(completion.job_id).ok_or_else(error)?;
        let snapshot = jobs.jobs.get_mut(&sequence).ok_or_else(error)?;
        if snapshot.status != JobStatus::Running || completion.status == JobStatus::Running {
            return Err(error());
        }
        snapshot.status = completion.status;
        snapshot.elapsed_ms = completion.elapsed_ms;
        snapshot.summary = bounded(&completion.result.summary, MAX_JOB_SUMMARY_BYTES).into();
        snapshot.output_id = completion.result.output_id().map(str::to_owned);
        snapshot.finished_at = Some(completion.event_id);
        jobs.running.remove(&sequence);
        jobs.release_foreground(sequence);
        self.active_since.remove(&sequence);
        Ok(())
    }

    pub(super) fn get(&self, agent: &str, id: &str) -> Result<&JobSnapshot> {
        job_sequence(id)
            .and_then(|sequence| self.agents.get(agent)?.jobs.get(&sequence))
            .filter(|job| job.id == id)
            .ok_or_else(|| Error::JobNotFound {
                agent: agent.to_owned(),
                id: id.to_owned(),
            })
    }

    fn summaries<'a>(&'a self, agent: Option<&str>, before: Option<u64>) -> JobPage {
        // The registration sequence is Session-wide. Merge bounded suffixes without
        // copying large results or scanning older history on every refresh.
        let mut recent = BTreeMap::new();
        let mut active = Vec::new();
        let mut add = |owner: &'a AgentJobs| {
            if before.is_none() {
                active.extend(owner.running.iter().rev().map(|id| &owner.jobs[id]));
            }
            let upper = before.unwrap_or(u64::MAX);
            for (&id, job) in owner
                .jobs
                .range(..upper)
                .rev()
                .filter(|(_, job)| job.finished_at.is_some())
                .take(RECENT_JOB_COUNT + 1)
            {
                recent.insert(id, job);
                if recent.len() > RECENT_JOB_COUNT + 1 {
                    recent.pop_first();
                }
            }
        };
        if let Some(agent) = agent {
            if let Some(owner) = self.agents.get(agent) {
                add(owner);
            }
        } else {
            for owner in self.agents.values() {
                add(owner);
            }
        }
        let next_before = if recent.len() > RECENT_JOB_COUNT {
            recent.pop_first();
            recent.first_key_value().map(|(&id, _)| id)
        } else {
            None
        };
        active.sort_unstable_by_key(|job| std::cmp::Reverse(job.started_at));
        let jobs = active
            .into_iter()
            .chain(recent.into_values().rev())
            .map(|job| self.observe_snapshot(job))
            .collect();
        JobPage { jobs, next_before }
    }

    fn page(&self, agent: &str, before: Option<u64>, limit: usize) -> Vec<JobSnapshot> {
        self.agents
            .get(agent)
            .into_iter()
            .flat_map(|jobs| jobs.jobs.values().rev())
            .skip_while(|job| before.is_some_and(|before| job.started_at >= before))
            .take(limit)
            .map(|snapshot| self.observe_snapshot(snapshot))
            .collect()
    }

    fn observe_snapshot(&self, snapshot: &JobSnapshot) -> JobSnapshot {
        let mut snapshot = snapshot.clone();
        if let Some((started, activity)) =
            job_sequence(&snapshot.id).and_then(|sequence| self.active_since.get(&sequence))
        {
            snapshot.elapsed_ms = Some(elapsed_ms(*started));
            if let Some((at, bytes)) = activity.latest() {
                snapshot.last_output_age_ms = Some(elapsed_ms(at));
                snapshot.output_bytes = Some(bytes);
            } else {
                snapshot.output_bytes = Some(0);
            }
        }
        snapshot
    }

    fn unsettled(&self) -> Vec<JobSnapshot> {
        let mut jobs = self.running().cloned().collect::<Vec<_>>();
        jobs.sort_unstable_by_key(|job| job.started_at);
        jobs
    }

    pub(super) fn active_call(
        &self,
        agent: &str,
        turn: u64,
        tool_call_id: &str,
    ) -> Option<&JobSnapshot> {
        let jobs = self.agents.get(agent)?;
        jobs.running
            .iter()
            .map(|seq| &jobs.jobs[seq])
            .find(|job| job.turn == turn && job.tool_call_id == tool_call_id)
    }

    pub(super) fn has_active(&self) -> bool {
        self.agents.values().any(|jobs| !jobs.running.is_empty())
    }

    pub(super) fn running(&self) -> impl Iterator<Item = &JobSnapshot> {
        self.agents
            .values()
            .flat_map(|jobs| jobs.running.iter().map(|sequence| &jobs.jobs[sequence]))
    }
}

pub(super) async fn await_job_cleanup(mut done: watch::Receiver<CleanupOutcome>) -> Result<()> {
    loop {
        if let Some(result) = done.borrow().clone() {
            return result.map_err(Error::InvalidEventStream);
        }
        done.changed().await.map_err(|_| {
            Error::InvalidEventStream("Job cleanup task ended before a terminal result".into())
        })?;
    }
}

fn job_id(sequence: u64) -> String {
    format!("job-{sequence}")
}

fn job_sequence(id: &str) -> Option<u64> {
    id.strip_prefix("job-")?.parse().ok()
}

fn missing_job_result(id: &str) -> Error {
    Error::InvalidEventStream(format!(
        "terminal state for job '{id}' is missing its result"
    ))
}

fn interrupted_job(id: &str) -> Error {
    Error::InterruptedOpenTool(format!("job '{id}' has no confirmed terminal result"))
}

fn hydrate_job(events_path: &Path, mut snapshot: JobSnapshot) -> Result<JobObservation> {
    let delivery = if let Some(cursor) = snapshot.finished_at {
        let events = EventStore::read_page(events_path, cursor - 1, 1)?;
        let event = events
            .first()
            .filter(|event| event.id == cursor)
            .ok_or_else(|| missing_job_result(&snapshot.id))?;
        let Some(Record::JobFinished {
            result, delivery, ..
        }) = Record::from_event(event)?
        else {
            return Err(missing_job_result(&snapshot.id));
        };
        snapshot.result = Some(result);
        Some(delivery)
    } else {
        None
    };
    Ok(JobObservation { snapshot, delivery })
}

fn offline_snapshot(mut snapshot: JobSnapshot) -> JobSnapshot {
    if snapshot.status == JobStatus::Running {
        snapshot.status = JobStatus::Interrupted;
        snapshot.summary = "Job outcome was unconfirmed when the Session stopped".into();
        snapshot.output_id = None;
    }
    snapshot
}

fn bounded(text: &str, max_bytes: usize) -> &str {
    &text[..text.floor_char_boundary(text.len().min(max_bytes))]
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn unconfirmed_result(summary: String) -> ToolResultEnvelope {
    ToolResultEnvelope {
        faults: ToolFaults {
            cleanup_incomplete: true,
            ..ToolFaults::default()
        },
        ..ToolResultEnvelope::error(&summary, &summary)
    }
}

#[cfg(test)]
mod tests;
