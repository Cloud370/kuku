use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::json::{bool_field, optional_string_field, optional_u64_field, string_field, u64_field};
use super::tool;
use super::turn::PartialReply;

pub use super::model_stop_reason::ModelStopReason;
pub use super::stored_event::StoredEvent;

/// Identity of a submitted input recorded as an individual message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageDelivery {
    pub command_id: String,
    /// Client name recorded for this user input or reply, when supplied.
    #[serde(
        default,
        deserialize_with = "crate::Input::deserialize_channel",
        skip_serializing_if = "Option::is_none"
    )]
    pub channel: Option<String>,
    pub steering: bool,
    /// Output references sent to the recipient, including its own Job captures.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub values: Vec<crate::execution::OutputReference>,
}

/// All fact events that can be written to and read from a session's events.jsonl.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventPayload {
    ContextSkills {
        conversation: String,
        turn: u64,
        ts: String,
        catalog_id: String,
    },
    ModelResponse {
        conversation: String,
        turn: u64,
        ts: String,
        request_id: String,
        text: String,
        thinking: Option<String>,
        stop_reason: ModelStopReason,
        input_tokens_total: Option<u64>,
        output_tokens_total: Option<u64>,
    },
    ModelError {
        conversation: String,
        turn: u64,
        ts: String,
        request_id: String,
        kind: String,
        message: String,
    },
    ToolCall {
        turn: u64,
        ts: String,
        conversation: String,
        tool_call_id: String,
        request_id: String,
        index: u64,
        tool: String,
        args: Value,
    },
    PermissionAllow {
        turn: u64,
        ts: String,
        tool_call_id: String,
        tool: String,
        source: String,
    },
    PermissionRequested {
        turn: u64,
        ts: String,
        tool_call_id: String,
        tool: String,
        risk: String,
        summary: String,
        candidate: String,
        source: String,
        workspace: Option<std::path::PathBuf>,
    },
    PermissionDeny {
        turn: u64,
        ts: String,
        tool_call_id: String,
        tool: String,
        reason: String,
        source: String,
    },
    ToolResult {
        turn: u64,
        ts: String,
        conversation: String,
        tool_call_id: String,
        status: String,
        summary: String,
        model_content: String,
        truncated: bool,
        structured: Option<Value>,
    },
    SessionCreated {
        ts: String,
        session_id: String,
        created_at: String,
        default_model: Option<crate::config::ModelRef>,
    },
    MessageUser {
        ts: String,
        conversation: String,
        turn: u64,
        text: String,
        source: crate::InputSource,
        delivery: MessageDelivery,
        images: Vec<crate::execution::InputImage>,
    },
    TurnStarted {
        ts: String,
        conversation: String,
        turn: u64,
    },
    TurnCancelled {
        ts: String,
        conversation: String,
        turn: u64,
        stop_source: crate::StopSource,
        stop_event_id: Option<u64>,
    },
    TurnInterrupted {
        ts: String,
        conversation: String,
        turn: u64,
        reason: String,
        partial_reply: Option<PartialReply>,
    },
    Unknown(Value),
}

impl EventPayload {
    pub(crate) fn explicit_stop(&self, address: &str, turn: u64) -> Option<crate::StopSource> {
        let Self::Unknown(value) = self else {
            return None;
        };
        let record = &value["record"];
        if value["kind"] == "runtime.operation"
            && record["operation"] == "agent_stopped"
            && record["address"] == address
            && record["interruption"]["turn"] == turn
        {
            serde_json::from_value(record["stop_source"].clone()).ok()
        } else {
            None
        }
    }

    pub fn kind_name(&self) -> &str {
        match self {
            Self::ContextSkills { .. } => "context.skills",
            Self::ModelResponse { .. } => "model.response",
            Self::ModelError { .. } => "model.error",
            Self::ToolCall { .. } => "tool.call",
            Self::PermissionRequested { .. } => "permission.requested",
            Self::PermissionAllow { .. } => "permission.allow",
            Self::PermissionDeny { .. } => "permission.deny",
            Self::ToolResult { .. } => "tool.result",
            Self::SessionCreated { .. } => "session.created",
            Self::MessageUser { .. } => "message.user",
            Self::TurnStarted { .. } => "turn.started",
            Self::TurnCancelled { .. } => "turn.cancelled",
            Self::TurnInterrupted { .. } => "turn.interrupted",
            Self::Unknown(value) => value
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("unknown"),
        }
    }

