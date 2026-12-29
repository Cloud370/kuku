//! Only corrections to frozen notes enter the suffix. The Markdown and its
//! provenance are otherwise read only when assembling a fresh prelude.

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::json;

use super::{AdmittedMessage, CanonicalMessage, MessageOrigin, TurnState};
use crate::Result;
use crate::context::MessageBlock;
use crate::context::runtime::ContextCursor;
use crate::memory::{MemoryScope, MemoryStatus, MemoryUpdate, store::MemoryStore};

fn notice(scope: MemoryScope, before: Option<&str>, after: Option<&str>) -> MessageBlock {
    let update = json!({"scope": scope, "before": before, "after": after});
    MessageBlock::Text(format!(
        "<kuku_memory_update>\n{update}\n</kuku_memory_update>"
    ))
}

pub(super) async fn append_updates(
    pending: &mut TurnState,
    cursor: &ContextCursor,
    messages: &mut Vec<AdmittedMessage>,
    frozen_head: usize,
) -> Result<()> {
    let mut changes = Vec::new();
    let mut verified = None;
    for (admitted_at, value) in cursor.memory_updates() {
        let update = MemoryUpdate::deserialize(value)?;
        let edit = update.change.edit;
        let visible = match edit.scope {
            MemoryScope::Global => pending.conversation.is_main(),
            MemoryScope::Project => update.workspace == pending.workspace,
        };
        if !visible {
            continue;
        }
        let (before, mut after) = match update.status {
            MemoryStatus::Saved if edit.before.is_some() => (edit.before, edit.after),
            MemoryStatus::Undone => (edit.after, edit.before),
            _ => continue,
        };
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
                    .is_some_and(|entries| entries.contains(text))
            });
        }
        if before.is_none() && after.is_none() {
            continue;
        }
        changes.push(AdmittedMessage {
            instructions: None,
            turn: pending.turn,
            origin: MessageOrigin::Memory,
            message: CanonicalMessage::user(vec![notice(
                edit.scope,
                before.as_deref(),
                after.as_deref(),
            )]),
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

/// A checkpoint may omit the tool result that superseded an
/// instruction still present in the prelude. Carry only that local change.
#[derive(Default)]
pub(super) struct DiscardedTools {
    memory_calls: HashSet<String>,
}

impl DiscardedTools {
    pub(super) fn correction(&mut self, entry: &AdmittedMessage) -> Option<AdmittedMessage> {
        let mut changes = Vec::new();
        for block in &entry.message.blocks {
            match block {
                MessageBlock::ToolUse(call) if call.name == "update_memory" => {
                    self.memory_calls.insert(call.id.clone());
                }
                MessageBlock::ToolResult(result)
                    if self.memory_calls.remove(&result.tool_call_id)
                        && result.status == "ok"
                        && !result.truncated =>
                {
                    #[derive(Deserialize)]
                    struct Receipt {
                        status: MemoryStatus,
                        scope: MemoryScope,
                        before: String,
                        text: Option<String>,
                    }
                    if let Ok(receipt) = serde_json::from_str::<Receipt>(&result.model_content)
                        && receipt.status == MemoryStatus::Saved
                    {
                        changes.push(notice(
                            receipt.scope,
                            Some(&receipt.before),
                            receipt.text.as_deref(),
                        ));
                    }
                }
                _ => {}
            }
        }
        (!changes.is_empty()).then(|| AdmittedMessage {
            instructions: None,
            turn: entry.turn,
            origin: MessageOrigin::Memory,
            message: CanonicalMessage::user(changes),
            admitted_at: entry.admitted_at,
        })
    }
}
