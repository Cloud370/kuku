use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use crate::config::{ProviderFormat, ProviderProfile};
use crate::context::{CanonicalMessage, MessageBlock, Role};
use crate::event::ModelStopReason;
use crate::execution::ModelImage;
use crate::util::json::has_out_of_range_integer;

use super::chunk::ProviderChunk;
use super::media::{ImageTargets, ToolImageTarget};
use super::replay::{
    AssistantReplay, MAX_REPLAY_ITEMS, ReplayBudget, assistant_replay, validate_replay_size,
};
use super::report::ReportAccumulator;
use super::sse::{parse_sse_frame, stream_sse_events};
use super::transport::TransportResponse;
use super::types::{PreparedProviderRequest, ProviderFailure, ProviderRequest, ResolvedProvider};

const TRUNCATED_STREAM_MESSAGE: &str = "provider stream ended before message_stop";

#[cfg(test)]
#[path = "anthropic_thinking_tests.rs"]
mod thinking_tests;

#[cfg(test)]
pub(crate) fn render_body(request: &ProviderRequest<'_>) -> Value {
    render_body_with_images(request, None)
}

pub(super) fn render_body_with_images(
    request: &ProviderRequest<'_>,
    mut images: Option<&mut ImageTargets>,
) -> Value {
    let mut messages = Vec::new();
    for message in request.prelude_messages {
        messages.push(convert_canonical_message(
            message,
            messages.len(),
            images.as_deref_mut(),
        ));
    }
    for (index, message) in request.history.iter().enumerate() {
        let offset = messages.len();
        if let Some(images) = images.as_deref_mut()
            && images.current_user_index == Some(index)
        {
            images.current_input_offset = Some(offset);
        }
        messages.push(convert_canonical_message(
            message,
            offset,
            images.as_deref_mut(),
        ));
    }

    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "system": [{
            "type": "text",
            "text": request.system_prompt,
        }],
    });

    if let Some(max_tokens) = request.max_output_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    if !request.tools.is_empty() {
        body["tools"] = json!(
            request
                .tools
                .iter()
                .map(|schema| {
                    json!({
                        "name": schema.name,
                        "description": schema.description,
                        "input_schema": schema.input_schema,
                    })
                })
                .collect::<Vec<_>>()
        );
    }
    body
}

fn convert_canonical_message(
    message: &CanonicalMessage,
    index: usize,
    mut images: Option<&mut ImageTargets>,
) -> Value {
    if let Some(AssistantReplay::Message(native)) =
        assistant_replay(message, Some(ProviderFormat::Anthropic))
    {
        return native.clone();
    }
    match message.role {
        Role::User => {
            let mut content = Vec::new();
            for block in &message.blocks {
                match block {
                    MessageBlock::Text(text) => content.push(json!({"type": "text", "text": text})),
                    MessageBlock::ToolResult(result) => {
                        if let Some(images) = images.as_deref_mut()
                            && let Some(image) = result
                                .structured
                                .as_ref()
                                .and_then(ModelImage::from_tool_result)
                        {
                            images.tools.push((
                                ToolImageTarget::MessageBlock {
                                    message: index,
                                    block: content.len(),
                                },
                                image,
                            ));
                        }
                        content.push(json!({
                            "type": "tool_result",
                            "tool_use_id": result.tool_call_id,
                            "content": result.model_content,
                            "is_error": result.status != "ok",
                        }));
                    }
                    MessageBlock::InputImage(image) => {
                        if let Some(images) = images.as_deref_mut() {
                            images.user.push((index, image.clone()));
                        }
                    }
                    MessageBlock::ToolUse(_)
                    | MessageBlock::Thinking(_)
                    | MessageBlock::ProviderReplay { .. } => {}
                }
            }

            json!({"role": "user", "content": content})
        }
        Role::Assistant => {
            let content = message
                .blocks
                .iter()
                .filter_map(|block| match block {
                    MessageBlock::Thinking(text) => {
                        Some(json!({"type": "thinking", "thinking": text}))
                    }
                    MessageBlock::Text(text) => Some(json!({"type": "text", "text": text})),
                    MessageBlock::ToolUse(tool_use) => Some(json!({
                        "type": "tool_use",
                        "id": tool_use.id,
                        "name": tool_use.name,
                        "input": tool_use.args,
                    })),
                    MessageBlock::ToolResult(_)
                    | MessageBlock::InputImage(_)
                    | MessageBlock::ProviderReplay { .. } => None,
                })
                .collect::<Vec<_>>();

            json!({"role": "assistant", "content": content})
        }
    }
}

