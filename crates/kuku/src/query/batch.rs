//! Persist the complete proposal before invoking the Harness. Only a submitted
//! batch reaches preparation. Submission itself carries no authority.
use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::event::EventPayload;
use crate::{BatchDecision, ProposedCall, Result, Turn};
use tokio::sync::{mpsc, watch};

use super::helpers::{display_summary, now_timestamp};
use super::types::{ExecSlot, QueuedToolCall, SlotEvent, ToolCall, TurnState};

/// Only submitted calls enter this queue. A promoted job stops belonging to the batch.
#[derive(Debug)]
pub(super) struct ToolBatch {
    pub(super) queue: VecDeque<QueuedToolCall>,
    pub(super) slots: HashMap<String, ExecSlot>,
    pub(super) slot_event_tx: mpsc::Sender<(String, SlotEvent)>,
    pub(super) slot_event_rx: mpsc::Receiver<(String, SlotEvent)>,
    // This worker observes the Session's wait until it wakes or yields for approval.
    pub(super) waiting_for_job_input: Option<String>,
    pub(super) job_controls: Option<JobControls>,
}

#[derive(Clone, Debug)]
pub(super) struct JobControls {
    pub(super) snapshot_waits: bool,
    pub(super) completed: watch::Sender<Option<String>>,
}

impl ToolBatch {
    pub(super) fn new(pending: &TurnState, queue: VecDeque<QueuedToolCall>) -> Self {
        let (slot_event_tx, slot_event_rx) = mpsc::channel(256);
        let waiting_for_job_input = pending
            .session
            .foreground_job_id(pending.conversation.as_str(), pending.turn);
        Self {
            queue,
            slots: HashMap::new(),
            slot_event_tx,
            slot_event_rx,
            waiting_for_job_input,
            job_controls: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    #[default]
    Model,
    Harness,
}

impl Origin {
    // A model can reason about an unsuccessful call. A direct delegation
    // promises a reply, which a failed action will never deliver.
    pub(super) fn interrupts(self, status: &str) -> bool {
        self == Self::Harness && status != "ok"
    }
}

pub(super) fn propose(
    pending: &mut TurnState,
    request_id: &str,
    calls: Vec<ToolCall>,
    origin: Origin,
    response: impl IntoIterator<Item = EventPayload>,
) -> Result<VecDeque<QueuedToolCall>> {
    let execution = pending.execution;
    let session = pending.session.clone();
    let address = pending.conversation.as_str();
    let turn = pending.turn;
    let ts = now_timestamp()?;
    let proposals = calls.iter().map(|call| EventPayload::ToolCall {
        turn,
        ts: ts.clone(),
        conversation: address.to_owned(),
        tool_call_id: call.id.clone(),
        request_id: request_id.to_owned(),
        index: call.index,
        tool: call.name.clone(),
        args: call.args.clone(),
    });
    // A torn append must expose an open proposal before any native replay
    // item can reference a call. No partial batch is eligible for submission.
    // Every history lookup sees the same prefix, before any sibling proposal or replay.
    let history_before =
        session.commit_tool_facts(address, execution, turn, proposals.chain(response))?;
    pending.tools.rounds += 1;
    pending
        .admitted_tool_call_ids
        .extend(calls.iter().map(|call| call.id.clone()));

    // Preserve the exact wire proposal above. From here on the Harness and
    // runtime operate on the same action, including its real workspace access.
    let calls: VecDeque<_> = calls
        .into_iter()
        .map(|mut call| {
            let (target, _) = crate::tool::registry::action(&call.name, &call.args);
            let wrapped = target != call.name;
            if wrapped {
                call.name = target.to_owned();
                call.args = call.args["arguments"].take();
            }
            let display = display_summary(&call.name, &call.args, None);
            let mut queued = QueuedToolCall::new(call, display);
            queued.history_before = history_before;
            queued.origin = origin;
            queued.wrapped = wrapped;
            queued
        })
        .collect();
    if origin == Origin::Model {
        let view = Turn::new(&session, address, execution, turn, None);
        let batch: Vec<_> = calls
            .iter()
            .map(|queued| &queued.tool_call)
            .map(|call| ProposedCall {
                id: &call.id,
                name: &call.name,
                arguments: &call.args,
                read_only: super::run::find_tool_definition(pending, &call.name)
                    .is_some_and(|tool| tool.read_only),
            })
            .collect();
        match session.decide_with(address, |h| h.review(&view, &batch)) {
            Ok(BatchDecision::Submit) => {}
            Ok(BatchDecision::Decline(reason)) => {
                decline(pending, &calls, &reason)?;
                return Ok(VecDeque::new());
            }
            Err(error) => {
                decline(
                    pending,
                    &calls,
                    "The Harness could not review this proposal.",
                )?;
                return Err(error);
            }
        }
    }

    // Bind the definitions the Harness reviewed, including the absence of an
    // unknown tool. Store one digest per name even when the batch repeats it.
    let mut definitions = BTreeMap::new();
    for call in calls.iter().map(|queued| &queued.tool_call) {
        if let std::collections::btree_map::Entry::Vacant(entry) =
            definitions.entry(call.name.clone())
        {
            let digest = super::run::find_tool_definition(pending, &call.name)
                .map(|tool| {
                    super::discovery::fingerprint(&session, &pending.resolved.registry, tool)
                })
                .transpose()?;
            entry.insert(digest);
        }
    }
    let submitted = EventPayload::Unknown(serde_json::json!({
        "kind": crate::event::tool::SUBMITTED, "ts": now_timestamp()?, "turn": turn,
        "agent": address, "request_id": request_id, "origin": origin,
        "definitions": definitions,
        "tool_call_ids": calls.iter().map(|queued| &queued.tool_call.id).collect::<Vec<_>>(),
    }));
    session.commit_tool_facts(address, execution, turn, [submitted])?;
    Ok(calls
        .into_iter()
        .map(|mut queued| {
            queued.reviewed_definition = definitions[&queued.tool_call.name].clone();
            queued
        })
        .collect())
}

fn decline(pending: &mut TurnState, calls: &VecDeque<QueuedToolCall>, reason: &str) -> Result<()> {
    let address = pending.conversation.as_str();
    let ts = now_timestamp()?;
    // Bound the preview once, before the same explanation is attached to every call.
    let prefix = "Not executed. The Harness declined this batch. ";
    let limit = pending.session.inner.options.limits.max_preview_bytes;
    let end = reason.floor_char_boundary(reason.len().min(limit.saturating_sub(prefix.len())));
    let content = format!("{prefix}{}", &reason[..end]);
    let blocked =
        calls
            .iter()
            .map(|queued| &queued.tool_call)
            .map(|call| EventPayload::ToolResult {
                turn: pending.turn,
                ts: ts.clone(),
                conversation: address.to_owned(),
                tool_call_id: call.id.clone(),
                status: "blocked".into(),
                summary: "Harness declined this batch before dispatch".into(),
                model_content: content.clone(),
                truncated: end < reason.len(),
                structured: Some(serde_json::json!({"kind":"not_dispatched", "source":"harness"})),
            });
    pending
        .session
        .commit_tool_facts(address, pending.execution, pending.turn, blocked)?;
    for call in calls {
        pending.record_inline_tool(&call.tool_call.name, "blocked");
    }
    Ok(())
}
