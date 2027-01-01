use std::cmp::Reverse;
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use super::{AdmittedMessage, ContextCommit};
use crate::context::runtime::{InstructionNotice, RECENT_SCOPES, RecentDirectory};

#[cfg(test)]
use crate::context::runtime::InstructionState;

/// Only already delivered directory rules can give way to a tight budget.
#[derive(Default)]
pub(in crate::query) struct RecentInstructions(Vec<Arc<InstructionNotice>>);

impl RecentInstructions {
    pub(super) fn select(
        messages: &[AdmittedMessage],
        first_rule: Option<usize>,
        last_response: Option<usize>,
        recent_dirs: &[RecentDirectory],
        retained: &mut HashSet<usize>,
    ) -> Self {
        let mut recent = Self::default();
        let Some(first) = first_rule else {
            return recent;
        };
        let mut seen = HashSet::new();
        let mut recent_slots = RECENT_SCOPES;
        let mut applicable = 0;
        let mut ranked = Vec::new();
        let mut statuses = Vec::new();
        for (index, entry) in messages.iter().enumerate().skip(first).rev() {
            let Some(notice) = &entry.instructions else {
                continue;
            };
            let pending = last_response.is_none_or(|response| index > response);
            // A removal, failed read or omission supersedes the earlier
            // text just as a new version does. The empty scope is a single
            // batch overflow notice, never an active directory.
            if !seen.insert(notice.scope.as_str()) {
                continue;
            }
            if pending {
                retained.insert(index);
            }
            if notice.scope.is_empty() {
                continue;
            }
            // A checkpoint may quote a withdrawn rule. Keep its superseding
            // status alongside the checkpoint, even after the first delivery.
            if notice.scope == "." {
                retained.insert(index);
                continue;
            }
            if pending {
                // The reverse scan visits every pending notice before the
                // first delivered one. Even an oversized pending set survives.
                if notice.has_rules() {
                    recent_slots = recent_slots.saturating_sub(1);
                }
                continue;
            }

            // Revisiting an unchanged directory produces no new notice. Rank
            // by actual access first, with the nearest applicable scope first.
            // Equal ranks retain the reverse admission order.
            let scope = Path::new(&notice.scope);
            let position = recent_dirs
                .iter()
                .position(|dir| Path::new(&dir.path).starts_with(scope));
            if !notice.has_rules() {
                // A delivered withdrawal must not evict another directory's
                // active rules. Release these bounded reminders first.
                if position.is_some() && statuses.len() < RECENT_SCOPES {
                    retained.insert(index);
                    statuses.push(Arc::clone(notice));
                }
                continue;
            }
            let priority = match position {
                Some(position) => {
                    applicable += 1;
                    (position, Reverse(scope.components().count()))
                }
                None => (recent_dirs.len(), Reverse(0)),
            };
            // The recency limit counts paths, not levels in their ancestry.
            let available = recent_slots.max(applicable);
            let slot = ranked.partition_point(|(other, _, _)| *other <= priority);
            if slot < available {
                ranked.insert(slot, (priority, index, notice));
                ranked.truncate(available);
            }
        }
        for (_, index, notice) in ranked {
            retained.insert(index);
            recent.0.push(Arc::clone(notice));
        }
        recent.0.extend(statuses);
        recent
    }

    pub(in crate::query) fn release_lowest_priority(
        &mut self,
        candidate: &mut ContextCommit,
    ) -> bool {
        let Some(released) = self.0.pop() else {
            return false;
        };
        // Selection and Skill restoration can move the original ordinal.
        let messages = Arc::make_mut(&mut candidate.messages);
        let index = messages
            .iter()
            .position(|entry| {
                entry
                    .instructions
                    .as_ref()
                    .is_some_and(|notice| Arc::ptr_eq(notice, &released))
            })
            .expect("the selected directory rule survives into the candidate");
        messages.remove(index);
        if released.has_rules() {
            for dir in Arc::make_mut(&mut candidate.recent_dirs) {
                dir.set_released(&released.scope, true);
            }
        }
        candidate.checkpointed_messages += 1;
        if index < candidate.current_input {
            candidate.current_input -= 1;
        }
        true
    }
}

