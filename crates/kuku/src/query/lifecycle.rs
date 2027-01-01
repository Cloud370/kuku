use std::collections::{HashMap, VecDeque};
use std::path::Path;

use serde_json::Value;

use crate::conversation::address::ConversationAddress;
use crate::event::tool::{ToolFact, ToolPhase};
use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::{Error, Result};

use super::helpers::display_summary;
use super::types::{PermissionRequest, QueuedToolCall, ToolCall, ToolPreparation};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage<'a> {
    Proposed,
    Submitted,
    Allowed,
    Denied,
    Dispatched,
    Completed { status: &'a str, event_id: u64 },
}

// Borrow the bounded startup projection. Only unresolved calls copy arguments
// or definitions, and no individual approval requires another journal scan.
struct Call<'a> {
    history_before: u64,
    wrapped: bool,
    origin: super::batch::Origin,
    id: &'a str,
    request_id: &'a str,
    index: u64,
    tool: &'a str,
    args: &'a Value,
    reviewed_definition: Option<&'a str>,
    preparation: Option<&'a Value>,
    permission: Option<&'a EventPayload>,
    stage: Stage<'a>,
}

#[derive(Default)]
pub(super) struct RecordedBatch<'a> {
    calls: Vec<Call<'a>>,
    by_id: HashMap<&'a str, usize>,
}

pub(crate) fn last_completed_batch<'a>(
    events: &[StoredEvent],
    path: &Path,
    turn: &'a crate::Turn<'_>,
) -> Result<Vec<crate::CompletedCall<'a>>> {
    // While reviewing a proposal, skip its calls before building any lookup.
    let Some(result) = events
        .iter()
        .rposition(|event| matches!(event.payload, EventPayload::ToolResult { .. }))
    else {
        return Ok(Vec::new());
    };
    let mut events = &events[..=result];
    let hidden = EventStore::agent_rewind_ranges(path, turn.agent, u64::MAX)?;
    // A proposal is appended as one contiguous run of calls. Skip a hidden or
    // partially paired batch as a unit, preserving the original proposal order.
    while let Some(last) = events
        .iter()
        .rposition(|event| matches!(event.payload, EventPayload::ToolCall { .. }))
    {
        let start = events[..last]
            .iter()
            .rposition(|event| !matches!(event.payload, EventPayload::ToolCall { .. }))
            .map_or(0, |index| index + 1);
        let batch = RecordedBatch::from_events(&events[start..], &hidden, turn.agent, turn.id)?;
        if !batch.calls.is_empty() && !batch.has_open_calls() {
            return Ok(batch
                .calls
                .into_iter()
                .map(|call| {
                    let Stage::Completed { status, event_id } = call.stage else {
                        unreachable!("the batch has a result for every call")
                    };
                    crate::CompletedCall::new(turn, call.id, call.tool, status, event_id)
                })
                .collect());
        }
        events = &events[..start];
    }
    Ok(Vec::new())
}

fn invalid_submission() -> Error {
    Error::InvalidEventStream("submission does not match the tool batch".into())
}

// Both the Session's resume decision and queue reconstruction require the
// entire proposal in model order. A submission grants no authority by itself.
pub(crate) fn validate_submission<'a>(
    value: &Value,
    request: &str,
    calls: impl ExactSizeIterator<Item = (&'a str, &'a str)>,
) -> Result<super::batch::Origin> {
    let ids = value["tool_call_ids"]
        .as_array()
        .ok_or_else(invalid_submission)?;
    if ids.is_empty() || ids.len() != calls.len() || value["request_id"] != request {
        return Err(invalid_submission());
    }
    for ((id, tool), recorded) in calls.zip(ids) {
        if recorded != id
            || !matches!(
                value["definitions"].get(tool),
                Some(Value::Null | Value::String(_))
            )
        {
            return Err(invalid_submission());
        }
    }
    serde_json::from_value(value["origin"].clone()).map_err(|_| invalid_submission())
}

impl<'a> RecordedBatch<'a> {
    pub(super) fn read(
        events: &'a [StoredEvent],
        events_path: &Path,
        conversation: &ConversationAddress,
        turn: u64,
    ) -> Result<Self> {
        let hidden = EventStore::agent_rewind_ranges(events_path, conversation.as_str(), u64::MAX)?;
        Self::from_events(events, &hidden, conversation.as_str(), turn)
    }

    fn from_events(
        events: &'a [StoredEvent],
        hidden: &[std::ops::Range<u64>],
        agent: &str,
        turn: u64,
    ) -> Result<Self> {
        let mut batch = Self::default();
        for event in events {
            if crate::event::history::hidden_range(hidden, event.id).is_none() {
                batch.record(event.id, &event.payload, agent, turn)?;
            }
        }
        Ok(batch)
    }

