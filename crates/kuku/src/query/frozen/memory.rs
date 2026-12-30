//! Only corrections to frozen notes enter the suffix. The Markdown and its
//! provenance are otherwise read only when assembling a fresh prelude.

use std::collections::HashSet;

use serde::Deserialize;

use super::{AdmittedMessage, CanonicalMessage, MessageOrigin, TurnState};
use crate::Result;
use crate::context::MessageBlock;
use crate::context::runtime::{ContextCursor, ToolCalls};
use crate::memory::{MemoryScope, MemoryStatus, MemoryUpdate, store::MemoryStore};

fn notice(scope: MemoryScope, before: Option<&str>, after: Option<&str>) -> MessageBlock {
    MessageBlock::Text(crate::memory::correction_text(scope, before, after))
}

pub(super) async fn append_updates(
    pending: &mut TurnState,
    cursor: &ContextCursor,
    messages: &mut Vec<AdmittedMessage>,
    frozen_head: usize,
) -> Result<()> {
    let mut changes = Vec::new();
    let mut verified = None;
    let mut delivered = None;
    for (admitted_at, value) in cursor.memory_updates() {
        let update = MemoryUpdate::deserialize(value)?;
        let Some((before, mut after)) = update.applied_text(false) else {
            continue;
        };
        let edit = &update.change.edit;
        let visible = match edit.scope {
            MemoryScope::Global => pending.conversation.is_main(),
            MemoryScope::Project => update.workspace == pending.workspace,
        };
        if !visible {
            continue;
        }
        // Only a complete, matching result in the unconfirmed suffix can
        // deliver this correction in place of the durable operation. In
        // particular a batch preview, missing result or rewind cannot.
        if update.status == MemoryStatus::Saved
            && delivered
                .get_or_insert_with(|| {
                    let mut tools = MemoryTools::default();
                    let mut ids = HashSet::new();
                    for entry in &messages[frozen_head..] {
                        ids.extend(tools.receipts(entry).map(|receipt| receipt.id));
                    }
                    ids
                })
                .contains(&update.id)
        {
            continue;
        }
        // A human can edit entries the prelude intentionally withheld. Do
        // not introduce the hidden text merely to describe its removal.
        let before = before.filter(|text| {
            !cursor
                .segment
                .iter()
                .flat_map(|segment| segment.memory.iter())
                .filter(|doc| doc.scope == edit.scope)
                .flat_map(|doc| &doc.entries)
                .any(|entry| entry.stale && entry.text == *text)
        });
        // Undo can restore a source-backed entry whose file has since changed.
        // Check only these exceptional restorations and new sourced corrections,
        // at most once per batch. Never admit unrelated additions from this read.
        if edit.scope == MemoryScope::Project
            && after.is_some()
            && (update.status == MemoryStatus::Undone || edit.reference.is_some())
        {
            if verified.is_none() {
                let home = pending.kuku_home.clone();
                let workspace = pending.workspace.clone();
                let limit = pending
                    .session
                    .inner
                    .options
                    .limits
                    .workspace_io
                    .context_file_bytes;
                verified = Some(
                    tokio::task::spawn_blocking(move || {
                        MemoryStore::new(&home, &workspace, limit)
                            .read(MemoryScope::Project)
                            .into_iter()
                            .flat_map(|doc| doc.entries)
                            .filter(|entry| !entry.stale)
                            .map(|entry| entry.text)
                            .collect::<HashSet<_>>()
                    })
                    .await
                    .map_err(std::io::Error::other)?,
                );
            }
            after = after.filter(|text| {
                verified
                    .as_ref()
                    .is_some_and(|entries| entries.contains(*text))
            });
        }
        if before.is_none() && after.is_none() {
            continue;
        }
        changes.push(AdmittedMessage {
            instructions: None,
            turn: pending.turn,
            origin: MessageOrigin::Memory,
            message: CanonicalMessage::user(vec![notice(edit.scope, before, after)]),
            admitted_at,
        });
    }
    if !changes.is_empty() {
        // Keep a new input last and never split a tool call from its results.
        let index = messages
            .iter()
            .enumerate()
            .skip(frozen_head)
            .find(|(_, message)| message.turn == pending.turn && message.origin.is_input())
            .map_or(messages.len(), |(index, _)| {
                super::admission::before_input(messages, index)
            });
        messages.splice(index..index, changes);
    }
    Ok(())
}

/// A fresh prelude already reflects the latest notes, including any undo.
/// Keep historical tool results, but expire their role as corrections to
/// the previous prelude before a later checkpoint can revive them.
pub(super) fn reset_corrections(entry: &mut AdmittedMessage) {
    if entry.origin == MessageOrigin::ToolResults {
        for block in &mut entry.message.blocks {
            if let MessageBlock::ToolResult(result) = block
                && let Some(fields) = result
                    .structured
                    .as_mut()
                    .and_then(serde_json::Value::as_object_mut)
            {
                fields.remove("correction");
            }
        }
    }
}

#[derive(Deserialize)]
struct Receipt {
    id: String,
    status: MemoryStatus,
    scope: MemoryScope,
    before: String,
    text: Option<String>,
}

#[derive(Default)]
pub(super) struct MemoryTools<'a>(ToolCalls<'a>);

impl<'a> MemoryTools<'a> {
    fn receipts(&mut self, entry: &'a AdmittedMessage) -> impl Iterator<Item = Receipt> + '_ {
        if entry.origin == MessageOrigin::Response {
            self.0 = ToolCalls::new(&entry.message.blocks);
        }
        entry.message.blocks.iter().filter_map(|block| {
            let MessageBlock::ToolResult(result) = block else {
                return None;
            };
            if self.0.name(result) != "update_memory"
                || result.status != "ok"
                || result.truncated
                || !result
                    .structured
                    .as_ref()
                    .is_some_and(|fields| fields["correction"] == true)
            {
                return None;
            }
            let receipt = serde_json::from_str::<Receipt>(&result.model_content).ok()?;
            (receipt.status == MemoryStatus::Saved).then_some(receipt)
        })
    }

    /// A checkpoint can drop a complete receipt that originally delivered
    /// the correction. Carry just its change into the successor.
    pub(super) fn correction(&mut self, entry: &'a AdmittedMessage) -> Option<AdmittedMessage> {
        let changes = self
            .receipts(entry)
            .map(|receipt| {
                notice(
                    receipt.scope,
                    Some(&receipt.before),
                    receipt.text.as_deref(),
                )
            })
            .collect::<Vec<_>>();
        (!changes.is_empty()).then(|| AdmittedMessage {
            instructions: None,
            turn: entry.turn,
            origin: MessageOrigin::Memory,
            message: CanonicalMessage::user(changes),
            admitted_at: entry.admitted_at,
        })
    }
}
