use std::collections::HashSet;
use std::time::Instant;

use serde_json::json;
use sha2::{Digest, Sha256};
use tokio_stream::StreamExt;

use crate::Result;
use crate::context::{CanonicalMessage, MessageBlock};
use crate::event::store::MAX_RECORD_BYTES;
use crate::event::{EventPayload, ModelStopReason};
use crate::provider::ProviderChunkStream;
use crate::provider::chunk::ProviderChunk;
use crate::provider::cost::RequestPricing;
use crate::provider::types::{
    PreparedProviderRequest, ProviderCorrelation, ProviderReport, ProviderUsage, ResolvedProvider,
};
use crate::query::frozen::{ContextCommit, PreparedContext};
use crate::query::helpers::now_timestamp;
use crate::query::request::{IMAGE_TOKENS, OwnedRequestBase};
use crate::query::types::{AttemptUsage, TurnState};

use super::dispatch::{checked_attempt, prepare_request};

const COMPACTION_RELIEF_TOKENS: u32 = 512;
const MIN_RETRY_MATERIAL_TOKENS: u32 = 512;
const EXCERPT_BYTES: [usize; 3] = [4096, 1024, 256];

pub(super) enum Outcome {
    Keep,
    Failed,
    Replace(Box<PreparedProviderRequest>),
    Cancelled,
}

#[derive(Clone, Copy)]
pub(super) enum Trigger<'a> {
    Pressure,
    RequestBytes,
    ProviderOverflow { rejected_request: &'a str },
    Manual { closed_turn: bool },
}

pub(super) fn needed(
    pending: &TurnState,
    context: &PreparedContext,
    resolved: &ResolvedProvider,
) -> bool {
    let budget = context.request.context_headroom(resolved).input_budget();
    budget > 0
        && context.commit.estimated_input_tokens
            >= pressure_threshold(budget, pending.config.handoff().threshold)
}

fn pressure_threshold(budget: u32, threshold: f64) -> u32 {
    (f64::from(budget) * threshold).ceil() as u32
}

