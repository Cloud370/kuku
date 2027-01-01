//! ACP conversation updates for one Session, shared by load and prompt.

mod calls;
mod files;
mod script;
mod tool;
mod usage;
pub(crate) use tool::command_line;

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use kuku::event::{EventPayload, ModelStopReason, StoredEvent};
use kuku::{InputSource, Observation, UiEvent};
use serde_json::{Value, json};

use calls::{end, start};

const CHUNK_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub(crate) struct Updates {
    pub(crate) cursor: u64,
    pub(crate) v2: bool,
    pub(crate) unsent: std::vec::IntoIter<Value>,
    // A broadcast can arrive after the observer has drained a newer journal page.
    closed_at: u64,
    reply: Stream,
    thought: Stream,
    cwd: PathBuf,
    calls: calls::Calls,
    pub(crate) usage: usage::Usage,
    // A Turn may admit multiple inputs, including background deliveries.
    audience: Option<(u64, bool)>,
    // A successful settlement usually repeats the last model response.
    candidate: Option<(u64, u64)>,
    // InputOutcome identifies the Turn but omits its structured stop reason.
    token_limit_turn: Option<u64>,
}

impl Updates {
    pub(crate) fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            ..Self::default()
        }
    }

    pub(crate) fn has_jobs(&self) -> bool {
        self.calls.has_jobs()
    }

    pub(crate) fn begin_prompt(&mut self, command_id: &str) {
        self.usage = usage::Usage::for_prompt(command_id);
    }

    pub(crate) fn resume_approval(&mut self, approval: &kuku::PendingApproval) {
        let request = &approval.request;
        if request.conversation.as_str() != "main" {
            return;
        }
        let id = tool_call_id(request.turn, &request.tool_call_id);
        let (name, args) = if approval.kind == kuku::ApprovalKind::Script {
            ("run_js", &Value::Null)
        } else {
            (
                request.tool.as_str(),
                request.arguments.as_ref().unwrap_or(&Value::Null),
            )
        };
        self.calls.begin(id, name, args, &self.cwd);
    }

    pub(crate) async fn replay(
        &mut self,
        event: &StoredEvent,
        session: &kuku::Session,
    ) -> Vec<Value> {
        let chunks = self.event(event, true);
        if let EventPayload::MessageUser {
            text,
            images,
            source,
            conversation,
            ..
        } = &event.payload
            && conversation == "main"
            && source.is_user()
            && !images.is_empty()
        {
            let session = session.clone();
            let id = event.id;
            let text = text.clone();
            let mut images = images.clone();
            return tokio::task::spawn_blocking(move || {
                let mut offset = 0;
                let mut parts = Vec::new();
                images.sort_by_key(|image| image.marker().map_or(usize::MAX, |marker| marker.offset));
                for image in images {
                    let Some(block) = crate::agent::replay_image(&session, &image) else { continue };
                    let range = image.marker().and_then(|marker| marker.range_in(&text))
                        .unwrap_or(text.len()..text.len());
                    if range.start < offset { continue }
                    parts.extend(message("user_message_chunk", &text[offset..range.start], Some(id)));
                    parts.push(json!({"sessionUpdate":"user_message_chunk", "messageId":format!("msg-{id}"),"content":block}));
                    offset = range.end;
                }
                parts.extend(message("user_message_chunk", &text[offset..], Some(id)));
                parts
            }).await.unwrap_or(chunks);
        }
        chunks
    }

    pub(crate) fn hit_token_limit(&self, turn: u64) -> bool {
        self.token_limit_turn == Some(turn)
    }

    pub(crate) fn live(&mut self, observation: &Observation) -> Vec<Value> {
        match observation {
            Observation::Committed(event) => self.event(event, false),
            Observation::Lagged { .. } => {
                // Appending after a gap would make a later suffix repair impossible.
                self.reply.awaiting_prefix = true;
                self.thought.awaiting_prefix = true;
                Vec::new()
            }
            Observation::ReplyPreview {
                agent,
                after,
                reply,
            } if agent == "main" && *after >= self.closed_at && self.visible(reply.turn) => {
                self.thought.awaiting_prefix = reply.reasoning_preview_truncated;
                self.reply.awaiting_prefix = reply.truncated;
                let mut chunks =
                    self.thought
                        .suffix("agent_thought_chunk", &reply.reasoning_preview, None);
                chunks.extend(self.reply.suffix("agent_message_chunk", &reply.text, None));
                chunks
            }
            Observation::Live {
                agent,
                after,
                turn,
                event,
                ..
            } if agent == "main" && *after >= self.closed_at && self.visible(*turn) => {
                match &**event {
                    UiEvent::TextDelta { text } => self.reply.delta("agent_message_chunk", text),
                    UiEvent::ThinkingDelta { text } => {
                        self.thought.delta("agent_thought_chunk", text)
                    }
                    UiEvent::ToolOutput { id, event } => self.calls.output(*turn, id, event),
                    UiEvent::ModelRequest { .. } => {
                        self.reply.awaiting_prefix = false;
                        self.thought.awaiting_prefix = false;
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
        if let EventPayload::MessageUser { source, turn, .. } = &event.payload {
            let interactive = self.v2 && matches!(source, InputSource::Job(_))
                || matches!(
                    source,
                    InputSource::User | InputSource::QuestionReply { .. }
                )
                || self.audience == Some((*turn, true));
            self.audience = Some((*turn, interactive));
        }
        let mut updates = self.project(event, replay);
        if self.audience.is_none_or(|(_, visible)| visible)
            && let Some(usage) = self.usage.observe(event)
        {
            updates.push(usage);
        }
        updates
    }

    fn project(&mut self, event: &StoredEvent, replay: bool) -> Vec<Value> {
        let id = replay.then_some(event.id);
        match &event.payload {
            EventPayload::MessageUser { source, text, .. } if replay && source.is_user() => {
                return message("user_message_chunk", text, id);
            }
            EventPayload::ModelResponse {
                turn,
                text,
                thinking,
                ..
            } if self.visible(*turn) => {
                self.candidate = Some((*turn, reply_hash(text)));
                let mut chunks = self.thought.suffix(
                    "agent_thought_chunk",
                    thinking.as_deref().unwrap_or_default(),
                    id,
                );
                chunks.extend(self.finish(event.id, text, id));
                return chunks;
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
            EventPayload::TurnCancelled { .. } if self.v2 => {
                self.reset(event.id);
                return self.calls.cancel_pending();
            }
            EventPayload::TurnStarted { .. } | EventPayload::TurnCancelled { .. } => {
                self.calls.clear();
                self.reset(event.id);
            }
            EventPayload::ToolCall {
                turn,
                tool_call_id: call,
                tool,
                args,
                ..
            } if self.visible(*turn) => {
                return vec![
                    self.calls
                        .begin(tool_call_id(*turn, call), tool, args, &self.cwd),
                ];
            }
            EventPayload::ToolResult { turn, .. } if self.visible(*turn) => {
                return self.calls.finish(&event.payload, &self.cwd);
            }
            EventPayload::Unknown(value) => {
                if value["kind"] == "runtime.operation"
                    && value["record"]["operation"] == "job_finished"
                {
                    return self.calls.job_finished(&value["record"], &self.cwd);
                }
                if let Some(turn) = value["turn"].as_u64()
                    && self.visible(turn)
                {
                    return self.calls.progress(turn, value, &self.cwd);
                }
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
        self.reply = Stream::default();
        self.thought = Stream::default();
    }

    fn finish(&mut self, event_id: u64, text: &str, message_id: Option<u64>) -> Vec<Value> {
        let chunks = self.reply.suffix("agent_message_chunk", text, message_id);
        self.reset(event_id);
        chunks
    }
}

// Reply text and public reasoning have independent prefix and lag boundaries.
#[derive(Default)]
struct Stream {
    streamed: usize,
    awaiting_prefix: bool,
}

impl Stream {
    fn delta(&mut self, kind: &str, text: &str) -> Vec<Value> {
        if self.awaiting_prefix {
            return Vec::new();
        }
        self.streamed += text.len();
        message(kind, text, None)
    }

    fn suffix(&mut self, kind: &str, prefix: &str, id: Option<u64>) -> Vec<Value> {
        let suffix = prefix.get(self.streamed..).unwrap_or_default();
        self.streamed += suffix.len();
        message(kind, suffix, id)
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

// The parent ID is opaque and may itself contain slashes or "action_1".
fn action_call_id(turn: u64, parent: &str, local: &str) -> String {
    let key = kuku::util::fingerprint(&(turn, parent, local))
        .expect("a Turn and strings serialize as JSON");
    format!("action-{key}")
}

pub(crate) fn permission_call(request: &kuku::PermissionRequest, script: bool) -> Value {
    let parent = &request.tool_call_id;
    let id = if script && let Some((_, local)) = request.id.rsplit_once('/') {
        action_call_id(request.turn, parent, local)
    } else {
        tool_call_id(request.turn, parent)
    };
    let args = request.arguments.as_ref().unwrap_or(&Value::Null);
    let cwd = request.workspace.as_deref().unwrap_or(Path::new(""));
    let mut update = start(&id, &request.tool, args, cwd);
    if let Some(binding) = &request.binding {
        update["_meta"]["kuku.dev/binding"] = json!(binding);
    }
    if script {
        update["_meta"]["kuku.dev/parentToolCallId"] = tool_call_id(request.turn, parent).into();
    }
    update.as_object_mut().unwrap().remove("sessionUpdate");
    update
}

#[cfg(test)]
mod tests;
