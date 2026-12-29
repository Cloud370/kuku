use std::time::{Duration, Instant};

use tokio::sync::OwnedSemaphorePermit;

use crate::error::Result;
use crate::event::EventPayload;
use crate::log::LogLevel;
use crate::provider::types::{
    PreparedProviderRequest, ProviderCorrelation, ProviderFailure, ProviderFailureKind,
    ResolvedProvider,
};
use crate::query::frozen::PreparedContext;
use crate::query::helpers::now_timestamp;
use crate::query::types::{ModelStreamState, RequestTiming, StepOutcome, TurnState, UiEvent};

use super::compaction::{self, Outcome as CompactionOutcome};
use super::retry::{
    RetryEvent, RetryPhase, RetryStopReason, preflight_stream, record_retry_event,
    retry_stop_reason, scheduled_retry_delay,
};
use super::{commit_model_fact, emit_runtime_log};

struct ProviderAttempt {
    stream: crate::provider::ProviderChunkStream,
    started: Instant,
    provider_attempt: u8,
}

enum DispatchOutcome {
    Attempt(ProviderAttempt),
    Failure(ProviderFailure),
    ContextRejected {
        failure: ProviderFailure,
        attempt: u8,
    },
}

/// Kept only while the current model response can still require regeneration.
pub(in crate::query) struct PreparedStep {
    resolved: ResolvedProvider,
    context: PreparedContext,
    request: PreparedProviderRequest,
    recover_context: bool,
}

async fn acquire_capacity(pending: &mut TurnState) -> Result<Option<OwnedSemaphorePermit>> {
    super::require_runtime_execution(pending)?;
    let capacity = crate::query::budget::acquire_model_permit(
        &pending.session.inner.model_capacity,
        &mut pending.stop,
    )
    .await?;
    if capacity.is_some() {
        super::require_runtime_execution(pending)?;
    }
    Ok(capacity)
}

pub(super) async fn dispatch_provider_step(
    pending: &mut TurnState,
    resolved_config: ResolvedProvider,
    mut context: PreparedContext,
) -> Result<StepOutcome> {
    let Some(capacity) = acquire_capacity(pending).await? else {
        return crate::query::step::cancellation_step(pending);
    };
    let correlation = super::request_correlation(pending, &resolved_config);
    let prepare_started = Instant::now();
    let max_request_bytes = pending.session.inner.options.limits.max_request_bytes;
    let mut prepared = prepare_request(pending, &resolved_config, &correlation, &context.request);
    let request_prepare_us = prepare_started
        .elapsed()
        .as_micros()
        .min(u128::from(u64::MAX)) as u64;
    if let Ok(request) = &prepared {
        context.account_tool_images(request);
    }
    let initial_bytes = prepared
        .as_ref()
        .ok()
        .map(|request| request.body.as_bytes().len());
    let mut recover_context = pending.config.handoff().enabled;
    let wire_pressure = matches!(
        &prepared,
        Err(crate::Error::Provider {
            kind: ProviderFailureKind::ContextTooLarge,
            ..
        })
    ) || initial_bytes
        .zip(max_request_bytes)
        .is_some_and(|(bytes, limit)| bytes > limit);
    if recover_context
        && (wire_pressure
            || (prepared.is_ok() && compaction::needed(pending, &context, &resolved_config)))
    {
        let trigger = if wire_pressure {
            compaction::Trigger::RequestBytes
        } else {
            compaction::Trigger::Pressure
        };
        match Box::pin(compaction::compact(
            pending,
            &mut context,
            &resolved_config,
            &correlation,
            initial_bytes,
            trigger,
        ))
        .await?
        {
            CompactionOutcome::Keep => {}
            CompactionOutcome::Failed => recover_context = false,
            CompactionOutcome::Replace(body) => {
                recover_context = false;
                prepared = Ok(*body);
            }
            CompactionOutcome::Cancelled => return super::super::step::cancellation_step(pending),
        }
    }
    let step = PreparedStep {
        resolved: resolved_config,
        context,
        request: prepared?,
        recover_context,
    };
    dispatch(pending, step, capacity, request_prepare_us).await
}

