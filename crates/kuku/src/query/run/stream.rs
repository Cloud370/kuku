use crate::error::{Error, Result};
use crate::event::{EventPayload, PartialReply};
use crate::provider::types::ProviderFailure;

use super::super::helpers::now_timestamp;
use super::super::provider::{RetryEvent, RetryPhase, RetryStopReason, record_retry_event};
use super::super::types::{ModelPhase, ModelStreamState, TurnState, TurnWorker, UiEvent};
use crate::provider::chunk::ProviderChunk;
use crate::provider::types::ProviderToolCall;
use tokio_stream::StreamExt;

use super::DriveFailure;

impl TurnWorker {
    pub(super) async fn poll_stream_chunk(
        pending: &mut TurnState,
        streaming: &mut ModelStreamState,
    ) -> std::result::Result<Option<UiEvent>, DriveFailure> {
        loop {
            let received = match streaming.stream.next().await {
                Some(Ok(chunk)) => chunk,
                Some(Err(failure)) => return Err(stream_failure(pending, streaming, failure)),
                None => return Ok(None),
            };

            if streaming.stream_ended {
                streaming.terminal_stream_invalid = true;
                continue;
            }

            if let Some(timing) = &mut streaming.request_timing {
                timing
                    .generation
                    .observe(&received.chunk, received.received_at);
            }
            match received.chunk {
                ProviderChunk::StreamStart { request_id: rid } => {
                    if streaming.stop_reason.is_some() || streaming.provider_request_id.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                    streaming.provider_request_id = Some(rid);
                }
                ProviderChunk::TextDelta { text } => {
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                    if let Some(start) = streaming.thinking_start.take() {
                        streaming.thinking_duration_ms += start.elapsed().as_millis() as u64;
                    }
                    if !text.is_empty() {
                        streaming.model_phase = Some((ModelPhase::Streaming, false));
                    }
                    streaming.accumulated_text.push_str(&text);
                    return Ok(Some(UiEvent::TextDelta { text }));
                }
                ProviderChunk::Reasoning => {
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                    streaming
                        .thinking_start
                        .get_or_insert_with(std::time::Instant::now);
                    if let Some(event) = streaming.model_progress(ModelPhase::Thinking, false) {
                        return Ok(Some(event));
                    }
                }
                ProviderChunk::ThinkingDelta { text } => {
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                    if !text.is_empty() {
                        streaming
                            .thinking_start
                            .get_or_insert_with(std::time::Instant::now);
                        streaming.model_phase = Some((ModelPhase::Thinking, false));
                    }
                    streaming.accumulated_thinking.push_str(&text);
                    return Ok(Some(UiEvent::ThinkingDelta { text }));
                }
                ProviderChunk::ToolCallStart { index, id, name } => {
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                    if let Some(start) = streaming.thinking_start.take() {
                        streaming.thinking_duration_ms += start.elapsed().as_millis() as u64;
                    }
                    if streaming
                        .tool_calls
                        .iter()
                        .any(|tool_call| tool_call.index == index)
                    {
                        streaming.tool_stream_invalid = true;
                    }
                    streaming.tool_calls.push(ProviderToolCall {
                        id,
                        name,
                        args: serde_json::json!({}),
                        index,
                    });
                    streaming.tool_arg_buffers.push((index, String::new()));
                    if !streaming.tool_stream_invalid {
                        if let Some(event) = streaming.tool_argument_progress() {
                            return Ok(Some(event));
                        }
                    }
                }
                ProviderChunk::ToolCallArgDelta { index, fragment } => {
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                    let has_single_start = streaming
                        .tool_calls
                        .iter()
                        .filter(|tool_call| tool_call.index == index)
                        .count()
                        == 1;
                    if !has_single_start || streaming.tool_call_completions.contains(&index) {
                        streaming.tool_stream_invalid = true;
                    }
                    let has_fragment = !fragment.is_empty();
                    if let Some((_, buf)) = streaming
                        .tool_arg_buffers
                        .iter_mut()
                        .find(|(i, _)| *i == index)
                    {
                        buf.push_str(&fragment);
                    } else {
                        streaming.tool_arg_buffers.push((index, fragment));
                    }
                    if has_fragment && !streaming.tool_stream_invalid {
                        if let Some(start) = streaming.thinking_start.take() {
                            streaming.thinking_duration_ms += start.elapsed().as_millis() as u64;
                        }
                        if let Some(event) = streaming.tool_argument_progress() {
                            return Ok(Some(event));
                        }
                    }
                }
                ProviderChunk::ToolCallStop { index } => {
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                    let has_single_start = streaming
                        .tool_calls
                        .iter()
                        .filter(|tool_call| tool_call.index == index)
                        .count()
                        == 1;
                    if has_single_start && !streaming.tool_call_completions.contains(&index) {
                        streaming.tool_call_completions.push(index);
                    } else {
                        streaming.tool_stream_invalid = true;
                    }
                }
                ProviderChunk::ContentBlockStop { index } => {
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                    let _ = index;
                }
                ProviderChunk::InvalidToolStream => {
                    streaming.tool_stream_invalid = true;
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    }
                }
                ProviderChunk::StopReason { reason } => {
                    if let Some(start) = streaming.thinking_start.take() {
                        streaming.thinking_duration_ms += start.elapsed().as_millis() as u64;
                    }
                    if streaming.stop_reason.is_some() {
                        streaming.terminal_stream_invalid = true;
                    } else {
                        streaming.stop_reason = Some(reason);
                    }
                }
                ProviderChunk::StreamUsage {
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                } => {
                    let entry =
                        streaming
                            .usage
                            .get_or_insert(crate::provider::types::ProviderUsage {
                                input_tokens: None,
                                output_tokens: None,
                                cache_read_input_tokens: None,
                                cache_creation_input_tokens: None,
                            });
                    if input_tokens.is_some() {
                        entry.input_tokens = input_tokens;
                    }
                    let updated_output =
                        output_tokens.filter(|count| entry.output_tokens != Some(*count));
                    if output_tokens.is_some() {
                        entry.output_tokens = output_tokens;
                    }
                    if cache_read_input_tokens.is_some() {
                        entry.cache_read_input_tokens = cache_read_input_tokens;
                    }
                    if cache_creation_input_tokens.is_some() {
                        entry.cache_creation_input_tokens = cache_creation_input_tokens;
                    }
                    if let Some(output_tokens) = updated_output {
                        return Ok(Some(UiEvent::ModelOutputUsage { output_tokens }));
                    }
                }
                ProviderChunk::Replay { protocol, value } => {
                    let replay = EventPayload::Unknown(serde_json::json!({
                        "kind": "runtime.provider_replay", "ts": now_timestamp()?,
                        "agent": pending.conversation.as_str(), "turn": pending.turn,
                        "request_id": streaming.request_id, "protocol": protocol, "value": value,
                    }));
                    streaming.provider_replay.push(replay);
                }
                ProviderChunk::Report { report } => {
                    let (session, execution) = (pending.session.clone(), pending.execution);
                    session.commit_model_facts(
                        pending.conversation.as_str(),
                        execution,
                        [EventPayload::Unknown(serde_json::json!({
                            "kind": "runtime.provider_report", "ts": now_timestamp()?,
                            "agent": pending.conversation.as_str(), "turn": pending.turn,
                            "request_id": streaming.request_id, "report": report,
                        }))],
                    )?;
                    streaming.accounting.report = Some(report);
                }
                ProviderChunk::ServerError { code, message } => {
                    let failure = crate::provider::classify_stream_error(&code, &message);
                    return Err(stream_failure(pending, streaming, failure));
                }
                ProviderChunk::StreamEnd => {
                    streaming.stream_ended = true;
                    if let Some(timing) = &mut streaming.request_timing {
                        timing.elapsed_us =
                            u64::try_from(timing.started.elapsed().as_micros()).ok();
                    }
                }
            }
        }
    }
}

