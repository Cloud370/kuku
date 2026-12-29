use std::io::Write;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::{Compression, write::ZlibEncoder};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_stream::StreamExt;

use crate::config::{ProviderConfig, RequestFields};
use crate::event::ModelStopReason;
use crate::{Error, Result};

use super::capabilities::resolve_settings;
use super::cost::{RequestCost, RequestPricing};
use super::prepare::{apply_settings, request_url};
use super::report::{ReportAccumulator, normalize_usage};
use super::types::{
    PreparedBody, PreparedProviderRequest, ProviderFailureKind, ProviderKind, ProviderReport,
    ProviderUsage, ResolvedProvider, SecretString,
};

mod tools;

/// Output budget for one opt-in setup test.
pub const TRIAL_OUTPUT_TOKENS: u32 = 4096;
const TRIAL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TRIAL_RESPONSE: usize = 512 * 1024;
const COLORS: [(&str, [u8; 3]); 6] = [
    ("red", [255, 0, 0]),
    ("green", [0, 192, 0]),
    ("blue", [0, 0, 255]),
    ("yellow", [255, 255, 0]),
    ("white", [255, 255, 255]),
    ("black", [0, 0, 0]),
];

/// One opted-in, bounded request sent against the selected model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelTrial {
    Text {
        effort: Option<String>,
        service_tier: Option<String>,
    },
    ImageInput {
        service_tier: Option<String>,
    },
    /// Check a synthetic function call and the reply to its supplied result.
    Tools {
        service_tier: Option<String>,
    },
}

/// Timing-independent trial evidence a host can retain or render.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrialResult {
    pub text_returned: bool,
    pub observed_reasoning: bool,
    pub reported_effort: Option<String>,
    /// Completion reason reported by the selected protocol, when available.
    pub stop_reason: Option<ModelStopReason>,
    pub image_match: Option<bool>,
    pub expected_colors: Option<[String; 4]>,
    pub observed_colors: Vec<String>,
    pub usage: Option<ProviderUsage>,
    pub provider_report: Option<ProviderReport>,
    pub cost: RequestCost,
    /// Whether a requested synthetic tool round trip completed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_round_trip: Option<bool>,
    /// Cost evidence for a follow-up request that supplied a synthetic tool result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_cost: Option<RequestCost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_usage: Option<ProviderUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_report: Option<ProviderReport>,
}

/// Test only the selected connection and model with synthetic input.
pub async fn trial_model(
    connection: &ProviderConfig,
    model: &str,
    trial: ModelTrial,
) -> Result<TrialResult> {
    trial_with_route_evidence(connection, model, trial)
        .await
        .map_err(|problem| *problem.error)
}

/// Test with the selected model route's request fields layered over the connection's fields.
pub async fn trial_model_with_route_request(
    connection: &ProviderConfig,
    model: &str,
    trial: ModelTrial,
    request: Option<&RequestFields>,
) -> Result<TrialResult> {
    run_trial(connection, model, trial, None, request)
        .await
        .map_err(|problem| *problem.error)
}

pub(super) struct TrialProblem {
    pub error: Box<Error>,
    pub route_missing: bool,
    pub status: Option<u16>,
    pub parameter_error: String,
    pub retry_after: Option<Duration>,
    pub rate_limited: bool,
}

impl From<Error> for TrialProblem {
    fn from(error: Error) -> Self {
        Self {
            error: Box::new(error),
            route_missing: false,
            status: None,
            parameter_error: String::new(),
            retry_after: None,
            rate_limited: false,
        }
    }
}

pub(super) async fn trial_with_route_evidence(
    connection: &ProviderConfig,
    model: &str,
    trial: ModelTrial,
) -> std::result::Result<TrialResult, TrialProblem> {
    run_trial(connection, model, trial, None, None).await
}

