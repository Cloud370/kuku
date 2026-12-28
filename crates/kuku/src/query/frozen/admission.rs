use std::collections::{BTreeSet, HashSet};

use crate::context::runtime::{AdmittedMessage, MessageOrigin};
use crate::context::{CanonicalMessage, MessageBlock};
use crate::skill::session::{admission_body, has_admission};
use crate::{Error, Result};

use super::TurnState;

pub(super) fn model_history(messages: &[AdmittedMessage], turn: u64) -> Vec<CanonicalMessage> {
    let media_turn = messages
        .iter()
        .map(|admitted| admitted.turn)
        .filter(|candidate| *candidate < turn)
        .max()
        .unwrap_or(turn);
    messages
        .iter()
        .map(|admitted| {
            let mut message = admitted.message.clone();
            if admitted.turn < media_turn {
                for block in &mut message.blocks {
                    if let MessageBlock::ToolResult(result) = block {
                        if result
                            .structured
                            .as_ref()
                            .is_some_and(|facts| facts["kind"] == "image_view")
                        {
                            result.structured = None;
                        }
                    }
                }
            }
            message
        })
        .collect()
}

pub(super) fn select_turns(
    messages: &mut Vec<AdmittedMessage>,
    current: u64,
    accepted: &HashSet<u64>,
    keep: usize,
) {
    // A retry can re-admit several inputs without rewriting their original
    // messages. Their Turns are active work, outside the history allowance.
    let active = |turn| turn >= current || accepted.contains(&turn);
    let mut retained = BTreeSet::new();
    for message in messages.iter().filter(|message| !active(message.turn)) {
        retained.insert(message.turn);
        if retained.len() > keep {
            retained.pop_first();
        }
    }
    messages.retain(|message| active(message.turn) || retained.contains(&message.turn));
}

pub(super) fn input_admissions(
    messages: &[AdmittedMessage],
    turn: u64,
    resume_input_turn: Option<u64>,
) -> impl DoubleEndedIterator<Item = &AdmittedMessage> {
    messages.iter().filter(move |entry| {
        entry.origin == MessageOrigin::Input
            && (entry.turn == turn || Some(entry.turn) == resume_input_turn)
    })
}

pub(super) fn append_input_skills(
    pending: &TurnState,
    messages: &mut Vec<AdmittedMessage>,
    prelude: &[CanonicalMessage],
) -> Result<Vec<String>> {
    let mut names = pending.input_skills.clone();
    if names.is_empty() {
        return Ok(names);
    }
    if pending.selection.no_skills {
        return Err(Error::InvalidArgument(
            "selected input skill cannot load while skills are disabled".into(),
        ));
    }
    let admitted_at = input_admissions(messages, pending.turn, pending.resume_input_turn)
        .next_back()
        .map_or(pending.turn, |message| message.admitted_at);
    let mut seen = BTreeSet::new();
    names.retain(|name| seen.insert(name.clone()));
    let mut admitted = Vec::new();
    for name in names {
        let registry = pending.skill_registry.as_ref();
        let body = registry
            .and_then(|registry| admission_body(registry, &name))
            .ok_or_else(|| {
                Error::InvalidArgument(format!("selected input skill '{name}' was not found"))
            })?;
        if prelude
            .iter()
            .chain(messages.iter().map(|admitted| &admitted.message))
            .any(|message| has_admission(message, &body))
        {
            continue;
        }
        admitted.push(name);
        messages.push(AdmittedMessage {
            turn: pending.turn,
            origin: MessageOrigin::Runtime,
            message: CanonicalMessage::user_text(body),
            admitted_at,
        });
    }
    Ok(admitted)
}
