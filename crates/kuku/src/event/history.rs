use std::ops::Range;

use super::{EventPayload, EventStore, StoredEvent};

impl EventStore {
    /// Match raw ledger records for an Agent in either scan direction. Keep
    /// Session creation visible to all Agents. An approval's Turn is the ID of
    /// its original admission, which may be outside the requested page.
    pub fn agent_filter<'a>(
        path: &'a std::path::Path,
        agent: Option<&'a str>,
    ) -> impl FnMut(&StoredEvent) -> crate::Result<bool> + 'a {
        let mut last_owner = None;
        move |event| {
            let Some(agent) = agent else { return Ok(true) };
            if matches!(event.payload, EventPayload::SessionCreated { .. }) {
                return Ok(true);
            }
            let Some(turn) = event.payload.permission_turn() else {
                return Ok(event.payload.agent_address().unwrap_or("main") == agent);
            };
            if turn == 0 || turn >= event.id {
                return Ok(false);
            }
            // Seek directly to the admission, including for copied journals
            // without a checkpoint. Consecutive decisions reuse this lookup.
            if let Some((cached, matches)) = last_owner
                && cached == turn
            {
                return Ok(matches);
            }
            let matches = Self::read_page_before(path, Some(turn + 1), 1)?
                .first()
                .is_some_and(|admission| {
                    admission.id == turn
                        && matches!(&admission.payload,
                        EventPayload::Unknown(value) if value["kind"] == "runtime.operation"
                            && value["record"]["operation"] == "inputs_accepted"
                            && value["record"]["turn"].is_null()
                            && value["record"]["address"] == agent)
                });
            last_owner = Some((turn, matches));
            Ok(matches)
        }
    }
}

#[cfg(test)]
pub(crate) fn successful_settlement(address: &str, turn: u64, output: &str) -> EventPayload {
    EventPayload::Unknown(serde_json::json!({
        "kind": "runtime.operation", "ts": "2026-05-13T00:00:04Z",
        "record": {
            "operation": "turn_settled", "address": address, "turn": turn,
            "status": "idle", "output": output, "error": null,
            "usage": {"model_requests": 0, "unreported_requests": 0}
        }
    }))
}

pub(crate) fn history_cut(event: &StoredEvent) -> Option<(&str, u64)> {
    let EventPayload::Unknown(value) = &event.payload else {
        return None;
    };
    if value["kind"] != "runtime.operation" {
        return None;
    }
    let record = &value["record"];
    let first_hidden = match record["operation"].as_str()? {
        "message_rewind" => record["target_event_id"].as_u64()?,
        "history_jump" => record["target_event_id"].as_u64()?.checked_add(1)?,
        _ => return None,
    };
    (first_hidden > 0 && first_hidden <= event.id)
        .then_some((record["address"].as_str()?, first_hidden))
}

pub(crate) fn hidden_history<'a>(
    controls: impl DoubleEndedIterator<Item = &'a StoredEvent>,
    address: &str,
) -> Vec<Range<u64>> {
    let mut ranges = Vec::new();
    let mut head = u64::MAX;
    for event in controls.rev() {
        if event.id > head {
            continue;
        }
        if let Some((agent, first_hidden)) = history_cut(event) {
            if agent == address {
                ranges.push(first_hidden..event.id);
                head = first_hidden - 1;
            }
        }
    }
    ranges.reverse();
    ranges
}

pub(crate) fn hidden_range(ranges: &[Range<u64>], id: u64) -> Option<&Range<u64>> {
    ranges
        .get(ranges.partition_point(|range| range.end <= id))
        .filter(|range| range.contains(&id))
}

pub(crate) fn event_turn(payload: &EventPayload) -> Option<u64> {
    match payload {
        EventPayload::ContextSkills { turn, .. }
        | EventPayload::ModelResponse { turn, .. }
        | EventPayload::ModelError { turn, .. }
        | EventPayload::ToolCall { turn, .. }
        | EventPayload::PermissionRequested { turn, .. }
        | EventPayload::PermissionAllow { turn, .. }
        | EventPayload::PermissionDeny { turn, .. }
        | EventPayload::ToolResult { turn, .. }
        | EventPayload::MessageUser { turn, .. }
        | EventPayload::TurnStarted { turn, .. }
        | EventPayload::TurnCancelled { turn, .. }
        | EventPayload::TurnInterrupted { turn, .. } => Some(*turn),
        EventPayload::Unknown(_) => payload.completed_turn().map(|(_, turn)| turn),
        EventPayload::SessionCreated { .. } => None,
    }
}

pub(crate) fn event_conversation(payload: &EventPayload) -> Option<&str> {
    match payload {
        EventPayload::ToolCall { conversation, .. }
        | EventPayload::ToolResult { conversation, .. }
        | EventPayload::ModelResponse { conversation, .. }
        | EventPayload::ModelError { conversation, .. }
        | EventPayload::MessageUser { conversation, .. }
        | EventPayload::TurnStarted { conversation, .. }
        | EventPayload::TurnCancelled { conversation, .. }
        | EventPayload::TurnInterrupted { conversation, .. }
        | EventPayload::ContextSkills { conversation, .. } => Some(conversation.as_str()),
        EventPayload::Unknown(_) => payload.completed_turn().map(|(agent, _)| agent),
        _ => None,
    }
}

impl EventPayload {
    /// The admitted Turn that supplies the Agent address for an approval fact.
    pub fn permission_turn(&self) -> Option<u64> {
        match self {
            Self::PermissionRequested { turn, .. }
            | Self::PermissionAllow { turn, .. }
            | Self::PermissionDeny { turn, .. } => Some(*turn),
            _ => None,
        }
    }

    /// Agent address and Turn ID of a committed successful settlement.
    /// Returning to idle without admitting a Turn does not complete one.
    pub fn completed_turn(&self) -> Option<(&str, u64)> {
        let Self::Unknown(value) = self else {
            return None;
        };
        if value["kind"] != "runtime.operation" {
            return None;
        }
        let record = &value["record"];
        if record["operation"] != "turn_settled"
            || record["status"] != "idle"
            || !record["output"].is_string()
        {
            return None;
        }
        Some((record["address"].as_str()?, record["turn"].as_u64()?))
    }

    pub(crate) fn terminal_turn(&self) -> Option<(&str, u64)> {
        match self {
            Self::TurnCancelled {
                conversation, turn, ..
            }
            | Self::TurnInterrupted {
                conversation, turn, ..
            } => Some((conversation, *turn)),
            _ => self.completed_turn(),
        }
    }

    /// Agent address carried explicitly by this event, when available.
    pub fn agent_address(&self) -> Option<&str> {
        match self {
            Self::Unknown(value)
                if value["kind"] == "runtime.operation"
                    && matches!(
                        value["record"]["operation"].as_str(),
                        Some("job_finished" | "job_output_published")
                    ) =>
            {
                value["record"]["agent"].as_str()
            }
            Self::Unknown(value) => value["agent"]
                .as_str()
                .or_else(|| value["conversation"].as_str())
                .or_else(|| value["record"]["address"].as_str())
                .or_else(|| value["record"]["input"]["target"].as_str()),
            payload => event_conversation(payload),
        }
    }
}
