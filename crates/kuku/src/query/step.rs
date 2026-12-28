use super::helpers::now_timestamp;
use super::tool_response::{self, ToolResponseError, validate_tool_calls};
use super::types::{ModelStreamState, StepOutcome, ToolCall, TurnState};
use crate::error::Result;
use crate::event::{EventPayload, ModelStopReason};
use crate::log::{LogLevel, LogRecord, LogScope};
use crate::provider::chunk::ProviderChunk;

pub(super) fn valid_stream_order(
    chunk: &ProviderChunk,
    started: bool,
    stopped: bool,
    ended: bool,
) -> bool {
    !ended
        && match chunk {
            ProviderChunk::StreamStart { .. } => !started && !stopped,
            ProviderChunk::StreamUsage { .. }
            | ProviderChunk::Report { .. }
            | ProviderChunk::Replay { .. }
            | ProviderChunk::ServerError { .. }
            | ProviderChunk::StreamEnd => true,
            _ => !stopped,
        }
}

pub(super) async fn finish_streaming(
    pending: &mut TurnState,
    mut state: ModelStreamState,
) -> Result<StepOutcome> {
    drop(state.stream);
    state.model_permit.take();
    let ModelStreamState {
        retry_step,
        request_id,
        accumulated_text,
        accumulated_thinking,
        provider_replay,
        accounting,
        stop_reason,
        mut tool_calls,
        tool_arg_buffers,
        tool_call_completions,
        tool_stream_invalid,
        terminal_stream_invalid,
        stream_ended,
        mut usage,
        request_timing,
        thinking_duration_ms,
        provider_attempt,
        ..
    } = state;

    pending.thinking_duration_ms += thinking_duration_ms;
    pending.model_request_count += 1;

    let has_streamed_tool_calls = !tool_calls.is_empty();
    let has_streamed_tool_artifacts = has_streamed_tool_calls
        || !tool_arg_buffers.is_empty()
        || !tool_call_completions.is_empty()
        || tool_stream_invalid;
    let validated_tool_calls = has_streamed_tool_artifacts.then(|| {
        validate_tool_calls(
            &mut tool_calls,
            tool_arg_buffers,
            tool_call_completions,
            tool_stream_invalid,
            &pending.admitted_tool_call_ids,
        )
    });
    let valid_terminal = stream_ended && !terminal_stream_invalid;
    let declared_tool_use = matches!(stop_reason, Some(ModelStopReason::ToolUse));
    let tool_error = match (&validated_tool_calls, declared_tool_use) {
        (Some(Err(error)), _) => Some(*error),
        (None, true) => Some(ToolResponseError::MissingCalls),
        _ => None,
    };
    let argument_rejection = match tool_error {
        Some(ToolResponseError::InvalidArguments { index, problem })
            if valid_terminal && declared_tool_use =>
        {
            let tool = tool_calls
                .iter()
                .find(|call| call.index == index)
                .and_then(|call| {
                    pending
                        .resolved
                        .registry
                        .iter()
                        .find(|definition| definition.name == call.name)
                });
            Some(EventPayload::Unknown(serde_json::json!({
                "kind": "runtime.tool_arguments_rejected",
                "ts": now_timestamp()?, "agent": pending.conversation.as_str(), "turn": pending.turn,
                "request_id": request_id, "tool_index": index, "tool": tool.map(|definition| &definition.name),
                "problem": problem, "step_attempt": u16::from(pending.tool_argument_retries) + 1,
            })))
        }
        _ => None,
    };
    let retry_step = retry_step
        .filter(|_| argument_rejection.is_some() && tool_response::can_regenerate(pending));
    let final_stop_reason =
        tool_response::stop_reason(stop_reason, !valid_terminal, validated_tool_calls.as_ref());
    let is_success = matches!(
        final_stop_reason,
        ModelStopReason::EndTurn | ModelStopReason::ToolUse
    );
    if !valid_terminal {
        if let Some(usage) = &mut usage {
            usage.output_tokens = None;
        }
    }
    let response = EventPayload::ModelResponse {
        conversation: pending.conversation.as_str().to_string(),
        turn: pending.turn,
        ts: now_timestamp()?,
        request_id: request_id.clone(),
        text: accumulated_text.clone(),
        thinking: (!accumulated_thinking.is_empty()).then_some(accumulated_thinking),
        stop_reason: final_stop_reason.clone(),
        input_tokens_total: usage.as_ref().and_then(|usage| usage.input_tokens),
        output_tokens_total: usage.as_ref().and_then(|usage| usage.output_tokens),
    };
    let execution = pending.execution;
    let session = pending.session.clone();
    let timing = request_timing.filter(|_| valid_terminal);
    let elapsed_us = timing.as_ref().and_then(|timing| timing.elapsed_us);
    let generation_us = timing.and_then(|timing| timing.generation.elapsed_us());
    let cost = accounting.cost(usage.as_ref().filter(|_| valid_terminal));
    let measurement = EventPayload::Unknown(serde_json::json!({
        "kind": "runtime.model_usage", "ts": now_timestamp()?,
        "agent": pending.conversation.as_str(), "turn": pending.turn,
        "request_id": request_id, "attempt": provider_attempt, "usage": usage, "elapsed_us": elapsed_us, "cost": cost,
        "generation_us": generation_us, "thinking_duration_ms": thinking_duration_ms,
    }));
    let facts = provider_replay
        .into_iter()
        .filter(|_| final_stop_reason != ModelStopReason::InvalidResponse)
        .chain(argument_rejection)
        .chain([measurement, response]);
    let proposed = is_success && !tool_calls.is_empty();
    let batch = if proposed {
        Some(super::batch::propose(
            pending,
            &request_id,
            tool_calls,
            super::batch::Origin::Model,
            facts,
        )?)
    } else {
        drop(tool_calls);
        session.commit_model_facts(pending.conversation.as_str(), execution, facts)?;
        None
    };

    if let Some(ref u) = usage {
        if let Err(error) = accumulate_usage(&mut pending.cumulative, u) {
            pending.flush_runtime_logs();
            return Err(error);
        }
        persist_runtime_model_usage_log(pending, &request_id, u)?;
    }

    if !is_success {
        if let Some(step) = retry_step {
            drop((accumulated_text, accounting));
            tool_response::record_regeneration(pending, &request_id)?;
            return Box::pin(step.regenerate(pending)).await;
        }
        let diagnostic = tool_error
            .filter(|_| final_stop_reason == ModelStopReason::InvalidResponse)
            .map(ToolResponseError::message);
        let failure = super::provider::record_terminal_stop(
            pending,
            &request_id,
            provider_attempt,
            &final_stop_reason,
            diagnostic,
        )?;
        return Err(failure);
    }

    if !accumulated_text.trim().is_empty() {
        pending.feedback_before_wait = false;
    }
    pending.tool_argument_retries = 0;
    if let Some(batch) = batch {
        Ok(StepOutcome::Batch(batch))
    } else {
        decide(pending, Some(&accumulated_text)).await
    }
}