#[cfg(test)]
fn rule(scope: &str, state: InstructionState) -> AdmittedMessage {
    AdmittedMessage {
        turn: 1,
        origin: super::MessageOrigin::ProjectInstructions,
        message: super::CanonicalMessage::user_text(format!("{scope} {state:?}")),
        instructions: Some(Arc::new(InstructionNotice {
            scope: scope.to_owned(),
            sources: if state == InstructionState::Active {
                vec![crate::context::FileSource {
                    path: format!("{scope}/AGENTS.md"),
                    hash: "sha256:example".into(),
                }]
            } else {
                Vec::new()
            },
            state,
        })),
        admitted_at: 1,
    }
}

#[test]
fn recent_access_prefers_the_nearest_ancestor_then_fills_by_latest_change() {
    let messages = ["src", "src/api", "ui", "docs", "changes", "src/a"]
        .map(|scope| rule(scope, InstructionState::Active));
    let mut retained = HashSet::new();
    let selected = RecentInstructions::select(
        &messages,
        Some(0),
        Some(messages.len()),
        &["src/api/models", "ui"].map(|path| RecentDirectory {
            path: path.into(),
            event: 1,
            released: 0,
        }),
        &mut retained,
    );
    let order: Vec<_> = selected.0.iter().map(|rule| rule.scope.as_str()).collect();
    // "src/a" is not an ancestor. It wins the last slot only by recency.
    assert_eq!(order, ["src/api", "src", "ui", "src/a"]);
    assert_eq!(retained, HashSet::from([0, 1, 2, 5]));
}

#[test]
fn budget_releases_delivered_directories_without_reinstating_superseded_text() {
    use super::{OwnedRequestBase, model_history};
    use crate::context::CanonicalMessage;
    use crate::context::runtime::MessageOrigin;
    use InstructionState::{Active, Omitted, Unavailable};

    let messages = vec![
        rule(".", Active),
        rule("private", Active),
        rule("first", Active),
        rule("private", Unavailable),
        rule("second", Active),
        rule("large", Active),
        AdmittedMessage {
            turn: 1,
            origin: MessageOrigin::Response,
            message: CanonicalMessage::assistant(Vec::new()),
            admitted_at: 2,
            instructions: None,
        },
        rule("large", Omitted),
        rule("pending", Active),
        rule("", Omitted),
        AdmittedMessage {
            turn: 2,
            origin: MessageOrigin::Input,
            message: CanonicalMessage::user_text("Continue."),
            admitted_at: 3,
            instructions: None,
        },
    ];
    let mut retained = HashSet::from([10]);
    let dirs = vec![RecentDirectory {
        path: "first/files".into(),
        event: 1,
        released: 0,
    }];
    let mut recent = RecentInstructions::select(&messages, Some(0), Some(6), &dirs, &mut retained);
    assert_eq!(retained, HashSet::from([0, 2, 4, 7, 8, 9, 10]));
    let mut candidate = super::checkpoint_fixture(messages);
    candidate.recent_dirs = Arc::new(dirs);
    let task = OwnedRequestBase::new(
        Arc::clone(&candidate.segment),
        model_history(&candidate.messages),
        &candidate.messages[10].message,
        None,
        10,
    )
    .unwrap();
    candidate.apply_checkpoint(2, "summary".into(), &retained, 11);
    let mut request = candidate.compacted_request(&task);
    for expected in [
        vec![".", "first", "large", "pending", ""],
        vec![".", "large", "pending", ""],
    ] {
        let before = request.estimated_input_tokens(None);
        assert!(recent.release_lowest_priority(&mut candidate));
        request = candidate.compacted_request(&task);
        assert!(request.estimated_input_tokens(None) < before);
        let scopes: Vec<_> = candidate
            .messages
            .iter()
            .filter_map(|entry| {
                entry
                    .instructions
                    .as_ref()
                    .map(|notice| notice.scope.as_str())
            })
            .collect();
        assert_eq!(expected, scopes);
        assert_eq!(
            CanonicalMessage::user_text("Continue."),
            request.request().history[request.current_user_index()]
        );
    }
    assert!(!recent.release_lowest_priority(&mut candidate));
    assert_eq!(candidate.recent_dirs[0].released, 1 << 1);
    assert_eq!(6, candidate.checkpointed_messages);
}
