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
    // Resolve replacements before filtering Turns. Keeping a retry's original
    // input must never revive a rule withdrawn in a later, discarded Turn.
    let mut scopes = HashSet::new();
    let mut latest = HashSet::new();
    for (index, entry) in messages.iter().enumerate().rev() {
        if let Some(rule) = &entry.instructions
            && scopes.insert(&rule.scope)
        {
            latest.insert(index);
        }
    }
    // Filter in place. A discarded Turn may have introduced the channel of
    // a later retained input, possibly with unrelated deliveries in between.
    let mut channels = ChannelSelection::default();
    let mut write = 0;
    for index in 0..messages.len() {
        let entry = &messages[index];
        if entry.instructions.is_some() && !latest.contains(&index) {
            continue;
        }
        if entry.origin == MessageOrigin::InputChannel {
            channels.pending = Some(index);
            continue;
        }
        if !active(entry.turn) && !retained.contains(&entry.turn) {
            continue;
        }
        if entry.origin == MessageOrigin::Input
            && let Some(notice) = channels.take_notice(messages, &messages[..write])
        {
            messages.swap(write, notice);
            messages[write].turn = messages[index].turn;
            messages[write].admitted_at = messages[index].admitted_at;
            write += 1;
        }
        // A delivery can move into the pending notice's slot before the
        // next user input. Keep track of where the swap leaves that notice.
        if channels.pending == Some(write) {
            channels.pending = Some(index);
        }
        messages.swap(write, index);
        write += 1;
    }
    messages.truncate(write);
}

/// A successor can omit any number of channel switches. Carry the exact
/// admitted fact to the first surviving user input only if still needed.
#[derive(Default)]
pub(super) struct ChannelSelection {
    pub(super) pending: Option<usize>,
    visible: Option<usize>,
}

impl ChannelSelection {
    pub(super) fn take_notice(
        &mut self,
        source: &[AdmittedMessage],
        selected: &[AdmittedMessage],
    ) -> Option<usize> {
        let pending = self.pending.take()?;
        let previous = self
            .visible
            .and_then(|index| selected[index].input_channel());
        if previous == source[pending].input_channel() {
            return None;
        }
        self.visible = Some(selected.len());
        Some(pending)
    }
}

pub(super) fn before_input(messages: &[AdmittedMessage], index: usize) -> usize {
    if index > 0 && messages[index - 1].origin == MessageOrigin::InputChannel {
        index - 1
    } else {
        index
    }
}

pub(super) fn input_admissions(
    messages: &[AdmittedMessage],
    turn: u64,
    resume_input_turn: Option<u64>,
) -> impl DoubleEndedIterator<Item = &AdmittedMessage> {
    messages.iter().filter(move |entry| {
        entry.origin.is_input() && (entry.turn == turn || Some(entry.turn) == resume_input_turn)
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
            instructions: None,
        });
    }
    Ok(admitted)
}