pub(super) async fn decide(
    pending: &mut TurnState,
    candidate: Option<&str>,
) -> Result<StepOutcome> {
    use crate::session::runtime::TextBoundary;
    use crate::{Action, Turn};

    let execution = pending.execution;
    let session = pending.session.clone();
    let address = pending.conversation.as_str();
    let view = Turn::new(&session, address, execution, pending.turn, candidate);
    let action = session.decide_with(address, |h| h.next(&view))?;
    let skills = pending
        .skill_registry
        .as_ref()
        .map_or(&[][..], |registry| registry.names());
    let admission = match action {
        Action::Model => return Box::pin(super::provider::call_provider_step(pending)).await,
        Action::Deliver(text) => {
            match session.text_boundary(address, execution, pending.turn, skills)? {
                TextBoundary::Finish => return Ok(deliver(pending, text)),
                TextBoundary::Wait(input) => input,
            }
        }
        Action::WaitFor(request) => {
            session.wait_for_delegation(address, execution, pending.turn, request, skills)?
        }
        Action::Delegate { to, task, values } => {
            if super::run::find_tool_definition(pending, "delegate").is_none() {
                return Err(crate::Error::InvalidArgument(
                    "delegate is not granted to this Agent".into(),
                ));
            }
            let id = format!(
                "harness_{}_{}",
                pending.turn,
                pending.admitted_tool_call_ids.len()
            );
            if pending.admitted_tool_call_ids.contains(&id) {
                return Err(crate::Error::InvalidEventStream(
                    "delegation call ID already in use".into(),
                ));
            }
            let mut args = serde_json::json!({"to":to,"task":task});
            if !values.is_empty() {
                args["values"] = serde_json::to_value(values)?;
            }
            let call = ToolCall {
                id: id.clone(),
                index: 0,
                name: "delegate".into(),
                args,
            };
            let batch =
                super::batch::propose(pending, &id, vec![call], super::batch::Origin::Harness, [])?;
            return Ok(StepOutcome::Batch(batch));
        }
    };
    if let Some(input) = admission {
        pending.admitted(input);
        Ok(StepOutcome::Ready)
    } else {
        pending.flush_runtime_logs();
        Ok(StepOutcome::Paused)
    }
}

