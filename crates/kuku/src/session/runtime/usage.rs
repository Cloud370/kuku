use std::collections::HashMap;
use std::time::Instant;

use serde_json::Value;

use crate::event::history::event_turn;
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::provider::RequestCost;
use crate::{Error, ProviderUsage, Result};

use super::record::{AgentState, Record, State, timestamp};
use super::{AgentStatus, ContextUsage, CostTotals, ModelUsageSample, Session, UsageTotals};

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) struct SummaryRequest {
    id: String,
    turn: u64,
    #[serde(skip)]
    started: Option<Instant>,
}

pub(super) enum UnfinishedSummary {
    Cancelled,
    Interrupted(&'static str),
}

impl SummaryRequest {
    fn terminal(&self, address: &str, end: UnfinishedSummary) -> Result<EventPayload> {
        let (status, reason) = match end {
            UnfinishedSummary::Cancelled => ("cancelled", None),
            UnfinishedSummary::Interrupted(reason) => ("interrupted", Some(reason)),
        };
        let elapsed_ms = self
            .started
            .and_then(|start| u64::try_from(start.elapsed().as_millis()).ok());
        Ok(EventPayload::Unknown(serde_json::json!({
            "kind":"runtime.compaction_finished", "ts": timestamp()?, "agent": address,
            "turn": self.turn, "request_id": self.id, "status": status, "reason": reason,
            "elapsed_ms": elapsed_ms,
        })))
    }
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct AgentUsage {
    turn: Option<u64>,
    settled: bool,
    attempts: HashMap<String, ModelAttempt>,
    latest_request: Option<String>,
    // Snapshot only. The durable model_usage event owns accounting.
    #[serde(skip)]
    live_report: Option<ProviderUsage>,
    totals: UsageTotals,
    #[serde(default)]
    thinking_duration_ms: u64,
}

#[derive(Default)]
struct RequestTiming {
    elapsed_us: Option<u64>,
    ttft_us: Option<u64>,
    thinking_duration_ms: u64,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct ModelAttempt {
    context_window_tokens: Option<u32>,
    input_limit_tokens: Option<u32>,
    #[serde(default)]
    compaction: bool,
    number: u64,
    finished: bool,
}

impl AgentUsage {
    pub(super) fn settle(&mut self, turn: Option<u64>) {
        *self = Self {
            turn,
            settled: true,
            ..Self::default()
        };
    }

    pub(super) fn turn_totals(&self, turn: Option<u64>) -> UsageTotals {
        if self.has_turn(turn) {
            self.totals.clone()
        } else {
            UsageTotals::default()
        }
    }

    pub(super) fn stop_totals(&self, turn: Option<u64>) -> UsageTotals {
        let mut totals = self.turn_totals(turn);
        if self.has_turn(turn)
            && let Some(report) = &self.live_report
        {
            // A malformed provider count must never prevent cancellation.
            if add_totals(&mut totals, &reported_counts(report)).is_err() {
                return self.totals.clone();
            }
            if report.input_tokens.is_some() && report.output_tokens.is_some() {
                totals.unreported_requests -= 1;
            }
        }
        totals
    }

    fn prepare(
        &mut self,
        request: &str,
        context_window_tokens: Option<u32>,
        input_limit_tokens: Option<u32>,
        compaction: bool,
        usage: &mut UsageTotals,
    ) -> Result<()> {
        if self.attempts.contains_key(request) {
            return Ok(());
        }
        self.attempts.insert(
            request.into(),
            ModelAttempt {
                context_window_tokens,
                input_limit_tokens,
                compaction,
                number: 1,
                ..ModelAttempt::default()
            },
        );
        self.latest_request = Some(request.into());
        self.live_report = None;
        self.totals.latest_request = None;
        usage.latest_request = None;
        self.count_request(usage)
    }

    fn retry(&mut self, request: &str, retry: u64, usage: &mut UsageTotals) -> Result<()> {
        let attempt = self
            .attempts
            .get_mut(request)
            .filter(|attempt| retry > attempt.number);
        if let Some(attempt) = attempt {
            // The preceding attempt can have reported usage before the retry.
            // Attempts for a prepared request run in strict journal order.
            attempt.number = retry;
            attempt.finished = false;
            if self.latest_request.as_deref() == Some(request) {
                self.live_report = None;
                self.totals.latest_request = None;
                usage.latest_request = None;
            }
            self.count_request(usage)?;
        }
        Ok(())
    }