    pub fn type_name(&self) -> &str {
        self.kind_name()
    }

    pub(super) fn from_stored_value(value: Value) -> Option<Self> {
        let object = value.as_object()?;
        let kind = object.get("kind").and_then(Value::as_str)?;
        match kind {
            "context.skills" => Some(Self::ContextSkills {
                conversation: string_field(object, "conversation")?,
                turn: u64_field(object, "turn")?,
                ts: string_field(object, "ts")?,
                catalog_id: string_field(object, "catalog_id")?,
            }),
            "model.response" => Some(Self::ModelResponse {
                conversation: string_field(object, "conversation")?,
                turn: u64_field(object, "turn")?,
                ts: string_field(object, "ts")?,
                request_id: string_field(object, "request_id")?,
                text: string_field(object, "text")?,
                thinking: optional_string_field(object, "thinking"),
                stop_reason: ModelStopReason::from_wire(object.get("stop_reason")?.as_str()?)?,
                input_tokens_total: optional_u64_field(object, "input_tokens_total"),
                output_tokens_total: optional_u64_field(object, "output_tokens_total"),
            }),
            "model.error" => Some(Self::ModelError {
                conversation: string_field(object, "conversation")?,
                turn: u64_field(object, "turn")?,
                ts: string_field(object, "ts")?,
                request_id: string_field(object, "request_id")?,
                kind: string_field(object, "error_kind")?,
                message: string_field(object, "message")?,
            }),
            "tool.call" => Some(Self::ToolCall {
                turn: u64_field(object, "turn")?,
                ts: string_field(object, "ts")?,
                conversation: string_field(object, "conversation")?,
                tool_call_id: string_field(object, "tool_call_id")?,
                request_id: string_field(object, "request_id")?,
                index: u64_field(object, "index")?,
                tool: string_field(object, "tool")?,
                args: object.get("args")?.clone(),
            }),
            "permission.allow" => Some(Self::PermissionAllow {
                turn: u64_field(object, "turn")?,
                ts: string_field(object, "ts")?,
                tool_call_id: string_field(object, "tool_call_id")?,
                tool: string_field(object, "tool")?,
                source: string_field(object, "source")?,
            }),
            "permission.requested" => Some(Self::PermissionRequested {
                turn: u64_field(object, "turn")?,
                ts: string_field(object, "ts")?,
                tool_call_id: string_field(object, "tool_call_id")?,
                tool: string_field(object, "tool")?,
                risk: string_field(object, "risk")?,
                summary: string_field(object, "summary")?,
                candidate: string_field(object, "candidate")?,
                source: string_field(object, "source")?,
                workspace: optional_string_field(object, "workspace").map(std::path::PathBuf::from),
            }),
            "permission.deny" => Some(Self::PermissionDeny {
                turn: u64_field(object, "turn")?,
                ts: string_field(object, "ts")?,
                tool_call_id: string_field(object, "tool_call_id")?,
                tool: string_field(object, "tool")?,
                reason: string_field(object, "reason")?,
                source: string_field(object, "source")?,
            }),
            "tool.result" => Some(Self::ToolResult {
                turn: u64_field(object, "turn")?,
                ts: string_field(object, "ts")?,
                conversation: string_field(object, "conversation")?,
                tool_call_id: string_field(object, "tool_call_id")?,
                status: string_field(object, "status")?,
                summary: string_field(object, "summary")?,
                model_content: string_field(object, "model_content")?,
                truncated: bool_field(object, "truncated")?,
                structured: object.get("structured").cloned(),
            }),
            "session.created" => Some(Self::SessionCreated {
                ts: string_field(object, "ts")?,
                session_id: string_field(object, "session_id")?,
                created_at: string_field(object, "created_at")?,
                default_model: match object.get("default_model") {
                    Some(value) => serde_json::from_value(value.clone()).ok()?,
                    None => None,
                },
            }),
            "message.user" => Some(Self::MessageUser {
                ts: string_field(object, "ts")?,
                conversation: string_field(object, "conversation")?,
                turn: u64_field(object, "turn")?,
                text: string_field(object, "text")?,
                source: serde_json::from_value(object.get("source")?.clone()).ok()?,
                delivery: serde_json::from_value(object.get("delivery")?.clone()).ok()?,
                images: match object.get("images") {
                    Some(value) => serde_json::from_value(value.clone()).ok()?,
                    None => Vec::new(),
                },
            }),
            "turn.started" => Some(Self::TurnStarted {
                ts: string_field(object, "ts")?,
                conversation: string_field(object, "conversation")?,
                turn: u64_field(object, "turn")?,
            }),
            "turn.cancelled" => Some(Self::TurnCancelled {
                ts: string_field(object, "ts")?,
                conversation: string_field(object, "conversation")?,
                turn: u64_field(object, "turn")?,
                stop_source: serde_json::from_value(object.get("stop_source")?.clone()).ok()?,
                stop_event_id: optional_u64_field(object, "stop_event_id"),
            }),
            "turn.interrupted" => Some(Self::TurnInterrupted {
                ts: string_field(object, "ts")?,
                conversation: string_field(object, "conversation")?,
                turn: u64_field(object, "turn")?,
                reason: string_field(object, "reason")?,
                partial_reply: object
                    .get("partial_reply")
                    .and_then(|value| serde_json::from_value(value.clone()).ok()),
            }),
            // Validate before any per-Agent filter can skip a damaged dispatch
            // and make the corresponding call appear safe to reissue.
            tool::SUBMITTED | tool::PREPARED | tool::DISPATCHED => {
                tool::ToolFact::read(&value)?;
                Some(Self::Unknown(value))
            }
            _ => Some(Self::Unknown(value)),
        }
    }

