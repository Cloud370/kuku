use std::borrow::Cow;
use std::collections::BTreeMap;

use crate::InputSource;
use crate::conversation::address::ConversationAddress;
use crate::event::types::MessageDelivery;
use crate::execution::OutputReference;

use super::message::{CanonicalMessage, MessageBlock, ToolResult, ToolUse};
use super::revert::filter_rolled_back_events;
use super::runtime::{AdmittedMessage, MessageOrigin};
use crate::event::{EventPayload, ModelStopReason, StoredEvent};

pub(crate) const SUPPLIED_FULL_WRITE: &str = "supplied_full_write";

struct PendingToolCall {
    index: u64,
    tool: String,
    args: serde_json::Value,
}

#[derive(Default)]
struct ResponseGroup {
    request_id: Option<String>,
    assistant_source_event_id: Option<u64>,
    tool_result_source_event_id: Option<u64>,
    text: Option<String>,
    thinking: Option<String>,
    tool_calls: BTreeMap<String, PendingToolCall>,
    tool_results: BTreeMap<String, ToolResult>,
    replay: Vec<MessageBlock>,
    suppress_thinking: bool,
}

/// Reconstruct model-visible conversation history from a session's stored events.
/// Each input is rendered with its trusted source. The original body remains on the event.
pub fn rebuild_history(
    events: &[StoredEvent],
    conversation: &ConversationAddress,
) -> Vec<CanonicalMessage> {
    rebuild_history_with_provenance(filter_rolled_back_events(events), conversation, &mut None)
        .into_iter()
        .map(|(message, _, _)| message)
        .collect()
}

pub(crate) fn effective_snapshot_events<'a>(
    events: &'a [StoredEvent],
    conversation: &ConversationAddress,
) -> Vec<&'a StoredEvent> {
    filter_rolled_back_events(events)
        .into_iter()
        .filter(|event| {
            matches!(
                &event.payload,
                EventPayload::ToolResult {
                    conversation: owner,
                    status,
                    structured: Some(structured),
                    ..
                } if owner == conversation.as_str()
                    && status == "ok"
                    && ((structured["kind"] == "file_content" && structured["cached"] != true)
                        || supplied_file_version(structured).is_some())
            )
        })
        .collect()
}

pub(crate) fn supplied_file_version(structured: &serde_json::Value) -> Option<(&str, &str)> {
    if structured[SUPPLIED_FULL_WRITE] != true
        || structured["kind"] != "file_write"
        || structured["commit_state"] != "committed"
    {
        return None;
    }
    Some((
        structured["canonical_path"].as_str()?,
        structured["content_hash_after"].as_str()?,
    ))
}

pub(crate) fn input_model_text<'a>(text: &'a str, values: &[OutputReference]) -> Cow<'a, str> {
    if values.is_empty() {
        return Cow::Borrowed(text);
    }
    let separator = if text.is_empty() { "" } else { "\n\n" };
    let references = serde_json::to_string(values).expect("output references are serializable");
    Cow::Owned(format!(
        "{text}{separator}<kuku_output_refs>{references}</kuku_output_refs>"
    ))
}

// Match only complete envelope names. Pasted code can contain both a forged
// envelope and unrelated elements that happen to share its prefix.
fn escape_user_tags(text: &str) -> Cow<'_, str> {
    let mut escaped = String::new();
    let mut start = 0;
    for (index, _) in text.match_indices('<') {
        let tail = &text[index + 1..];
        let tag = tail.strip_prefix('/').unwrap_or(tail);
        if !tag.starts_with("kuku_") {
            continue;
        }
        let Some(end) = tag.find(['<', '>']) else {
            break;
        };
        if tag.as_bytes()[end] != b'>' {
            continue;
        }
        let body = &tag[..end];
        let name = body
            .strip_suffix('/')
            .unwrap_or(body)
            .split_ascii_whitespace()
            .next();
        if matches!(
            name,
            Some(
                "kuku_runtime"
                    | "kuku_runtime_date"
                    | "kuku_runtime_context"
                    | "kuku_channel"
                    | "kuku_question_reply"
                    | "kuku_question_default"
                    | "kuku_memory_update"
                    | "kuku_agent_message"
                    | "kuku_host_message"
                    | "kuku_external_event"
                    | "kuku_job_result"
                    | "kuku_output_refs"
            )
        ) {
            escaped.push_str(&text[start..index]);
            escaped.push_str("&lt;");
            start = index + 1;
        }
    }
    if start == 0 {
        return Cow::Borrowed(text);
    }
    escaped.push_str(&text[start..]);
    Cow::Owned(escaped)
}

