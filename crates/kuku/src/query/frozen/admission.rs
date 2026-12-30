use std::collections::{BTreeSet, HashMap, HashSet};

use crate::context::runtime::{AdmittedMessage, ConfirmedCatalog, MessageOrigin, ToolCalls};
use crate::context::{CanonicalMessage, MessageBlock};
use crate::skill::definition::SkillSource;
use crate::skill::registry::SkillRegistry;
use crate::skill::session::{admission_body, admission_key, admitted_body, read_catalog_id};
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
    // A retry can execute a batch or summarize earlier work without writing
    // another input. Empty failures must not evict either kind of evidence.
    let first = accepted.iter().copied().min().unwrap_or(current);
    let work_turns = messages
        .iter()
        .filter(|entry| {
            (first..current).contains(&entry.turn)
                && matches!(
                    entry.origin,
                    MessageOrigin::ToolResults | MessageOrigin::Checkpoint
                )
        })
        .map(|entry| entry.turn)
        .collect::<HashSet<_>>();
    let active = |turn| turn >= current || accepted.contains(&turn) || work_turns.contains(&turn);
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

fn reused_revision<'a>(
    registry: Option<&'a SkillRegistry>,
    current_turn: bool,
    facts: &serde_json::Value,
    loaded: impl FnOnce(&str) -> bool,
) -> Option<&'a str> {
    let registry = registry?;
    let def = registry.get(facts["name"].as_str()?)?;
    if facts["revision"] != def.hash || facts["source"] != def.source.as_str() {
        return None;
    }
    // A journal snapshot pins the bundle before its directory exists.
    // It can confirm a retained body but cannot supply a usable location.
    let same_source = match def.source {
        SkillSource::Builtin => {
            (current_turn || facts["version"].as_str() == registry.docs_bundle())
                && (def.source_path.is_some() || loaded(&def.name))
        }
        _ => current_turn || facts["skill_directory"].as_str() == def.source_path.as_deref(),
    };
    same_source.then_some(def.name.as_str())
}

// A discovery page alone must not pull every previously loaded body into
// the successor. Leave the original bytes intact unless a true flag expired.
fn update_skill_page(text: &str, mut loaded: impl FnMut(&str) -> bool) -> Option<String> {
    let mut page = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let mut changed = false;
    for row in page.get_mut("skills")?.as_array_mut()? {
        if row["loaded"] == true && row["name"].as_str().is_some_and(|name| !loaded(name)) {
            row["loaded"] = false.into();
            changed = true;
        }
    }
    changed.then(|| page.to_string())
}

/// Admit selected Skills and, only after dropping history, repair the
/// dependencies of surviving tool results. Never rewrite a committed prefix.
pub(super) fn admit_skills(
    pending: &TurnState,
    messages: &mut Vec<AdmittedMessage>,
    prelude: &[CanonicalMessage],
    successor: bool,
    confirmed: Option<&ConfirmedCatalog>,
) -> Result<(Vec<String>, bool)> {
    let mut needed = Vec::new();
    if !pending.input_skills.is_empty() {
        if pending.selection.no_skills {
            return Err(Error::InvalidArgument(
                "selected input skill cannot load while skills are disabled".into(),
            ));
        }
        let at = input_admissions(messages, pending.turn, pending.resume_input_turn)
            .next_back()
            .map_or(pending.turn, |message| message.admitted_at);
        needed.extend(
            pending
                .input_skills
                .iter()
                .map(|name| (name.as_str(), pending.turn, at)),
        );
    }
    if needed.is_empty() && !successor {
        return Ok((Vec::new(), false));
    }
    let mut bodies = prelude
        .iter()
        .flat_map(|message| &message.blocks)
        .filter_map(admitted_body)
        .collect::<HashSet<_>>();
    let mut calls = ToolCalls::default();
    let mut reused = Vec::new();
    let mut pages = Vec::new();
    for entry in messages.iter_mut() {
        if !successor || entry.origin != MessageOrigin::ToolResults {
            if entry.origin == MessageOrigin::Response && successor {
                calls = ToolCalls::new(&entry.message.blocks);
            }
            bodies.extend(entry.message.blocks.iter().filter_map(admitted_body));
            continue;
        }
        for block in &mut entry.message.blocks {
            let MessageBlock::ToolResult(result) = block else {
                bodies.extend(admitted_body(block));
                continue;
            };
            let tool = calls.name(result);
            if result.status != "ok" || result.truncated {
                continue;
            }
            match tool {
                "list_skills" | "search_skills" => pages.push(&mut result.model_content),
                "use_skill"
                    if result
                        .structured
                        .as_ref()
                        .is_some_and(|facts| facts["reused"] == true) =>
                {
                    reused.push((entry.turn, entry.admitted_at, result));
                }
                _ => bodies.extend(admission_key(&result.model_content)),
            }
        }
    }
    if needed.is_empty() && reused.is_empty() && pages.is_empty() {
        return Ok((Vec::new(), false));
    }
    // Manual compaction has no live registry. Only consult the snapshot
    // already admitted by this Agent, without discovering new packages.
    let snapshot = if pending.skill_registry.is_none() && !pending.selection.no_skills {
        confirmed
            .map(|catalog| read_catalog_id(&pending.events_path, &catalog.id))
            .transpose()?
    } else {
        None
    };
    let visible = |body: &str| admission_key(body).is_some_and(|key| bodies.contains(key));
    let registry = pending.skill_registry.as_ref().or(snapshot.as_ref());
    let mut loaded = HashMap::new();
    let is_loaded = |cache: &mut HashMap<String, bool>, name: &str| {
        *cache.entry(name.to_owned()).or_insert_with(|| {
            registry
                .and_then(|r| admission_body(r, name))
                .is_some_and(|body| visible(&body))
        })
    };
    let mut changed = false;
    for (turn, admitted_at, result) in reused {
        let facts = result.structured.as_ref().expect("checked Skill reuse");
        if let Some(name) = reused_revision(registry, turn == pending.turn, facts, |name| {
            is_loaded(&mut loaded, name)
        }) {
            needed.push((name, turn, admitted_at));
        } else {
            result.model_content = "Skill reuse expired for this context. Call use_skill again with the same skill_name for the full instructions and directory.".into();
            result.summary.clone_from(&result.model_content);
            result.structured = None;
            changed = true;
        }
    }

    let mut selected = Vec::new();
    let mut additions = Vec::new();
    for (index, (name, turn, admitted_at)) in needed.into_iter().enumerate() {
        if loaded.insert(name.to_owned(), true) == Some(true) {
            continue;
        }
        let body = registry
            .and_then(|registry| admission_body(registry, name))
            .ok_or_else(|| {
                Error::InvalidArgument(format!("selected input skill '{name}' was not found"))
            })?;
        if !visible(&body) {
            if index < pending.input_skills.len() {
                selected.push(name.to_owned());
            }
            additions.push(AdmittedMessage {
                instructions: None,
                turn,
                admitted_at,
                origin: MessageOrigin::Runtime,
                message: CanonicalMessage::user_text(body),
            });
        }
    }
    for page in pages {
        if let Some(text) = update_skill_page(page, |name| is_loaded(&mut loaded, name)) {
            *page = text;
            changed = true;
        }
    }
    changed |= !additions.is_empty();
    messages.extend(additions);
    Ok((selected, changed))
}
