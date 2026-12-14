use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{ContextCommit, MessageOrigin, OwnedRequestBase, model_history};
use crate::Result;
use crate::context::runtime::AdmittedMessage;
use crate::context::{CanonicalMessage, MessageBlock};
use crate::event::{EventPayload, EventStore};
use crate::query::request::estimated_message_tokens;
use crate::query::types::{FailedCompaction, PendingRun};

const CHECKPOINT_TOOL_PREVIEW_BYTES: usize = 2048;

impl ContextCommit {
    pub(in crate::query) fn failed_compaction(&self, material_tokens: u32) -> FailedCompaction {
        FailedCompaction {
            segment: self.segment.id,
            signature: self.segment.signature.clone(),
            material_tokens,
        }
    }

    pub(in crate::query) fn matches_failed_compaction(&self, failure: &FailedCompaction) -> bool {
        failure.segment == self.segment.id && failure.signature == self.segment.signature
    }

    pub(in crate::query) fn checkpoint_source_head(&self) -> u64 {
        self.source_head
    }

    pub(in crate::query) fn checkpointed_messages(&self) -> usize {
        self.checkpointed_messages
    }

    pub(in crate::query) fn record_checkpoint(
        &mut self,
        pending: &mut PendingRun,
        completion: serde_json::Value,
    ) -> Result<bool> {
        let Some(segment) = super::commit_context(pending, self.clone(), completion, true)? else {
            return Ok(false);
        };
        Arc::make_mut(&mut self.segment).id = segment;
        self.checkpoint_file_delta = Default::default();
        self.new_segment = false;
        self.prefix_context_head = self.messages.len();
        Ok(true)
    }

    pub(in crate::query) fn can_checkpoint(&self) -> bool {
        let mut open_calls = HashSet::new();
        let mut has_response = false;
        for entry in &self.messages {
            for block in &entry.message.blocks {
                match block {
                    MessageBlock::ToolUse(call) => {
                        if !open_calls.insert(call.id.as_str()) {
                            return false;
                        }
                    }
                    MessageBlock::ToolResult(result)
                        if !open_calls.remove(result.tool_call_id.as_str()) =>
                    {
                        return false;
                    }
                    _ => {}
                }
            }
            has_response |= entry.origin == MessageOrigin::Response;
        }
        has_response && open_calls.is_empty()
    }

    pub(in crate::query) fn checkpoint_source(&self, turn: u64) -> Vec<CanonicalMessage> {
        model_history(&self.messages, turn)
    }

    pub(in crate::query) fn checkpoint_evidence(
        &self,
        retained: &HashSet<usize>,
        preview_bytes: Option<usize>,
    ) -> Vec<CanonicalMessage> {
        let handoff = self
            .segment
            .handoff_prelude
            .and_then(|index| self.segment.prelude.get(index));
        let history = self
            .messages
            .iter()
            .enumerate()
            .filter(|(index, _)| !retained.contains(index))
            .map(|(_, entry)| &entry.message);
        handoff
            .into_iter()
            .chain(history)
            .filter_map(|message| {
                let mut message = message.clone();
                message.blocks.retain_mut(|block| match block {
                    MessageBlock::Thinking(_) | MessageBlock::ProviderReplay { .. } => false,
                    MessageBlock::ToolResult(result) => {
                        result.structured = None;
                        let limit = preview_bytes.unwrap_or(CHECKPOINT_TOOL_PREVIEW_BYTES);
                        result.truncated |= excerpt(&mut result.model_content, limit);
                        if let Some(limit) = preview_bytes {
                            excerpt(&mut result.summary, limit);
                        }
                        true
                    }
                    MessageBlock::Text(text) => {
                        if let Some(limit) = preview_bytes {
                            excerpt(text, limit);
                        }
                        true
                    }
                    MessageBlock::ToolUse(call) => {
                        if let Some(limit) = preview_bytes {
                            let mut args = call.args.to_string();
                            if excerpt(&mut args, limit) {
                                call.args = serde_json::Value::String(args);
                            }
                        }
                        true
                    }
                    _ => true,
                });
                (!message.blocks.is_empty()).then_some(message)
            })
            .collect()
    }