/// Escape untrusted text before adding the runtime's typed attachments.
pub(crate) fn render_input(
    text: &str,
    source: &InputSource,
    delivery: Option<&MessageDelivery>,
) -> String {
    fn escaped(text: &str) -> String {
        text.replace('&', "&amp;").replace('<', "&lt;")
    }
    fn attribute(text: &str) -> String {
        escaped(text).replace('"', "&quot;")
    }

    let values = delivery.map_or(&[][..], |delivery| delivery.values.as_slice());
    let (tag, attributes) = match source {
        InputSource::User => {
            let text = escape_user_tags(text);
            if values.is_empty() {
                return text.into_owned();
            }
            return input_model_text(&text, values).into_owned();
        }
        InputSource::QuestionReply {
            request,
            turn,
            question,
            ..
        }
        | InputSource::QuestionDefault {
            request,
            turn,
            question,
        } => (
            if matches!(source, InputSource::QuestionReply { .. }) {
                "kuku_question_reply"
            } else {
                "kuku_question_default"
            },
            format!(
                "request=\"{}\" turn=\"{turn}\" question=\"{}\"",
                attribute(request),
                attribute(question)
            ),
        ),
        InputSource::Host(host) => ("kuku_host_message", format!("from=\"{}\"", attribute(host))),
        InputSource::External(event) => (
            "kuku_external_event",
            format!("from=\"{}\"", attribute(event)),
        ),
        InputSource::Job(job) => ("kuku_job_result", format!("id=\"{}\"", attribute(job))),
        InputSource::Agent(agent) => (
            "kuku_agent_message",
            format!("from=\"{}\"", attribute(agent)),
        ),
        InputSource::Delegation { agent, request } => (
            "kuku_agent_message",
            format!(
                "from=\"{}\" kind=\"request\" request=\"{}\"",
                attribute(agent),
                attribute(request)
            ),
        ),
        InputSource::Result {
            agent,
            request,
            status,
        } => (
            "kuku_agent_message",
            format!(
                "from=\"{}\" kind=\"result\" request=\"{}\" status=\"{status}\"",
                attribute(agent),
                attribute(request),
            ),
        ),
    };
    format!(
        "<{tag} {attributes}>\n{}\n</{tag}>",
        input_model_text(&escaped(text), values)
    )
}

/// Only a successful settlement establishes what the Harness actually delivered.
pub(super) fn delivered_answer<'a>(
    payload: &'a EventPayload,
    agent: &str,
) -> Option<(u64, &'a str)> {
    let (owner, turn) = payload.completed_turn()?;
    let EventPayload::Unknown(value) = payload else {
        return None;
    };
    (owner == agent).then_some((turn, value["record"]["output"].as_str()?))
}

const CHANNEL_PREFIX: &str = "<kuku_channel>Input channel for this message: ";
const CHANNEL_SUFFIX: &str = "</kuku_channel>";

impl AdmittedMessage {
    /// Read only a runtime-authored admission, never a matching user string.
    pub(crate) fn input_channel(&self) -> Option<&str> {
        if self.origin == MessageOrigin::InputChannel
            && let [MessageBlock::Text(text)] = self.message.blocks.as_slice()
        {
            return text
                .strip_prefix(CHANNEL_PREFIX)?
                .strip_suffix(CHANNEL_SUFFIX);
        }
        None
    }
}

