use std::collections::HashMap;
use std::path::Path;

use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::Result;
use crate::event::store::Replay;
use crate::event::{EventPayload, EventStore, ModelStopReason, StoredEvent};

use super::record::Record;
use super::{
    AgentSnapshot, AgentStatus, CacheWarning, ModelRequestRoute, TurnSummary, UsageTotals,
};

mod cache;
use cache::{CacheHistory, TurnCache};

/// Per-Agent Turn numbering and terminal statistics derived from committed facts.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct TurnIndex {
    by_agent: HashMap<String, Vec<IndexedTurn>>,
    summaries: HashMap<u64, (u64, TurnSummary)>,
    cache: HashMap<String, CacheHistory>,
    // At most one started but unsettled Turn per Agent. The transcript's
    // terminal event can survive a crash before the runtime settlement.
    unsettled: HashMap<String, (u64, TurnProgress)>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub(super) enum TurnProgress {
    Started { model_interruption: Option<String> },
    Cancelled,
    Interrupted(String),
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct IndexedTurn {
    id: u64,
    start: Option<u64>,
    tool_calls: u64,
    end: Option<TurnEnd>,
    cache: TurnCache,
    preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    prepared_model_route: Option<ModelRequestRoute>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_model_route: Option<ModelRequestRoute>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct TurnEnd {
    event_id: u64,
    explicit_stop: bool,
    can_continue: bool,
}

/// A Turn that can be selected when browsing conversation history.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HistoryPoint {
    /// Journal cursor at the end of the Turn, or its admission when still open.
    pub event_id: u64,
    /// Whether the Agent can continue after this cursor.
    pub can_continue: bool,
    /// Durable Turn identity.
    pub turn: u64,
    /// One-based display number within the Agent.
    pub number: u64,
    /// Short preview of the input, when available.
    pub preview: Option<String>,
}

impl TurnIndex {
    pub(super) fn progress(&self, address: &str, turn: u64) -> Option<&TurnProgress> {
        let (id, progress) = self.unsettled.get(address)?;
        (*id == turn).then_some(progress)
    }

    fn progress_mut(&mut self, address: &str, turn: u64) -> Option<&mut TurnProgress> {
        let (id, progress) = self.unsettled.get_mut(address)?;
        (*id == turn).then_some(progress)
    }

    pub(super) fn end_event_id(&self, address: &str, turn: u64) -> Option<u64> {
        Some(self.indexed(address, turn)?.1.end.as_ref()?.event_id)
    }

    /// Rebuild the Turn index and its source cursor without acquiring a runtime writer.
    pub fn read(events_path: &Path) -> Result<(Self, u64)> {
        let mut index = Self::default();
        let cursor = EventStore::visit_recovery_path(events_path, |item| index.replay(item))?;
        Ok((index, cursor))
    }

    pub(super) fn replay(&mut self, item: Replay<'_>) -> Result<bool> {
        match item {
            Replay::Checkpoint(raw) => {
                #[derive(serde::Deserialize)]
                struct Checkpoint {
                    state: SavedState,
                }
                #[derive(serde::Deserialize)]
                struct SavedState {
                    turns: TurnIndex,
                }
                let Ok(saved) = serde_json::from_str::<Checkpoint>(raw.get()) else {
                    return Ok(false);
                };
                *self = saved.state.turns;
            }
            Replay::Event(event) => {
                let record = if matches!(&event.payload, EventPayload::Unknown(value)
                    if value["kind"] == "runtime.operation" && matches!(value["record"]["operation"].as_str(),
                        Some("inputs_accepted" | "turn_settled" | "agent_stopped")))
                {
                    Record::from_event(&event)?
                } else {
                    None
                };
                self.observe(&event, record.as_ref());
            }
        }
        Ok(true)
    }

    /// Return the one-based display number for a known Turn belonging to an Agent.
    pub fn number(&self, address: &str, turn: u64) -> Option<u64> {
        let (position, _) = self.indexed(address, turn)?;
        Some(position as u64 + 1)
    }

    pub(super) fn can_continue_after(&self, address: &str, event_id: u64) -> Option<u64> {
        let (turn, _) = self.summaries.get(&event_id)?;
        let end = self.indexed(address, *turn)?.1.end.as_ref()?;
        (end.event_id == event_id && end.can_continue).then_some(*turn)
    }

    /// List conversation points, newest first, from any branch of this Agent.
    pub fn history_points(&self, address: &str, before: u64, limit: usize) -> Vec<HistoryPoint> {
        self.by_agent
            .get(address)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, turn)| {
                let event_id = turn.end.as_ref().map_or(turn.id, |end| end.event_id);
                let can_continue = turn.end.as_ref().is_some_and(|end| end.can_continue);
                (event_id < before).then(|| HistoryPoint {
                    event_id,
                    can_continue,
                    turn: turn.id,
                    number: index as u64 + 1,
                    preview: turn.preview.clone(),
                })
            })
            .take(limit)
            .collect()
    }

    pub(super) fn previous(&self, address: &str, turn: u64) -> Option<u64> {
        let (position, _) = self.indexed(address, turn)?;
        Some(
            self.by_agent
                .get(address)?
                .get(position.checked_sub(1)?)?
                .id,
        )
    }

    /// Return the durable first admission time in Unix milliseconds.
    pub fn started_at_ms(&self, address: &str, turn: u64) -> Option<u64> {
        self.indexed(address, turn)?.1.start
    }

    /// Return the Turn identity and summary carried by the terminal event, if any.
    pub fn summary_at(&self, event_id: u64) -> Option<(u64, TurnSummary)> {
        self.summaries.get(&event_id).cloned()
    }

    /// Return whether the Turn ended with a committed explicit stop.
    pub fn explicitly_stopped(&self, address: &str, turn: u64) -> bool {
        self.indexed(address, turn)
            .and_then(|(_, turn)| turn.end.as_ref())
            .is_some_and(|end| end.explicit_stop)
    }

    pub(super) fn time_snapshot(&self, snapshot: &mut AgentSnapshot) {
        snapshot.cache_warning = self
            .cache
            .get(&snapshot.address)
            .and_then(CacheHistory::warning);
        let Some((position, turn)) = snapshot
            .turn
            .and_then(|id| self.indexed(&snapshot.address, id))
        else {
            return;
        };
        snapshot.last_model_route = self.by_agent[&snapshot.address][..=position]
            .iter()
            .rev()
            .find_map(|turn| turn.last_model_route.as_ref())
            .cloned();
        snapshot.turn_started_at_ms = turn.start;
        snapshot.turn_elapsed_ms = turn
            .end
            .as_ref()
            .and_then(|end| self.summaries[&end.event_id].1.elapsed_ms);
    }

    pub(super) fn observe(&mut self, event: &StoredEvent, record: Option<&Record>) {
        match record {
            Some(Record::InputsAccepted {
                address,
                turn: None,
                ..
            }) => {
                self.unsettled.remove(address);
                self.by_agent
                    .entry(address.clone())
                    .or_default()
                    .push(IndexedTurn {
                        id: event.id,
                        start: event_ms(event),
                        tool_calls: 0,
                        end: None,
                        cache: TurnCache::default(),
                        preview: None,
                        prepared_model_route: None,
                        last_model_route: None,
                    });
            }
            Some(Record::TurnSettled {
                address,
                turn: Some(turn),
                usage,
                status,
                ..
            }) => {
                if self.progress(address, *turn).is_some() {
                    self.unsettled.remove(address);
                }
                self.finish(address, *turn, event, usage, Some(*status));
            }
            Some(Record::AgentStopped {
                address,
                interruption: Some(stopped),
                cleanup_pending,
                ..
            }) => {
                if let Some(turn) = stopped.turn {
                    if !cleanup_pending && self.progress(address, turn).is_some() {
                        self.unsettled.remove(address);
                    }
                    self.finish(address, turn, event, &stopped.usage, None);
                }
            }
            None => {
                if let EventPayload::MessageUser {
                    conversation,
                    turn,
                    text,
                    source: crate::InputSource::User,
                    ..
                } = &event.payload
                {
                    self.preview(conversation, *turn, text);
                }
                match &event.payload {
                    EventPayload::TurnStarted {
                        conversation, turn, ..
                    } => {
                        self.unsettled.insert(
                            conversation.clone(),
                            (
                                *turn,
                                TurnProgress::Started {
                                    model_interruption: None,
                                },
                            ),
                        );
                    }
                    EventPayload::TurnCancelled {
                        conversation, turn, ..
                    }
                    | EventPayload::TurnInterrupted {
                        conversation, turn, ..
                    } => {
                        // A retry can close the preceding transcript after a new
                        // admission. Never settle the new Turn on its behalf.
                        if let Some(progress @ TurnProgress::Started { .. }) =
                            self.progress_mut(conversation, *turn)
                        {
                            *progress = match &event.payload {
                                EventPayload::TurnInterrupted { reason, .. } => {
                                    TurnProgress::Interrupted(reason.clone())
                                }
                                _ => TurnProgress::Cancelled,
                            };
                        }
                    }
                    EventPayload::Unknown(value) => match value["kind"].as_str() {
                        Some("runtime.step_prepared") => self.observe_prepared(value),
                        Some("runtime.model_retry")
                            if value["recovery"] == "regenerate_tool_arguments" =>
                        {
                            // The rejected response is no longer terminal, even if
                            // preparing its replacement fails before dispatch.
                            if let (Some(address), Some(turn)) =
                                (value["agent"].as_str(), value["turn"].as_u64())
                                && let Some(TurnProgress::Started { model_interruption }) =
                                    self.progress_mut(address, turn)
                            {
                                *model_interruption = None;
                            }
                        }
                        Some("runtime.model_dispatched") => {
                            if let (Some(address), Some(turn)) =
                                (value["agent"].as_str(), value["turn"].as_u64())
                            {
                                self.promote_route(address, turn);
                            }
                        }
                        _ => {}
                    },
                    EventPayload::ModelResponse {
                        conversation,
                        turn,
                        stop_reason,
                        ..
                    } => {
                        self.promote_route(conversation, *turn);
                        if !matches!(
                            stop_reason,
                            ModelStopReason::EndTurn | ModelStopReason::ToolUse
                        ) && let Some(TurnProgress::Started { model_interruption }) =
                            self.progress_mut(conversation, *turn)
                        {
                            *model_interruption = Some(stop_reason.wire_value().to_owned());
                        }
                    }
                    _ => {}
                }
                if let EventPayload::ToolCall {
                    conversation, turn, ..
                } = &event.payload
                {
                    let pending = self.by_agent.get_mut(conversation.as_str());
                    if let Some(index) = pending
                        .and_then(|turns| turns.last_mut())
                        .filter(|index| index.id == *turn && index.end.is_none())
                    {
                        index.tool_calls += 1;
                    }
                }
            }
            _ => {}
        }
    }

    fn observe_prepared(&mut self, value: &serde_json::Value) {
        let (Some(address), Some(id)) = (value["agent"].as_str(), value["turn"].as_u64()) else {
            return;
        };
        let Some(turn) = self
            .by_agent
            .get_mut(address)
            .and_then(|turns| turns.last_mut())
            .filter(|turn| turn.id == id && turn.end.is_none())
        else {
            return;
        };
        turn.prepared_model_route = (|| {
            let service_tier = match value["settings"].get("service_tier") {
                Some(serde_json::Value::String(name)) => Some(Some(name.as_str())),
                Some(serde_json::Value::Null) => Some(None),
                _ => None,
            };
            ModelRequestRoute::from_endpoint_hash(
                value["connection"].as_str()?,
                value["model"].as_str()?,
                value["protocol"].as_str()?.parse().ok()?,
                value["endpoint_hash"].as_str()?.to_owned(),
                service_tier,
            )
        })();
        turn.cache.prepare(value);
        let cache = &turn.cache;
        if let Some(history) = self.cache.get_mut(address) {
            history.observe_prefix(cache);
        }
    }

    fn promote_route(&mut self, address: &str, id: u64) {
        if let Some(turn) = self.open_turn(address, id) {
            if let Some(route) = turn.prepared_model_route.take() {
                turn.last_model_route = Some(route);
            }
        }
    }

    fn open_turn(&mut self, address: &str, id: u64) -> Option<&mut IndexedTurn> {
        self.by_agent
            .get_mut(address)?
            .last_mut()
            .filter(|turn| turn.id == id && turn.end.is_none())
    }

    fn indexed(&self, address: &str, turn: u64) -> Option<(usize, &IndexedTurn)> {
        let turns = self.by_agent.get(address)?;
        let index = turns.binary_search_by_key(&turn, |known| known.id).ok()?;
        Some((index, &turns[index]))
    }

    pub(super) fn preview(&mut self, address: &str, turn: u64, text: &str) {
        if let Some(indexed) = self
            .by_agent
            .get_mut(address)
            .and_then(|turns| turns.last_mut())
            .filter(|known| known.id == turn)
        {
            indexed
                .preview
                .get_or_insert_with(|| text.chars().take(160).collect());
        }
    }

    fn finish(
        &mut self,
        address: &str,
        turn: u64,
        event: &StoredEvent,
        usage: &UsageTotals,
        settled: Option<AgentStatus>,
    ) {
        let explicit_stop = settled.is_none();
        let Some(turns) = self.by_agent.get_mut(address) else {
            return;
        };
        let Ok(index) = turns.binary_search_by_key(&turn, |known| known.id) else {
            return;
        };
        let known = &mut turns[index];
        // Cleanup can settle costs after a stop. Never change a published summary.
        if known.end.is_some() {
            return;
        }
        known.prepared_model_route = None;
        let cache = std::mem::take(&mut known.cache);
        let summary = TurnSummary {
            elapsed_ms: known
                .start
                .and_then(|start| event_ms(event)?.checked_sub(start)),
            input_tokens: usage.input_tokens.filter(|_| usage.input_tokens_complete()),
            output_tokens: usage
                .output_tokens
                .filter(|_| usage.output_tokens_complete()),
            cache_hit_percent: usage.cache_hit_percent(),
            low_cache_hit: !explicit_stop
                && self
                    .cache
                    .entry(address.to_owned())
                    .or_default()
                    .finish(turn, cache, usage),
            tool_calls: known.tool_calls,
        };
        known.end = Some(TurnEnd {
            event_id: event.id,
            explicit_stop,
            can_continue: settled == Some(AgentStatus::Idle),
        });
        self.summaries.insert(event.id, (turn, summary));
    }
}