    fn finish(
        &mut self,
        request: &str,
        number: u64,
        report: ProviderUsage,
        timing: RequestTiming,
        cost: RequestCost,
        usage: &mut UsageTotals,
    ) -> Result<()> {
        if !self.attempts.contains_key(request) {
            self.prepare(request, None, None, false, usage)?;
        }
        let attempt = self.attempts.get_mut(request).expect("prepared request");
        if attempt.number != number || attempt.finished {
            return Ok(());
        }
        attempt.finished = true;
        let RequestTiming {
            elapsed_us,
            ttft_us,
            thinking_duration_ms,
        } = timing;
        let elapsed_us = elapsed_us.filter(|us| !attempt.compaction && *us > 0);
        let ttft_us = ttft_us.filter(|first| elapsed_us.is_some_and(|end| *first <= end));
        self.thinking_duration_ms = checked_add(self.thinking_duration_ms, thinking_duration_ms)?;
        if self.latest_request.as_deref() == Some(request) {
            self.live_report = None;
            let latest = ModelUsageSample {
                input_tokens: report.input_tokens,
                output_tokens: report.output_tokens,
                context_window_tokens: attempt.context_window_tokens,
                input_limit_tokens: attempt.input_limit_tokens,
                elapsed_us,
                ttft_us,
            };
            if !attempt.compaction
                && let Some(input_tokens) = report.input_tokens
            {
                let context = ContextUsage {
                    input_tokens,
                    input_limit_tokens: attempt
                        .input_limit_tokens
                        .or(attempt.context_window_tokens)
                        .filter(|limit| *limit > 0),
                };
                self.totals.latest_context = Some(context.clone());
                usage.latest_context = Some(context);
            }
            usage.latest_request = Some(latest.clone());
            self.totals.latest_request = Some(latest);
        }
        // A counter can fit this Turn but overflow the Agent's lifetime sum.
        // Keep the request sample above and reduce each scope independently.
        for total in [&mut self.totals, usage] {
            let mut report = report.clone();
            filter_token_overflow(total, &mut report);
            // Estimates already use the exact per-request sample. A saturated
            // token counter does not invalidate a representable charge.
            let costs = checked_cost(total, &cost).unwrap_or_default();
            let (measured_output_tokens, measured_elapsed_us) =
                match (report.output_tokens, elapsed_us) {
                    (Some(output), Some(elapsed)) => (output, elapsed),
                    _ => (0, 0),
                };
            let delta = UsageTotals {
                measured_output_tokens,
                measured_elapsed_us,
                ttft_total_us: ttft_us.unwrap_or_default(),
                ttft_requests: u64::from(ttft_us.is_some()),
                costs,
                ..reported_counts(&report)
            };
            add_totals(total, &delta)?;
            if report.input_tokens.is_some() && report.output_tokens.is_some() {
                total.unreported_requests -= 1;
            }
        }
        Ok(())
    }

    fn count_request(&mut self, usage: &mut UsageTotals) -> Result<()> {
        let delta = UsageTotals {
            model_requests: 1,
            unreported_requests: 1,
            ..UsageTotals::default()
        };
        add_totals(&mut self.totals, &delta)?;
        add_totals(usage, &delta)
    }

    fn has_turn(&self, turn: Option<u64>) -> bool {
        self.turn.is_some() && self.turn == turn
    }
}

fn reported_counts(report: &ProviderUsage) -> UsageTotals {
    let (cache_measured_read_tokens, cache_measured_input_tokens) =
        report.cache_input_counts().unwrap_or_default();
    UsageTotals {
        input_tokens: report.input_tokens,
        output_tokens: report.output_tokens,
        cache_read_input_tokens: report.cache_read_input_tokens,
        cache_creation_input_tokens: report.cache_creation_input_tokens,
        input_reported_requests: u64::from(report.input_tokens.is_some()),
        output_reported_requests: u64::from(report.output_tokens.is_some()),
        cache_measured_input_tokens,
        cache_measured_read_tokens,
        ..UsageTotals::default()
    }
}

// Preserve independent measurements when a provider counter cannot be
// represented in a total. Paired cache and throughput samples are
// derived from these same counters and can never exceed their totals.
fn filter_token_overflow(totals: &UsageTotals, report: &mut ProviderUsage) -> bool {
    let mut overflow = false;
    for (total, count) in [
        (totals.input_tokens, &mut report.input_tokens),
        (totals.output_tokens, &mut report.output_tokens),
        (
            totals.cache_read_input_tokens,
            &mut report.cache_read_input_tokens,
        ),
        (
            totals.cache_creation_input_tokens,
            &mut report.cache_creation_input_tokens,
        ),
    ] {
        if count.is_some_and(|value| total.unwrap_or(0).checked_add(value).is_none()) {
            *count = None;
            overflow = true;
        }
    }
    overflow
}

fn checked_cost(totals: &UsageTotals, cost: &RequestCost) -> Option<CostTotals> {
    Some(match cost {
        RequestCost::Reported { nanodollars } => {
            totals
                .costs
                .reported_nanodollars
                .checked_add(*nanodollars)?;
            CostTotals {
                reported_nanodollars: *nanodollars,
                reported_requests: 1,
                ..Default::default()
            }
        }
        RequestCost::Estimated { nanodollars, .. } => {
            totals
                .costs
                .estimated_nanodollars
                .checked_add(*nanodollars)?;
            CostTotals {
                estimated_nanodollars: *nanodollars,
                estimated_requests: 1,
                ..Default::default()
            }
        }
        RequestCost::Unknown => CostTotals::default(),
    })
}

impl Session {
    // One worker owns all attempts for this Agent. Mark overflow in either
    // scope before committing, and return only the Turn delta to its worker.
    pub(crate) fn check_attempt_usage(
        &self,
        address: &str,
        report: &mut Option<ProviderUsage>,
        cost: &RequestCost,
    ) -> Result<bool> {
        if report.is_none() && matches!(cost, RequestCost::Unknown) {
            return Ok(false);
        }
        let state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        let totals = &agent.snapshot.usage;
        let turn = &agent.model_usage.totals;
        let mut overflow = false;
        if let Some(report) = report {
            overflow = filter_token_overflow(totals, &mut report.clone());
            overflow |= filter_token_overflow(turn, report);
        }
        Ok(overflow || checked_cost(totals, cost).is_none() || checked_cost(turn, cost).is_none())
    }

