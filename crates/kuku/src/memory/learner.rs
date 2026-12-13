//! One isolated, tool-free review of committed evidence. Only the caller can apply edits.

mod evidence;
#[cfg(test)]
mod tests;

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_stream::StreamExt;

use crate::adapter::RequestCost;
use crate::context::{CanonicalMessage, ContextAssembly, estimate_text_tokens};
use crate::event::ModelStopReason;
use crate::provider::cost::RequestPricing;
use crate::provider::prepare::prepare_provider_request;
use crate::provider::types::{
    CanonicalPromptInput, PreparedProviderRequest, ProviderCorrelation, ProviderRequest,
    ResolvedProvider,
};
use crate::{
    Error, ModelEvent, PromptCatalog, ProviderFailureKind, ProviderReport, ProviderUsage, Query,
    Result,
};

use super::{MemoryDocument, MemoryEdit, MemoryReference};
use evidence::Review;
pub(crate) use evidence::sensitive;

const MAX_REQUEST_BYTES: usize = 48 * 1024;
const MAX_REPLY_BYTES: usize = 8 * 1024;
const REVIEW_TIMEOUT: Duration = Duration::from_secs(75);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EvidenceKind {
    User,
    /// Only a successful result verified by the runtime can carry this label.
    Tool,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MemoryEvidence {
    pub event: u64,
    pub kind: EvidenceKind,
    pub text: String,
    pub reference: Option<MemoryReference>,
}

pub(crate) struct LearnRequest<'a> {
    pub query: &'a Query,
    pub session_id: &'a str,
    pub agent: &'a str,
    pub turn: u64,
    pub request_id: &'a str,
    pub evidence: &'a [MemoryEvidence],
    pub documents: &'a [MemoryDocument],
}

pub(crate) struct Candidate {
    pub event: u64,
    pub quote: String,
    pub edit: MemoryEdit,
    pub suggest_only: bool,
    pub reason: Option<String>,
}

pub(crate) struct LearningResult {
    pub dispatched: bool,
    pub edits: Result<Vec<Candidate>>,
    pub usage: Option<ProviderUsage>,
    pub report: Option<ProviderReport>,
    pub cost: RequestCost,
    pub connection: String,
    pub model: String,
}

pub(crate) async fn learn(input: LearnRequest<'_>) -> Result<LearningResult> {
    let query = input.query;
    let (resolved, correlation) = query.review_provider(input.session_id, input.agent)?;
    let mut result = LearningResult {
        dispatched: false,
        edits: Ok(Vec::new()),
        usage: None,
        report: None,
        cost: RequestCost::Unknown,
        connection: resolved.connection_name.clone(),
        model: resolved.model.clone(),
    };
    let Some(review) = Review::new(input.agent, input.evidence, input.documents) else {
        return Ok(result);
    };
    let catalog = match query.review_prompts_dir() {
        Some(path) => {
            let path = path.to_owned();
            tokio::task::spawn_blocking(move || PromptCatalog::load_from_dir(&path))
                .await
                .map_err(|_| Error::PromptRender("could not load memory prompt".into()))??
        }
        None => crate::builtin_prompt_catalog(),
    };
    let _permit = match &query.model_capacity {
        Some(capacity) => Some(
            capacity
                .acquire()
                .await
                .map_err(|_| Error::InvalidArgument("session model capacity is closed".into()))?,
        ),
        None => None,
    };
    let prepared = prepare(
        &review,
        &catalog,
        &resolved,
        &correlation,
        query.runtime_limits.max_request_bytes,
    )?;
    query.reserve_background_request()?;
    result.dispatched = true;
    let response = tokio::time::timeout(REVIEW_TIMEOUT, async {
        let stream = query
            .stream_model(
                input.session_id,
                input.turn,
                input.request_id,
                &resolved,
                &prepared,
                None,
            )
            .await
            .map_err(|error| provider_error(error.kind))?;
        result.read(stream).await
    })
    .await;
    result.edits = response
        .unwrap_or_else(|_| Err(provider_error(ProviderFailureKind::Timeout)))
        .and_then(|text| review.validate(&text));
    result.cost = RequestPricing::new(
        &resolved.options,
        &prepared.model,
        &prepared.url,
        prepared.settings.service_tier.as_deref(),
    )
    .cost(result.usage.as_ref(), result.report.as_ref());
    Ok(result)
}

