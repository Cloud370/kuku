//! Command envelopes and the client view of committed and live Session facts.

use std::path::PathBuf;

use base64::Engine;
use kuku::UiEvent;
use kuku::event::{EventPayload, StoredEvent};
use kuku::execution::OutputReference;
use kuku::execution::{ImageMarker, InputImage, MAX_INPUT_IMAGES, MAX_MODEL_IMAGE_BYTES};
use kuku::session::{
    AgentConfig, AgentSnapshot, Input, InputStatus, InputTiming, Receipt, ReplyPreview,
};
use kuku_client::ImageAttachment;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::run_manager::TurnLookup;

#[derive(Deserialize)]
pub(crate) struct CommandRequest {
    pub(crate) workspace: PathBuf,
    pub(crate) agent: String,
    pub(crate) command_id: String,
    #[serde(flatten)]
    pub(crate) command: Command,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Command {
    Send {
        text: String,
        channel: Option<String>,
        #[serde(default)]
        timing: SendTiming,
        original_message: Option<u64>,
        #[serde(default)]
        values: Vec<OutputReference>,
        #[serde(default)]
        images: Vec<ImageAttachment>,
        bootstrap_skill: Option<String>,
        create: Option<Box<AgentConfig>>,
        config_patch: Option<Box<AgentConfig>>,
        #[serde(default)]
        create_agent_if_missing: bool,
        prompts_dir: Option<PathBuf>,
    },
    CreateAgent {
        #[serde(default)]
        config: Box<AgentConfig>,
        title: Option<String>,
    },
    RenameAgent {
        title: String,
    },
    Configure {
        config: Box<AgentConfig>,
    },
    ReplyQuestion {
        request_id: String,
        text: String,
        channel: Option<String>,
    },
    ReplyPermission {
        request_id: String,
        allow: bool,
    },
    Withdraw {
        input_command_id: String,
    },
    ReplaceQueued {
        input_command_id: String,
        text: String,
        channel: Option<String>,
        #[serde(default)]
        image_markers: Vec<ImageMarker>,
    },
    RewindMessage {
        target_event_id: u64,
        text: Option<String>,
        #[serde(default)]
        restore_files: bool,
    },
    HistoryJump {
        target_event_id: u64,
        file_restore: Option<String>,
    },
    SetContextLimit {
        session: bool,
        tokens: Option<std::num::NonZeroU32>,
    },
    Memory {
        action: kuku::memory::MemoryAction,
    },
    Compact,
    RestoreContext,
    Advance,
    ReviewJobCleanup {
        job_id: String,
    },
    Cancel {
        execution_id: u64,
        #[serde(default)]
        requester: kuku::StopRequester,
    },
    Interrupt {
        execution_id: u64,
        #[serde(default)]
        requester: kuku::StopRequester,
    },
}

impl Command {
    pub(crate) fn creation(&self) -> Option<&AgentConfig> {
        if let Self::Send { create, .. } = self {
            create.as_deref()
        } else {
            None
        }
    }

    pub(crate) fn values(&self) -> &[OutputReference] {
        if let Self::Send { values, .. } = self {
            values
        } else {
            &[]
        }
    }

    pub(crate) fn decode_images(&self) -> kuku::Result<Vec<(InputImage, Vec<u8>)>> {
        let Self::Send { images, text, .. } = self else {
            return Ok(Vec::new());
        };
        if images.len() > MAX_INPUT_IMAGES {
            return Err(kuku::Error::InvalidArgument(format!(
                "attach up to {MAX_INPUT_IMAGES} images"
            )));
        }
        ImageMarker::validate_all(text, images.iter().map(|image| &image.marker))?;
        let mut ordered: Vec<_> = images.iter().collect();
        ordered.sort_unstable_by_key(|image| image.marker.offset);
        ordered
            .into_iter()
            .map(|image| {
                if image.data.len() > MAX_MODEL_IMAGE_BYTES.div_ceil(3) * 4 {
                    return Err(kuku::Error::InvalidArgument(
                        "each encoded image must be at most 1 MiB before base64".into(),
                    ));
                }
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(&image.data)
                    .map_err(|_| kuku::Error::InvalidArgument("invalid base64 image".into()))?;
                let mut input = InputImage::from_bytes(&bytes)?.with_marker(image.marker.clone());
                if let Some(directory) = &image.source_dir {
                    input = input.with_source_dir(directory)?;
                }
                Ok((input, bytes))
            })
            .collect()
    }