    pub(crate) fn preview_attempt_usage(
        &self,
        address: &str,
        execution: u64,
        request: &str,
        attempt: u8,
        report: &ProviderUsage,
    ) {
        let mut state = self.inner.state.lock().unwrap();
        let Ok(agent) = state.agent_mut(address) else {
            return;
        };
        let ledger = &mut agent.model_usage;
        if agent.snapshot.execution_id == Some(execution)
            && ledger.latest_request.as_deref() == Some(request)
            && ledger
                .attempts
                .get(request)
                .is_some_and(|a| !a.finished && a.number == u64::from(attempt))
        {
            let mut report = report.clone();
            filter_token_overflow(&ledger.totals, &mut report);
            ledger.live_report = Some(report);
        }
    }

    pub(crate) fn resumed_usage(&self, address: &str, turn: u64) -> Result<(ProviderUsage, u64)> {
        let state = self.inner.state.lock().unwrap();
        let ledger = &state.agent(address)?.model_usage;
        if !ledger.has_turn(Some(turn)) {
            return Ok(Default::default());
        }
        let totals = &ledger.totals;
        Ok((
            ProviderUsage {
                input_tokens: totals.input_tokens,
                output_tokens: totals.output_tokens,
                cache_read_input_tokens: totals.cache_read_input_tokens,
                cache_creation_input_tokens: totals.cache_creation_input_tokens,
            },
            ledger.thinking_duration_ms,
        ))
    }

    pub(crate) fn commit_model_facts(
        &self,
        address: &str,
        execution: u64,
        payloads: impl IntoIterator<Item = EventPayload>,
    ) -> Result<()> {
        self.commit_model_batch(address, execution, |_| Ok(payloads.into_iter().collect()))
    }

    pub(crate) fn commit_model_batch(
        &self,
        address: &str,
        execution: u64,
        build: impl FnOnce(u64) -> Result<Vec<EventPayload>>,
    ) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        self.executing_agent(&state, address, execution)?;
        self.append_execution_facts(&mut state, build).map(drop)
    }

    pub(crate) fn commit_tool_facts(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        payloads: impl IntoIterator<Item = EventPayload>,
    ) -> Result<Option<u64>> {
        let mut state = self.inner.state.lock().unwrap();
        self.executing_turn(&state, address, execution, turn)?;
        // A response and its proposals can share a barrier. Permission events
        // carry only the Session-wide Turn identity.
        let payloads: Vec<_> = payloads.into_iter().collect();
        if !payloads.iter().all(|payload| match payload {
            EventPayload::Unknown(data) => data["agent"] == address && data["turn"] == turn,
            EventPayload::PermissionRequested { .. }
            | EventPayload::PermissionAllow { .. }
            | EventPayload::PermissionDeny { .. } => event_turn(payload) == Some(turn),
            _ => payload.agent_address() == Some(address) && event_turn(payload) == Some(turn),
        }) {
            return Err(Error::ExecutionNotActive(execution));
        }
        self.append_execution_facts(&mut state, |_| Ok(payloads))
            .map(|events| events.first().map(|event| event.id))
    }

    fn require_tool_result_owner(
        &self,
        state: &State,
        address: &str,
        execution: u64,
        turn: u64,
    ) -> Result<()> {
        let agent = state.agent(address)?;
        // Stop and close prevent new dispatches. The worker still owns its
        // outstanding results until it releases the Turn or a successor takes it.
        if state.closed
            || agent.active_epoch.is_none()
            || agent.snapshot.execution_id != Some(execution)
            || agent.snapshot.turn != Some(turn)
            || !matches!(
                agent.snapshot.status,
                AgentStatus::Running | AgentStatus::Stopped
            )
        {
            return Err(Error::ExecutionNotActive(execution));
        }
        self.ensure_journal_healthy()
    }

    pub(crate) fn cancel_queued_tools<'a>(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        source: crate::StopSource,
        calls: impl Iterator<Item = (&'a str, &'static str)>,
    ) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        self.require_tool_result_owner(&state, address, execution, turn)?;
        self.append_execution_facts(&mut state, |_| {
            calls
                .map(|(id, reason)| {
                    let result = crate::tool::ToolResultEnvelope::cancelled(reason);
                    super::controls::cancelled_tool_result(address, turn, id, result, Some(source))
                })
                .collect()
        })
        .map(drop)
    }

    pub(crate) fn commit_tool_result(
        &self,
        execution: u64,
        payload: EventPayload,
        job_control: bool,
    ) -> Result<StoredEvent> {
        let EventPayload::ToolResult {
            turn,
            conversation: address,
            ..
        } = &payload
        else {
            return Err(Error::InvalidEventStream("tool result has no owner".into()));
        };
        let mut state = self.inner.state.lock().unwrap();
        self.require_tool_result_owner(&state, address, execution, *turn)?;
        let control = job_control
            .then(|| state.validate_job_control_result(&payload))
            .transpose()?;
        let turn = *turn;
        let event = self.append_execution_fact(&mut state, payload)?;
        if let Some((agent, id)) = control {
            state.acknowledge_job_result(&agent, &id, turn)?;
        }
        Ok(event)
    }