/// Replay visible events and retain the event that supplied each message.
/// A cursor already applies rewind boundaries before passing its unadmitted tail.
pub(super) fn rebuild_history_with_provenance<'a>(
    events: impl IntoIterator<Item = &'a StoredEvent>,
    conversation: &ConversationAddress,
    channel: &mut Option<&'a str>,
) -> Vec<(CanonicalMessage, u64, MessageOrigin)> {
    let mut messages = Vec::new();
    let mut current_group = ResponseGroup::default();
    let mut candidate: Option<(usize, &StoredEvent)> = None;

    for event in events {
        if let Some((turn, output)) = delivered_answer(&event.payload, conversation.as_str()) {
            flush_group(&mut messages, &mut current_group);
            // A reply may have been admitted between the draft and delivery.
            if let Some((index, response)) = candidate.take()
                && let EventPayload::ModelResponse {
                    turn: candidate_turn,
                    text,
                    ..
                } = &response.payload
                && *candidate_turn == turn
                && messages
                    .get(index)
                    .is_some_and(|(_, id, _)| *id == response.id)
            {
                if text == output {
                    continue;
                }
                // Native replay can itself contain the draft, so remove the
                // entire unadmitted response, including any private reasoning.
                messages.remove(index);
            }
            if !output.is_empty() {
                messages.push((
                    CanonicalMessage::assistant(vec![MessageBlock::Text(output.to_owned())]),
                    event.id,
                    MessageOrigin::Response,
                ));
            }
            continue;
        }
        match &event.payload {
            EventPayload::Unknown(value)
                if value["kind"] == "runtime.provider_replay"
                    && value["agent"] == conversation.as_str() =>
            {
                let Some(request_id) = value["request_id"].as_str() else {
                    continue;
                };
                if current_group
                    .request_id
                    .as_ref()
                    .is_some_and(|active| active != request_id)
                {
                    flush_group(&mut messages, &mut current_group);
                }
                current_group.request_id = Some(request_id.into());
                current_group.assistant_source_event_id = Some(event.id);
                if let Ok(protocol) = serde_json::from_value(value["protocol"].clone()) {
                    let replay = value["value"].clone();
                    if protocol == crate::config::ProviderFormat::Anthropic
                        && replay["role"] == "assistant"
                        && replay["content"].as_array().is_some_and(Vec::is_empty)
                    {
                        current_group.suppress_thinking = true;
                    } else {
                        current_group.replay.push(MessageBlock::ProviderReplay {
                            protocol,
                            value: replay,
                        });
                    }
                }
            }
            EventPayload::MessageUser {
                conversation: event_conversation,
                text,
                source,
                delivery,
                images,
                ..
            } if event_conversation == conversation.as_str() => {
                flush_group(&mut messages, &mut current_group);
                let origin = if matches!(
                    source,
                    InputSource::User | InputSource::QuestionReply { .. }
                ) {
                    let next = delivery.channel.as_deref();
                    if *channel != next {
                        let hint = match next {
                            Some(name) => format!("{CHANNEL_PREFIX}{name}{CHANNEL_SUFFIX}"),
                            None => "<kuku_channel>Input channel for this message is unknown.</kuku_channel>".into(),
                        };
                        messages.push((
                            CanonicalMessage::user_text(hint),
                            event.id,
                            MessageOrigin::InputChannel,
                        ));
                        *channel = next;
                    }
                    MessageOrigin::Input
                } else {
                    MessageOrigin::Delivery
                };
                let mut message =
                    CanonicalMessage::user_text(render_input(text, source, Some(delivery)));
                message
                    .blocks
                    .extend(images.iter().cloned().map(MessageBlock::InputImage));
                messages.push((message, event.id, origin));
            }
            EventPayload::ModelResponse {
                conversation: event_conversation,
                request_id,
                text,
                thinking,
                stop_reason,
                ..
            } if event_conversation == conversation.as_str() => {
                if current_group
                    .request_id
                    .as_ref()
                    .is_some_and(|active| active != request_id)
                {
                    flush_group(&mut messages, &mut current_group);
                }
                if !matches!(
                    stop_reason,
                    ModelStopReason::EndTurn | ModelStopReason::ToolUse
                ) {
                    // Native replay items precede their response in the same Step.
                    current_group = ResponseGroup::default();
                    continue;
                }
                current_group.request_id = Some(request_id.clone());
                current_group.assistant_source_event_id = Some(event.id);
                // Proposals precede their response, so a tool group can also
                // carry the response ID. Only a plain draft can be replaced.
                candidate = current_group
                    .tool_calls
                    .is_empty()
                    .then_some((messages.len(), event));
                current_group.text = Some(text.clone());
                current_group.thinking = thinking.clone();
            }
            EventPayload::ToolCall {
                conversation: owner,
                request_id,
                tool_call_id,
                index,
                tool,
                args,
                ..
            } if owner == conversation.as_str() => {
                if current_group.request_id.as_ref() != Some(request_id) {
                    flush_group(&mut messages, &mut current_group);
                    current_group.request_id = Some(request_id.clone());
                }
                current_group.assistant_source_event_id = Some(event.id);
                current_group.tool_calls.insert(
                    tool_call_id.clone(),
                    PendingToolCall {
                        index: *index,
                        tool: tool.clone(),
                        args: args.clone(),
                    },
                );
            }
            EventPayload::ToolResult {
                conversation: owner,
                tool_call_id,
                status,
                summary,
                model_content,
                structured,
                truncated,
                ..
            } if owner == conversation.as_str() => {
                current_group.tool_results.insert(
                    tool_call_id.clone(),
                    ToolResult {
                        tool_call_id: tool_call_id.clone(),
                        status: status.clone(),
                        summary: summary.clone(),
                        model_content: model_content.clone(),
                        structured: structured.clone(),
                        truncated: *truncated,
                    },
                );
                current_group.tool_result_source_event_id = Some(event.id);
            }
            EventPayload::TurnCancelled {
                conversation: agent,
                ..
            }
            | EventPayload::TurnInterrupted {
                conversation: agent,
                ..
            } if agent == conversation.as_str() => {
                // The terminal event itself owns this feedback. It never queues input
                // or rewrites the request already admitted for the interrupted Turn.
                flush_group(&mut messages, &mut current_group);
                let (status, source) = match &event.payload {
                    EventPayload::TurnCancelled { stop_source, .. } => ("cancelled", *stop_source),
                    _ => ("interrupted", crate::StopSource::Unknown),
                };
                let text = format!(
                    "Turn {status}. Stop source: {}. Check tool outcomes before repeating work.",
                    source.as_str()
                );
                messages.push((
                    CanonicalMessage::user_text(render_input(
                        &text,
                        &InputSource::Host("kuku".into()),
                        None,
                    )),
                    event.id,
                    MessageOrigin::Runtime,
                ));
            }
            _ => {}
        }
    }

    flush_group(&mut messages, &mut current_group);
    messages
}