pub(super) async fn run_trial(
    connection: &ProviderConfig,
    model: &str,
    trial: ModelTrial,
    probe_effort: Option<&str>,
    route_request: Option<&RequestFields>,
) -> std::result::Result<TrialResult, TrialProblem> {
    tokio::time::timeout(
        TRIAL_TIMEOUT,
        trial_request(connection, model, trial, probe_effort, route_request),
    )
    .await
    .map_err(|_| Error::Provider {
        kind: ProviderFailureKind::Timeout,
        message: "Model trial timed out.".into(),
        provider: None,
        model: None,
    })?
}

async fn trial_request(
    connection: &ProviderConfig,
    model: &str,
    trial: ModelTrial,
    probe_effort: Option<&str>,
    route_request: Option<&RequestFields>,
) -> std::result::Result<TrialResult, TrialProblem> {
    let capabilities = crate::adapter::inspect_connection_model(connection, model)?;
    let mut challenge = None;
    let tool_trial = matches!(&trial, ModelTrial::Tools { .. });
    if tool_trial
        && connection.format == crate::config::ProviderFormat::OpenAiChat
        && super::setup_requires_responses_for_tools(connection, model)
    {
        return Err(Error::InvalidArgument("This route needs Responses for tools.".into()).into());
    }
    let (effort, service_tier) = match trial {
        ModelTrial::Text {
            effort,
            service_tier,
        } => (effort, service_tier),
        ModelTrial::Tools { service_tier } => (None, service_tier),
        ModelTrial::ImageInput { service_tier } => {
            let colors = challenge_colors();
            challenge = Some((colors, color_grid(colors)?));
            (
                capabilities
                    .reasoning_efforts
                    .iter()
                    .find(|effort| *effort == "none")
                    .cloned(),
                service_tier,
            )
        }
    };
    let mut settings = resolve_settings("trial", &capabilities, effort, None, service_tier)?;
    if let Some(effort) = probe_effort {
        settings.reasoning_effort = Some(effort.to_owned());
    }
    let config = ResolvedProvider {
        connection_name: "trial".into(),
        model: model.into(),
        kind: ProviderKind::from(connection.format),
        base_url: connection.base_url.clone(),
        api_key: SecretString::from_config(connection.api_key.clone()),
        options: connection.options.clone(),
        route_request: route_request.cloned(),
        capabilities,
        settings,
        ..ResolvedProvider::default()
    };
    let mut body = trial_body(&config, challenge.as_ref().map(|(_, data)| data.as_str()));
    if tool_trial {
        tools::set_challenge(config.kind, &mut body);
    }
    apply_settings(&config, &mut body, config.options.subscription.is_some());
    let url = request_url(&config).map_err(trial_error)?;
    let fields = super::request_fields::prepare(
        &config,
        &url,
        &mut body,
        super::request_fields::RequestPurpose::Trial,
        || None,
    )
    .map_err(trial_error)?;
    if let Some(account) = &config.options.subscription {
        super::subscription::apply_request_shape(account.channel(), &mut body);
    }
    let mut prepared = PreparedProviderRequest {
        kind: config.kind,
        connection_name: config.connection_name.clone(),
        model: model.into(),
        url,
        body: PreparedBody::from_json(body),
        settings: config.settings.clone(),
        correlation_id: None,
        fields,
    };
    let response = receive_trial(&config, &prepared).await?;
    let pricing = RequestPricing::new(
        &config.options,
        model,
        &prepared.url,
        prepared.settings.service_tier.as_deref(),
    );
    let mut result = interpret_trial(
        connection.format,
        &pricing,
        &response,
        challenge.map(|(colors, _)| colors),
    )?;
    if tool_trial {
        result.tool_round_trip = Some(false);
        let answer = format!("kuku-{:016x}", fastrand::u64(..));
        let mut continuation = prepared.body.as_json().clone();
        if tools::continue_call(config.kind, &mut continuation, &response, &answer) {
            prepared.body = PreparedBody::from_json(continuation);
            let reply = receive_trial(&config, &prepared).await?;
            let continuation = interpret_trial(connection.format, &pricing, &reply, None)?;
            result.continuation_cost = Some(continuation.cost);
            result.continuation_usage = continuation.usage;
            result.continuation_report = continuation.provider_report;
            result.tool_round_trip = Some(tools::replied_with(config.kind, &reply, &answer));
        }
    }
    Ok(result)
}

