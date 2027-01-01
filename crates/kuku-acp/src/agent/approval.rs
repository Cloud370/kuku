//! A script action can outlive the prompt that started it. Its permission
//! request belongs to the open Session until the SDK consumes or ends it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use kuku::event::EventPayload;
use kuku::permission::PermissionReply;
use kuku::{ApprovalKind, Observation, PendingApproval, Session};
use serde_json::{Value, json};

use super::{Peer, command_id};
use crate::updates::{Updates, permission_call};

pub(super) fn params(session: &Session, approval: &PendingApproval, v2: bool) -> Value {
    let request = &approval.request;
    let agent = request.conversation.as_str();
    let mut title = format!("[{agent}] {}: {}", request.tool, request.summary);
    if let Some(binding) = &request.binding {
        title.push_str(&format!(
            " ({}.{}, {})",
            binding.server, binding.tool, binding.scope
        ));
    }
    if let Some(cwd) = &request.workspace {
        title.push_str(&format!(" in {}", cwd.display()));
    }
    let mut call = permission_call(request, approval.kind == ApprovalKind::Script);
    call["title"] = title.clone().into();
    let mut params = json!({
        "sessionId":session.id(),
        "options":[
            {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
            {"optionId":"reject_once","name":"Reject once","kind":"reject_once"}
        ]
    });
    if v2 {
        params["subject"] = json!({"type":"tool_call","toolCall":call});
        params["title"] = title.into();
    } else {
        params["toolCall"] = call;
    }
    params
}

pub(super) fn decision(response: &Value) -> PermissionReply {
    let outcome = &response["outcome"];
    match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
        (Some("selected"), Some("allow_once")) => true.into(),
        (Some("selected"), Some("reject_once")) => false.into(),
        (Some("cancelled"), _) => PermissionReply::CANCELLED,
        _ => PermissionReply::UNAVAILABLE,
    }
}

struct Pending {
    agent: String,
    request: String,
}

// Keep only routing keys. The SDK owns the prepared action, the concurrency
// limit and the final check that a reply can still authorize this action.
#[derive(Clone, Default)]
pub(super) struct Scripts(Arc<Mutex<HashMap<String, Pending>>>);

impl Scripts {
    // The prompt and idle observer pass the same cursor back and forth.
    // Only live journal events create requests, never session/load replay.
    pub(super) fn frames(
        &self,
        session: &Session,
        updates: &mut Updates,
        event: &Observation,
    ) -> Vec<Value> {
        if let Some(frames) = self.control(session, event, false) {
            return frames;
        }
        updates
            .live(event)
            .into_iter()
            .map(|update| Peer::notification(session.id(), update))
            .collect()
    }

    pub(super) fn control(
        &self,
        session: &Session,
        event: &Observation,
        v2: bool,
    ) -> Option<Vec<Value>> {
        if let Observation::Committed(event) = event
            && let EventPayload::Unknown(value) = &event.payload
            && value["kind"] == "runtime.operation"
        {
            let record = &value["record"];
            match record["operation"].as_str() {
                Some("script_permission_waiting") => {
                    let id = &record["request"]["id"];
                    // A deadline may have elapsed while the peer was reading earlier updates.
                    let Some(approval) = session
                        .pending_approvals()
                        .into_iter()
                        .find(|a| a.kind == ApprovalKind::Script && id == &a.request.id)
                    else {
                        return Some(vec![]);
                    };
                    let callback = command_id();
                    let params = params(session, &approval, v2);
                    self.0.lock().unwrap().insert(
                        callback.clone(),
                        Pending {
                            agent: approval.request.conversation.as_str().to_owned(),
                            request: approval.request.id,
                        },
                    );
                    return Some(vec![
                        json!({"jsonrpc":"2.0","id":callback,"method":"session/request_permission","params":params}),
                    ]);
                }
                Some("script_permission_ended") => {
                    let mut pending = self.0.lock().unwrap();
                    if let Some(id) = pending.iter().find_map(|(id, action)| {
                        (record["request_id"] == action.request).then(|| id.clone())
                    }) {
                        pending.remove(&id);
                        return Some(vec![cancel(&id)]);
                    }
                }
                _ => {}
            }
        }
        None
    }

    pub(super) fn pending(&self, id: &str) -> bool {
        self.0.lock().unwrap().contains_key(id)
    }

    pub(super) fn reply(
        &self,
        session: &Session,
        id: &str,
        frame: &Value,
        cancelling: bool,
    ) -> kuku::Result<bool> {
        let Some(action) = self.0.lock().unwrap().remove(id) else {
            return Ok(false);
        };
        // A prompt cancellation must not authorize a foreground operation.
        // Detached jobs keep their own lifetime across unrelated prompts.
        if cancelling
            && !session
                .pending_approvals()
                .iter()
                .any(|a| a.request.id == action.request && !a.blocks_turn)
        {
            return Ok(true);
        }
        let reply = if frame.get("error").is_some() {
            PermissionReply::UNAVAILABLE
        } else {
            decision(&frame["result"])
        };
        match session.reply_permission(&command_id(), &action.agent, &action.request, reply) {
            Ok(_) | Err(kuku::Error::PermissionRequestNotPending(_)) => Ok(true),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn close(&self, peer: &Peer) {
        let pending = std::mem::take(&mut *self.0.lock().unwrap());
        for id in pending.keys() {
            let _ = peer.send(cancel(id)).await;
        }
    }
}

pub(super) fn cancel(id: &str) -> Value {
    json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":id}})
}