impl PreparedStep {
    pub(in crate::query) async fn regenerate(self, pending: &mut TurnState) -> Result<StepOutcome> {
        let Some(capacity) = acquire_capacity(pending).await? else {
            return crate::query::step::cancellation_step(pending);
        };
        pending.request_num += 1;
        dispatch(pending, self, capacity, 0).await
    }
}

async fn dispatch(
    pending: &mut TurnState,
    mut step: PreparedStep,
    capacity: OwnedSemaphorePermit,
    request_prepare_us: u64,
) -> Result<StepOutcome> {
    let max_request_bytes = pending.session.inner.options.limits.max_request_bytes;
    let resolved_config = &step.resolved;
    let (request_id, outcome) = loop {
        let prepared = &step.request;
        let request_bytes = prepared.body.as_bytes().len();
        if let Some(limit) = max_request_bytes.filter(|limit| request_bytes > *limit) {
            return Err(crate::Error::InvalidArgument(format!(
                "prepared model request exceeds the configured byte limit ({request_bytes} bytes, limit {limit} bytes)"
            )));
        }
        let input_limit = step
            .context
            .request
            .context_headroom(resolved_config)
            .input_budget();
        let estimated_input = step.context.commit.estimated_input_tokens;
        if estimated_input > input_limit {
            return Err(crate::Error::Provider {
                kind: ProviderFailureKind::ContextTooLarge,
                message: format!(
                    "prepared request needs about {estimated_input} input tokens; the current limit is {input_limit}"
                ),
                provider: Some(resolved_config.kind.as_str().to_owned()),
                model: Some(resolved_config.model.clone()),
            });
        }
        let request_id = format!("req_{}", pending.request_num);
        let outcome = dispatch_prepared(
            pending,
            resolved_config,
            prepared,
            &request_id,
            &mut step.context,
            request_prepare_us,
            step.recover_context,
        )
        .await?;
        let DispatchOutcome::ContextRejected { failure, attempt } = outcome else {
            break (request_id, outcome);
        };

        commit_model_fact(
            pending,
            EventPayload::Unknown(serde_json::json!({
                "kind": "runtime.model_rejected", "ts": now_timestamp()?, "agent": pending.conversation.as_str(),
                "turn": pending.turn, "request_id": request_id, "attempt": attempt, "status": failure.status,
                "reason": failure.kind.as_event_kind(),
            })),
        )?;
        pending.model_request_count += 1;
        // Compact the exact request the provider rejected. Re-preparing here
        // would append fresh Job timing and other dynamic notices to this Step.
        let correlation = super::request_correlation(pending, resolved_config);
        match Box::pin(compaction::compact(
            pending,
            &mut step.context,
            resolved_config,
            &correlation,
            Some(request_bytes),
            compaction::Trigger::ProviderOverflow {
                rejected_request: &request_id,
            },
        ))
        .await?
        {
            CompactionOutcome::Replace(body) => {
                step.recover_context = false;
                step.request = *body;
                pending.request_num += 1;
            }
            CompactionOutcome::Keep | CompactionOutcome::Failed => {
                record_retry_event(
                    pending,
                    RetryEvent {
                        request_id: &request_id,
                        failure: &failure,
                        phase: RetryPhase::Stopped,
                        attempt,
                        failed_attempt: attempt,
                        delay: Duration::ZERO,
                        stop_reason: Some(RetryStopReason::NonRetryable),
                    },
                )?;
                break (request_id, DispatchOutcome::Failure(failure));
            }
            CompactionOutcome::Cancelled => return super::super::step::cancellation_step(pending),
        }
    };

    match outcome {
        DispatchOutcome::Attempt(ProviderAttempt {
            stream,
            started,
            provider_attempt,
        }) => {
            let pricing = crate::provider::cost::RequestPricing::new(
                &resolved_config.options,
                &step.request.model,
                &step.request.url,
                step.request.settings.service_tier.as_deref(),
            );
            Ok(StepOutcome::Streaming(Box::new(ModelStreamState {
                retry_step: crate::query::tool_response::can_regenerate(pending).then_some(step),
                request_id,
                stream,
                provider_attempt,
                accounting: super::super::types::RequestAccounting {
                    pricing,
                    ..Default::default()
                },
                accumulated_text: String::new(),
                accumulated_thinking: String::new(),
                model_phase: None,
                provider_replay: Vec::new(),
                stop_reason: None,
                tool_calls: Vec::new(),
                tool_arg_buffers: Vec::new(),
                tool_call_completions: Vec::new(),
                tool_stream_invalid: false,
                terminal_stream_invalid: false,
                stream_ended: false,
                provider_request_id: None,
                usage: None,
                request_timing: Some(RequestTiming::new(started)),
                thinking_start: None,
                thinking_duration_ms: 0,
                model_permit: Some(capacity),
            })))
        }
        DispatchOutcome::ContextRejected { .. } => unreachable!(),
        DispatchOutcome::Failure(failure) => {
            commit_model_fact(
                pending,
                EventPayload::ModelError {
                    conversation: pending.conversation.as_str().into(),
                    turn: pending.turn,
                    ts: now_timestamp()?,
                    request_id,
                    kind: failure.kind.as_event_kind().into(),
                    message: failure.message.clone(),
                },
            )?;
            Err(crate::error::Error::Provider {
                kind: failure.kind,
                message: failure.message,
                provider: Some(resolved_config.kind.as_str().to_string()),
                model: Some(resolved_config.model.clone()),
            })
        }
    }
}