async fn receive_trial(
    config: &ResolvedProvider,
    prepared: &PreparedProviderRequest,
) -> std::result::Result<Value, TrialProblem> {
    let mut error_body = String::new();
    let response = super::transport::send_trial(config, prepared, &mut error_body)
        .await
        .map_err(|failure| TrialProblem {
            route_missing: matches!(failure.status, Some(404 | 405 | 501)),
            status: failure.status,
            parameter_error: error_body,
            retry_after: failure.retry_after,
            rate_limited: failure.kind == ProviderFailureKind::RateLimited,
            error: Box::new(trial_error(failure)),
        })?;
    if response
        .response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"))
    {
        return Err(TrialProblem {
            route_missing: true,
            ..TrialProblem::from(invalid_receipt())
        });
    }
    if config.options.subscription.is_some() {
        return receive_subscription_trial(response.response).await;
    }
    let mut stream = response.response.bytes_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| invalid_receipt())?;
        if bytes.len().saturating_add(chunk.len()) > MAX_TRIAL_RESPONSE {
            return Err(invalid_receipt().into());
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| invalid_receipt().into())
}

async fn receive_subscription_trial(
    response: wreq::Response,
) -> std::result::Result<Value, TrialProblem> {
    let mut decoder = super::sse::SseDecoder::default();
    let mut stream = response.bytes_stream();
    let mut size = 0usize;
    while let Some(chunk) = stream.next().await {
        let bytes = chunk.map_err(|_| invalid_receipt())?;
        size = size.saturating_add(bytes.len());
        if size > MAX_TRIAL_RESPONSE {
            return Err(invalid_receipt().into());
        }
        for frame in decoder.feed(&bytes).map_err(trial_error)? {
            if let Some(receipt) = subscription_trial_receipt(&frame)? {
                return Ok(receipt);
            }
        }
    }
    if let Some(frame) = decoder.finish().map_err(trial_error)? {
        if let Some(receipt) = subscription_trial_receipt(&frame)? {
            return Ok(receipt);
        }
    }
    Err(invalid_receipt().into())
}

fn subscription_trial_receipt(frame: &str) -> Result<Option<Value>> {
    let Some(frame) = super::sse::parse_sse_frame(frame) else {
        return Ok(None);
    };
    let Ok(mut value) = serde_json::from_str::<Value>(&frame.data) else {
        return Ok(None);
    };
    match value["type"].as_str().or(frame.event.as_deref()) {
        Some("response.completed" | "response.incomplete") => Ok(Some(value["response"].take())),
        Some("response.failed" | "error") => {
            let error = value
                .pointer("/response/error")
                .or_else(|| value.get("error"))
                .unwrap_or(&value);
            let failure = super::error::classify_stream_error(
                error["code"].as_str().unwrap_or_default(),
                error["message"]
                    .as_str()
                    .unwrap_or("subscription model trial failed"),
            );
            Err(trial_error(failure))
        }
        _ => Ok(None),
    }
}