    pub(crate) fn input(&self, command_id: &str, address: &str) -> kuku::Result<Option<Input>> {
        let Self::Send {
            text,
            channel,
            timing,
            bootstrap_skill,
            config_patch,
            create_agent_if_missing,
            ..
        } = self
        else {
            return Ok(None);
        };
        if config_patch
            .as_ref()
            .is_some_and(|patch| patch.connection.is_some() != patch.model.is_some())
        {
            return Err(kuku::Error::InvalidArgument(
                "select a model with both connection and model".into(),
            ));
        }
        let mut input = Input::new(command_id, address, text);
        input.channel.clone_from(channel);
        input.bootstrap_skill.clone_from(bootstrap_skill);
        input.timing = match timing {
            SendTiming::Steer => InputTiming::NextStep,
            SendTiming::NextTurn => InputTiming::NextTurn,
        };
        if config_patch.is_some() || *create_agent_if_missing {
            let digest = Sha256::digest(serde_json::to_vec(&(
                config_patch,
                create_agent_if_missing,
            ))?);
            input.correlation = Some(format!("http:send:{digest:x}"));
        }
        Ok(Some(input))
    }
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SendTiming {
    #[default]
    Steer,
    NextTurn,
}

#[derive(Serialize)]
pub(crate) struct CommandResult {
    ok: bool,
    pub(crate) receipt: Receipt,
    replayed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<InputStatus>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

impl CommandResult {
    pub(crate) fn new(receipt: Receipt, replayed: bool, status: Option<InputStatus>) -> Self {
        Self {
            ok: true,
            receipt,
            replayed,
            status,
            warnings: Vec::new(),
        }
    }