    // A stopped worker still owns its final accounting until it releases the execution.
    pub(crate) fn commit_attempt_accounting(
        &self,
        address: &str,
        execution: u64,
        payload: EventPayload,
    ) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        let agent = state.agent(address)?;
        if agent.active_epoch.is_none() || agent.snapshot.execution_id != Some(execution) {
            return Err(Error::ExecutionNotActive(execution));
        }
        self.append_execution_fact(&mut state, payload).map(drop)
    }

    pub(super) fn settle_open_summary(
        &self,
        state: &mut State,
        address: &str,
        end: UnfinishedSummary,
    ) -> Result<()> {
        if let Some(summary) = state.agent(address)?.summary_request.as_ref() {
            let terminal = summary.terminal(address, end)?;
            self.append_execution_fact(state, terminal)?;
        }
        Ok(())
    }

    pub(super) fn append_execution_fact(
        &self,
        state: &mut State,
        payload: EventPayload,
    ) -> Result<StoredEvent> {
        Ok(self
            .append_execution_facts(state, |_| Ok(vec![payload]))?
            .pop()
            .expect("one event was submitted"))
    }

    pub(super) fn append_execution_facts(
        &self,
        state: &mut State,
        build: impl FnOnce(u64) -> Result<Vec<EventPayload>>,
    ) -> Result<Vec<StoredEvent>> {
        let mut writer = self.inner.writer.lock().unwrap();
        let writer = writer
            .as_mut()
            .ok_or_else(|| Error::InvalidArgument("session resources are closed".into()))?;
        let events = writer.append_batch(build)?;
        for event in &events {
            state.turns.observe(event, None);
            if matches!(
                event.payload.kind_name(),
                "runtime.step_prepared" | "runtime.model_retry" | "model.response" | "model.error"
            ) && let Some(agent) = event
                .payload
                .agent_address()
                .and_then(|address| state.agents.get_mut(address))
            {
                agent.reply_preview = None;
            }
            reduce_execution_fact(state, event).map_err(|error| {
                let failure = self.remember_journal_failure(error);
                writer.changed().notify_waiters();
                failure
            })?;
        }
        Ok(events)
    }
}

#[derive(Debug, Default, serde::Deserialize)]
pub(super) struct MemoryPrelude {
    workspace: String,
    memory: Vec<crate::memory::MemoryDocument>,
    memory_unavailable: Vec<crate::memory::MemoryScope>,
}

impl MemoryPrelude {
    fn apply(self, agent: &mut AgentState, origin: Option<u64>) {
        agent.memory_origin = origin;
        agent.memory_versions.supply(&self.workspace, &self.memory);
        let memory = std::sync::Arc::make_mut(&mut agent.snapshot.memory);
        memory.supplied = self.memory;
        memory.unavailable = self.memory_unavailable;
    }
}

impl State {
    /// History controls can select a different confirmed prelude. A checkpoint
    /// that kept the same one also keeps the Agent's observed write versions.
    pub(super) fn restore_memory_views(&mut self, events: &std::path::Path) -> Result<()> {
        for address in std::mem::take(&mut self.memory_rewinds) {
            let agent = self.agent_mut(&address)?;
            agent.pending_memory = None;
            let origin = EventStore::context_marks(events, &address)?
                .segment
                .map(|mark| mark.memory_origin);
            if origin == agent.memory_origin {
                continue;
            }
            let prelude = match origin {
                Some(id) => {
                    let event = crate::context::runtime::read_indexed_event(events, id)?;
                    let EventPayload::Unknown(value) = event.payload else {
                        return Err(Error::InvalidEventStream("missing memory prelude".into()));
                    };
                    serde_json::from_value(value)?
                }
                None => MemoryPrelude::default(),
            };
            prelude.apply(agent, origin);
        }
        Ok(())
    }
}

pub(super) fn reduce_execution_fact(state: &mut State, event: &StoredEvent) -> Result<()> {
    state.observe_tool(&event.payload)?;
    reduce_model_fact(state, event)
}