fn announce_request(
    pending: &mut TurnState,
    resolved: &ResolvedProvider,
    request_id: &str,
) -> Result<()> {
    let provider = resolved.kind.as_str().to_owned();
    let model = resolved.model.clone();
    let metadata = serde_json::json!({"provider":provider, "model":model, "request_id":request_id});
    let description = format!("requesting {provider} model {model}");
    pending.publish(UiEvent::ModelRequest {
        model,
        provider,
        conversation: pending.conversation.clone(),
        turn: pending.turn,
        request_id: request_id.into(),
        request_ordinal: pending.model_request_count + 1,
    });
    emit_runtime_log(
        pending,
        LogLevel::Info,
        "runtime.model_request",
        description,
        Some(metadata),
    )
}

pub(super) fn prepare_request(
    pending: &TurnState,
    resolved: &ResolvedProvider,
    correlation: &ProviderCorrelation,
    request: &crate::query::request::OwnedRequestBase,
) -> Result<PreparedProviderRequest> {
    let current_user_index = request.current_user_index();
    let request = request.request();
    if pending.session.inner.options.model_adapter.is_none() {
        crate::provider::prepare::prepare_provider_request_with_media(
            resolved,
            &request,
            correlation,
            pending.session.inner.options.limits.context_replay_bytes(),
            current_user_index,
            |image| {
                pending
                    .session
                    .read_model_image(pending.conversation.as_str(), image)
            },
            |image| {
                pending
                    .session
                    .read_input_image(pending.conversation.as_str(), image)
            },
        )
    } else {
        crate::provider::prepare::prepare_provider_request(resolved, &request, correlation)
    }
    .map_err(|failure| crate::Error::Provider {
        kind: failure.kind,
        message: failure.message,
        provider: Some(resolved.connection_name.clone()),
        model: Some(resolved.model.clone()),
    })
}

pub(super) fn checked_attempt<T>(
    pending: &TurnState,
    resolved: &ResolvedProvider,
    attempt: std::result::Result<T, ProviderFailure>,
) -> Result<T> {
    // Acquiring credentials can suspend. Only charge an attempt once local
    // preparation is complete and this execution still owns the Turn.
    super::require_runtime_execution(pending)?;
    attempt.map_err(|failure| crate::Error::Provider {
        kind: failure.kind,
        message: failure.message,
        provider: Some(resolved.connection_name.clone()),
        model: Some(resolved.model.clone()),
    })
}