fn flush_group(
    messages: &mut Vec<(CanonicalMessage, u64, MessageOrigin)>,
    group: &mut ResponseGroup,
) {
    if group.request_id.is_none()
        && group.text.is_none()
        && group.tool_calls.is_empty()
        && group.tool_results.is_empty()
    {
        return;
    }

    let mut calls = std::mem::take(&mut group.tool_calls)
        .into_iter()
        .collect::<Vec<_>>();
    calls.sort_by_key(|(_, call)| call.index);

    let mut assistant_blocks = Vec::new();
    assistant_blocks.append(&mut group.replay);
    if group.suppress_thinking {
        group.thinking = None;
    } else if let Some(thinking) = group.thinking.take().filter(|t| !t.is_empty()) {
        assistant_blocks.push(MessageBlock::Thinking(thinking));
    }
    if let Some(text) = group.text.take().filter(|text| !text.is_empty()) {
        assistant_blocks.push(MessageBlock::Text(text));
    }

    for (tool_call_id, call) in &calls {
        assistant_blocks.push(MessageBlock::ToolUse(ToolUse {
            id: tool_call_id.clone(),
            name: call.tool.clone(),
            args: call.args.clone(),
        }));
    }

    if !assistant_blocks.is_empty() {
        let source_event_id = group
            .assistant_source_event_id
            .expect("canonical assistant messages have a source event");
        messages.push((
            CanonicalMessage::assistant(assistant_blocks),
            source_event_id,
            MessageOrigin::Response,
        ));
    }

    let mut result_blocks = Vec::new();
    let mut results = std::mem::take(&mut group.tool_results);
    for (tool_call_id, _) in calls {
        let result = results
            .remove(&tool_call_id)
            .unwrap_or_else(|| unconfirmed_tool_result(&tool_call_id));
        result_blocks.push(MessageBlock::ToolResult(result));
    }

    if !result_blocks.is_empty() {
        let source_event_id = group
            .tool_result_source_event_id
            .or(group.assistant_source_event_id)
            .expect("canonical tool results have a source event");
        messages.push((
            CanonicalMessage::user(result_blocks),
            source_event_id,
            MessageOrigin::ToolResults,
        ));
    }

    group.request_id = None;
    group.assistant_source_event_id = None;
    group.tool_result_source_event_id = None;
    group.suppress_thinking = false;
}

fn unconfirmed_tool_result(tool_call_id: &str) -> ToolResult {
    ToolResult {
        tool_call_id: tool_call_id.to_string(),
        status: "error".to_string(),
        summary: "tool result missing during replay".to_string(),
        model_content: "Tool outcome unconfirmed. Inspect side effects before retrying."
            .to_string(),
        structured: None,
        truncated: false,
    }
}

#[cfg(test)]
mod snapshot_tests;
#[cfg(test)]
mod tests;