fn trial_body(config: &ResolvedProvider, image: Option<&str>) -> Value {
    let prompt = if image.is_some() {
        "Look at the four colored squares separated by gray lines. Give exactly four English color names in this order: top left, top right, bottom left, bottom right."
    } else {
        "What is 17 times 23 minus 14? Reply with the number only."
    };
    let mut content = vec![match config.kind {
        ProviderKind::OpenAiResponses => json!({"type":"input_text","text":prompt}),
        _ => json!({"type":"text","text":prompt}),
    }];
    if let Some(data) = image {
        let data_url = format!("data:image/png;base64,{data}");
        content.push(match config.kind {
            ProviderKind::OpenAiResponses => json!({
                "type":"input_image","image_url":data_url,"detail":"low"
            }),
            ProviderKind::OpenAiCompatible => json!({
                "type":"image_url","image_url":{"url":data_url,"detail":"low"}
            }),
            ProviderKind::Anthropic => json!({
                "type":"image","source":{"type":"base64","media_type":"image/png","data":data}
            }),
        });
    }
    let messages = json!([{"role":"user","content":content}]);
    match config.kind {
        ProviderKind::OpenAiResponses if config.options.subscription.is_some() => json!({
            "model":config.model,"input":messages
        }),
        ProviderKind::OpenAiResponses => json!({
            "model":config.model,"input":messages,"max_output_tokens":TRIAL_OUTPUT_TOKENS
        }),
        ProviderKind::OpenAiCompatible | ProviderKind::Anthropic => json!({
            "model":config.model,"messages":messages,"max_tokens":TRIAL_OUTPUT_TOKENS
        }),
    }
}

fn interpret_trial(
    format: crate::config::ProviderFormat,
    pricing: &RequestPricing,
    response: &Value,
    expected: Option<[usize; 4]>,
) -> Result<TrialResult> {
    use crate::config::ProviderFormat;
    let (text, reasoning_block, reason) = match format {
        ProviderFormat::OpenAiChat => {
            let message = response
                .pointer("/choices/0/message")
                .ok_or_else(invalid_receipt)?;
            (
                match &message["content"] {
                    Value::String(text) => text.clone(),
                    Value::Array(parts) => texts(parts.iter(), "text"),
                    _ => String::new(),
                },
                ["reasoning", "reasoning_content", "reasoning_details"]
                    .iter()
                    .any(|name| present_content(&message[*name])),
                response.pointer("/choices/0/finish_reason"),
            )
        }
        ProviderFormat::OpenAiResponses => {
            let output = response["output"].as_array().ok_or_else(invalid_receipt)?;
            let content = output
                .iter()
                .filter_map(|item| item["content"].as_array())
                .flatten();
            (
                texts(content, "output_text"),
                output.iter().any(|item| item["type"] == "reasoning"),
                response.pointer("/incomplete_details/reason"),
            )
        }
        ProviderFormat::Anthropic => {
            let content = response["content"].as_array().ok_or_else(invalid_receipt)?;
            (
                texts(content.iter(), "text"),
                content.iter().any(|item| {
                    matches!(
                        item["type"].as_str(),
                        Some("thinking" | "redacted_thinking")
                    )
                }),
                response.get("stop_reason"),
            )
        }
    };
    let mut reports = ReportAccumulator::default();
    let report = reports.observe(response).map_err(trial_error)?;
    let usage = report.as_ref().and_then(|report| {
        report
            .raw_usage
            .as_ref()
            .map(|raw| normalize_usage(format, raw))
    });
    let observed_reasoning = reasoning_block
        || [
            "/usage/output_tokens_details/reasoning_tokens",
            "/usage/completion_tokens_details/reasoning_tokens",
        ]
        .iter()
        .any(|path| {
            response
                .pointer(path)
                .and_then(Value::as_u64)
                .is_some_and(|count| count > 0)
        });
    let expected_colors = expected.map(|indexes| indexes.map(|index| COLORS[index].0.to_owned()));
    let observed_colors = expected_colors
        .as_ref()
        .map_or_else(Vec::new, |_| recognized_colors(&text));
    let image_match = expected_colors
        .as_ref()
        .map(|expected| observed_colors.as_slice() == expected.as_slice());
    let cost = pricing.cost(usage.as_ref(), report.as_ref());
    Ok(TrialResult {
        text_returned: !text.trim().is_empty(),
        observed_reasoning,
        reported_effort: report
            .as_ref()
            .and_then(|report| report.reasoning_effort.clone()),
        stop_reason: reason
            .and_then(Value::as_str)
            .and_then(ModelStopReason::from_wire),
        image_match,
        expected_colors,
        observed_colors,
        usage,
        provider_report: report,
        cost,
        tool_round_trip: None,
        continuation_cost: None,
        continuation_usage: None,
        continuation_report: None,
    })
}