fn reduce_model_fact(state: &mut State, event: &StoredEvent) -> Result<()> {
    use serde::Deserialize;

    let EventPayload::Unknown(value) = &event.payload else {
        return Ok(());
    };
    if value["kind"] == "runtime.context_segment" {
        if let Some(agent) = value["agent"]
            .as_str()
            .and_then(|address| state.agents.get_mut(address))
        {
            agent.snapshot.usage.latest_context = None;
            agent.model_usage.totals.latest_context = None;
            // An interrupted batch may end here. Publish only on a matching
            // Step or completed checkpoint, just like the context cursor.
            agent.pending_memory = (value["memory_reused"] != true
                && value.get("memory").is_some())
            .then(|| (event.id, Box::new(MemoryPrelude::deserialize(value))));
        }
        return Ok(());
    }
    if value["kind"] == "runtime.context_admitted"
        && value["agent"] == "main"
        && let Some(agent) = state.agents.get_mut("main")
    {
        agent.memory_versions.admit_correction(value);
    }
    if crate::context::runtime::context_confirmation(value)
        && let Some(agent) = value["agent"]
            .as_str()
            .and_then(|address| state.agents.get_mut(address))
    {
        if let Some((id, prelude)) = agent.pending_memory.take()
            && value["segment"] == id
        {
            (*prelude)?.apply(agent, Some(id));
        }
        agent.memory_versions.confirm_corrections(value);
    }
    let Some(
        kind @ ("runtime.step_prepared"
        | "runtime.model_dispatched"
        | "runtime.compaction_started"
        | "runtime.compaction_finished"
        | "runtime.model_retry"
        | "runtime.model_usage"),
    ) = value.get("kind").and_then(Value::as_str)
    else {
        return Ok(());
    };
    let (Some(address), Some(turn), Some(request)) = (
        value["agent"].as_str(),
        value["turn"].as_u64(),
        value["request_id"].as_str(),
    ) else {
        return Ok(());
    };
    let Some(agent) = state.agents.get_mut(address) else {
        return Ok(());
    };
    match kind {
        "runtime.compaction_started" => {
            agent.summary_request = Some(SummaryRequest {
                id: request.to_owned(),
                turn,
                started: agent.active_epoch.map(|_| Instant::now()),
            })
        }
        "runtime.compaction_finished" => {
            if agent
                .summary_request
                .as_ref()
                .is_some_and(|summary| summary.id == request)
            {
                agent.summary_request = None;
            }
            if let Some(manual) = &mut agent.manual_compaction {
                if request
                    .strip_prefix("compact_")
                    .and_then(|id| id.parse::<u64>().ok())
                    == Some(manual.execution)
                {
                    manual.finished = true;
                }
            }
            return Ok(());
        }
        _ => {}
    }
    if agent.snapshot.turn != Some(turn) {
        return Ok(());
    }
    if kind == "runtime.model_dispatched" {
        agent.mark_inputs_sent(event.id);
        return Ok(());
    }
    let ledger = &mut agent.model_usage;
    if !ledger.has_turn(Some(turn)) {
        *ledger = AgentUsage {
            turn: Some(turn),
            ..AgentUsage::default()
        };
    }
    if ledger.settled {
        return Ok(());
    }
    let usage = &mut agent.snapshot.usage;
    match kind {
        "runtime.step_prepared" | "runtime.compaction_started" => ledger.prepare(
            request,
            value["context_window_tokens"]
                .as_u64()
                .and_then(|window| u32::try_from(window).ok()),
            value["input_limit_tokens"]
                .as_u64()
                .and_then(|limit| u32::try_from(limit).ok()),
            kind == "runtime.compaction_started",
            usage,
        ),
        "runtime.model_retry" => match value.get("phase").and_then(Value::as_str) {
            Some("started") => ledger.retry(request, value["attempt"].as_u64().unwrap_or(2), usage),
            _ => Ok(()),
        },
        "runtime.model_usage" => {
            let report = serde_json::from_value::<Option<ProviderUsage>>(value["usage"].clone())?
                .unwrap_or_default();
            let cost = serde_json::from_value::<Option<RequestCost>>(value["cost"].clone())?
                .unwrap_or_default();
            ledger.finish(
                request,
                value["attempt"].as_u64().unwrap_or(1),
                report,
                RequestTiming {
                    elapsed_us: value["elapsed_us"].as_u64(),
                    ttft_us: value["ttft_us"].as_u64(),
                    thinking_duration_ms: value["thinking_duration_ms"]
                        .as_u64()
                        .unwrap_or_default(),
                },
                cost,
                usage,
            )
        }
        _ => unreachable!(),
    }
}

pub(super) fn recover_compaction(writer: &mut EventStore, state: &mut State) -> Result<()> {
    let interrupted = state
        .agents
        .iter()
        .filter(|(_, agent)| agent.manual_compaction.is_some() || agent.summary_request.is_some())
        .map(|(address, agent)| {
            (
                address.clone(),
                agent
                    .manual_compaction
                    .as_ref()
                    .map(|manual| (manual.execution, manual.previous_status, manual.finished)),
                agent.summary_request.clone(),
            )
        })
        .collect::<Vec<_>>();
    let reason = "Compaction was interrupted before the Session reopened";
    for (address, manual, summary) in interrupted {
        if let Some(summary) = summary {
            let event = writer
                .append(summary.terminal(&address, UnfinishedSummary::Interrupted(reason))?)?;
            reduce_model_fact(state, &event)?;
        }
        if let Some((execution, status, finished)) = manual {
            let record = Record::CompactionSettled {
                address,
                execution,
                status,
                cancelled: false,
                error: (!finished).then(|| reason.into()),
            };
            let event = writer.append(record.payload()?)?;
            state.reduce_stored(&event, record)?;
        }
    }
    Ok(())
}