    pub(crate) fn with_warnings(mut self, warnings: Vec<String>) -> Self {
        self.warnings = warnings;
        self
    }
}

/// Encode a live runtime event as one line of the shared CLI event format.
pub fn serialize_event(event: &UiEvent) -> Option<String> {
    Some(format!("{}\n", event_value(event)?))
}

pub(crate) fn event_agent(payload: &EventPayload) -> Option<&str> {
    payload.agent_address()
}

pub(crate) fn agent_summary(agent: &AgentSnapshot) -> Value {
    // The SDK binds preset and Session defaults when committing each configuration.
    let effective = agent.active_config.as_ref().unwrap_or(&agent.config);
    json!({
        "address": agent.address,
        "title": agent.title,
        "model": effective.model.as_deref().filter(|model| !model.trim().is_empty()),
        "creation_event_id": agent.creation_event_id,
        "status": agent.status,
        "pending_inputs": agent.pending_inputs,
        "assignment": agent.assignment,
        "assignment_task": agent.assignment_task,
        "pending_delegations": agent.pending_delegations,
        "waiting_for_delegation": agent.waiting_for_delegation,
        "admitted_task": agent.admitted_task,
        "queued_task": agent.queued_task,
        "execution_id": agent.execution_id,
        "turn": agent.turn,
        "permission": agent.permission,
        "questions": agent.questions,
        "last_output_preview": agent.last_output.as_deref().map(agent_preview),
        "last_error_preview": agent.last_error.as_deref().map(agent_preview),
    })
}

#[cfg(test)]
fn history_entry(event: &StoredEvent, turns: &TurnLookup) -> Option<Value> {
    history_entry_for_agent(event, turns, event_agent(&event.payload).unwrap_or("main"))
}

pub(crate) fn history_entry_for_agent(
    event: &StoredEvent,
    turns: &TurnLookup,
    agent: &str,
) -> Option<Value> {
    let mut summary = None;
    let mut entry = match &event.payload {
        EventPayload::MessageUser {
            turn,
            ts,
            text,
            source,
            delivery,
            images,
            ..
        } => {
            // The reply already has its own history entry at delivery.
            if matches!(source, kuku::InputSource::QuestionReply { .. }) {
                return None;
            }
            let mut entry = json!({"ts":ts,"type":"user","turn":turn,"text":text,"source":source});
            if !delivery.values.is_empty() {
                entry["values"] = json!(delivery.values);
            }
            if delivery.steering && source.is_user() {
                entry["steering"] = json!(true);
            }
            if !images.is_empty() {
                entry["has_images"] = json!(true);
            }
            entry
        }
        EventPayload::ModelResponse {
            turn,
            ts,
            text,
            request_id,
            thinking,
            ..
        } if !text.is_empty() || thinking.as_ref().is_some_and(|text| !text.is_empty()) => {
            let mut entry =
                json!({"ts":ts,"type":"assistant","turn":turn,"text":text,"request_id":request_id});
            if let Some(summary) = thinking.as_ref().filter(|text| !text.is_empty()) {
                entry["reasoning_preview"] = json!(summary);
            }
            entry
        }
        EventPayload::ModelError {
            turn,
            ts,
            kind,
            message,
            request_id,
            ..
        } => {
            json!({"ts":ts,"type":"error","turn":turn,"code":kind,"text":message,"request_id":request_id})
        }
        EventPayload::ToolCall {
            turn,
            ts,
            tool_call_id,
            tool,
            args,
            ..
        } => {
            json!({"ts":ts,"type":"tool_call","turn":turn,"tool_call_id":tool_call_id,"tool":tool,"args":args})
        }
        EventPayload::ToolResult {
            turn,
            ts,
            tool_call_id,
            status,
            summary,
            model_content,
            truncated,
            structured,
            ..
        } => json!({
            "ts":ts,"type":"tool_result",
            "turn":turn,
            "tool_call_id":tool_call_id,
            "status":status,
            "summary":summary,
            "model_content":model_content,
            "truncated":truncated,
            "structured":structured,
            "output_id":structured.as_ref().and_then(output_id),
        }),
        EventPayload::TurnCancelled {
            turn,
            ts,
            stop_source,
            stop_event_id: None,
            ..
        } if !turns.explicitly_stopped(agent, *turn) => {
            json!({"ts":ts,"type":"status","turn":turn,"status":"cancelled","stop_source":stop_source})
        }
        EventPayload::TurnInterrupted {
            turn,
            ts,
            reason,
            partial_reply,
            ..
        } if !turns.explicitly_stopped(agent, *turn) => {
            let mut entry =
                json!({"ts":ts,"type":"status","turn":turn,"status":"interrupted","text":reason});
            if let Some(reply) = partial_reply {
                entry["partial_reply"] = json!(reply.text);
                entry["truncated"] = json!(reply.truncated);
            }
            entry
        }
        EventPayload::Unknown(value) if value["kind"] == "runtime.operation" => {
            let record = &value["record"];
            match record["operation"].as_str()? {
                "job_finished" => {
                    let result = &record["result"]["structured"];
                    let mut entry = json!({
                        "type":"job_finished",
                        "turn":record["turn"],
                        "job_id":record["job_id"],
                        "status":record["status"],
                        "summary":record["result"]["summary"],
                        "stop_source":record["result"]["stop_source"],
                        "cleanup_incomplete":record["result"]["cleanup_incomplete"],
                        "elapsed_ms":record["elapsed_ms"],
                        "output_id":output_id(result),
                    });
                    if result["kind"] == "command_result" {
                        entry["command"] = json!({
                            "duration_ms":result["duration_ms"],
                            "exit_code":result["exit_code"],
                            "signal":result["signal"],
                            "termination":result["termination"],
                        });
                    }
                    entry
                }
                "turn_settled" => {
                    summary = Some(turns.summary_at(event.id)?);
                    json!({"type":"turn_summary"})
                }
                "compaction_reverted" => json!({
                    "type":"compaction", "status":"restored", "request_id":format!("restore_{}", event.id),
                }),
                "compaction_requested" => json!({
                    "type":"compaction", "status":"queued", "turn":record["turn"],
                    "request_id":format!("compact_{}", event.id),
                }),
                "compaction_settled"
                    if record["error"].is_string() || record["cancelled"] == true =>
                {
                    json!({
                        "type":"compaction", "status":if record["cancelled"] == true { "cancelled" } else { "failed" },
                        "request_id":format!("compact_{}", record["execution"].as_u64()?),
                        "reason":record["error"],
                    })
                }
                "agent_stopped" => {
                    summary = turns.summary_at(event.id);
                    interaction_entry(record)?
                }
                _ => interaction_entry(record)?,
            }
        }
        EventPayload::Unknown(value)
            if value["kind"] == "runtime.step_prepared" && value["catalog_changes"].is_array() =>
        {
            json!({"type":"catalog_changed","turn":value["turn"],"catalog_changes":value["catalog_changes"]})
        }
        EventPayload::Unknown(value) if value["kind"] == "runtime.model_retry" => json!({
            "type":"retry",
            "turn":value["turn"],
            "retry":retry_metadata(value)?,
        }),
        EventPayload::Unknown(value)
            if matches!(
                value["kind"].as_str(),
                Some("runtime.compaction_started" | "runtime.compaction_finished")
            ) =>
        {
            json!({
                "type":"compaction",
                "turn":value["turn"],
                "request_id":value["request_id"],
                "ts":value["ts"],
                "status":value["status"].as_str().unwrap_or("running"),
                "reason":value["reason"],
                "continues_with_previous_context":value["continues_with_previous_context"],
                "provider_limit":value["rejected_request_id"].is_string(),
                "elapsed_ms":value["elapsed_ms"],
                "estimated_input_tokens_before":value["estimated_input_tokens_before"],
                "estimated_input_tokens_after":value["estimated_input_tokens_after"],
                "summary_output_tokens":value["summary_output_tokens"],
                "checkpointed_messages":value["checkpointed_messages"],
                "catalog_changes":value["catalog_changes"],
                "text":value["summary"],
            })
        }
        _ => return None,
    };
    entry["id"] = json!(event.id);
    entry["agent"] = json!(agent);
    if let Some((turn, summary)) = summary {
        entry["turn"] = json!(turn);
        entry["turn_summary"] = json!(summary);
    }
    if let Some(turn) = entry["turn"].as_u64() {
        if let Some(number) = turns.number(agent, turn) {
            entry["turn_number"] = json!(number);
        }
        if let Some(started_at) = turns.started_at_ms(agent, turn) {
            entry["turn_started_at_ms"] = json!(started_at);
        }
    }
    if entry.get("ts").is_none() {
        if let EventPayload::Unknown(value) = &event.payload {
            if let Some(ts) = value["ts"].as_str() {
                entry["ts"] = json!(ts);
            }
        }
    }
    Some(entry)
}

pub(crate) fn retry_metadata(record: &Value) -> Option<Value> {
    Some(json!({
        "source":"runtime.model_retry",
        "phase":record["phase"].as_str()?,
        "attempt":record["attempt"],
        "failed_attempt":record["failed_attempt"],
        "max_attempts":record["max_attempts"],
        "failed_kind":record["failed_kind"],
        "request_id":record["request_id"],
        "delay_ms":record["delay_ms"],
        "ts":record["ts"],
        "will_retry":record["will_retry"],
        "message":record["message"],
        "status":record["status"],
        "stop_reason":record["stop_reason"],
    }))
}

#[cfg(test)]
fn committed_frame(
    event: &StoredEvent,
    target: Option<&str>,
    include_agent_activity: bool,
    turns: &TurnLookup,
) -> Value {
    committed_frame_for_agent(event, None, target, include_agent_activity, turns)
}

pub(crate) fn committed_frame_for_agent(
    event: &StoredEvent,
    turn_owner: Option<&str>,
    target: Option<&str>,
    include_agent_activity: bool,
    turns: &TurnLookup,
) -> Value {
    let kind = event.payload.kind_name();
    let agent = event_agent(&event.payload).or(turn_owner);
    let mut value = json!({"type":"committed","id":event.id,"kind":kind});
    if let Some(agent) = agent {
        value["agent"] = json!(agent);
    }
    let matches = target.is_none_or(|target| agent.unwrap_or("main") == target);
    if matches {
        if let Some(entry) = history_entry_for_agent(event, turns, agent.unwrap_or("main")) {
            value["entry"] = entry;
        }
        match &event.payload {
            EventPayload::ModelResponse {
                turn, request_id, ..
            }
            | EventPayload::ModelError {
                turn, request_id, ..
            } => {
                value["turn"] = json!(turn);
                value["request_id"] = json!(request_id);
            }
            EventPayload::Unknown(record)
                if matches!(kind, "runtime.step_prepared" | "runtime.model_dispatched") =>
            {
                value["turn"] = record["turn"].clone();
                value["request_id"] = record["request_id"].clone();
            }
            EventPayload::Unknown(_) if kind == "runtime.context_segment" => {
                // The selected Agent's frozen memory may have changed.
                value["state_changed"] = json!(true);
            }
            EventPayload::Unknown(record) if kind == "runtime.tool_dispatched" => {
                value["tool_call_id"] = record["tool_call_id"].clone();
            }
            _ => {}
        }
    }
    // Hosts need a single invalidation signal when a peer starts a Job.
    // Never project its tool result into another Agent's transcript.
    if (matches || include_agent_activity)
        && let EventPayload::ToolResult {
            structured: Some(data),
            ..
        } = &event.payload
        && data["kind"] == "job"
    {
        value["operation"] = json!("job_started");
    }
    if !matches && include_agent_activity {
        match &event.payload {
            EventPayload::ToolResult { tool_call_id, .. } => {
                value["tool_call_id"] = json!(tool_call_id);
            }
            EventPayload::Unknown(payload) if kind == "runtime.tool_dispatched" => {
                value["tool_call_id"] = payload["tool_call_id"].clone();
            }
            _ => {}
        }
    }
    if let EventPayload::Unknown(payload) = &event.payload {
        // A publication intent reserves a file change. Refresh observers only
        // once the corresponding memory or mode receipt is durable.
        if kind == "runtime.operation"
            && !matches!(
                payload["record"]["operation"].as_str(),
                Some("session_closed" | "memory_publishing" | "memory_mode_publishing")
            )
        {
            value["state_changed"] = json!(true);
            let record = &payload["record"];
            value["operation"] = record["operation"].clone();
            if (matches || include_agent_activity) && record["operation"] == "question_replied" {
                value["request_id"] = record["request_id"].clone();
            }
            if matches {
                match record["operation"].as_str() {
                    Some("message_rewind" | "history_jump") => {
                        value["rewind_command_id"] = record["command"]["command_id"].clone();
                    }
                    Some("inputs_accepted") => {
                        value["delivery"] =
                            json!({"status":"accepted","receipt_ids":record["receipt_ids"]});
                        let turn = record["turn"].as_u64().unwrap_or(event.id);
                        value["turn"] = json!(turn);
                        if turn == event.id {
                            if let Some(start) =
                                turns.started_at_ms(agent.unwrap_or("main"), event.id)
                            {
                                value["turn_started_at_ms"] = json!(start);
                            }
                        }
                    }
                    Some("input_withdrawal") if record["status"] == "withdrawn" => {
                        value["delivery"] =
                            json!({"status":"withdrawn","input_id":record["input_command_id"]});
                    }
                    Some("input_replacement") => {
                        value["delivery"] = json!({
                            "status": "replaced",
                            "input_id": record["input_command_id"],
                            "replacement_id": record["command"]["command_id"],
                        });
                    }
                    _ => {}
                }
            }
            if !matches && include_agent_activity && record["operation"] == "agent_stopped" {
                value["cleanup_pending"] = record["cleanup_pending"].clone();
            }
            if record["operation"] == "turn_settled" {
                if let Some((_, turn)) = event.payload.completed_turn() {
                    value["kind"] = json!("turn.completed");
                    value["turn"] = json!(turn);
                }
                if matches {
                    value["settlement"] = json!({
                        "status":record["status"],"turn":record["turn"],"output":record["output"],
                        "error":record["error"],"usage":record["usage"],
                    });
                } else if include_agent_activity {
                    value["settlement"] = json!({
                        "status":record["status"],"turn":record["turn"],
                        "output":record["output"].as_str().map(agent_preview),
                        "error":record["error"].as_str().map(agent_preview),
                    });
                }
            }
        }
    }
    value
}

pub(crate) fn live_frame(
    event: &UiEvent,
    agent: &str,
    execution_id: u64,
    turn: u64,
    cursor: u64,
    turn_number: Option<u64>,
    agent_scoped: bool,
) -> Option<Value> {
    let event = if agent_scoped {
        match event {
            UiEvent::ThinkingDelta { text } if !text.is_empty() => {
                json!({"type":"reasoning_preview", "content":text})
            }
            _ => event_value(event)?,
        }
    } else {
        event_value(event)?
    };
    let mut frame = live_payload(event, agent, execution_id, turn, cursor);
    if let Some(number) = turn_number {
        frame["turn_number"] = json!(number);
    }
    Some(frame)
}

pub(crate) fn agent_activity_frame(
    event: &UiEvent,
    agent: &str,
    execution_id: u64,
    turn: u64,
    cursor: u64,
) -> Option<Value> {
    let event = match event {
        UiEvent::TextDelta { text } if !text.is_empty() => {
            json!({"type":"text","content":agent_preview(text)})
        }
        UiEvent::ThinkingDelta { .. }
        | UiEvent::ModelProgress { .. }
        | UiEvent::ModelRequest { .. } => peer_event_value(event)?,
        _ => return None,
    };
    Some(live_payload(event, agent, execution_id, turn, cursor))
}

pub(crate) fn reply_preview_frame(
    agent: &str,
    cursor: u64,
    reply: &ReplyPreview,
    turn_number: Option<u64>,
) -> Value {
    let mut event = json!({
        "type": "reply_preview",
        "phase": reply.phase,
        "content": reply.text,
        "truncated": reply.truncated,
        "reasoning_preview": reply.reasoning_preview,
        "reasoning_preview_truncated": reply.reasoning_preview_truncated,
        "output_bytes": reply.output_bytes,
        "output_tokens": reply.output_tokens,
    });
    if reply.preparing_file_contents {
        event["preparing_file_contents"] = json!(true);
    }
    let mut frame = live_payload(event, agent, reply.execution_id, reply.turn, cursor);
    if let Some(number) = turn_number {
        frame["turn_number"] = json!(number);
    }
    frame
}

fn live_payload(event: Value, agent: &str, execution_id: u64, turn: u64, cursor: u64) -> Value {
    json!({
        "type":"live",
        "agent":agent,
        "execution_id":execution_id,
        "turn":turn,
        "cursor":cursor,
        "event":event,
    })
}

fn agent_preview(text: &str) -> &str {
    const MAX_PREVIEW_BYTES: usize = 512;
    &text[..text.floor_char_boundary(text.len().min(MAX_PREVIEW_BYTES))]
}

fn output_id(structured: &Value) -> Option<&str> {
    structured["output_id"]
        .as_str()
        .or_else(|| structured["output_ref"]["id"].as_str())
        .or_else(|| structured["console_output_ref"]["id"].as_str())
}

fn interaction_entry(record: &Value) -> Option<Value> {
    let request = &record["request"];
    match record["operation"].as_str()? {
        "question_requested" => Some(json!({
            "type":"question",
            "turn":request["turn"],
            "text":request["text"],
            "request":request,
        })),
        operation @ ("permission_waiting" | "script_permission_waiting") => Some(json!({
            "type":"permission",
            "approval_kind": if operation == "permission_waiting" {
                kuku::ApprovalKind::Tool
            } else {
                kuku::ApprovalKind::Script
            },
            "turn":request["turn"],
            "text":request["summary"],
            "request":request,
        })),
        "question_replied" => Some(json!({
            "type":"question_reply",
            "turn":record["turn"],
            "request_id":record["request_id"],
            "text":record["input"]["text"],
            "command_id":record["input"]["command_id"],
            "question_text":record["input"]["source"]["identity"]["question"],
        })),
        "permission_replied" | "script_permission_replied" => Some(json!({
            "type":"permission_reply",
            "request_id":record["request_id"],
            "allow":record["allow"],
        })),
        "script_permission_ended" => Some(json!({
            "type":"status",
            "status":"interrupted",
            "request_id":record["request_id"],
            "turn":record["turn"],
            "text":record["reason"],
        })),
        "agent_stopped" if record["interruption"].is_object() => {
            let stopped = &record["interruption"];
            Some(json!({
                "type":"status",
                "status":"interrupted",
                "stop_source":record["stop_source"],
                "execution_id":stopped["execution_id"],
                "turn":stopped["turn"],
                "text":stopped["text"],
                "truncated":stopped["truncated"].as_bool().unwrap_or(false),
            }))
        }
        _ => None,
    }
}

fn peer_event_value(event: &UiEvent) -> Option<Value> {
    match event {
        UiEvent::ThinkingDelta { text } => (!text.is_empty()).then(|| json!({"type":"thinking"})),
        _ => event_value(event),
    }
}

fn event_value(event: &UiEvent) -> Option<Value> {
    let mut value = kuku::wire::to_wire(event)?;
    match event {
        UiEvent::PermissionRequested { request } => {
            value["conversation"] = json!(request.conversation.as_str());
            value["turn"] = json!(request.turn);
        }
        UiEvent::Done { output, .. } => value["conversation"] = json!(output.conversation.as_str()),
        _ => {}
    }
    Some(value)
}

#[cfg(test)]
mod retry_tests {
    use std::sync::Arc;