fn recognized_colors(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_ascii_alphabetic())
        .filter_map(|word| {
            COLORS
                .iter()
                .find(|(color, _)| word.eq_ignore_ascii_case(color))
                .map(|(color, _)| (*color).to_owned())
        })
        .take(5)
        .collect()
}

fn texts<'a>(items: impl Iterator<Item = &'a Value>, kind: &str) -> String {
    items
        .filter(|item| item["type"] == kind)
        .filter_map(|item| item["text"].as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

fn present_content(value: &Value) -> bool {
    value.as_str().is_some_and(|value| !value.is_empty())
        || value.as_array().is_some_and(|value| !value.is_empty())
}

fn invalid_receipt() -> Error {
    Error::InvalidArgument("Model endpoint did not return a readable trial response.".into())
}

fn trial_error(error: super::types::ProviderFailure) -> Error {
    Error::Provider {
        kind: error.kind,
        message: error.status.map_or(error.message.clone(), |status| {
            format!("HTTP {status} · {}", error.message)
        }),
        provider: None,
        model: None,
    }
}

fn challenge_colors() -> [usize; 4] {
    let mut palette = std::array::from_fn::<_, { COLORS.len() }, _>(|index| index);
    fastrand::shuffle(&mut palette);
    [palette[0], palette[1], palette[2], palette[3]]
}

fn color_grid(colors: [usize; 4]) -> Result<String> {
    const SIDE: usize = 256;
    const GAP: usize = 8;
    let separator = |axis| (SIDE / 2 - GAP..SIDE / 2 + GAP).contains(&axis);
    let mut raw = Vec::with_capacity(SIDE * (SIDE * 3 + 1));
    for y in 0..SIDE {
        raw.push(0);
        for x in 0..SIDE {
            if separator(x) || separator(y) {
                raw.extend_from_slice(&[128, 128, 128]);
                continue;
            }
            let index = usize::from(y >= SIDE / 2) * 2 + usize::from(x >= SIDE / 2);
            raw.extend_from_slice(&COLORS[colors[index]].1);
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&raw)?;
    let mut data = b"\x89PNG\r\n\x1a\n".to_vec();
    let side = (SIDE as u32).to_be_bytes();
    let mut header = side.repeat(2);
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut data, b"IHDR", &header);
    png_chunk(&mut data, b"IDAT", &encoder.finish()?);
    png_chunk(&mut data, b"IEND", &[]);
    Ok(STANDARD.encode(data))
}

fn png_chunk(png: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    png.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend_from_slice(kind);
    png.extend_from_slice(data);
    png.extend_from_slice(&crc32fast::hash(&png[start..]).to_be_bytes());
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::config::{ApiKey, ProviderConfig, ProviderFormat};
    use crate::event::ModelStopReason;

    use super::{
        ProviderKind, RequestPricing, interpret_trial, recognized_colors,
        subscription_trial_receipt, tools,
    };

    #[test]
    fn responses_trial_only_sends_an_output_limit_for_api_keys() {
        use crate::config::{SubscriptionAccount, SubscriptionChannel};

        let mut config = super::ResolvedProvider {
            kind: ProviderKind::OpenAiResponses,
            ..Default::default()
        };
        let body = super::trial_body(&config, None);
        assert_eq!(body["max_output_tokens"], super::TRIAL_OUTPUT_TOKENS);

        let home = tempfile::tempdir().unwrap();
        config.options.subscription = Some(
            SubscriptionAccount::new(home.path(), SubscriptionChannel::ChatGpt, "fixture").unwrap(),
        );
        let body = super::trial_body(&config, None);
        assert!(body.get("max_output_tokens").is_none());
        assert!(body.get("max_tokens").is_none());
    }

    #[test]
    fn subscription_trial_continues_the_streamed_tool_call() {
        let initial = r#"event: response.created
data: {"type":"response.created","response":{"status":"in_progress"}}"#;
        assert!(subscription_trial_receipt(initial).unwrap().is_none());
        let completed = r#"event: response.completed
data: {"type":"response.completed","response":{"status":"completed","output":[{"type":"function_call","namespace":"kuku","name":"kuku_setup_check","call_id":"call_1","arguments":"{}"}]}}"#;
        let receipt = subscription_trial_receipt(completed).unwrap().unwrap();
        let mut continuation = json!({ "input": [] });
        assert!(tools::continue_call(
            ProviderKind::OpenAiResponses,
            &mut continuation,
            &receipt,
            "tool-result"
        ));
        assert_eq!("kuku", continuation["input"][0]["namespace"]);
        assert_eq!("call_1", continuation["input"][1]["call_id"]);
        assert_eq!("tool-result", continuation["input"][1]["output"]);
    }

    #[test]
    fn chat_trial_distinguishes_a_cut_off_reply_from_a_wrong_image_answer() {
        let connection = ProviderConfig {
            format: ProviderFormat::OpenAiChat,
            base_url: "https://fixture.test/v1".into(),
            api_key: ApiKey::Env("FIXTURE_KEY".into()),
            options: Default::default(),
        };
        let limit = json!({"choices": [{
            "message": {"content": null, "reasoning_content": "working"},
            "finish_reason": "length"
        }]});
        let result = interpret_trial(
            connection.format,
            &RequestPricing::default(),
            &limit,
            Some([0, 1, 2, 3]),
        )
        .unwrap();
        assert_eq!(Some(ModelStopReason::Length), result.stop_reason);
        assert!(!result.text_returned);
        assert!(result.observed_reasoning);
        assert_eq!(Some(false), result.image_match);

        let reply = json!({"choices": [{
            "message": {"content": [{"type": "text", "text": "red, green, blue, yellow"}]},
            "finish_reason": "stop"
        }]});
        let result = interpret_trial(
            connection.format,
            &RequestPricing::default(),
            &reply,
            Some([0, 1, 2, 3]),
        )
        .unwrap();
        assert_eq!(Some(ModelStopReason::EndTurn), result.stop_reason);
        assert!(result.text_returned);
        assert_eq!(Some(true), result.image_match);
    }

    #[test]
    fn image_probe_has_four_distinct_tiles_with_visible_separators() {
        for _ in 0..8 {
            let colors = super::challenge_colors();
            assert_eq!(
                colors
                    .into_iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len(),
                4
            );
            let bytes = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                super::color_grid(colors).unwrap(),
            )
            .unwrap();
            let grid = image::load_from_memory(&bytes).unwrap().into_rgb8();
            assert_eq!(grid.dimensions(), (256, 256));
            for ((x, y), color) in [(64, 64), (192, 64), (64, 192), (192, 192)]
                .into_iter()
                .zip(colors)
            {
                assert_eq!(grid.get_pixel(x, y).0, super::COLORS[color].1);
            }
            assert_eq!(grid.get_pixel(128, 60).0, [128; 3]);
            assert_eq!(grid.get_pixel(60, 128).0, [128; 3]);
        }
    }

    #[test]
    fn accepts_position_labels_and_keeps_extra_colors_for_mismatch() {
        assert_eq!(
            ["red", "red", "blue", "yellow"],
            recognized_colors(
                "Top left: Red, top right: red; bottom left: blue, bottom right: yellow."
            )
            .as_slice()
        );
        assert_eq!(
            5,
            recognized_colors("red yellow blue green black white").len()
        );
    }
}