fn add_totals(total: &mut UsageTotals, delta: &UsageTotals) -> Result<()> {
    for (tokens, add) in [
        (&mut total.input_tokens, delta.input_tokens),
        (&mut total.output_tokens, delta.output_tokens),
        (
            &mut total.cache_read_input_tokens,
            delta.cache_read_input_tokens,
        ),
        (
            &mut total.cache_creation_input_tokens,
            delta.cache_creation_input_tokens,
        ),
    ] {
        if let Some(add) = add {
            *tokens = Some(checked_add(tokens.unwrap_or(0), add)?);
        }
    }
    for (count, add) in [
        (&mut total.model_requests, delta.model_requests),
        (&mut total.unreported_requests, delta.unreported_requests),
        (
            &mut total.input_reported_requests,
            delta.input_reported_requests,
        ),
        (
            &mut total.output_reported_requests,
            delta.output_reported_requests,
        ),
        (
            &mut total.cache_measured_input_tokens,
            delta.cache_measured_input_tokens,
        ),
        (
            &mut total.cache_measured_read_tokens,
            delta.cache_measured_read_tokens,
        ),
        (
            &mut total.measured_output_tokens,
            delta.measured_output_tokens,
        ),
        (&mut total.measured_elapsed_us, delta.measured_elapsed_us),
        (&mut total.ttft_total_us, delta.ttft_total_us),
        (&mut total.ttft_requests, delta.ttft_requests),
        (
            &mut total.costs.reported_nanodollars,
            delta.costs.reported_nanodollars,
        ),
        (
            &mut total.costs.estimated_nanodollars,
            delta.costs.estimated_nanodollars,
        ),
        (
            &mut total.costs.reported_requests,
            delta.costs.reported_requests,
        ),
        (
            &mut total.costs.estimated_requests,
            delta.costs.estimated_requests,
        ),
    ] {
        *count = checked_add(*count, add)?;
    }
    Ok(())
}