pub(super) fn stream_response(
    config: &ResolvedProvider,
    prepared: &PreparedProviderRequest,
    transport: TransportResponse,
) -> super::ProviderChunkStream {
    let parser = Arc::new(Mutex::new(AnthropicSseParser::for_request(
        config.capabilities.profile,
        &config.model,
        prepared.body.as_json(),
    )));
    let frame_parser = Arc::clone(&parser);
    let eof_parser = Arc::clone(&parser);
    stream_sse_events(
        transport,
        move |frame| frame_parser.lock().unwrap().feed(frame),
        move || eof_parser.lock().unwrap().finish(),
    )
}

pub(super) fn supports_summarized_thinking(profile: ProviderProfile, model: &str) -> bool {
    profile == ProviderProfile::Anthropic
        || (profile == ProviderProfile::OpenRouter
            && model
                .trim_start_matches('~')
                .starts_with("anthropic/claude-"))
}

struct AnthropicSseParser {
    chunks: Vec<ProviderChunk>,
    thinking_signature_required_for_replay: bool,
    public_reasoning_text: bool,
    last_public_block: Option<u64>,
    tool_blocks: BTreeSet<u64>,
    invalid_tool_stream: bool,
    saw_terminal: bool,
    content_blocks: BTreeMap<u64, Value>,
    completed_blocks: BTreeSet<u64>,
    tool_arguments: BTreeMap<u64, String>,
    replay_budget: ReplayBudget,
    reports: ReportAccumulator,
}

// Only overflowing integers need the original wire representation. Normal
// inputs keep the compact encoding and the same budget as other blocks.
fn initial_tool_input(frame: &str, input: &Value) -> Result<String, ProviderFailure> {
    if !has_out_of_range_integer(frame.as_bytes()) {
        return Ok(input.to_string());
    }

    #[derive(serde::Deserialize)]
    struct Start<'a> {
        #[serde(borrow)]
        content_block: Block<'a>,
    }
    #[derive(serde::Deserialize)]
    struct Block<'a> {
        #[serde(borrow)]
        input: &'a RawValue,
    }

    let start: Start<'_> = serde_json::from_str(frame)
        .map_err(|_| super::prepare::invalid_response("invalid initial tool input"))?;
    let raw = start.content_block.input.get();
    // Ignore out-of-range integers in unrelated event metadata.
    Ok(if has_out_of_range_integer(raw.as_bytes()) {
        raw.to_owned()
    } else {
        input.to_string()
    })
}

impl AnthropicSseParser {
    fn for_request(profile: ProviderProfile, model: &str, body: &Value) -> Self {
        Self::new(
            profile == ProviderProfile::Anthropic,
            profile == ProviderProfile::DeepSeek
                || (supports_summarized_thinking(profile, model)
                    && body["thinking"]["display"] == "summarized"),
        )
    }

    fn new(thinking_signature_required_for_replay: bool, public_reasoning_text: bool) -> Self {
        Self {
            chunks: Vec::new(),
            thinking_signature_required_for_replay,
            public_reasoning_text,
            last_public_block: None,
            tool_blocks: BTreeSet::new(),
            invalid_tool_stream: false,
            saw_terminal: false,
            content_blocks: BTreeMap::new(),
            completed_blocks: BTreeSet::new(),
            tool_arguments: BTreeMap::new(),
            replay_budget: ReplayBudget::default(),
            reports: ReportAccumulator::default(),
        }
    }

    fn observe_thinking(&mut self, index: u64, text: &str) {
        if !self.public_reasoning_text || text.is_empty() {
            self.chunks.push(ProviderChunk::Reasoning);
            return;
        }
        let new_block = self
            .last_public_block
            .replace(index)
            .is_some_and(|last| last != index);
        let text = if new_block {
            format!("\n\n{text}")
        } else {
            text.to_owned()
        };
        self.chunks.push(ProviderChunk::ThinkingDelta { text });
    }