    use kuku::event::{EventPayload, StoredEvent};
    use serde_json::json;

    use super::{TurnLookup, history_entry, retry_metadata};

    #[test]
    fn send_rejects_duplicate_image_markers_before_decoding() {
        let marker = json!({"offset": 0, "label": "[Image #1]", "data": "AA=="});
        let command: super::Command = serde_json::from_value(json!({
            "type": "send",
            "text": "[Image #1]",
            "timing": "steer",
            "create": {},
            "images": [marker.clone(), marker],
        }))
        .unwrap();
        assert!(matches!(
            command.decode_images(),
            Err(kuku::Error::InvalidArgument(error)) if error == "image markers must be distinct"
        ));
    }

    #[test]
    fn non_successful_settlements_keep_the_operation_frame() {
        let turns = TurnLookup::Closed(Arc::default());
        for (status, turn) in [
            ("idle", None),
            ("stopped", Some(7)),
            ("interrupted", Some(7)),
        ] {
            let event = StoredEvent {
                id: 19,
                payload: EventPayload::Unknown(json!({
                    "kind":"runtime.operation",
                    "record":{"operation":"turn_settled","address":"main",
                        "turn":turn,"status":status,"output":null}
                })),
            };
            let frame = super::committed_frame(&event, Some("main"), false, &turns);
            assert_eq!("runtime.operation", frame["kind"]);
            assert_eq!("turn_settled", frame["operation"]);
            assert_eq!(true, frame["state_changed"]);
            assert_eq!(status, frame["settlement"]["status"]);
            assert_eq!(json!(turn), frame["settlement"]["turn"]);
        }
    }