fn deliver(pending: &mut TurnState, text: String) -> StepOutcome {
    pending.flush_runtime_logs();
    if let Some(cursor) = pending.context_cursor.take() {
        pending.session.inner.remember_context(pending.turn, cursor);
    }
    StepOutcome::Done(super::types::TurnOutput {
        session_id: pending.session_id.clone(),
        conversation: pending.conversation.clone(),
        text,
        usage: Some(std::mem::take(&mut pending.cumulative)),
        turn: pending.turn,
        model_request_count: pending.model_request_count,
        thinking_duration_ms: pending.thinking_duration_ms,
        tool_summary: std::mem::take(&mut pending.tools),
    })
}

fn persist_runtime_model_usage_log(
    pending: &mut TurnState,
    request_id: &str,
    usage: &crate::provider::types::ProviderUsage,
) -> Result<()> {
    let cache_hit_rate = usage
        .cache_input_counts()
        .filter(|(_, input)| *input > 0)
        .map(|(read, input)| read as f64 / input as f64);

    let mut record = LogRecord::new(now_timestamp()?, LogLevel::Info, LogScope::Runtime);
    record.kind = "runtime.model_usage".to_string();
    record.message = format!("model request {request_id} usage");
    record.session_id = Some(pending.session_id.clone());
    record.workspace = Some(pending.workspace.display().to_string());
    record.run_id = Some(pending.session_id.clone());
    record.request_id = Some(request_id.to_string());
    record.turn = Some(pending.turn);
    record.data = Some(serde_json::json!({
        "input_tokens": usage.input_tokens,
        "output_tokens": usage.output_tokens,
        "cache_read_input_tokens": usage.cache_read_input_tokens,
        "cache_creation_input_tokens": usage.cache_creation_input_tokens,
        "input_tokens_total": usage.input_tokens,
        "cache_hit_rate": cache_hit_rate,
    }));
    let _ = pending.runtime_log_writer.push(record);
    Ok(())
}

pub(super) fn accumulate_usage(
    cumulative: &mut super::types::CumulativeUsage,
    usage: &crate::provider::types::ProviderUsage,
) -> Result<()> {
    add_usage_total(&mut cumulative.input_tokens, usage.input_tokens)?;
    add_usage_total(&mut cumulative.output_tokens, usage.output_tokens)?;
    add_usage_total(
        &mut cumulative.cache_read_input_tokens,
        usage.cache_read_input_tokens,
    )?;
    add_usage_total(
        &mut cumulative.cache_creation_input_tokens,
        usage.cache_creation_input_tokens,
    )
}

fn add_usage_total(total: &mut Option<u64>, value: Option<u64>) -> Result<()> {
    let Some(value) = value else {
        return Ok(());
    };
    *total =
        Some(total.unwrap_or(0).checked_add(value).ok_or_else(|| {
            crate::error::Error::InvalidEventStream("model usage overflow".into())
        })?);
    Ok(())
}

pub(super) fn cancellation_step(pending: &mut TurnState) -> Result<StepOutcome> {
    pending.flush_runtime_logs();
    Ok(StepOutcome::Cancelled)
}
