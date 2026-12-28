use std::collections::HashSet;

use crate::event::{EventPayload, StoredEvent};

use super::address::ConversationAddress;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnState {
    pub turn: u64,
}

pub fn conversation_events<'a>(
    events: &'a [StoredEvent],
    address: &ConversationAddress,
) -> Vec<&'a StoredEvent> {
    events
        .iter()
        .filter(|event| {
            event
                .payload
                .agent_address()
                .is_none_or(|conversation| conversation == address.as_str())
        })
        .collect()
}

pub fn active_turn(events: &[StoredEvent], address: &ConversationAddress) -> Option<TurnState> {
    let mut terminal_turns = HashSet::new();
    let mut started_turns = Vec::new();

    for event in conversation_events(events, address) {
        if let EventPayload::TurnStarted { turn, .. } = &event.payload {
            started_turns.push(*turn);
        } else if let Some((_, turn)) = event.payload.terminal_turn() {
            terminal_turns.insert(turn);
        }
    }

    started_turns
        .into_iter()
        .rev()
        .find(|turn| !terminal_turns.contains(turn))
        .map(|turn| TurnState { turn })
}

#[cfg(test)]
mod tests {
    use super::{TurnState, active_turn, conversation_events};
    use crate::conversation::address::ConversationAddress;
    use crate::event::{EventPayload, StoredEvent};

    fn event(id: u64, payload: EventPayload) -> StoredEvent {
        StoredEvent { id, payload }
    }

    fn started(id: u64, conversation: &str, turn: u64) -> StoredEvent {
        event(
            id,
            EventPayload::TurnStarted {
                ts: "t".into(),
                conversation: conversation.into(),
                turn,
            },
        )
    }

    fn completed(id: u64, conversation: &str, turn: u64) -> StoredEvent {
        event(
            id,
            crate::event::history::successful_settlement(conversation, turn, "done"),
        )
    }

    #[test]
    fn active_turn_is_scoped_per_conversation() {
        let review = ConversationAddress::parse("review").unwrap();
        let explore = ConversationAddress::parse("explore").unwrap();
        let events = vec![
            started(3, "review", 1),
            started(4, "explore", 1),
            completed(5, "explore", 1),
            started(6, "explore", 2),
        ];

        assert_eq!(active_turn(&events, &review), Some(TurnState { turn: 1 }));
        assert_eq!(active_turn(&events[..3], &explore), None);
        assert_eq!(active_turn(&events, &explore), Some(TurnState { turn: 2 }));
    }

    #[test]
    fn conversation_events_scope_model_responses_to_their_agent() {
        let review = ConversationAddress::parse("review").unwrap();
        let response = |id, conversation: &str| {
            event(
                id,
                EventPayload::ModelResponse {
                    conversation: conversation.into(),
                    turn: 1,
                    ts: "t".into(),
                    request_id: "req_1".into(),
                    text: "answer".into(),
                    thinking: None,
                    stop_reason: crate::event::ModelStopReason::EndTurn,
                    input_tokens_total: None,
                    output_tokens_total: None,
                },
            )
        };
        let events = vec![response(1, "review"), response(2, "explore")];

        let ids = conversation_events(&events, &review)
            .into_iter()
            .map(|event| event.id)
            .collect::<Vec<_>>();

        assert_eq!(ids, vec![1]);
    }
}