fn prepare(
    review: &Review<'_>,
    catalog: &PromptCatalog,
    resolved: &ResolvedProvider,
    correlation: &ProviderCorrelation,
    max_request_bytes: Option<usize>,
) -> Result<PreparedProviderRequest> {
    let system_prompt = catalog.render("memory/learn.md", minijinja::context! {})?;
    let data = review.serialize_input()?;
    let estimated =
        estimate_text_tokens(&system_prompt).saturating_add(estimate_text_tokens(&data));
    // ChatGPT subscriptions reject explicit ceilings. Every stream still has local size and time bounds.
    let max_output_tokens = if resolved.options.subscription.is_some() {
        resolved.max_output_tokens
    } else {
        Some(resolved.max_output_tokens.unwrap_or(2048).min(2048))
    };
    let budget = resolved.context_headroom(max_output_tokens, resolved.think_level, None);
    if estimated > budget.input_budget() {
        return Err(provider_error(ProviderFailureKind::ContextTooLarge));
    }
    let message = CanonicalMessage::user_text(data);
    let request = ProviderRequest {
        assembly: ContextAssembly {
            system_prompt,
            history: vec![message.clone()],
            prelude_messages: vec![],
            tools: vec![],
            prompt_asset_sources: vec![],
            project_instruction_sources: vec![],
            memory_sources: vec![],
            runtime_context: None,
            handoff_summary: None,
        },
        catalog,
        current_input: CanonicalPromptInput {
            parts: vec![message],
        },
        model: resolved.model.clone(),
        max_output_tokens,
        temperature: None,
        stream: true,
        think_level: resolved.think_level,
        thinking: resolved.thinking.clone(),
    };
    let prepared = prepare_provider_request(resolved, &request, Some(correlation))
        .map_err(|error| provider_error(error.kind))?;
    let limit = max_request_bytes
        .unwrap_or(MAX_REQUEST_BYTES)
        .min(MAX_REQUEST_BYTES);
    if prepared.body.as_bytes().len() > limit {
        return Err(Error::InvalidArgument(format!(
            "memory review exceeds {limit} request bytes"
        )));
    }
    Ok(prepared)
}

impl LearningResult {
    async fn read(&mut self, mut stream: crate::provider::ProviderChunkStream) -> Result<String> {
        let mut text = String::new();
        let mut stop = None;
        let mut tool_call = false;
        while let Some(received) = stream.next().await {
            match received.map_err(|error| provider_error(error.kind))?.chunk {
                ModelEvent::TextDelta { text: next } => {
                    if stop.is_some() {
                        return Err(invalid_reply("review has text after its final stop"));
                    }
                    if next.len() > MAX_REPLY_BYTES.saturating_sub(text.len()) {
                        return Err(invalid_reply("review exceeded the reply size limit"));
                    }
                    text.push_str(&next);
                }
                ModelEvent::StreamUsage {
                    input_tokens,
                    output_tokens,
                    cache_read_input_tokens,
                    cache_creation_input_tokens,
                } => {
                    self.usage = Some(ProviderUsage {
                        input_tokens,
                        output_tokens,
                        cache_read_input_tokens,
                        cache_creation_input_tokens,
                    });
                }
                ModelEvent::Report { report } => self.report = Some(report),
                ModelEvent::StopReason { reason } => {
                    if stop.replace(reason).is_some() {
                        return Err(invalid_reply("review has multiple stop reasons"));
                    }
                }
                ModelEvent::ToolCallStart { .. }
                | ModelEvent::ToolCallArgDelta { .. }
                | ModelEvent::ToolCallStop { .. }
                | ModelEvent::InvalidToolStream => tool_call = true,
                ModelEvent::ServerError { code, message } => {
                    return Err(provider_error(
                        crate::provider::classify_stream_error(&code, &message).kind,
                    ));
                }
                ModelEvent::StreamEnd => {
                    return match stop {
                        _ if tool_call => Err(invalid_reply("review attempted a tool call")),
                        Some(ModelStopReason::EndTurn) => Ok(text),
                        Some(ModelStopReason::Length) => Err(invalid_reply("review was truncated")),
                        Some(ModelStopReason::ContentFilter) => {
                            Err(invalid_reply("review was declined"))
                        }
                        _ => Err(invalid_reply("review did not finish normally")),
                    };
                }
                ModelEvent::StreamStart { .. }
                | ModelEvent::Reasoning
                | ModelEvent::ThinkingDelta { .. }
                | ModelEvent::Replay { .. }
                | ModelEvent::ContentBlockStop { .. } => {}
            }
        }
        Err(invalid_reply("review stream ended early"))
    }
}

fn provider_error(kind: ProviderFailureKind) -> Error {
    Error::Provider {
        kind,
        message: format!("memory review failed: {}", kind.safe_retry_message()),
        provider: None,
        model: None,
    }
}

fn invalid_reply(reason: &str) -> Error {
    Error::Provider {
        kind: ProviderFailureKind::InvalidResponse,
        message: format!("invalid memory review: {reason}"),
        provider: None,
        model: None,
    }
}
