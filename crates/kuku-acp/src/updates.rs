//! ACP conversation updates for one Session, shared by load and prompt.

use std::hash::{DefaultHasher, Hash, Hasher};

use kuku::event::{EventPayload, ModelStopReason, StoredEvent};
use kuku::{InputSource, Observation, UiEvent};
use serde_json::{Value, json};

const CHUNK_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub(crate) struct Updates {
    // A broadcast can arrive after the observer has drained a newer journal page.
    closed_at: u64,
    streamed: usize,
    awaiting_prefix: bool,
    // A Turn may admit multiple inputs, including background deliveries.
    audience: Option<(u64, bool)>,
    // A successful settlement usually repeats the last model response.
    candidate: Option<(u64, u64)>,
    // InputOutcome identifies the Turn but omits its structured stop reason.
    token_limit_turn: Option<u64>,
}

impl Updates {
    pub(crate) fn hit_token_limit(&self, turn: u64) -> bool {
        self.token_limit_turn == Some(turn)
    }

    pub(crate) fn live(&mut self, observation: &Observation) -> Vec<Value> {
        match observation {
            Observation::Committed(event) => self.event(event, false),
            Observation::Lagged { .. } => {
                // Appending after a gap would make a later suffix repair impossible.
                self.awaiting_prefix = true;
                Vec::new()
            }
            Observation::ReplyPreview {
                agent,
                after,
                reply,
            } if agent == "main" && *after >= self.closed_at && self.visible(reply.turn) => {
                self.awaiting_prefix = reply.truncated;
                let suffix = reply.text.get(self.streamed..).unwrap_or_default();
                self.streamed += suffix.len();
                message("agent_message_chunk", suffix, None)
            }
            Observation::Live {
                agent,
                after,
                turn,
                event,
                ..
            } if agent == "main" && *after >= self.closed_at && self.visible(*turn) => {
                match &**event {
                    UiEvent::TextDelta { text } if !self.awaiting_prefix => {
                        self.streamed += text.len();
                        message("agent_message_chunk", text, None)
                    }
                    UiEvent::ModelRequest { .. } => {
                        self.awaiting_prefix = false;
                        Vec::new()
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn event(&mut self, event: &StoredEvent, replay: bool) -> Vec<Value> {
        if event.payload.agent_address() != Some("main") {
            return Vec::new();
        }
        let id = replay.then_some(event.id);
        match &event.payload {
            EventPayload::MessageUser {
                source, turn, text, ..
            } => {
                let interactive = matches!(
                    source,
                    InputSource::User | InputSource::QuestionReply { .. }
                ) || self.audience == Some((*turn, true));
                self.audience = Some((*turn, interactive));
                if replay && source.is_user() {
                    return message("user_message_chunk", text, id);
                }
            }
            EventPayload::ModelResponse { turn, text, .. } if self.visible(*turn) => {
                self.candidate = Some((*turn, reply_hash(text)));
                return self.finish(event.id, text, id);
            }
            EventPayload::TurnInterrupted {
                turn,
                reason,
                partial_reply,
                ..
            } if self.visible(*turn) => {
                if ModelStopReason::from_wire(reason) == Some(ModelStopReason::Length) {
                    self.token_limit_turn = Some(*turn);
                }
                let text = partial_reply
                    .as_ref()
                    .map_or("", |reply| reply.text.as_str());
                return self.finish(event.id, text, id);
            }
            EventPayload::TurnStarted { .. } | EventPayload::TurnCancelled { .. } => {
                self.reset(event.id);
            }
            EventPayload::ToolCall {
                turn,
                tool_call_id: call,
                tool,
                ..
            } if self.visible(*turn) => {
                // Even summaries can include commands, credentials, paths or file contents.
                let name = tool_name(tool);
                return vec![json!({
                    "sessionUpdate": "tool_call", "toolCallId": tool_call_id(*turn, call),
                    "title": name, "name": name, "kind": tool_kind(name), "status": "pending",
                })];
            }
            EventPayload::ToolResult {
                turn,
                tool_call_id: call,
                status,
                ..
            } if self.visible(*turn) => {
                return vec![json!({
                    "sessionUpdate": "tool_call_update", "toolCallId": tool_call_id(*turn, call),
                    "status": if status == "ok" { "completed" } else { "failed" },
                })];
            }
            EventPayload::Unknown(value) => {
                // A Harness can deliver an answer without making a model request.
                if let Some(("main", turn)) = event.payload.completed_turn()
                    && self.visible(turn)
                    && let Some(output) = value["record"]["output"].as_str()
                {
                    if self.candidate.take() != Some((turn, reply_hash(output))) {
                        return self.finish(event.id, output, id);
                    }
                    self.reset(event.id);
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn visible(&self, turn: u64) -> bool {
        self.audience != Some((turn, false))
    }

    fn reset(&mut self, event_id: u64) {
        self.closed_at = event_id;
        self.streamed = 0;
        self.awaiting_prefix = false;
    }

    fn finish(&mut self, event_id: u64, text: &str, message_id: Option<u64>) -> Vec<Value> {
        // SDK TextDelta and ReplyPreview both cover a UTF-8 prefix of this response.
        let suffix = text.get(self.streamed..).unwrap_or_default();
        self.reset(event_id);
        message("agent_message_chunk", suffix, message_id)
    }
}

fn message(kind: &str, mut text: &str, id: Option<u64>) -> Vec<Value> {
    let mut chunks = Vec::new();
    while !text.is_empty() {
        let end = text.floor_char_boundary(CHUNK_BYTES.min(text.len()));
        let mut chunk = json!({
            "sessionUpdate": kind, "content": { "type": "text", "text": &text[..end] },
        });
        if let Some(id) = id {
            chunk["messageId"] = json!(format!("msg-{id}"));
        }
        chunks.push(chunk);
        text = &text[end..];
    }
    chunks
}

// Compare adjacent response and settlement text without retaining a second reply.
fn reply_hash(value: &str) -> u64 {
    let mut hash = DefaultHasher::new();
    value.hash(&mut hash);
    hash.finish()
}

// The SDK scopes provider IDs to a Turn. Only this bounded display ID crosses
// the ACP boundary. Permission decisions still use the original SDK request.
pub(crate) fn tool_call_id(turn: u64, id: &str) -> String {
    let key =
        kuku::util::fingerprint(&(turn, id)).expect("a Turn number and string serialize as JSON");
    format!("call-{key}")
}

fn tool_name(name: &str) -> &str {
    if (1..=200).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        name
    } else {
        "Tool"
    }
}

fn tool_kind(name: &str) -> &'static str {
    match name {
        "read_file" | "stat_file" | "read_output" => "read",
        "edit_file" | "write_file" => "edit",
        "remove_file" => "delete",
        "find_files" | "search_text" | "query_session" | "tool_search" => "search",
        "run_command" | "run_js" => "execute",
        "fetch_url" => "fetch",
        _ => "other",
    }
}

#[cfg(test)]
mod tests;