    #[test]
    fn peer_settlement_requires_activity_and_only_includes_a_preview() {
        let turns = TurnLookup::Closed(Arc::default());
        let text = format!("{}private suffix", "x".repeat(512));
        for (status, field) in [("idle", "output"), ("interrupted", "error")] {
            let event = StoredEvent {
                id: 19,
                payload: EventPayload::Unknown(json!({
                    "kind":"runtime.operation",
                    "record":{"operation":"turn_settled","address":"worker","turn":7,
                        "status":status,(field):text,"usage":{"model_requests":3}}
                })),
            };
            let peer = super::committed_frame(&event, Some("main"), false, &turns);
            assert_eq!(19, peer["id"]);
            assert_eq!(true, peer["state_changed"]);
            assert_eq!("turn_settled", peer["operation"]);
            assert!(peer.get("entry").is_none());
            assert!(peer.get("settlement").is_none());
            let preview = super::committed_frame(&event, Some("main"), true, &turns);
            assert_eq!(&text[..512], preview["settlement"][field]);
            assert!(preview["settlement"].get("usage").is_none());
            for target in [Some("worker"), None] {
                let full = super::committed_frame(&event, target, false, &turns);
                assert_eq!(text, full["settlement"][field]);
                assert_eq!(3, full["settlement"]["usage"]["model_requests"]);
            }
        }
    }