    pub(super) fn has_open_calls(&self) -> bool {
        self.calls
            .iter()
            .any(|call| !matches!(call.stage, Stage::Completed { .. }))
    }

    fn get(&mut self, id: &str) -> Option<&mut Call<'a>> {
        self.calls.get_mut(*self.by_id.get(id)?)
    }

    #[cfg(test)]
    fn observe(&mut self, event: &'a EventPayload, agent: &str, turn: u64) -> Result<()> {
        self.record(0, event, agent, turn)
    }

    fn record(
        &mut self,
        event_id: u64,
        event: &'a EventPayload,
        agent: &str,
        turn: u64,
    ) -> Result<()> {
        match event {
            EventPayload::ToolCall {
                turn: current,
                conversation: owner,
                tool_call_id,
                request_id,
                index,
                tool,
                args,
                ..
            } if *current == turn && owner == agent => {
                let (target, args) = crate::tool::registry::action(tool, args);
                let wrapped = target != tool;
                if let Some(call) = self.get(tool_call_id) {
                    if call.request_id != request_id
                        || call.wrapped != wrapped
                        || call.tool != target
                        || call.args != args
                    {
                        return Err(Error::InvalidEventStream(format!(
                            "conflicting tool call {tool_call_id} in turn {turn}"
                        )));
                    }
                    return Ok(());
                }
                self.by_id.insert(tool_call_id, self.calls.len());
                let history_before = self
                    .calls
                    .last()
                    .filter(|c| c.request_id == request_id)
                    .map_or(event_id, |c| c.history_before);
                self.calls.push(Call {
                    history_before,
                    origin: Default::default(),
                    id: tool_call_id,
                    request_id,
                    index: *index,
                    wrapped,
                    tool: target,
                    args,
                    reviewed_definition: None,
                    preparation: None,
                    permission: None,
                    stage: Stage::Proposed,
                });
            }
            EventPayload::ToolResult {
                turn: current,
                conversation: owner,
                tool_call_id,
                status,
                ..
            } if *current == turn && owner == agent => {
                if let Some(call) = self.get(tool_call_id) {
                    call.stage = Stage::Completed { status, event_id };
                }
            }
            EventPayload::Unknown(value) => {
                let Some(fact) =
                    ToolFact::read(value).filter(|fact| fact.agent == agent && fact.turn == turn)
                else {
                    return Ok(());
                };
                let Some(id) = fact.call_id() else {
                    return self.submit(value);
                };
                let Some(call) = self.get(id) else {
                    return Err(Error::InvalidEventStream(
                        "tool action has no matching proposal".into(),
                    ));
                };
                if matches!(call.stage, Stage::Completed { .. }) {
                    return Ok(());
                }
                if let ToolPhase::Dispatched { tool, .. } = fact.phase {
                    if call.tool != tool {
                        return Err(Error::InvalidEventStream(format!(
                            "dispatch does not match tool call {id}"
                        )));
                    }
                    call.stage = Stage::Dispatched;
                } else if call.stage != Stage::Submitted || call.preparation.is_some() {
                    return Err(Error::InvalidEventStream(format!(
                        "unexpected preparation for tool call {id}"
                    )));
                } else {
                    call.preparation = Some(value);
                }
            }
            EventPayload::PermissionRequested {
                turn: current,
                tool_call_id,
                tool,
                ..
            }
            | EventPayload::PermissionAllow {
                turn: current,
                tool_call_id,
                tool,
                ..
            }
            | EventPayload::PermissionDeny {
                turn: current,
                tool_call_id,
                tool,
                ..
            } if *current == turn => {
                if let Some(call) = self.get(tool_call_id)
                    && matches!(call.stage, Stage::Submitted | Stage::Allowed)
                {
                    if call.tool != tool {
                        return Err(Error::InvalidEventStream(format!(
                            "permission does not match tool call {tool_call_id}"
                        )));
                    }
                    match event {
                        EventPayload::PermissionRequested { .. } => call.permission = Some(event),
                        EventPayload::PermissionAllow { .. } => call.stage = Stage::Allowed,
                        EventPayload::PermissionDeny { .. } => call.stage = Stage::Denied,
                        _ => unreachable!("matched a permission event"),
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn submit(&mut self, value: &'a Value) -> Result<()> {
        let request = self.calls.last().ok_or_else(invalid_submission)?.request_id;
        let start = self
            .calls
            .iter()
            .rposition(|call| call.request_id != request)
            .map_or(0, |i| i + 1);
        let proposal = &mut self.calls[start..];
        if proposal.iter().any(|call| call.stage != Stage::Proposed) {
            return Err(invalid_submission());
        }
        let origin = validate_submission(
            value,
            request,
            proposal.iter().map(|call| (call.id, call.tool)),
        )?;
        for call in proposal {
            call.reviewed_definition = value["definitions"][call.tool].as_str();
            call.origin = origin;
            call.stage = Stage::Submitted;
        }
        Ok(())
    }

    pub(super) fn resume(
        self,
        conversation: &ConversationAddress,
        turn: u64,
    ) -> Result<VecDeque<QueuedToolCall>> {
        let mut queue = VecDeque::<QueuedToolCall>::new();
        for call in self.calls {
            let blocked = match call.stage {
                Stage::Completed { status, .. } => {
                    // A crash may separate a direct action's result from Turn
                    // settlement. Do not ask a fresh Harness to issue it again.
                    if call.origin.interrupts(status) {
                        return Err(Error::InvalidArgument(format!(
                            "{} failed before restart ({}): {status}",
                            call.tool, call.id
                        )));
                    }
                    continue;
                }
                Stage::Proposed => Some("awaits a Harness batch decision"),
                Stage::Dispatched => Some("was dispatched with no confirmed result"),
                Stage::Denied => Some("was denied with no paired result"),
                Stage::Submitted | Stage::Allowed => None,
            };
            if let Some(reason) = blocked {
                return Err(Error::InterruptedOpenTool(format!(
                    "agent '{}' tool {} ({}) from turn {turn} {reason}",
                    conversation.as_str(),
                    call.tool,
                    call.id
                )));
            }
            let mut queued = call.queued()?;
            queued.approval = call.request(conversation, turn, &queued)?.map(Box::new);
            queue.push_back(queued);
        }
        // Resume the exact outstanding approval first. Its siblings retain their order.
        if let Some(index) = queue.iter().position(|call| call.approval.is_some()) {
            let first = queue.remove(index).expect("position in this queue");
            queue.push_front(first);
        }
        Ok(queue)
    }
}

impl PermissionRequest {
    pub(crate) fn matches_tool_request(&self, agent: &str) -> bool {
        self.conversation.as_str() == agent
            && self.id == Self::tool_request_id(agent, self.turn, &self.tool_call_id)
    }
}

impl Call<'_> {
    fn queued(&self) -> Result<QueuedToolCall> {
        let invalid = || {
            Error::InvalidEventStream(format!(
                "missing or invalid prepared action for tool call {}",
                self.id
            ))
        };
        // A paired proposal in the startup projection only carries its identity.
        // Hiding its result must never turn that marker into a runnable action.
        if !self.args.is_object() {
            return Err(invalid());
        }
        let preparation = if let Some(data) = self.preparation {
            if !data["args"].is_object() {
                return Err(invalid());
            }
            Some(ToolPreparation {
                source_fingerprint: data["source_fingerprint"]
                    .as_str()
                    .ok_or_else(invalid)?
                    .to_owned(),
                workspace: serde_json::from_value(data["workspace"].clone())
                    .map_err(|_| invalid())?,
                args: data["args"].clone(),
            })
        } else if self.stage == Stage::Allowed || self.permission.is_some() {
            return Err(invalid());
        } else {
            None
        };
        let args = preparation
            .as_ref()
            .map_or(self.args, |prepared| &prepared.args);
        Ok(QueuedToolCall {
            history_before: Some(self.history_before),
            wrapped: self.wrapped,
            origin: self.origin,
            reviewed_definition: self.reviewed_definition.map(str::to_owned),
            approval: None,
            tool_call: ToolCall {
                id: self.id.into(),
                name: self.tool.into(),
                index: self.index,
                args: args.clone(),
            },
            display_summary: display_summary(self.tool, args, None),
            preparation,
        })
    }

    fn request(
        &self,
        conversation: &ConversationAddress,
        turn: u64,
        queued: &QueuedToolCall,
    ) -> Result<Option<PermissionRequest>> {
        let Some(EventPayload::PermissionRequested {
            risk,
            summary,
            candidate,
            source,
            workspace,
            ..
        }) = self.permission
        else {
            return Ok(None);
        };
        if workspace.as_ref() != queued.preparation.as_ref().map(|action| &action.workspace) {
            return Err(Error::InvalidEventStream(format!(
                "permission target does not match tool call {}",
                self.id
            )));
        }
        Ok(Some(PermissionRequest {
            id: PermissionRequest::tool_request_id(conversation.as_str(), turn, self.id),
            conversation: conversation.clone(),
            turn,
            tool_call_id: self.id.into(),
            tool: self.tool.into(),
            binding: self
                .preparation
                .and_then(|data| data.get("binding"))
                .map(|value| serde_json::from_value(value.clone()))
                .transpose()?
                .flatten(),
            risk: risk.clone(),
            summary: summary.clone(),
            candidate: candidate.clone(),
            source: source.clone(),
            workspace: workspace.clone(),
            arguments: Some(queued.tool_call.args.clone()),
        }))
    }
}

#[cfg(test)]
mod tests;