    pub(in crate::query) fn checkpoint_active_goal(&self, retained: &HashSet<usize>) -> String {
        let mut goal = self
            .messages
            .iter()
            .enumerate()
            .filter(|(index, entry)| {
                retained.contains(index) && entry.origin == MessageOrigin::Input
            })
            .flat_map(|(_, entry)| &entry.message.blocks)
            .filter_map(|block| match block {
                MessageBlock::Text(text) => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        excerpt(&mut goal, 4096);
        goal
    }

    pub(in crate::query) fn new_checkpoint_material_tokens(
        &self,
        retained: &HashSet<usize>,
    ) -> u32 {
        estimated_message_tokens(
            self.messages
                .iter()
                .enumerate()
                .filter(|(index, entry)| {
                    entry.origin != MessageOrigin::Checkpoint && !retained.contains(index)
                })
                .map(|(_, entry)| &entry.message),
        )
    }

    pub(in crate::query) fn retained_at_checkpoint(
        &self,
        input_turns: Option<&HashSet<u64>>,
    ) -> HashSet<usize> {
        let mut retained: HashSet<usize> = [self.runtime_date_index, self.permission_mode_index]
            .into_iter()
            .flatten()
            .collect();
        if let Some(input_turns) = input_turns {
            retained.insert(self.current_input);
            let after_response = self
                .messages
                .iter()
                .rposition(|entry| entry.origin == MessageOrigin::Response)
                .map_or(0, |position| position + 1);
            retained.extend(
                self.messages
                    .iter()
                    .enumerate()
                    .filter_map(|(index, entry)| {
                        // Notices added after the last response still belong to the next task request.
                        match entry.origin {
                            MessageOrigin::Input if input_turns.contains(&entry.turn) => {
                                Some(index)
                            }
                            MessageOrigin::Runtime if index >= after_response => Some(index),
                            _ => None,
                        }
                    }),
            );
        }
        retained
    }

    pub(in crate::query) fn record_checkpoint_files(
        &mut self,
        pending: &PendingRun,
        retained: &HashSet<usize>,
    ) -> Result<()> {
        let mut response = 0;
        let mut first = u64::MAX;
        let mut last = 0;
        let mut sources = HashMap::<_, Vec<_>>::new();
        for (index, entry) in self.messages.iter().enumerate() {
            if entry.origin == MessageOrigin::Response {
                response = entry.admitted_at;
            }
            if retained.contains(&index) {
                continue;
            }
            for block in &entry.message.blocks {
                if let MessageBlock::ToolResult(result) = block {
                    sources
                        .entry((entry.turn, result.tool_call_id.as_str()))
                        .or_default()
                        .push(response..=entry.admitted_at);
                    first = first.min(response);
                    last = last.max(entry.admitted_at);
                }
            }
        }
        if sources.is_empty() {
            return Ok(());
        }

        let agent = pending.conversation.as_str();
        let files = &mut self.checkpoint_file_delta;
        EventStore::visit_committed(&pending.events_path, first.saturating_sub(1), |event| {
            if event.id > last {
                return Ok(false);
            }
            if let EventPayload::ToolResult {
                turn,
                conversation,
                tool_call_id,
                status,
                structured: Some(facts),
                ..
            } = &event.payload
            {
                if conversation.as_deref().unwrap_or("main") == agent
                    && sources
                        .get(&(*turn, tool_call_id.as_str()))
                        .is_some_and(|ranges| ranges.iter().any(|range| range.contains(&event.id)))
                {
                    files.record_result(status, facts);
                }
            }
            Ok(true)
        })?;
        let segment = Arc::make_mut(&mut self.segment);
        segment.checkpoint_files_omitted |= segment.checkpoint_files.update_preview(files)?;
        Ok(())
    }

    pub(in crate::query) fn summary_with_files(&self, summary: &str) -> String {
        self.segment
            .checkpoint_files
            .append_to(summary, self.segment.checkpoint_files_omitted)
    }

    pub(in crate::query) fn apply_checkpoint(
        &mut self,
        request: &mut OwnedRequestBase,
        turn: u64,
        checkpoint: String,
        retained: &HashSet<usize>,
    ) {
        let segment = Arc::make_mut(&mut self.segment);
        if let Some(index) = segment.handoff_prelude.take() {
            segment.prelude.remove(index);
            request.remove_handoff_prelude(index);
            if segment.identity_slot > index {
                segment.identity_slot -= 1;
            }
        }
        let previous_input = self.current_input;
        let mut history = vec![AdmittedMessage {
            turn,
            origin: MessageOrigin::Checkpoint,
            message: CanonicalMessage::user_text(checkpoint),
            admitted_at: self.source_head,
        }];
        let mut current_input = 0;
        let mut updates = super::memory::DiscardedTools::default();
        for (index, mut entry) in std::mem::take(&mut self.messages).into_iter().enumerate() {
            if !retained.contains(&index) && !updates.retain_correction(&mut entry) {
                self.checkpointed_messages += 1;
                continue;
            }
            if index == previous_input {
                current_input = history.len();
            }
            history.push(entry);
        }
        self.messages = history;
        self.current_input = current_input;
        self.new_segment = true;
        self.prefix_context_head = 0;
        self.reason = "compaction";
        request.replace_checkpoint_history(model_history(&self.messages, turn), self.current_input);
    }

    pub(in crate::query) fn restore_selected_skills(
        &mut self,
        pending: &PendingRun,
        request: &mut OwnedRequestBase,
    ) -> crate::Result<()> {
        let restored =
            super::skill_catalog::append_notice(pending, &self.segment, &mut self.messages, 0)?;
        if restored.is_some_and(|index| index <= self.current_input) {
            self.current_input += 1;
        }
        if pending.query.input_skills.is_empty() && restored.is_none() {
            return Ok(());
        }
        self.input_skills
            .extend(super::admission::append_input_skills(
                pending,
                &mut self.messages,
                &self.segment.prelude,
            )?);
        self.input_skills.sort();
        self.input_skills.dedup();
        request.replace_checkpoint_history(
            model_history(&self.messages, pending.turn),
            self.current_input,
        );
        Ok(())
    }

    pub(in crate::query) fn fill_checkpoint(
        &mut self,
        request: &mut OwnedRequestBase,
        turn: u64,
        checkpoint: String,
    ) {
        self.messages[0].message = CanonicalMessage::user_text(checkpoint);
        request.replace_checkpoint_history(model_history(&self.messages, turn), self.current_input);
    }
}

fn excerpt(text: &mut String, limit: usize) -> bool {
    if text.len() <= limit {
        return false;
    }
    let half = limit / 2;
    let head = text.floor_char_boundary(half);
    let tail = text.ceil_char_boundary(text.len() - half);
    text.replace_range(
        head..tail,
        "\n[Additional content remains in the Session]\n",
    );
    true
}