    #[test]
    fn a_job_invalidates_peer_host_lists_without_publishing_tool_content() {
        let turns = TurnLookup::Closed(Arc::default());
        let event = StoredEvent {
            id: 19,
            payload: EventPayload::ToolResult {
                turn: 7,
                ts: String::new(),
                conversation: "review".into(),
                tool_call_id: "build".into(),
                status: "ok".into(),
                summary: "private summary".into(),
                model_content: "private content".into(),
                truncated: false,
                structured: Some(json!({"kind":"job","job_id":"job-3","title":"private command"})),
            },
        };
        let peer = super::committed_frame(&event, Some("main"), true, &turns);
        assert_eq!("job_started", peer["operation"]);
        assert!(peer["entry"].is_null());
        assert!(!peer.to_string().contains("private"));
        assert!(super::committed_frame(&event, Some("main"), false, &turns)["operation"].is_null());
    }

    #[test]
    fn permission_history_preserves_the_invocation_kind_for_late_replies() {
        for (operation, id, expected) in [
            ("permission_waiting", "script:direct", "tool"),
            ("script_permission_waiting", "opaque", "script"),
        ] {
            let entry = super::interaction_entry(&json!({
                "operation":operation,
                "request":{"id":id,"turn":3,"source":"permission_mode"}
            }))
            .unwrap();
            assert_eq!(entry["approval_kind"], expected);
            assert_eq!(entry["request"]["id"], id);
            assert_eq!(entry["request"]["source"], "permission_mode");
        }
    }