async fn dispatch_prepared(
    pending: &mut TurnState,
    resolved: &ResolvedProvider,
    prepared: &PreparedProviderRequest,
    request_id: &str,
    context: &mut PreparedContext,
    prepare_us: u64,
    recover_context: bool,
) -> Result<DispatchOutcome> {
    let trace = crate::provider::trace::ProviderTraceMetadata {
        kuku_home: pending.kuku_home.clone(),
        session_id: pending.session_id.clone(),
        turn: pending.turn,
        request_id: request_id.into(),
        logs: pending.config.logs(),
        mode: pending.session.inner.options.provider_trace,
    };
    let mut failed_attempt = 1;
    let first = crate::query::adapters::prepare_model_dispatch(
        pending,
        request_id,
        resolved,
        prepared,
        Some(trace.clone()),
    )
    .await;
    let mut attempt = checked_attempt(pending, resolved, first)?;
    pending.session.inner.model_budget.reserve()?;
    crate::query::frozen::record_prepared(
        pending,
        request_id,
        prepared,
        &mut context.commit,
        prepare_us,
        context.request.context_headroom(resolved).input_budget(),
        resolved.route_context_window,
    )?;
    announce_request(pending, resolved, request_id)?;
    commit_model_fact(
        pending,
        EventPayload::Unknown(serde_json::json!({
            "kind": "runtime.model_dispatched",
            "ts": now_timestamp()?,
            "agent": pending.conversation.as_str(),
            "turn": pending.turn,
            "request_id": request_id,
        })),
    )?;
    loop {
        let started = Instant::now();
        let failure = match attempt.await {
            Ok(stream) => {
                match preflight_stream(stream, pending, request_id, failed_attempt).await? {
                    Ok(stream) => {
                        return Ok(DispatchOutcome::Attempt(ProviderAttempt {
                            stream,
                            started,
                            provider_attempt: failed_attempt,
                        }));
                    }
                    Err(failure) => failure,
                }
            }
            Err(failure) => failure,
        };
        if recover_context && failure.kind == ProviderFailureKind::ContextTooLarge {
            return Ok(DispatchOutcome::ContextRejected {
                failure,
                attempt: failed_attempt,
            });
        }
        let stop_reason = retry_stop_reason(
            pending
                .session
                .inner
                .options
                .limits
                .retry_transient_provider_errors,
            &failure,
            failed_attempt,
            pending.session.inner.model_budget.exhausted(),
        );
        if let Some(stop_reason) = stop_reason {
            record_retry_event(
                pending,
                RetryEvent {
                    request_id,
                    failure: &failure,
                    phase: RetryPhase::Stopped,
                    attempt: failed_attempt,
                    failed_attempt,
                    delay: Duration::ZERO,
                    stop_reason: Some(stop_reason),
                },
            )?;
            return Ok(DispatchOutcome::Failure(failure));
        }

        let delay = scheduled_retry_delay(failed_attempt, failure.retry_after);
        record_retry_event(
            pending,
            RetryEvent {
                request_id,
                failure: &failure,
                phase: RetryPhase::Waiting,
                attempt: failed_attempt + 1,
                failed_attempt,
                delay,
                stop_reason: None,
            },
        )?;
        // The worker cancels the whole model step, including backoff and preflight.
        tokio::time::sleep(delay).await;
        super::require_runtime_execution(pending)?;
        let next = crate::query::adapters::prepare_model_dispatch(
            pending,
            request_id,
            resolved,
            prepared,
            Some(trace.clone()),
        )
        .await;
        super::require_runtime_execution(pending)?;
        attempt = match next {
            Ok(attempt) => attempt,
            Err(local) => {
                record_retry_event(
                    pending,
                    RetryEvent {
                        request_id,
                        failure: &local,
                        phase: RetryPhase::Stopped,
                        attempt: failed_attempt,
                        failed_attempt,
                        delay: Duration::ZERO,
                        stop_reason: Some(RetryStopReason::NonRetryable),
                    },
                )?;
                return Ok(DispatchOutcome::Failure(local));
            }
        };
        if pending.session.inner.model_budget.reserve().is_err() {
            record_retry_event(
                pending,
                RetryEvent {
                    request_id,
                    failure: &failure,
                    phase: RetryPhase::Stopped,
                    attempt: failed_attempt,
                    failed_attempt,
                    delay: Duration::ZERO,
                    stop_reason: Some(RetryStopReason::RequestBudget),
                },
            )?;
            return Ok(DispatchOutcome::Failure(failure));
        }
        let next_attempt = failed_attempt + 1;
        record_retry_event(
            pending,
            RetryEvent {
                request_id,
                failure: &failure,
                phase: RetryPhase::Started,
                attempt: next_attempt,
                failed_attempt,
                delay: Duration::ZERO,
                stop_reason: None,
            },
        )?;
        failed_attempt = next_attempt;
    }
}