fn event_ms(event: &StoredEvent) -> Option<u64> {
    let EventPayload::Unknown(value) = &event.payload else {
        return None;
    };
    epoch_ms(OffsetDateTime::parse(value["ts"].as_str()?, &Rfc3339).ok()?)
}

fn epoch_ms(time: OffsetDateTime) -> Option<u64> {
    u64::try_from(time.unix_timestamp_nanos().div_euclid(1_000_000)).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::AgentStatus;
    use super::{EventPayload, EventStore, Record, TurnIndex, UsageTotals};

    #[test]
    fn previous_request_route_survives_replay_for_each_turn_and_agent() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        let main = accept(&mut store, 1, "main", None);
        let peer = accept(&mut store, 2, "reviewer", None);
        let mut record = |agent: &str, turn, model: &str, tier: Option<&str>| {
            store
                .append(EventPayload::Unknown(json!({
                    "kind": "runtime.step_prepared", "agent": agent, "turn": turn,
                    "connection": "gateway", "model": model, "protocol": "openai-responses",
                    "url": "http://fixture/v1/responses", "settings": {"service_tier": tier},
                    "endpoint_hash": crate::config::request_url_hash("http://fixture/v1/responses")
                })))
                .unwrap();
            store
                .append(EventPayload::ModelResponse {
                    conversation: agent.into(),
                    turn,
                    ts: "2026-10-01T01:30:02Z".into(),
                    request_id: "req_1".into(),
                    text: "Hello".into(),
                    thinking: None,
                    stop_reason: crate::event::ModelStopReason::EndTurn,
                    input_tokens_total: None,
                    output_tokens_total: None,
                })
                .unwrap();
        };
        record("main", main, "first", None);
        record("reviewer", peer, "peer", Some("flex"));
        finish(&mut store, 4, "main", main, UsageTotals::default());
        let next = accept(&mut store, 5, "main", None);
        store
            .append(EventPayload::Unknown(json!({
                "kind": "runtime.step_prepared", "agent": "main", "turn": next,
                "connection": "gateway", "model": "never returned", "protocol": "openai-responses",
                "url": "http://fixture/v1/responses",
                "endpoint_hash": crate::config::request_url_hash("http://fixture/v1/responses")
            })))
            .unwrap();
        finish(&mut store, 6, "main", next, UsageTotals::default());
        let (index, _) = TurnIndex::read(&path).unwrap();
        let route = |agent, turn| {
            index
                .indexed(agent, turn)
                .unwrap()
                .1
                .last_model_route
                .as_ref()
                .unwrap()
        };
        assert_eq!(route("main", main).model, "first");
        assert_eq!(route("main", main).service_tier(), Some(None));
        assert_eq!(route("reviewer", peer).model, "peer");
        assert_eq!(route("reviewer", peer).service_tier(), Some(Some("flex")));
        assert!(
            index
                .indexed("main", next)
                .unwrap()
                .1
                .last_model_route
                .is_none()
        );
    }

    fn append(store: &mut EventStore, second: u8, record: Record) -> u64 {
        store
            .append(EventPayload::Unknown(json!({
                "kind":"runtime.operation",
                "ts":format!("2026-10-01T01:30:{second:02}Z"),
                "record":record,
            })))
            .unwrap()
            .id
    }

    fn accept(store: &mut EventStore, second: u8, address: &str, turn: Option<u64>) -> u64 {
        append(
            store,
            second,
            Record::InputsAccepted {
                address: address.into(),
                receipt_ids: vec![u64::from(second)],
                message_indices: Vec::new(),
                result_request_ids: Vec::new(),
                turn,
            },
        )
    }

    fn finish(
        store: &mut EventStore,
        second: u8,
        address: &str,
        turn: u64,
        usage: UsageTotals,
    ) -> u64 {
        append(
            store,
            second,
            Record::TurnSettled {
                delegated_preview: None,
                address: address.into(),
                status: AgentStatus::Idle,
                turn: Some(turn),
                output: Some("complete".into()),
                error: None,
                resume_blocked: false,
                usage,
            },
        )
    }

    #[test]
    fn replay_preserves_each_agents_first_admission_and_available_usage() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        let main = accept(&mut store, 1, "main", None);
        let peer = accept(&mut store, 2, "reviewer", None);
        accept(&mut store, 3, "main", Some(main));
        let peer_usage = UsageTotals {
            model_requests: 2,
            unreported_requests: 1,
            input_tokens: Some(50),
            input_reported_requests: 1,
            cache_measured_input_tokens: 50,
            cache_measured_read_tokens: 10,
            ..UsageTotals::default()
        };
        let peer_end = finish(&mut store, 5, "reviewer", peer, peer_usage);
        let main_usage = UsageTotals {
            model_requests: 2,
            input_tokens: Some(80),
            output_tokens: Some(9),
            input_reported_requests: 2,
            output_reported_requests: 2,
            cache_measured_input_tokens: 80,
            cache_measured_read_tokens: 30,
            ..UsageTotals::default()
        };
        let main_end = finish(&mut store, 7, "main", main, main_usage);
        drop(store);

        let (index, cursor) = TurnIndex::read(&path).unwrap();
        assert_eq!(main_end, cursor);
        assert_eq!(Some(1), index.number("main", main));
        assert_eq!(Some(1), index.number("reviewer", peer));
        assert_eq!(None, index.number("reviewer", main));
        let (turn, summary) = index.summary_at(main_end).unwrap();
        assert_eq!(main, turn);
        assert_eq!(Some(6_000), summary.elapsed_ms);
        assert_eq!(Some(80), summary.input_tokens);
        assert_eq!(Some(9), summary.output_tokens);
        assert_eq!(Some(37.5), summary.cache_hit_percent);
        let (turn, summary) = index.summary_at(peer_end).unwrap();
        assert_eq!(peer, turn);
        assert_eq!(Some(3_000), summary.elapsed_ms);
        assert_eq!(None, summary.input_tokens);
        assert_eq!(None, summary.output_tokens);
        assert_eq!(Some(20.0), summary.cache_hit_percent);
    }

    #[test]
    fn cache_warnings_replay_per_agent_and_reset_when_the_prefix_changes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("events.jsonl");
        let mut store = EventStore::open(&path).unwrap();
        let mut settled = Vec::new();
        let mut last_warning = None;
        for (index, (segment, read)) in [
            (1, Some(0)),
            (1, Some(820)),
            (1, Some(370)),
            (1, Some(0)),
            (1, Some(900)),
            (1, None),
            (1, Some(400)),
            (1, Some(200)),
            (2, Some(0)),
        ]
        .into_iter()
        .enumerate()
        {
            let second = index as u8 + 1;
            let turn = accept(&mut store, second, "main", None);
            store
                .append(EventPayload::Unknown(json!({
                    "kind":"runtime.step_prepared", "agent":"main", "turn":turn, "segment":segment,
                    "prefix_hash":"fixed system", "request_id": format!("request-{turn}"),
                })))
                .unwrap();
            let usage = UsageTotals {
                cache_measured_input_tokens: u64::from(read.is_some()) * 1000,
                cache_measured_read_tokens: read.unwrap_or_default(),
                ..UsageTotals::default()
            };
            settled.push(finish(&mut store, second, "main", turn, usage));
            let (replayed, _) = TurnIndex::read(&path).unwrap();
            let warning = replayed.cache["main"].warning();
            if index == 3 {
                let witness = warning.as_ref().unwrap();
                assert_eq!(
                    (0, 370, 2000),
                    (
                        witness.latest_percent,
                        witness.read_tokens,
                        witness.input_tokens
                    )
                );
                last_warning = Some(witness.since_turn);
            } else if index == 7 {
                assert_ne!(last_warning, Some(warning.unwrap().since_turn));
            } else {
                assert!(warning.is_none());
            }
            assert!(!replayed.cache.contains_key("reviewer"));
        }
        let (index, _) = TurnIndex::read(&path).unwrap();
        let flags: Vec<_> = settled
            .iter()
            .map(|id| index.summary_at(*id).unwrap().1.low_cache_hit)
            .collect();
        assert_eq!(
            flags,
            [false, false, true, true, false, false, true, true, false]
        );
    }
}