    #[test]
    fn peer_question_activity_closes_the_exact_request_without_exposing_answer_text() {
        let turns = TurnLookup::Closed(Arc::default());
        let event = StoredEvent {
            id: 12,
            payload: EventPayload::Unknown(json!({
                "kind":"runtime.operation",
                "record":{"operation":"question_replied","request_id":"q-9","turn":9,
                    "input":{"target":"worker","text":"private choice","command_id":"answer",
                        "source":{"kind":"question_reply","identity":{
                            "request":"q-9","turn":9,"question":"private question","required":false
                        }}}}
            })),
        };
        let hidden = super::committed_frame(&event, Some("main"), false, &turns);
        assert!(hidden.get("request_id").is_none());
        let peer = super::committed_frame(&event, Some("main"), true, &turns);
        assert_eq!("worker", peer["agent"]);
        assert_eq!("q-9", peer["request_id"]);
        assert!(!peer.to_string().contains("private"));
        let selected = super::committed_frame(&event, Some("worker"), true, &turns);
        assert_eq!("question_reply", selected["entry"]["type"]);
        assert_eq!("private choice", selected["entry"]["text"]);
        assert_eq!("private question", selected["entry"]["question_text"]);
        assert_eq!(9, selected["entry"]["turn"]);
    }

    #[test]
    fn history_preserves_author_and_purpose_including_job_notifications() {
        let turns = TurnLookup::Closed(Arc::default());
        let message = |source| StoredEvent {
            id: 9,
            payload: EventPayload::MessageUser {
                ts: "2026-01-01T00:00:00Z".into(),
                conversation: "main".into(),
                turn: 7,
                text: "Input to the model".into(),
                source,
                delivery: kuku::event::types::MessageDelivery {
                    command_id: "input".into(),
                    channel: None,
                    steering: false,
                    values: Vec::new(),
                },
                images: Vec::new(),
            },
        };
        let entry = history_entry(&message(kuku::InputSource::User), &turns).unwrap();
        assert_eq!(entry["type"], "user");
        assert_eq!(entry["ts"], "2026-01-01T00:00:00Z");
        assert_eq!(entry["source"], json!({"kind":"user"}));
        let job = history_entry(&message(kuku::InputSource::Job("job-7".into())), &turns).unwrap();
        assert_eq!(job["source"], json!({"kind":"job","identity":"job-7"}));
        let mut result = message(kuku::InputSource::Result {
            agent: "reviewer".into(),
            request: "review".into(),
            status: kuku::DelegationStatus::Completed,
        });
        let EventPayload::MessageUser { delivery, .. } = &mut result.payload else {
            unreachable!()
        };
        *delivery = kuku::event::types::MessageDelivery {
            command_id: "result".into(),
            channel: None,
            steering: true,
            values: vec![kuku::OutputReference {
                id: "out-1".into(),
                offset: 3,
                bytes: 42,
            }],
        };
        let entry = history_entry(&result, &turns).unwrap();
        assert_eq!(
            entry["values"],
            json!([{"id":"out-1","offset":3,"bytes":42}])
        );
    }

    #[test]
    fn background_command_history_distinguishes_job_elapsed_from_command_duration() {
        let turns = TurnLookup::Closed(Arc::default());
        let event = StoredEvent {
            id: 12,
            payload: EventPayload::Unknown(json!({
                "kind":"runtime.operation",
                "record":{
                    "operation":"job_finished","agent":"main","turn":7,
                    "job_id":"job-23","status":"completed","elapsed_ms":162000,
                    "result":{
                        "summary":"command exited 0 in 161877ms",
                        "structured":{
                            "kind":"command_result","duration_ms":161877,"termination":"exited",
                            "exit_code":0,"signal":null,"output_ref":{"id":"output-23"},
                            "output_preview":"raw stdout remains separate",
                        }
                    }
                }
            })),
        };
        let entry = history_entry(&event, &turns).unwrap();
        assert_eq!(entry["elapsed_ms"], 162000);
        assert_eq!(entry["command"]["duration_ms"], 161877);
        assert_eq!(entry["summary"], "command exited 0 in 161877ms");
        assert_eq!(entry["command"]["exit_code"], 0);
        assert_eq!(entry["output_id"], "output-23");
        assert!(entry["command"].get("output_preview").is_none());
    }