fn stream_failure(
    pending: &mut TurnState,
    streaming: &ModelStreamState,
    failure: ProviderFailure,
) -> DriveFailure {
    pending.flush_runtime_logs();
    if let Err(error) = record_failure(pending, streaming, &failure) {
        return error.into();
    }
    let error = Error::Provider {
        kind: failure.kind,
        message: failure.message,
        provider: None,
        model: None,
    };
    match PartialReply::from_text(&streaming.accumulated_text) {
        Some(reply) => DriveFailure::PartialReply(error, reply),
        None => error.into(),
    }
}

fn record_failure(
    pending: &TurnState,
    streaming: &ModelStreamState,
    failure: &ProviderFailure,
) -> Result<()> {
    let stop_reason = if failure.retryable && failure.kind.is_retryable() {
        RetryStopReason::StreamStarted
    } else {
        RetryStopReason::NonRetryable
    };
    record_retry_event(
        pending,
        RetryEvent {
            request_id: &streaming.request_id,
            failure,
            phase: RetryPhase::Stopped,
            attempt: streaming.provider_attempt,
            failed_attempt: streaming.provider_attempt,
            delay: std::time::Duration::ZERO,
            stop_reason: Some(stop_reason),
        },
    )?;

    let turn = pending.turn;
    let address = pending.conversation.as_str();
    let ts = now_timestamp()?;
    let usage = EventPayload::Unknown(serde_json::json!({
        "kind": "runtime.model_usage", "ts": ts, "agent": address, "turn": turn,
        "request_id": streaming.request_id, "attempt": streaming.provider_attempt,
        "cost": streaming.accounting.cost(None),
    }));
    let error = EventPayload::ModelError {
        conversation: address.into(),
        turn,
        ts,
        request_id: streaming.request_id.clone(),
        kind: failure.kind.as_event_kind().into(),
        message: failure.message.clone(),
    };
    let (session, execution) = (pending.session.clone(), pending.execution);
    session.commit_model_facts(address, execution, [usage, error])
}