fn checked_add(total: u64, add: u64) -> Result<u64> {
    total
        .checked_add(add)
        .ok_or_else(|| Error::InvalidEventStream("usage counter overflow".into()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::event::EventStore;
    use crate::session::runtime::record::Record;

    use super::*;

    fn create_agent(store: &mut EventStore, address: &str) {
        store
            .append(
                Record::AgentCreated {
                    external_harness: false,
                    task: None,
                    title: None,
                    command_id: format!("create-{address}"),
                    fingerprint: String::new(),
                    address: address.into(),
                    config: Default::default(),
                }
                .payload()
                .unwrap(),
            )
            .unwrap();
    }

    fn begin_turn(store: &mut EventStore, address: &str) -> u64 {
        store
            .append(
                Record::InputsAccepted {
                    address: address.into(),
                    receipt_ids: Vec::new(),
                    message_indices: Vec::new(),
                    result_request_ids: Vec::new(),
                    turn: None,
                }
                .payload()
                .unwrap(),
            )
            .unwrap()
            .id
    }

    fn settle_turn(store: &mut EventStore, address: &str, turn: u64, usage: Value) {
        store
            .append(EventPayload::Unknown(json!({
                "kind": "runtime.operation",
                "record": {"operation": "turn_settled", "address": address,
                    "status": "idle", "turn": turn, "output": "done", "usage": usage}
            })))
            .unwrap();
    }

    fn model_fact(
        store: &mut EventStore,
        address: &str,
        turn: u64,
        request: &str,
        mut fact: Value,
    ) {
        fact["agent"] = json!(address);
        fact["turn"] = json!(turn);
        fact["request_id"] = json!(request);
        store.append(EventPayload::Unknown(fact)).unwrap();
    }

    #[test]
    fn replay_counts_each_request_attempt_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        create_agent(&mut store, "main");
        let turn = begin_turn(&mut store, "main");
        let model_facts = [
            json!({"kind":"runtime.step_prepared","context_window_tokens":128,"input_limit_tokens":100}),
            json!({"kind":"runtime.model_retry","phase":"started","attempt":2}),
            json!({"kind":"runtime.model_usage","attempt":2,"usage":{"input_tokens":8,"cache_read_input_tokens":3},"thinking_duration_ms":41}),
        ];
        for fact in model_facts {
            model_fact(&mut store, "main", turn, "req_1", fact.clone());
            model_fact(&mut store, "main", turn, "req_1", fact);
        }
        let (state, _, _) =
            crate::session::runtime::recovery::read_state(&path, State::default()).unwrap();
        assert_eq!(state.agents["main"].model_usage.thinking_duration_ms, 41);
        let before = Session::read_view(&path, "main").unwrap().snapshot.usage;
        assert_eq!(2, before.model_requests);
        assert_eq!(2, before.unreported_requests);
        assert_eq!(Some(8), before.input_tokens);
        assert_eq!(None, before.output_tokens);
        assert!(!before.input_tokens_complete() && !before.output_tokens_complete());
        assert_eq!(Some(8.0), before.context_percent());
        assert_eq!(None, before.output_tokens_per_second());
        assert_eq!(None, before.average_output_tokens_per_second());
        assert_eq!(Some(37.5), before.cache_hit_percent());
        settle_turn(
            &mut store,
            "main",
            turn,
            json!({"input_tokens":8,"cache_read_input_tokens":3,
                "model_requests":2,"unreported_requests":2}),
        );
        assert_eq!(
            before,
            Session::read_view(&path, "main").unwrap().snapshot.usage
        );
    }

    #[test]
    fn retry_replay_keeps_failed_counters_without_timing_or_duplicate_charges() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        create_agent(&mut store, "main");
        let turn = begin_turn(&mut store, "main");
        let failed = json!({
            "kind":"runtime.model_usage","attempt":1,
            "usage":{"input_tokens":10,"output_tokens":4,"cache_read_input_tokens":8},
            "cost":{"source":"reported","nanodollars":17}
        });
        let success = json!({
            "kind":"runtime.model_usage","attempt":2,
            "usage":{"input_tokens":30,"output_tokens":6,"cache_read_input_tokens":2},
            "elapsed_us":2_000_000,"ttft_us":100_000
        });
        for fact in [
            json!({"kind":"runtime.step_prepared"}),
            failed.clone(),
            json!({"kind":"runtime.model_retry","phase":"started","attempt":2}),
            failed,
            success.clone(),
            success,
        ] {
            model_fact(&mut store, "main", turn, "retry", fact);
        }
        let usage = Session::read_view(&path, "main").unwrap().snapshot.usage;
        assert_eq!(2, usage.model_requests);
        assert_eq!(0, usage.unreported_requests);
        assert_eq!(Some(40), usage.input_tokens);
        assert_eq!(Some(10), usage.output_tokens);
        assert_eq!(Some(25.0), usage.cache_hit_percent());
        assert_eq!(17, usage.costs.reported_nanodollars);
        assert_eq!(1, usage.ttft_requests);
        assert_eq!(6, usage.measured_output_tokens);
        assert_eq!(2_000_000, usage.measured_elapsed_us);
    }

    #[test]
    fn retry_usage_counts_only_started_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        create_agent(&mut store, "main");
        let turn = begin_turn(&mut store, "main");
        model_fact(
            &mut store,
            "main",
            turn,
            "req_1",
            json!({"kind":"runtime.step_prepared"}),
        );
        for phase in ["waiting", "stopped"] {
            model_fact(
                &mut store,
                "main",
                turn,
                "req_1",
                json!({"kind":"runtime.model_retry","phase":phase,"attempt":2}),
            );
        }
        assert_eq!(
            1,
            Session::read_view(&path, "main")
                .unwrap()
                .snapshot
                .usage
                .model_requests
        );

        model_fact(
            &mut store,
            "main",
            turn,
            "req_1",
            json!({"kind":"runtime.model_retry","phase":"started","attempt":2}),
        );
        assert_eq!(
            2,
            Session::read_view(&path, "main")
                .unwrap()
                .snapshot
                .usage
                .model_requests
        );
    }

    #[test]
    fn cache_hits_weight_only_paired_reports_and_survive_unreported_attempts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        create_agent(&mut store, "main");
        let turn = begin_turn(&mut store, "main");
        let reports = [
            json!({"input_tokens":10,"cache_read_input_tokens":0}),
            json!({"input_tokens":90,"cache_read_input_tokens":90}),
            json!({"input_tokens":500}),
            json!({"cache_read_input_tokens":30}),
            json!({"input_tokens":8,"cache_read_input_tokens":6,"cache_creation_input_tokens":4}),
            json!({"input_tokens":0,"cache_read_input_tokens":0}),
        ];
        for (index, usage) in reports.into_iter().enumerate() {
            model_fact(
                &mut store,
                "main",
                turn,
                &format!("request-{index}"),
                json!({"kind":"runtime.model_usage","usage":usage}),
            );
        }
        let previous = Session::read_view(&path, "main").unwrap().snapshot.usage;
        assert_eq!(Some(608), previous.input_tokens);
        assert_eq!(Some(126), previous.cache_read_input_tokens);
        assert_eq!(100, previous.cache_measured_input_tokens);
        assert_eq!(90, previous.cache_measured_read_tokens);
        assert_eq!(Some(90.0), previous.cache_hit_percent());
        settle_turn(&mut store, "main", turn, json!(previous));

        let next = begin_turn(&mut store, "main");
        for fact in [
            json!({"kind":"runtime.step_prepared"}),
            json!({"kind":"runtime.model_retry","phase":"started","attempt":2}),
        ] {
            model_fact(&mut store, "main", next, "unreported", fact);
        }
        let reopened = Session::read_view(&path, "main").unwrap().snapshot.usage;
        assert_eq!(8, reopened.model_requests);
        assert_eq!(Some(90.0), reopened.cache_hit_percent());
        assert_eq!(100, reopened.cache_measured_input_tokens);
        assert_eq!(90, reopened.cache_measured_read_tokens);

        create_agent(&mut store, "reviewer");
        let review = Session::read_view(&path, "reviewer")
            .unwrap()
            .snapshot
            .usage;
        assert_eq!(None, review.cache_hit_percent());
    }

    #[test]
    fn replays_weighted_throughput_for_each_agent_across_turns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        for (agent, output) in [("main", 40), ("reviewer", 0)] {
            create_agent(&mut store, agent);
            let turn = begin_turn(&mut store, agent);
            let measurement = json!({
                "kind": "runtime.model_usage", "elapsed_us": 1_000_000,
                "ttft_us": (output > 0).then_some(500_000),
                "usage": {"output_tokens": output}
            });
            model_fact(&mut store, agent, turn, "req_1", measurement.clone());
            model_fact(&mut store, agent, turn, "req_1", measurement);
            let usage = Session::read_view(&path, agent).unwrap().snapshot.usage;
            assert_eq!(
                Some(f64::from(output)),
                usage.average_output_tokens_per_second()
            );
            settle_turn(&mut store, agent, turn, json!(usage));
        }

        let turn = begin_turn(&mut store, "main");
        model_fact(
            &mut store,
            "main",
            turn,
            "req_1",
            json!({"kind": "runtime.step_prepared", "context_window_tokens": 128, "input_limit_tokens": 100}),
        );
        let running = Session::read_view(&path, "main").unwrap().snapshot.usage;
        assert_eq!(None, running.output_tokens_per_second());
        assert_eq!(Some(40.0), running.average_output_tokens_per_second());
        assert_eq!(
            Some(std::time::Duration::from_millis(500)),
            running.average_ttft()
        );

        for (request, output, elapsed, ttft) in [
            ("req_1", Some(8), Some(3_000_000), Some(2_000_000)),
            ("req_2", Some(0), Some(2_000_000), None),
            ("req_3", Some(50), None, None),
            ("req_4", Some(50), Some(0), Some(0)),
            ("req_5", None, Some(5_000_000), Some(5_000_001)),
            ("req_6", None, Some(5_000_000), Some(5_000_000)),
        ] {
            model_fact(
                &mut store,
                "main",
                turn,
                request,
                json!({
                    "kind": "runtime.model_usage", "elapsed_us": elapsed,
                    "ttft_us": ttft,
                    "usage": {"output_tokens": output}
                }),
            );
        }
        let main = Session::read_view(&path, "main").unwrap().snapshot.usage;
        assert_eq!(Some(148), main.output_tokens);
        assert_eq!(48, main.measured_output_tokens);
        assert_eq!(6_000_000, main.measured_elapsed_us);
        assert_eq!(Some(8.0), main.average_output_tokens_per_second());
        assert_eq!((3, 7_500_000), (main.ttft_requests, main.ttft_total_us));
        assert_eq!(
            Some(std::time::Duration::from_millis(2500)),
            main.average_ttft()
        );
        assert_eq!(
            Some(5_000_000),
            main.latest_request.as_ref().unwrap().ttft_us
        );
        assert_eq!(None, main.output_tokens_per_second());
        let reviewer = Session::read_view(&path, "reviewer")
            .unwrap()
            .snapshot
            .usage;
        assert_eq!(Some(0.0), reviewer.average_output_tokens_per_second());
        assert_eq!(None, reviewer.average_ttft());
    }

    #[test]
    fn replays_context_while_a_step_is_pending_and_until_the_context_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        create_agent(&mut store, "main");
        let turn = begin_turn(&mut store, "main");
        let read_usage = || Session::read_view(&path, "main").unwrap().snapshot.usage;
        let prepared = json!({
            "kind": "runtime.step_prepared", "context_window_tokens": 200
        });
        model_fact(&mut store, "main", turn, "req_1", prepared.clone());
        model_fact(
            &mut store,
            "main",
            turn,
            "req_1",
            json!({
                "kind": "runtime.model_usage", "usage": {"input_tokens": 20}
            }),
        );
        model_fact(&mut store, "main", turn, "req_2", prepared);
        let running = read_usage();
        assert_eq!(Some(10.0), running.context_percent());
        assert!(running.latest_request.is_none());

        model_fact(
            &mut store,
            "main",
            turn,
            "req_2",
            json!({
                "kind": "runtime.model_usage", "usage": {"output_tokens": 5}
            }),
        );
        model_fact(
            &mut store,
            "main",
            turn,
            "compact_1",
            json!({
                "kind": "runtime.compaction_started"
            }),
        );
        model_fact(
            &mut store,
            "main",
            turn,
            "compact_1",
            json!({
                "kind": "runtime.model_usage", "usage": {"input_tokens": 300, "output_tokens": 40},
                "elapsed_us": 250_000, "ttft_us": 100_000
            }),
        );
        let compacted = read_usage();
        assert_eq!(Some(10.0), compacted.context_percent());
        assert_eq!(Some(45), compacted.output_tokens);
        assert_eq!(None, compacted.average_output_tokens_per_second());
        assert_eq!(None, compacted.average_ttft());

        store
            .append(EventPayload::Unknown(json!({
                "kind": "runtime.context_segment", "agent": "main"
            })))
            .unwrap();
        assert!(read_usage().latest_context.is_none());
    }

    #[test]
    fn zero_denominators_are_unknown() {
        let usage = UsageTotals {
            input_tokens: Some(0),
            cache_read_input_tokens: Some(0),
            model_requests: 1,
            latest_request: Some(ModelUsageSample {
                input_tokens: Some(0),
                output_tokens: Some(0),
                context_window_tokens: Some(0),
                input_limit_tokens: None,
                elapsed_us: Some(0),
                ttft_us: None,
            }),
            ..UsageTotals::default()
        };
        assert_eq!(None, usage.cache_hit_percent());
        assert_eq!(None, usage.context_percent());
        assert_eq!(None, usage.output_tokens_per_second());
        assert_eq!(None, usage.average_output_tokens_per_second());
    }
}