    pub(super) fn to_new_json(&self, id: u64) -> serde_json::Result<Value> {
        match self {
            Self::Unknown(value) => Ok(value.clone()),
            Self::SessionCreated {
                ts,
                session_id,
                created_at,
                default_model,
            } => Ok(serde_json::json!({
                "id": id,
                "ts": ts,
                "kind": "session.created",
                "session_id": session_id,
                "created_at": created_at,
                "default_model": default_model,
            })),
            Self::ContextSkills {
                conversation,
                turn,
                ts,
                catalog_id,
            } => Ok(serde_json::json!({
                "id": id,
                "ts": ts,
                "kind": "context.skills",
                "conversation": conversation,
                "turn": turn,
                "catalog_id": catalog_id,
            })),
            Self::TurnStarted {
                turn,
                ts,
                conversation,
            } => {
                let mut map = Map::new();
                map.insert("id".into(), Value::from(id));
                map.insert("ts".into(), Value::from(ts.clone()));
                map.insert("kind".into(), Value::from("turn.started"));
                map.insert("turn".into(), Value::from(*turn));
                map.insert("conversation".into(), Value::from(conversation.clone()));
                Ok(Value::Object(map))
            }
            Self::MessageUser {
                turn,
                ts,
                text,
                conversation,
                source,
                delivery,
                images,
            } => {
                let mut map = Map::new();
                map.insert("id".into(), Value::from(id));
                map.insert("ts".into(), Value::from(ts.clone()));
                map.insert("kind".into(), Value::from("message.user"));
                map.insert("turn".into(), Value::from(*turn));
                map.insert("text".into(), Value::from(text.clone()));
                map.insert("conversation".into(), Value::from(conversation.clone()));
                map.insert("source".into(), serde_json::to_value(source)?);
                map.insert("delivery".into(), serde_json::to_value(delivery)?);
                if !images.is_empty() {
                    map.insert("images".into(), serde_json::to_value(images)?);
                }
                Ok(Value::Object(map))
            }
            Self::ModelResponse {
                conversation,
                turn,
                ts,
                request_id,
                text,
                thinking,
                stop_reason,
                input_tokens_total,
                output_tokens_total,
            } => {
                let mut map = Map::new();
                map.insert("id".into(), Value::from(id));
                map.insert("ts".into(), Value::from(ts.clone()));
                map.insert("kind".into(), Value::from("model.response"));
                map.insert("turn".into(), Value::from(*turn));
                map.insert("request_id".into(), Value::from(request_id.clone()));
                map.insert("text".into(), Value::from(text.clone()));
                map.insert("conversation".into(), Value::from(conversation.clone()));
                if let Some(thinking) = thinking {
                    map.insert("thinking".into(), Value::from(thinking.clone()));
                }
                map.insert("stop_reason".into(), Value::from(stop_reason.wire_value()));
                if let Some(input_tokens_total) = input_tokens_total {
                    map.insert(
                        "input_tokens_total".into(),
                        Value::from(*input_tokens_total),
                    );
                }
                if let Some(output_tokens_total) = output_tokens_total {
                    map.insert(
                        "output_tokens_total".into(),
                        Value::from(*output_tokens_total),
                    );
                }
                Ok(Value::Object(map))
            }
            Self::ModelError {
                conversation,
                turn,
                ts,
                request_id,
                kind,
                message,
            } => {
                let mut map = Map::new();
                map.insert("id".into(), Value::from(id));
                map.insert("ts".into(), Value::from(ts.clone()));
                map.insert("kind".into(), Value::from("model.error"));
                map.insert("turn".into(), Value::from(*turn));
                map.insert("request_id".into(), Value::from(request_id.clone()));
                map.insert("error_kind".into(), Value::from(kind.clone()));
                map.insert("message".into(), Value::from(message.clone()));
                map.insert("conversation".into(), Value::from(conversation.clone()));
                Ok(Value::Object(map))
            }
            Self::ToolCall {
                turn,
                ts,
                conversation,
                tool_call_id,
                request_id,
                index,
                tool,
                args,
            } => {
                let mut map = Map::new();
                map.insert("id".into(), Value::from(id));
                map.insert("ts".into(), Value::from(ts.clone()));
                map.insert("kind".into(), Value::from("tool.call"));
                map.insert("turn".into(), Value::from(*turn));
                map.insert("tool_call_id".into(), Value::from(tool_call_id.clone()));
                map.insert("request_id".into(), Value::from(request_id.clone()));
                map.insert("index".into(), Value::from(*index));
                map.insert("tool".into(), Value::from(tool.clone()));
                map.insert("args".into(), args.clone());
                map.insert("conversation".into(), Value::from(conversation.clone()));
                Ok(Value::Object(map))
            }
            Self::PermissionAllow {
                turn,
                ts,
                tool_call_id,
                tool,
                source,
            } => Ok(serde_json::json!({
                "id": id,
                "ts": ts,
                "kind": "permission.allow",
                "turn": turn,
                "tool_call_id": tool_call_id,
                "tool": tool,
                "source": source,
            })),
            Self::PermissionRequested {
                turn,
                ts,
                tool_call_id,
                tool,
                risk,
                summary,
                candidate,
                source,
                workspace,
            } => Ok(serde_json::json!({
                "id": id,
                "ts": ts,
                "kind": "permission.requested",
                "turn": turn,
                "tool_call_id": tool_call_id,
                "tool": tool,
                "risk": risk,
                "summary": summary,
                "candidate": candidate,
                "source": source,
                "workspace": workspace,
            })),
            Self::PermissionDeny {
                turn,
                ts,
                tool_call_id,
                tool,
                reason,
                source,
            } => Ok(serde_json::json!({
                "id": id,
                "ts": ts,
                "kind": "permission.deny",
                "turn": turn,
                "tool_call_id": tool_call_id,
                "tool": tool,
                "reason": reason,
                "source": source,
            })),
            Self::ToolResult {
                turn,
                ts,
                conversation,
                tool_call_id,
                status,
                summary,
                model_content,
                truncated,
                structured,
            } => {
                let mut map = Map::new();
                map.insert("id".into(), Value::from(id));
                map.insert("ts".into(), Value::from(ts.clone()));
                map.insert("kind".into(), Value::from("tool.result"));
                map.insert("turn".into(), Value::from(*turn));
                map.insert("tool_call_id".into(), Value::from(tool_call_id.clone()));
                map.insert("status".into(), Value::from(status.clone()));
                map.insert("summary".into(), Value::from(summary.clone()));
                map.insert("model_content".into(), Value::from(model_content.clone()));
                map.insert("truncated".into(), Value::from(*truncated));
                map.insert("conversation".into(), Value::from(conversation.clone()));
                if let Some(structured) = structured {
                    map.insert("structured".into(), structured.clone());
                }
                Ok(Value::Object(map))
            }
            Self::TurnCancelled {
                ts,
                conversation,
                turn,
                stop_source,
                stop_event_id,
            } => {
                let mut value = serde_json::json!({
                    "id": id,
                    "ts": ts,
                    "kind": "turn.cancelled",
                    "conversation": conversation,
                    "turn": turn,
                    "stop_source": stop_source,
                });
                if let Some(stop) = stop_event_id {
                    value["stop_event_id"] = serde_json::json!(stop);
                }
                Ok(value)
            }
            Self::TurnInterrupted {
                ts,
                conversation,
                turn,
                reason,
                partial_reply,
            } => super::turn::encode_interruption(
                id,
                ts,
                conversation,
                *turn,
                reason,
                partial_reply.as_ref(),
            ),
        }
    }
}