pub(super) async fn compact(
    pending: &mut TurnState,
    selection: &mut PreparedContext,
    resolved: &ResolvedProvider,
    correlation: &ProviderCorrelation,
    before_bytes: Option<usize>,
    trigger: Trigger<'_>,
) -> Result<Outcome> {
    let manual = matches!(trigger, Trigger::Manual { .. });
    let closed_turn = matches!(trigger, Trigger::Manual { closed_turn: true });
    let rejected_request = match trigger {
        Trigger::ProviderOverflow { rejected_request } => Some(rejected_request),
        _ => None,
    };
    let wire_limit = pending.session.inner.options.limits.max_request_bytes;
    let PreparedContext {
        request: task,
        commit: context,
        tool_image_tokens,
        measured_prefix,
    } = selection;
    let (session, execution) = (pending.session.clone(), pending.execution);
    let agent = pending.conversation.as_str().to_owned();
    let input_turns = if closed_turn {
        None
    } else {
        let mut turns = session.accepted_input_turns(&agent, execution)?;
        turns.insert(pending.turn);
        Some(turns)
    };
    let Some((retained, source_end, mut recent_instructions)) =
        context.retained_at_checkpoint(pending, input_turns.as_ref(), manual)?
    else {
        return Ok(Outcome::Keep);
    };
    let headroom = task.context_headroom(resolved);
    let context_limit = headroom.total_budget();
    let budget = headroom.input_budget();
    // Savings compare two local estimates. Only the original request can
    // reuse a provider measurement, never its rewritten successor.
    let before_tokens = task
        .estimated_input_tokens(None)
        .saturating_add(*tool_image_tokens);
    let pressure = matches!(trigger, Trigger::Pressure) && context.estimated_input_tokens <= budget;
    let mut minimum_savings = 1;
    let material_tokens = if pressure {
        let tokens = context.new_checkpoint_material_tokens(&retained);
        if pending.failed_compaction.as_ref().is_some_and(|failure| {
            context.matches_failed_compaction(failure)
                && tokens
                    < failure
                        .material_tokens
                        .saturating_add(MIN_RETRY_MATERIAL_TOKENS)
        }) {
            return Ok(Outcome::Keep);
        }
        let threshold = pressure_threshold(budget, pending.config.handoff().threshold);
        if threshold > 0 && context.estimated_input_tokens < budget {
            let relief = COMPACTION_RELIEF_TOKENS.min(threshold / 20);
            minimum_savings = context
                .estimated_input_tokens
                .saturating_sub(threshold.saturating_sub(relief))
                .max(1);
        }
        tokens
    } else {
        0
    };
    if pressure && material_tokens < minimum_savings.max(COMPACTION_RELIEF_TOKENS) {
        return Ok(Outcome::Keep);
    }
    let Some(instruction) = task.checkpoint_instruction()? else {
        return Ok(Outcome::Keep);
    };
    let mut jobs: Vec<_> = session
        .running_jobs()
        .into_iter()
        .filter_map(|(owner, id)| (owner == agent).then_some(id))
        .collect();
    jobs.sort_unstable();
    let running_jobs = if jobs.is_empty() {
        String::new()
    } else {
        format!(
            "\n\n## Jobs running at the checkpoint\n\n{}. Completion is delivered automatically.",
            jobs.join(", ")
        )
    };
    let instruction = format!("{instruction}{running_jobs}");
    let mut candidate = context.clone();
    candidate.record_checkpoint_files(pending, source_end)?;
    let empty_checkpoint = task.render_checkpoint(&candidate.summary_with_files(&running_jobs))?;
    candidate.apply_checkpoint(pending.turn, empty_checkpoint, &retained, source_end);
    candidate.restore_selected_skills(pending)?;
    let fits_tokens =
        |tokens| tokens <= budget && before_tokens.saturating_sub(tokens) >= minimum_savings;
    let fits_bytes = |bytes| {
        wire_limit.is_none_or(|limit| bytes <= limit)
            && (rejected_request.is_none() || before_bytes.is_none_or(|before| bytes < before))
    };
    let prepare_candidate = |pending: &TurnState, next: &OwnedRequestBase, tokens: u32| {
        let request = prepare_request(pending, resolved, correlation, next).ok()?;
        let tokens = tokens.saturating_add(request.body.tool_image_count * IMAGE_TOKENS);
        (fits_tokens(tokens) && fits_bytes(request.body.as_bytes().len()))
            .then_some((request, tokens))
    };
    // Release previously delivered directory rules before touching a pending
    // batch. Only a hard limit can require a bounded result preview.
    let mut limits = EXCERPT_BYTES.into_iter();
    let mut reduce = |candidate: &mut ContextCommit| {
        recent_instructions.release_lowest_priority(candidate)
            || (!manual && !pressure && limits.any(|limit| candidate.limit_pending_results(limit)))
    };
    let check_body = matches!(trigger, Trigger::RequestBytes) || *tool_image_tokens > 0;
    // Derive the model view only for a capacity check. The admissions alone
    // survive the summary request, so a failed attempt leaves the task intact.
    loop {
        let next = candidate.compacted_request(task);
        let tokens = next.estimated_input_tokens(None);
        if fits_tokens(tokens)
            && (!check_body || prepare_candidate(pending, &next, tokens).is_some())
        {
            break;
        }
        if !reduce(&mut candidate) {
            return Ok(Outcome::Keep);
        }
    }

    let prepared = {
        let max_summary_input = if rejected_request.is_some() {
            context_limit.min(before_tokens.saturating_sub((before_tokens / 32).max(1)))
        } else {
            context_limit
        };
        let prepare_summary = |mut checkpoint: OwnedRequestBase,
                               prefix: Option<(usize, u32, u32)>| {
            let estimated_input =
                checkpoint.estimated_input_tokens(prefix.map(|(head, tokens, _)| (head, tokens)));
            if estimated_input > budget || estimated_input >= max_summary_input {
                return None;
            }
            checkpoint.limit_checkpoint_output(context_limit - estimated_input);
            let prepared = prepare_request(pending, resolved, correlation, &checkpoint).ok()?;
            // A reused prefix already includes its images. A changed summary
            // must independently fit its actual media and reserved output.
            let tokens = checkpoint.with_tool_images(
                estimated_input,
                prefix.map_or(0, |(_, _, images)| images),
                prepared.body.tool_image_count * IMAGE_TOKENS,
            );
            if tokens > budget
                || tokens >= max_summary_input
                || checkpoint
                    .request()
                    .max_output_tokens
                    .is_some_and(|limit| limit > context_limit - tokens)
            {
                return None;
            }
            wire_limit
                .is_none_or(|limit| prepared.body.as_bytes().len() <= limit)
                .then_some(prepared)
        };
        // Try the complete request first. A large new input can cross the
        // window even though the previous response and the instruction fit.
        // Never reuse a token measurement for a shorter history than it covers.
        let prepare_prefix = |end: usize| {
            let history = task.request().history;
            let prefix = if end == history.len() {
                Some((end, context.estimated_input_tokens, *tool_image_tokens))
            } else {
                measured_prefix.filter(|(head, _, _)| *head <= end)
            };
            if prefix.is_some_and(|(_, tokens, _)| tokens >= budget) {
                return None;
            }
            let checkpoint =
                task.checkpoint_request(history[..end].to_vec(), instruction.clone(), true);
            prepare_summary(checkpoint, prefix)
        };
        let warm = if rejected_request.is_some() {
            None
        } else {
            prepare_prefix(source_end).or_else(|| {
                if manual {
                    return None;
                }
                let end = context.settled_prefix(&retained)?;
                prepare_prefix(end)
            })
        };
        match warm {
            Some(prepared) => prepared,
            None => {
                let Some(prepared) = prepare_isolated_summary(
                    task,
                    context,
                    source_end,
                    &retained,
                    &instruction,
                    |checkpoint| prepare_summary(checkpoint, None),
                )?
                else {
                    return Ok(Outcome::Keep);
                };
                prepared
            }
        }
    };

    let request_id = if manual {
        format!("compact_{execution}")
    } else {
        format!(
            "compact_{}_{}",
            pending.turn,
            context.checkpoint_source_head()
        )
    };
    super::require_runtime_execution(pending)?;
    let mut cancellation = pending.stop.clone();
    let first = tokio::select! {
        biased;
        _ = cancellation.wait_for(Option::is_some) => return Ok(Outcome::Cancelled),
        result = crate::query::adapters::prepare_model_dispatch(
            pending, &request_id, resolved, &prepared, None,
        ) => result,
    };
    let attempt = checked_attempt(pending, resolved, first)?;
    if !pending
        .session
        .inner
        .model_budget
        .try_reserve_compaction(manual)
    {
        return Ok(Outcome::Keep);
    }
    let started = Instant::now();
    session.commit_model_facts(&agent, execution, [EventPayload::Unknown(json!({
        "kind":"runtime.compaction_started", "ts":now_timestamp()?, "agent":agent,
        "turn":pending.turn, "request_id":request_id, "before_bytes":before_bytes,
        "request_bytes":prepared.body.as_bytes().len(), "source_head":context.checkpoint_source_head(),
        "connection":prepared.connection_name, "model":prepared.model, "manual":manual,
        "trigger":match trigger {
            Trigger::Pressure => "token_budget",
            Trigger::RequestBytes => "request_byte_budget",
            Trigger::ProviderOverflow { .. } => "provider_overflow",
            Trigger::Manual { .. } => "manual",
        },
        "estimated_input_tokens":context.estimated_input_tokens,
        "context_window_tokens":resolved.route_context_window,"input_limit_tokens":budget,
        "rejected_request_id":rejected_request,
        "request_hash":format!("{:x}", Sha256::digest(prepared.body.as_bytes())),
    }))])?;
    let mut summary = Summary::default();
    pending.unsettled_usage = Some(AttemptUsage::new(&request_id, 1));
    let completed = tokio::select! {
        biased;
        _ = cancellation.wait_for(Option::is_some) => false,
        _ = async {
            match attempt.await {
                Ok(stream) => summary.read(stream, |chunk| pending.observe_attempt(chunk)).await,
                Err(error) => summary.provider_failure(error.kind),
            }
        } => true,
    };
    pending.model_request_count += 1;
    let elapsed_us = started.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    let pricing = RequestPricing::new(
        &resolved.options,
        &prepared.model,
        &prepared.url,
        prepared.settings.service_tier.as_deref(),
    );
    let mut usage = pending
        .unsettled_usage
        .take()
        .expect("summary attempt")
        .usage;
    let cost = summary.cost(&pricing, usage.as_ref(), completed);
    session.commit_attempt_accounting(
        &agent,
        execution,
        EventPayload::Unknown(pending.usage_fact(
            &now_timestamp()?,
            &request_id,
            1,
            &mut usage,
            cost,
        )?),
    )?;
    if let Some(usage) = &usage {
        crate::query::step::accumulate_usage(&mut pending.cumulative, usage)?;
    }
    let mut finish = json!({
        "kind":"runtime.compaction_finished", "ts":now_timestamp()?, "agent":agent, "turn":pending.turn,
        "request_id":request_id, "elapsed_ms":elapsed_us/1000, "before_bytes":before_bytes,
        "estimated_input_tokens_before":before_tokens,
        "stop_reason":summary.stop.as_ref(),
    });
    let mut record_too_large = false;
    // A queued delivery cannot invalidate this frozen Step. The next admission
    // boundary will see it unless the sender withdraws it in the meantime.
    if completed && summary.usable() {
        let text = format!("{}{running_jobs}", summary.text.trim());
        let summary_with_files = candidate.summary_with_files(&text);
        let text = task.render_checkpoint(&summary_with_files)?;
        candidate.fill_checkpoint(text);
        loop {
            let next = candidate.compacted_request(task);
            let tokens = next.estimated_input_tokens(None);
            if fits_tokens(tokens)
                && let Some((body, after_tokens)) = prepare_candidate(pending, &next, tokens)
            {
                let bytes = body.body.as_bytes().len();
                let mut confirmation = finish.clone();
                confirmation["elapsed_ms"] = u64::try_from(started.elapsed().as_millis())
                    .unwrap_or(u64::MAX)
                    .into();
                confirmation["status"] = "completed".into();
                confirmation["url"] = crate::config::journal_url(
                    &prepared.url,
                    resolved.options.endpoint_url.is_some(),
                )
                .into();
                confirmation["after_bytes"] = bytes.into();
                confirmation["estimated_input_tokens_after"] = after_tokens.into();
                if let Some(tokens) = usage.as_ref().and_then(|usage| usage.output_tokens) {
                    confirmation["summary_output_tokens"] = tokens.into();
                }
                confirmation["checkpointed_messages"] = candidate.checkpointed_messages().into();
                confirmation["summary"] = summary_with_files.into();
                match candidate.record_checkpoint(pending, confirmation) {
                    Ok(true) => {
                        candidate.estimated_input_tokens = after_tokens;
                        *tool_image_tokens = after_tokens - tokens;
                        *context = candidate;
                        pending.failed_compaction = None;
                        *task = next;
                        return Ok(Outcome::Replace(Box::new(body)));
                    }
                    Ok(false) => {
                        record_too_large = true;
                        break;
                    }
                    Err(crate::Error::ExecutionNotActive(current)) if current == execution => {
                        finish["status"] = "cancelled".into();
                        session.commit_attempt_accounting(
                            &agent,
                            execution,
                            EventPayload::Unknown(finish),
                        )?;
                        return Ok(Outcome::Cancelled);
                    }
                    Err(error) => return Err(error),
                }
            }
            if !reduce(&mut candidate) {
                break;
            }
        }
    }
    let (outcome, status, reason) = if !completed {
        (Outcome::Cancelled, "cancelled", None)
    } else {
        let reason = if record_too_large {
            "The checkpoint exceeds the Session journal record limit".into()
        } else {
            summary.failure()
        };
        (Outcome::Failed, "failed", Some(reason))
    };
    finish["elapsed_ms"] = u64::try_from(started.elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .into();
    finish["status"] = status.into();
    finish["reason"] = reason.into();
    if status == "failed" {
        if pressure {
            pending.failed_compaction = Some(context.failed_compaction(material_tokens));
        }
        finish["continues_with_previous_context"] = (matches!(trigger, Trigger::Pressure)
            && context.estimated_input_tokens <= budget
            && wire_limit.is_none_or(|limit| before_bytes.is_some_and(|bytes| bytes <= limit)))
        .into();
    }
    session.commit_attempt_accounting(&agent, execution, EventPayload::Unknown(finish))?;
    Ok(outcome)
}

fn prepare_isolated_summary(
    task: &OwnedRequestBase,
    context: &ContextCommit,
    source_end: usize,
    retained: &HashSet<usize>,
    instruction: &str,
    prepare: impl Fn(OwnedRequestBase) -> Option<PreparedProviderRequest>,
) -> Result<Option<PreparedProviderRequest>> {
    let mut active_goal = context.checkpoint_active_goal(source_end, retained);
    if !active_goal.is_empty() {
        active_goal = format!("<active_input_excerpt>\n{active_goal}\n</active_input_excerpt>\n\n");
    }
    let attempt = |transcript| {
        let text = format!("{active_goal}<checkpoint_source>\n{transcript}\n</checkpoint_source>");
        prepare(task.checkpoint_request(
            vec![CanonicalMessage::user_text(text)],
            instruction.to_owned(),
            false,
        ))
    };
    let mut evidence = context.checkpoint_evidence(source_end, retained, None);
    for limit in EXCERPT_BYTES {
        if let Some(prepared) = attempt(serde_json::to_string(&evidence)?) {
            return Ok(Some(prepared));
        }
        evidence = context.checkpoint_evidence(source_end, retained, Some(limit));
    }
    if let Some(prepared) = attempt(serde_json::to_string(&evidence)?) {
        return Ok(Some(prepared));
    }

    // Drop old evidence by model step so a result keeps the call that produced it.
    let groups: Vec<_> = evidence
        .chunk_by(|_, next| {
            next.blocks
                .iter()
                .any(|block| matches!(block, MessageBlock::ToolResult(_)))
        })
        .collect();
    let latest_tool_batch = groups.iter().rposition(|group| group.len() > 1);
    let early = groups.len().min(2);
    let omitted = CanonicalMessage::user_text(
        "Some intermediate evidence is omitted from this excerpt. The Session retains the original entries.",
    );
    let mut recent = groups.len() - early;
    while recent > 1 {
        recent /= 2;
        let start = groups.len() - recent;
        let batch = latest_tool_batch.filter(|index| (early..start).contains(index));
        let excerpt: Vec<_> = groups[..early]
            .iter()
            .flat_map(|group| group.iter())
            .chain(std::iter::once(&omitted))
            .chain(batch.into_iter().flat_map(|index| groups[index]))
            .chain(groups[start..].iter().flat_map(|group| group.iter()))
            .collect();
        if let Some(prepared) = attempt(serde_json::to_string(&excerpt)?) {
            return Ok(Some(prepared));
        }
    }
    Ok(None)
}

#[derive(Default)]
struct Summary {
    text: String,
    report: Option<ProviderReport>,
    end: bool,
    stop: Option<ModelStopReason>,
    problem: Option<String>,
}

impl Summary {
    async fn read(
        &mut self,
        mut stream: ProviderChunkStream,
        mut observe: impl FnMut(&ProviderChunk),
    ) {
        let mut started = false;
        while let Some(item) = stream.next().await {
            let received = match item {
                Ok(received) => received,
                Err(error) => {
                    self.provider_failure(error.kind);
                    break;
                }
            };
            if !crate::query::step::valid_stream_order(
                &received.chunk,
                started,
                self.stop.is_some(),
                self.end,
            ) {
                self.problem = Some("The provider sent summary events out of order".into());
                break;
            }
            observe(&received.chunk);
            match received.chunk {
                ProviderChunk::StreamStart { .. } => started = true,
                ProviderChunk::TextDelta { text } => {
                    if text.len() > MAX_RECORD_BYTES.saturating_sub(self.text.len()) {
                        self.problem =
                            Some("The checkpoint exceeds the Session journal record limit".into());
                        break;
                    }
                    if self.problem.is_none() {
                        self.text.push_str(&text);
                    }
                }
                ProviderChunk::Report { report } => self.report = Some(report),
                ProviderChunk::StopReason { reason } => self.stop = Some(reason),
                ProviderChunk::StreamEnd => self.end = true,
                ProviderChunk::ToolCallStart { .. }
                | ProviderChunk::ToolCallArgDelta { .. }
                | ProviderChunk::ToolCallStop { .. }
                | ProviderChunk::InvalidToolStream => {
                    self.problem = Some("The summary response attempted a tool call".into());
                }
                ProviderChunk::ServerError { .. } => {
                    self.problem = Some("The provider stopped the summary with an error".into());
                    break;
                }
                _ => {}
            }
        }
    }

    fn cost(
        &self,
        pricing: &RequestPricing,
        usage: Option<&ProviderUsage>,
        completed: bool,
    ) -> crate::provider::RequestCost {
        // Interrupted streams can report usage without confirming a charge.
        pricing.cost(
            usage.filter(|_| completed && self.usable()),
            self.report.as_ref(),
        )
    }

    fn usable(&self) -> bool {
        self.end
            && self.problem.is_none()
            && self.stop == Some(ModelStopReason::EndTurn)
            && !self.text.trim().is_empty()
    }

    fn provider_failure(&mut self, kind: crate::provider::types::ProviderFailureKind) {
        self.problem = Some(format!(
            "Provider error · {}",
            kind.as_event_kind().replace('_', " ")
        ));
    }

    fn failure(self) -> String {
        if self.usable() {
            "The checkpoint did not make the context small enough".into()
        } else if let Some(problem) = self.problem {
            problem
        } else if self.stop == Some(ModelStopReason::Length) {
            "The model reached its output limit before completing the checkpoint".into()
        } else {
            "The model did not finish a usable checkpoint".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::chunk::ReceivedChunk;

    async fn read_summary(tail: Vec<ProviderChunk>) -> (Summary, AttemptUsage) {
        let chunks = std::iter::once(ProviderChunk::TextDelta {
            text: "checkpoint".into(),
        })
        .chain(tail)
        .map(|chunk| {
            Ok(ReceivedChunk {
                chunk,
                received_at: Instant::now(),
            })
        });
        let mut summary = Summary::default();
        let mut accounting = AttemptUsage::new("summary", 1);
        summary
            .read(Box::pin(tokio_stream::iter(chunks)), |chunk| {
                accounting.observe(chunk)
            })
            .await;
        (summary, accounting)
    }

    #[tokio::test]
    async fn failed_or_cancelled_summary_only_counts_explicit_charges() {
        use crate::config::{ModelPricing, ProviderOptions, TokenRates};
        use crate::provider::RequestCost;
        let mut options = ProviderOptions::default();
        options.model_pricing.insert(
            "test".into(),
            ModelPricing::Configured {
                rates: TokenRates {
                    input: Some(2.0),
                    output: Some(4.0),
                    ..Default::default()
                },
            },
        );
        let pricing = RequestPricing::new(&options, "test", "https://example.com/responses", None);
        let counters = ProviderChunk::StreamUsage {
            input_tokens: Some(12),
            output_tokens: Some(0),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
        };
        let (failed, attempt) = read_summary(vec![
            counters.clone(),
            ProviderChunk::ServerError {
                code: "rate_limit_error".into(),
                message: "retry".into(),
            },
        ])
        .await;
        let usage = attempt.usage.as_ref();
        assert_eq!(Some(12), usage.unwrap().input_tokens);
        assert_eq!(RequestCost::Unknown, failed.cost(&pricing, usage, true));
        let (mut completed, _) = read_summary(vec![
            counters,
            ProviderChunk::StopReason {
                reason: ModelStopReason::EndTurn,
            },
            ProviderChunk::StreamEnd,
        ])
        .await;
        assert!(matches!(
            completed.cost(&pricing, usage, true),
            RequestCost::Estimated { .. }
        ));
        assert_eq!(RequestCost::Unknown, completed.cost(&pricing, usage, false));
        completed.report = Some(ProviderReport {
            cost_usd: Some(0.00001),
            ..Default::default()
        });
        assert_eq!(
            RequestCost::Reported {
                nanodollars: 10_000
            },
            completed.cost(&pricing, usage, false)
        );
    }

    #[tokio::test]
    async fn summary_requires_one_successful_stop_and_a_clean_stream_end() {
        use ProviderChunk::{StopReason, StreamEnd, StreamUsage, TextDelta};

        let done = StopReason {
            reason: ModelStopReason::EndTurn,
        };
        let usage = StreamUsage {
            input_tokens: None,
            output_tokens: Some(7),
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
        };
        let (valid, accounting) = read_summary(vec![done.clone(), usage.clone(), StreamEnd]).await;
        assert!(valid.usable());
        assert_eq!(accounting.usage.unwrap().output_tokens, Some(7));
        for tail in [
            vec![done.clone()],
            vec![done.clone(), done.clone(), StreamEnd],
            vec![
                StopReason {
                    reason: ModelStopReason::Length,
                },
                done.clone(),
                StreamEnd,
            ],
            vec![
                done.clone(),
                TextDelta {
                    text: "late".into(),
                },
                StreamEnd,
            ],
            vec![done.clone(), StreamEnd, StreamEnd],
            vec![
                done.clone(),
                StreamEnd,
                ProviderChunk::ServerError {
                    code: "failed".into(),
                    message: "late failure".into(),
                },
            ],
            vec![done, StreamEnd, usage],
        ] {
            assert!(!read_summary(tail).await.0.usable());
        }
    }
}