    #[test]
    fn memory_publication_advances_the_cursor_but_only_the_receipt_refreshes_the_view() {
        let frame = |id, operation: &str| {
            let record = if operation == "memory_mode_publishing" {
                json!({"operation":operation,"command_id":"mode-change"})
            } else {
                json!({"operation":operation,"address":"reviewer"})
            };
            let event = StoredEvent {
                id,
                payload: EventPayload::Unknown(
                    json!({"kind":"runtime.operation", "record":record}),
                ),
            };
            super::committed_frame(
                &event,
                Some("reviewer"),
                false,
                &TurnLookup::Closed(Arc::default()),
            )
        };
        for (start, finish) in [
            ("memory_publishing", "memory_updated"),
            ("memory_mode_publishing", "memory_mode"),
        ] {
            let intent = frame(10, start);
            assert_eq!(10, intent["id"]);
            if start == "memory_publishing" {
                assert_eq!("reviewer", intent["agent"]);
            } else {
                assert!(intent.get("agent").is_none());
            }
            assert!(intent.get("state_changed").is_none());
            let receipt = frame(11, finish);
            assert_eq!(finish, receipt["operation"]);
            assert_eq!(true, receipt["state_changed"]);
        }
    }

    #[test]
    fn late_script_console_publication_reaches_the_owning_agent() {
        let event = StoredEvent {
            id: 10,
            payload: EventPayload::Unknown(json!({"kind":"runtime.operation", "record":{
                "operation":"job_output_published","agent":"reviewer","job_id":"job-2","output_id":"out_8"
            }})),
        };
        let frame = super::committed_frame(
            &event,
            Some("reviewer"),
            false,
            &TurnLookup::Closed(Arc::default()),
        );
        assert_eq!(frame["agent"], "reviewer");
        assert_eq!(frame["operation"], "job_output_published");
    }

    #[test]
    fn catalog_change_is_one_agent_scoped_entry_without_private_request_fields() {
        let event = StoredEvent {
            id: 19,
            payload: EventPayload::Unknown(json!({
                "kind":"runtime.step_prepared","agent":"reviewer","turn":4,"request_id":"r",
                "catalog_changes":["tools","skills"], "settings":"private"
            })),
        };
        let turns = TurnLookup::Closed(Arc::default());
        let frame = super::committed_frame(&event, Some("reviewer"), false, &turns);
        assert_eq!(frame["entry"]["type"], "catalog_changed");
        assert_eq!(
            frame["entry"]["catalog_changes"],
            json!(["tools", "skills"])
        );
        assert_eq!(
            frame["entry"],
            super::history_entry(&event, &turns).unwrap()
        );
        assert!(!frame.to_string().contains("private"));
        let other = super::committed_frame(&event, Some("main"), true, &turns);
        assert!(other.get("entry").is_none());
    }

    #[test]
    fn started_retry_history_preserves_provider_metadata() {
        let event = StoredEvent {
            id: 8,
            payload: EventPayload::Unknown(json!({
                "kind":"runtime.model_retry","agent":"main","turn":7,"phase":"started",
                "request_id":"request-2","failed_kind":"transport","attempt":2,
                "delay_ms":5000,"ts":"2025-01-01T00:00:00Z"
            })),
        };
        let entry = history_entry(&event, &TurnLookup::Closed(Arc::default())).unwrap();
        let entry: kuku_client::HistoryEntry = serde_json::from_value(entry).unwrap();
        assert_eq!(entry.kind, kuku_client::HistoryKind::Retry);
        assert_eq!(entry.turn, Some(7));
        let retry: kuku_client::RetryMetadata =
            serde_json::from_value(entry.details["retry"].clone()).unwrap();
        assert_eq!(retry.source, kuku_client::RetrySource::Provider);
        assert_eq!(retry.phase, kuku_client::RetryPhase::Started);
        assert_eq!(retry.attempt, Some(2));
        assert_eq!(
            retry.failed_kind,
            Some(kuku_client::RetryFailureKind::Transport)
        );
        assert_eq!(retry.request_id.as_deref(), Some("request-2"));
        assert_eq!(retry.delay_ms, Some(5000));
        assert_eq!(retry.ts.as_deref(), Some("2025-01-01T00:00:00Z"));
    }

    #[test]
    fn retry_projection_retains_future_phase_and_authoritative_stop_decision() {
        let payload = json!({
            "kind":"runtime.model_retry","agent":"main","turn":7,
            "phase":"future_phase","attempt":2,"failed_attempt":1,
            "max_attempts":4,"failed_kind":"future_kind","will_retry":false,
            "stop_reason":"future_policy","message":"Service unavailable","status":503
        });
        let retry = retry_metadata(&payload).unwrap();
        assert_eq!("future_phase", retry["phase"]);
        assert_eq!("future_kind", retry["failed_kind"]);
        assert_eq!(false, retry["will_retry"]);
        assert_eq!("future_policy", retry["stop_reason"]);
        assert_eq!(503, retry["status"]);
    }
}