    fn feed(&mut self, frame: &str) -> Result<Vec<ProviderChunk>, ProviderFailure> {
        if frame.is_empty() {
            return Ok(self.take_chunks());
        }

        let Some(frame) = parse_sse_frame(frame) else {
            return Ok(self.take_chunks());
        };
        if frame.data.is_empty() || frame.event.as_deref() == Some("ping") {
            return Ok(self.take_chunks());
        }
        let data: Value = serde_json::from_str(&frame.data).map_err(|_| {
            super::prepare::invalid_response("provider emitted malformed JSON event")
        })?;

        let event_type = frame
            .event
            .as_deref()
            .or_else(|| data.get("type").and_then(Value::as_str))
            .unwrap_or("");
        match event_type {
            "message_start" => {
                if let Some(msg) = data.get("message") {
                    let rid = msg
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    self.chunks
                        .push(ProviderChunk::StreamStart { request_id: rid });
                    self.record_report(msg, false)?;
                }
            }
            "content_block_start" => {
                if let Some(block) = data.get("content_block") {
                    let Some(index) = data.get("index").and_then(Value::as_u64) else {
                        self.invalidate_tool_stream();
                        return Ok(self.take_chunks());
                    };
                    let kind = block["type"].as_str();
                    let initial_input = match (kind, block["input"].as_object()) {
                        (Some("tool_use"), None) => {
                            self.invalidate_tool_stream();
                            return Ok(self.take_chunks());
                        }
                        (Some("tool_use"), Some(input)) if !input.is_empty() => {
                            Some(initial_tool_input(&frame.data, &block["input"])?)
                        }
                        _ => None,
                    };
                    // Whitespace and escapes can make the buffered wire arguments
                    // much larger than the decoded block.
                    self.replay_budget
                        .add_with_minimum(block, initial_input.as_ref().map_or(0, String::len))?;
                    if self.content_blocks.len() >= MAX_REPLAY_ITEMS {
                        return Err(super::prepare::invalid_request(
                            "too many native content blocks",
                        ));
                    }
                    if self.content_blocks.insert(index, block.clone()).is_some() {
                        self.invalidate_tool_stream();
                        return Ok(self.take_chunks());
                    }
                    match kind {
                        Some("text") => {
                            if let Some(text) = block
                                .get("text")
                                .and_then(Value::as_str)
                                .filter(|text| !text.is_empty())
                            {
                                self.chunks
                                    .push(ProviderChunk::TextDelta { text: text.into() });
                            }
                        }
                        Some("thinking") => self.observe_thinking(
                            index,
                            block["thinking"].as_str().unwrap_or_default(),
                        ),
                        Some("redacted_thinking") => self.chunks.push(ProviderChunk::Reasoning),
                        Some("tool_use") => {
                            self.tool_blocks.insert(index);
                            let id = block
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let name = block
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            self.chunks
                                .push(ProviderChunk::ToolCallStart { index, id, name });
                            if let Some(input) = initial_input {
                                self.chunks.push(ProviderChunk::ToolCallArgDelta {
                                    index,
                                    fragment: input,
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            "content_block_delta" => {
                if let Some(delta) = data.get("delta") {
                    let Some(index) = data.get("index").and_then(Value::as_u64) else {
                        self.invalidate_tool_stream();
                        return Ok(self.take_chunks());
                    };
                    let delta_type = delta.get("type").and_then(Value::as_str);
                    if !self.content_blocks.contains_key(&index)
                        || self.completed_blocks.contains(&index)
                        || self.tool_blocks.contains(&index)
                            != (delta_type == Some("input_json_delta"))
                    {
                        self.invalidate_tool_stream();
                        return Ok(self.take_chunks());
                    }
                    match delta_type {
                        Some("text_delta") => {
                            let text = delta.get("text").and_then(Value::as_str).unwrap_or("");
                            if self.append_native(index, "text", "text", text)? && !text.is_empty()
                            {
                                self.chunks.push(ProviderChunk::TextDelta {
                                    text: text.to_string(),
                                });
                            }
                        }
                        Some("thinking_delta") => {
                            let text = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                            if self.append_native(index, "thinking", "thinking", text)?
                                && !text.is_empty()
                            {
                                self.observe_thinking(index, text);
                            }
                        }
                        Some("signature_delta") => {
                            if let Some(signature) = delta.get("signature").and_then(Value::as_str)
                            {
                                self.append_native(index, "thinking", "signature", signature)?;
                            }
                        }
                        Some("input_json_delta") => {
                            let Some(fragment) = delta.get("partial_json").and_then(Value::as_str)
                            else {
                                self.invalidate_tool_stream();
                                return Ok(self.take_chunks());
                            };
                            if self
                                .content_blocks
                                .get(&index)
                                .and_then(|block| block.get("input"))
                                .and_then(Value::as_object)
                                .is_none_or(|input| !input.is_empty())
                            {
                                self.invalidate_tool_stream();
                            } else if !fragment.is_empty() {
                                self.replay_budget
                                    .add(&Value::String(fragment.to_string()))?;
                                self.tool_arguments
                                    .entry(index)
                                    .or_default()
                                    .push_str(fragment);
                                self.chunks.push(ProviderChunk::ToolCallArgDelta {
                                    index,
                                    fragment: fragment.to_string(),
                                });
                            }
                        }
                        _ => {}
                    }
                } else {
                    self.invalidate_tool_stream();
                }
            }
            "content_block_stop" => {
                let Some(index) = data.get("index").and_then(Value::as_u64) else {
                    self.invalidate_tool_stream();
                    return Ok(self.take_chunks());
                };
                if !self.content_blocks.contains_key(&index) || !self.completed_blocks.insert(index)
                {
                    self.invalidate_tool_stream();
                    return Ok(self.take_chunks());
                }
                if self.tool_blocks.contains(&index) {
                    if let Some(arguments) = self.tool_arguments.remove(&index) {
                        match serde_json::from_str::<Value>(&arguments) {
                            Ok(input) if input.is_object() => {
                                if let Some(block) = self.content_blocks.get_mut(&index) {
                                    block["input"] = input;
                                }
                            }
                            Ok(_) | Err(_) => {
                                self.invalidate_tool_stream();
                            }
                        }
                    } else if !self.invalid_tool_stream
                        && self
                            .content_blocks
                            .get(&index)
                            .and_then(|block| block.get("input"))
                            .and_then(Value::as_object)
                            .is_some_and(|input| input.is_empty())
                    {
                        self.chunks.push(ProviderChunk::ToolCallArgDelta {
                            index,
                            fragment: "{}".into(),
                        });
                    }
                    self.chunks.push(ProviderChunk::ToolCallStop { index });
                } else {
                    self.chunks.push(ProviderChunk::ContentBlockStop { index });
                }
            }
            "message_delta" => {
                if let Some(delta) = data.get("delta") {
                    if let Some(reason) = delta.get("stop_reason").and_then(Value::as_str) {
                        if let Some(reason) = ModelStopReason::from_wire(reason) {
                            if !self.invalid_tool_stream && !self.complete_content() {
                                self.invalidate_tool_stream();
                            }
                            self.chunks.push(ProviderChunk::StopReason {
                                reason: if self.invalid_tool_stream {
                                    ModelStopReason::InvalidResponse
                                } else {
                                    reason
                                },
                            });
                        }
                    }
                }
                let output_reported = data
                    .pointer("/usage/output_tokens")
                    .and_then(Value::as_u64)
                    .is_some();
                self.record_report(&data, output_reported)?;
            }
            "message_stop" => {
                if !self.invalid_tool_stream && !self.complete_content() {
                    self.invalidate_tool_stream();
                }
                if !self.invalid_tool_stream && !self.content_blocks.is_empty() {
                    let content = self
                        .content_blocks
                        .values()
                        .filter(|block| {
                            !self.thinking_signature_required_for_replay
                                || block["type"] != "thinking"
                                || block["signature"]
                                    .as_str()
                                    .is_some_and(|signature| !signature.is_empty())
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    let value = json!({"role": "assistant", "content": content});
                    validate_replay_size(&value)?;
                    self.chunks.push(ProviderChunk::Replay {
                        protocol: ProviderFormat::Anthropic,
                        value,
                    });
                }
                self.saw_terminal = true;
                self.chunks.push(ProviderChunk::StreamEnd);
            }
            "error" => {
                let error = data.get("error");
                let code = super::error::select_provider_error_code(
                    error
                        .and_then(|value| value.get("code"))
                        .and_then(Value::as_str),
                    error
                        .and_then(|value| value.get("type"))
                        .and_then(Value::as_str),
                )
                .unwrap_or("unknown")
                .to_string();
                let message = error
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("server error")
                    .to_string();
                self.chunks
                    .push(ProviderChunk::ServerError { code, message });
            }
            _ => {}
        }

        Ok(self.take_chunks())
    }

    fn complete_content(&self) -> bool {
        self.content_blocks.len() == self.completed_blocks.len()
    }

    fn invalidate_tool_stream(&mut self) {
        self.invalid_tool_stream = true;
        self.chunks.push(ProviderChunk::InvalidToolStream);
    }

    fn append_native(
        &mut self,
        index: u64,
        kind: &str,
        field: &str,
        fragment: &str,
    ) -> Result<bool, ProviderFailure> {
        let Some(block) = self
            .content_blocks
            .get_mut(&index)
            .filter(|block| block["type"] == kind)
        else {
            self.invalidate_tool_stream();
            return Ok(false);
        };
        self.replay_budget.add(&Value::String(fragment.into()))?;
        if let Some(Value::String(existing)) = block.get_mut(field) {
            existing.push_str(fragment);
        } else {
            block[field] = Value::String(fragment.to_string());
        }
        Ok(true)
    }

    fn record_report(
        &mut self,
        response: &Value,
        output_reported: bool,
    ) -> Result<(), ProviderFailure> {
        if let Some(report) = self.reports.observe(response)? {
            self.chunks.push(ProviderChunk::Report { report });
        }
        if response.get("usage").is_some_and(Value::is_object) {
            if let Some(usage) = self
                .reports
                .usage(ProviderFormat::Anthropic, output_reported)
            {
                self.chunks.push(usage);
            }
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<Vec<ProviderChunk>, ProviderFailure> {
        if self.saw_terminal {
            return Ok(self.take_chunks());
        }

        Err(ProviderFailure {
            kind: crate::provider::types::ProviderFailureKind::InvalidResponse,
            message: TRUNCATED_STREAM_MESSAGE.to_string(),
            status: None,
            provider_request_id: None,
            retry_after: None,
            retryable: false,
        })
    }

    fn take_chunks(&mut self) -> Vec<ProviderChunk> {
        std::mem::take(&mut self.chunks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn messages_initial_output_is_not_normalized_as_final_usage() {
        let mut parser = AnthropicSseParser::new(true, false);
        let start = parser.feed(
            "event: message_start\ndata: {\"message\":{\"id\":\"msg_use\",\"usage\":{\"input_tokens\":80,\"cache_read_input_tokens\":15,\"cache_creation_input_tokens\":5,\"output_tokens\":1}}}",
        ).unwrap();
        assert!(start.iter().any(|chunk| matches!(
            chunk,
            ProviderChunk::StreamUsage {
                input_tokens: Some(100),
                output_tokens: None,
                cache_read_input_tokens: Some(15),
                ..
            }
        )));
        let delta = parser.feed(
            "event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":12}}",
        ).unwrap();
        assert!(delta.iter().any(|chunk| matches!(
            chunk,
            ProviderChunk::StreamUsage {
                input_tokens: Some(100),
                output_tokens: Some(12),
                cache_read_input_tokens: Some(15),
                ..
            }
        )));
    }

    #[test]
    fn truncated_stream_does_not_emit_stream_end() {
        let mut parser = AnthropicSseParser::new(true, false);
        let mut chunks = parser
            .feed(
            "event: message_start\ndata: {\"message\":{\"id\":\"msg_truncated\",\"usage\":{\"input_tokens\":1}}}",
        )
            .unwrap();
        chunks.extend(parser.feed(
            r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
        ).unwrap());
        chunks.extend(parser.feed(
            "event: content_block_delta\ndata: {\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}",
        ).unwrap());
        chunks.extend(parser.feed("").unwrap());

        assert!(chunks.iter().any(|chunk| matches!(
            chunk,
            ProviderChunk::TextDelta { text } if text == "partial"
        )));
        assert!(
            !chunks
                .iter()
                .any(|chunk| matches!(chunk, ProviderChunk::StreamEnd))
        );
        let failure = parser.finish().unwrap_err();
        assert_eq!(
            crate::provider::types::ProviderFailureKind::InvalidResponse,
            failure.kind
        );
        assert!(!failure.retryable);
    }

    #[test]
    fn error_event_prefers_a_permanent_code_over_a_transient_type() {
        let mut parser = AnthropicSseParser::new(true, false);
        let chunks = parser
            .feed(concat!(
                "event: error\n",
                r#"data: {"error":{"code":"insufficient_quota","type":"overloaded_error","message":"quota exhausted"}}"#
            ))
            .unwrap();
        assert!(matches!(
            chunks.as_slice(),
            [ProviderChunk::ServerError { code, .. }] if code == "insufficient_quota"
        ));
    }

    #[test]
    fn text_content_block_stop_remains_generic_content() {
        let mut parser = AnthropicSseParser::new(true, false);
        parser
            .feed(
                "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}",
            )
            .unwrap();

        let chunks = parser
            .feed("event: content_block_stop\ndata: {\"index\":0}")
            .unwrap();

        assert!(matches!(
            chunks.as_slice(),
            [ProviderChunk::ContentBlockStop { index: 0 }]
        ));
    }

    #[test]
    fn initial_tool_arguments_preserve_wire_tokens_within_the_replay_budget() {
        let frame = |input: &str| {
            format!(
                r#"data: {{"type":"content_block_start","index":0,"content_block":{{"type":"tool_use","id":"call","name":"probe","input":{input}}}}}"#
            )
        };
        let mut parser = AnthropicSseParser::new(true, false);
        let input = r#"{ "z":123456789012345678901234567890, "ratio":1.20e-4, "text":"\u0061" }"#;
        let chunks = parser.feed(&frame(input)).unwrap();
        assert!(matches!(chunks.as_slice(), [
            ProviderChunk::ToolCallStart { .. },
            ProviderChunk::ToolCallArgDelta { index: 0, fragment }
        ] if fragment == input));

        let mut parser = AnthropicSseParser::new(true, false);
        // The replay limit is on the decoded block, not its wire encoding.
        let escaped = format!(r#"{{"text":"{}"}}"#, r"\u4e2d".repeat(88_000));
        let chunks = parser.feed(&frame(&escaped)).unwrap();
        assert!(
            matches!(&chunks[1], ProviderChunk::ToolCallArgDelta { fragment, .. }
            if fragment == &format!(r#"{{"text":"{}"}}"#, "中".repeat(88_000)))
        );

        let mut parser = AnthropicSseParser::new(true, false);
        let padded = format!(
            r#"{{"id":{}123456789012345678901234567890}}"#,
            " ".repeat(1024 * 1024)
        );
        let error = parser.feed(&frame(&padded)).unwrap_err();
        assert!(error.message.contains("byte limit"));
    }

    #[test]
    fn tool_content_block_stop_is_typed_as_tool_completion() {
        let mut parser = AnthropicSseParser::new(true, false);
        parser
            .feed(
                "event: content_block_start\ndata: {\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tool_1\",\"name\":\"read_file\",\"input\":{}}}",
            )
            .unwrap();
        assert!(parser.feed(r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":""}}"#).unwrap().is_empty());

        let chunks = parser
            .feed("event: content_block_stop\ndata: {\"index\":1}")
            .unwrap();

        assert!(matches!(chunks.as_slice(), [
            ProviderChunk::ToolCallArgDelta { index: 1, fragment },
            ProviderChunk::ToolCallStop { index: 1 }
        ] if fragment == "{}"));
    }

    #[test]
    fn tool_arguments_reject_missing_input_and_malformed_json_deltas() {
        for delta in [
            None,
            Some(json!({"partial_json":"{}"})),
            Some(json!({"type":"input_json_delta"})),
            Some(json!({"type":"input_json_delta","partial_json":null})),
            Some(json!({"type":"input_json_delta","partial_json":[]})),
        ] {
            let mut parser = AnthropicSseParser::new(true, false);
            let mut block = json!({"type":"tool_use","id":"call","name":"find_files"});
            if delta.is_some() {
                block["input"] = json!({});
            }
            let start = json!({"type":"content_block_start","index":0,"content_block":block});
            parser.feed(&format!("data: {start}")).unwrap();
            if let Some(delta) = delta {
                let event = json!({"type":"content_block_delta","index":0,"delta":delta});
                parser.feed(&format!("data: {event}")).unwrap();
            }
            let stop = parser
                .feed(r#"data: {"type":"content_block_stop","index":0}"#)
                .unwrap();
            assert!(
                !stop
                    .iter()
                    .any(|chunk| matches!(chunk, ProviderChunk::ToolCallArgDelta { .. }))
            );
            let terminal = parser
                .feed(r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#)
                .unwrap();
            assert!(matches!(
                terminal.as_slice(),
                [ProviderChunk::StopReason {
                    reason: ModelStopReason::InvalidResponse
                }]
            ));
            let ended = parser.feed(r#"data: {"type":"message_stop"}"#).unwrap();
            assert!(matches!(ended.as_slice(), [ProviderChunk::StreamEnd]));
        }
    }

    #[test]
    fn a_completed_tool_cannot_dispatch_with_incomplete_thinking() {
        let mut parser = AnthropicSseParser::new(true, false);
        let initial = parser.feed(r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"fixture"}}"#).unwrap();
        assert!(matches!(initial.as_slice(), [ProviderChunk::Reasoning]));
        parser.feed(r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture-signature"}}"#).unwrap();
        parser.feed(r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"call","name":"read_file","input":{}}}"#).unwrap();
        parser
            .feed(r#"data: {"type":"content_block_stop","index":1}"#)
            .unwrap();
        let terminal = parser
            .feed(r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#)
            .unwrap();
        assert!(matches!(
            terminal.as_slice(),
            [
                ProviderChunk::InvalidToolStream,
                ProviderChunk::StopReason {
                    reason: ModelStopReason::InvalidResponse
                }
            ]
        ));
        let ended = parser.feed(r#"data: {"type":"message_stop"}"#).unwrap();
        assert!(matches!(ended.as_slice(), [ProviderChunk::StreamEnd]));
    }

    #[test]
    fn unsigned_thinking_is_valid_but_omitted_from_native_replay() {
        let mut parser = AnthropicSseParser::new(true, true);
        let mut chunks = parser
            .feed(r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#)
            .unwrap();
        chunks.extend(parser.feed(r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"fixture reasoning"}}"#).unwrap());
        chunks.extend(
            parser
                .feed(r#"data: {"type":"content_block_stop","index":0}"#)
                .unwrap(),
        );
        chunks.extend(parser.feed(r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#).unwrap());
        chunks.extend(parser.feed(r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"answer"}}"#).unwrap());
        chunks.extend(
            parser
                .feed(r#"data: {"type":"content_block_stop","index":1}"#)
                .unwrap(),
        );

        let terminal = parser
            .feed(r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#)
            .unwrap();
        assert!(matches!(
            terminal.as_slice(),
            [ProviderChunk::StopReason {
                reason: ModelStopReason::EndTurn
            }]
        ));
        chunks.extend(terminal);
        let ended = parser.feed(r#"data: {"type":"message_stop"}"#).unwrap();
        let replay = ended.iter().find_map(|chunk| match chunk {
            ProviderChunk::Replay { value, .. } => Some(value),
            _ => None,
        });
        assert_eq!(
            Some(&json!([{"type":"text","text":"answer"}])),
            replay.and_then(|value| value.get("content"))
        );
        assert!(
            ended
                .iter()
                .any(|chunk| matches!(chunk, ProviderChunk::StreamEnd))
        );
        assert!(chunks.iter().any(|chunk| matches!(
            chunk,
            ProviderChunk::ThinkingDelta { text } if text == "fixture reasoning"
        )));
        assert!(chunks.iter().any(|chunk| matches!(
            chunk,
            ProviderChunk::TextDelta { text } if text == "answer"
        )));
        assert!(
            !chunks
                .iter()
                .any(|chunk| matches!(chunk, ProviderChunk::InvalidToolStream))
        );
    }

    #[test]
    fn signed_thinking_remains_in_native_replay() {
        let mut parser = AnthropicSseParser::new(true, false);
        parser
            .feed(r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"fixture reasoning"}}"#)
            .unwrap();
        parser.feed(r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"fixture-signature"}}"#).unwrap();
        parser
            .feed(r#"data: {"type":"content_block_stop","index":0}"#)
            .unwrap();
        let terminal = parser
            .feed(r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#)
            .unwrap();
        assert!(matches!(
            terminal.as_slice(),
            [ProviderChunk::StopReason {
                reason: ModelStopReason::EndTurn
            }]
        ));

        let ended = parser.feed(r#"data: {"type":"message_stop"}"#).unwrap();
        let replay = ended.iter().find_map(|chunk| match chunk {
            ProviderChunk::Replay { value, .. } => Some(value),
            _ => None,
        });
        assert_eq!(
            Some(
                &json!([{"type":"thinking","thinking":"fixture reasoning","signature":"fixture-signature"}])
            ),
            replay.and_then(|value| value.get("content"))
        );
    }

    #[test]
    fn compatible_connection_preserves_unsigned_thinking_replay() {
        let mut parser = AnthropicSseParser::new(false, false);
        parser
            .feed(r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"fixture reasoning"}}"#)
            .unwrap();
        parser
            .feed(r#"data: {"type":"content_block_stop","index":0}"#)
            .unwrap();
        let terminal = parser
            .feed(r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"}}"#)
            .unwrap();
        assert!(matches!(
            terminal.as_slice(),
            [ProviderChunk::StopReason {
                reason: ModelStopReason::EndTurn
            }]
        ));

        let ended = parser.feed(r#"data: {"type":"message_stop"}"#).unwrap();
        let replay = ended.iter().find_map(|chunk| match chunk {
            ProviderChunk::Replay { value, .. } => Some(value),
            _ => None,
        });
        assert_eq!(
            Some(&json!([{"type":"thinking","thinking":"fixture reasoning"}])),
            replay.and_then(|value| value.get("content"))
        );
    }

    #[test]
    fn text_delta_addressed_to_a_thinking_block_is_never_visible_text() {
        let mut parser = AnthropicSseParser::new(true, false);
        parser.feed(r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#).unwrap();
        let chunks = parser.feed(r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"private fixture"}}"#).unwrap();
        assert!(matches!(
            chunks.as_slice(),
            [ProviderChunk::InvalidToolStream]
        ));
    }

    #[test]
    fn missing_or_malformed_tool_index_is_invalid() {
        for index in ["null", "\"zero\""] {
            let mut parser = AnthropicSseParser::new(true, false);
            parser.feed(&format!(
                "event: content_block_start\ndata: {{\"index\":{index},\"content_block\":{{\"type\":\"tool_use\",\"id\":\"tool_1\",\"name\":\"read_file\",\"input\":{{}}}}}}"
            )).unwrap();
            let chunks = parser
                .feed("event: message_delta\ndata: {\"delta\":{\"stop_reason\":\"tool_use\"}}")
                .unwrap();
            assert!(chunks.iter().any(|chunk| matches!(chunk, ProviderChunk::StopReason { reason } if reason == &ModelStopReason::InvalidResponse)));
        }

        let mut parser = AnthropicSseParser::new(true, false);
        let chunks = parser.feed(
            "event: content_block_start\ndata: {\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"tool_1\",\"name\":\"read_file\",\"input\":{}}}",
        ).unwrap();
        assert!(
            chunks
                .iter()
                .any(|chunk| matches!(chunk, ProviderChunk::ToolCallStart { index: 0, .. }))
        );
    }
}
