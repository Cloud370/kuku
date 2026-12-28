use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use super::{ContextCommit, MessageOrigin, OwnedRequestBase, model_history};
use crate::context::runtime::{AdmittedMessage, read_indexed_event};
use crate::context::{CanonicalMessage, MessageBlock};
use crate::event::{EventPayload, EventStore};
use crate::query::request::estimated_message_tokens;
use crate::query::types::{FailedCompaction, TurnState};
use crate::{InputSource, Result};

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
        pending: &mut TurnState,
        completion: serde_json::Value,
    ) -> Result<bool> {
        let Some(segment) = super::commit_context(pending, self, completion, true)? else {
            return Ok(false);
        };
        debug_assert_eq!(self.segment.id, segment);
        self.checkpoint_file_delta = Default::default();
        self.new_segment = false;
        self.prefix_context_head = self.messages.len();
        Ok(true)
    }

    pub(in crate::query) fn can_checkpoint(&self) -> bool {
        let mut open_calls = HashSet::new();
        let mut has_response = false;
        for entry in self.messages.iter() {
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

    pub(in crate::query) fn checkpoint_evidence(
        &self,
        source_end: usize,
        retained: &HashSet<usize>,
        preview_bytes: Option<usize>,
    ) -> Vec<CanonicalMessage> {
        self.messages[..source_end]
            .iter()
            .enumerate()
            .filter(|(index, entry)| {
                !retained.contains(index)
                    || matches!(
                        entry.origin,
                        MessageOrigin::Response | MessageOrigin::ToolResults
                    )
            })
            .map(|(_, entry)| &entry.message)
            .filter_map(|message| {
                let mut message = message.clone();
                message.blocks.retain_mut(|block| match block {
                    MessageBlock::Thinking(_) | MessageBlock::ProviderReplay { .. } => false,
                    MessageBlock::ToolResult(result) => {
                        result.structured = None;
                        if let Some(limit) = preview_bytes {
                            result.truncated |= excerpt(&mut result.model_content, limit);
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

    pub(in crate::query) fn checkpoint_active_goal(
        &self,
        source_end: usize,
        retained: &HashSet<usize>,
    ) -> String {
        let mut goal = self.messages[..source_end]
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
        pending: &TurnState,
        input_turns: Option<&HashSet<u64>>,
        manual: bool,
    ) -> Result<(HashSet<usize>, usize)> {
        let mut retained: HashSet<usize> = [self.runtime_date_index, self.permission_mode_index]
            .into_iter()
            .flatten()
            .collect();
        let Some(input_turns) = input_turns else {
            return Ok((retained, self.messages.len()));
        };
        if manual {
            // An interrupted Turn is still active. Keep it out of both the
            // cached summary request and the isolated transcript.
            let active = active_history(&self.messages, input_turns);
            let end = active.start;
            retained.extend(active);
            return Ok((retained, end));
        }

        retain_pending(
            &self.messages,
            self.current_input,
            &pending.events_path,
            input_turns,
            &mut retained,
        )?;
        Ok((retained, self.messages.len()))
    }

    pub(in crate::query) fn record_checkpoint_files(
        &mut self,
        pending: &TurnState,
        source_end: usize,
    ) -> Result<()> {
        // A pending native result may remain visible after its confirmed file
        // changes have already been counted in the preceding checkpoint.
        let source = &self.messages[..source_end];
        let covered = source
            .iter()
            .find(|entry| entry.origin == MessageOrigin::Checkpoint)
            .map_or(0, |entry| entry.admitted_at);
        let mut response = 0;
        let mut first = u64::MAX;
        let mut last = 0;
        let mut sources = HashMap::<_, Vec<_>>::new();
        for entry in source {
            if entry.origin == MessageOrigin::Response {
                response = entry.admitted_at;
            }
            if entry.admitted_at <= covered {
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
                if conversation.as_str() == agent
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
        source_end: usize,
    ) {
        // Manual compaction can end before the interrupted Turn. Its source
        // watermark still covers all admissions, including the untouched tail.
        let admitted_at = if source_end == self.messages.len() {
            self.source_head
        } else {
            self.messages[..source_end]
                .iter()
                .map(|entry| entry.admitted_at)
                .max()
                .unwrap_or_default()
        };
        let mut history = vec![AdmittedMessage {
            turn,
            origin: MessageOrigin::Checkpoint,
            message: CanonicalMessage::user_text(checkpoint),
            admitted_at,
        }];
        let mut current_input = 0;
        let mut updates = super::memory::DiscardedTools::default();
        for (index, mut entry) in Arc::unwrap_or_clone(std::mem::take(&mut self.messages))
            .into_iter()
            .enumerate()
        {
            if !retained.contains(&index) && !updates.retain_correction(&mut entry) {
                self.checkpointed_messages += 1;
                continue;
            }
            if entry.origin == MessageOrigin::Input {
                current_input = history.len();
            }
            history.push(entry);
        }
        self.messages = Arc::new(history);
        self.current_input = current_input;
        self.new_segment = true;
        self.prefix_context_head = 0;
        self.reason = "compaction";
        request.replace_checkpoint_history(model_history(&self.messages, turn), self.current_input);
    }

    pub(in crate::query) fn restore_selected_skills(
        &mut self,
        pending: &TurnState,
        request: &mut OwnedRequestBase,
    ) -> crate::Result<()> {
        let restored = super::skill_catalog::append_notice(
            pending,
            &self.segment,
            Arc::make_mut(&mut self.messages),
            0,
        )?;
        if restored.is_some_and(|index| index <= self.current_input) {
            self.current_input += 1;
        }
        if pending.input_skills.is_empty() && restored.is_none() {
            return Ok(());
        }
        self.input_skills
            .extend(super::admission::append_input_skills(
                pending,
                Arc::make_mut(&mut self.messages),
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
        Arc::make_mut(&mut self.messages)[0].message = CanonicalMessage::user_text(checkpoint);
        request.replace_checkpoint_history(model_history(&self.messages, turn), self.current_input);
    }

    /// Only an automatic checkpoint can shorten an as-yet unsampled result.
    /// Keep the native assistant, its exact arguments and every matching ID.
    pub(in crate::query) fn limit_pending_results(
        &mut self,
        request: &mut OwnedRequestBase,
        turn: u64,
        limit: usize,
    ) -> bool {
        let mut changed = false;
        for entry in Arc::make_mut(&mut self.messages) {
            if entry.origin != MessageOrigin::ToolResults {
                continue;
            }
            for block in &mut entry.message.blocks {
                let MessageBlock::ToolResult(result) = block else {
                    continue;
                };
                if result.model_content.len() <= limit {
                    continue;
                }
                let notice = format!(
                    "\n[Middle omitted. Session journal tool.result in Turn {}, tool_call_id {:?}. \
                     If available, search query_session for that ID to locate the receipt. \
                     Use read_output by ID or name for saved output.]\n",
                    entry.turn, result.tool_call_id
                );
                if shorten(&mut result.model_content, limit, &notice) {
                    result.truncated = true;
                    changed = true;
                }
            }
        }
        if changed {
            request.replace_checkpoint_history(
                model_history(&self.messages, turn),
                self.current_input,
            );
        }
        changed
    }
}

// Retries reuse the original input messages. An intervening Turn can therefore
// execute tools without owning any input. Follow the visible history from the
// first active admission so rewound work stays outside the checkpoint.
fn active_history(
    messages: &[AdmittedMessage],
    input_turns: &HashSet<u64>,
) -> std::ops::Range<usize> {
    let start = messages
        .iter()
        .position(|entry| {
            entry.origin != MessageOrigin::Checkpoint && input_turns.contains(&entry.turn)
        })
        .unwrap_or(messages.len());
    start..messages.len()
}

fn retain_pending(
    messages: &[AdmittedMessage],
    current_input: usize,
    events_path: &Path,
    input_turns: &HashSet<u64>,
    retained: &mut HashSet<usize>,
) -> Result<()> {
    // A preparation, rejection, or Harness-issued call is not evidence
    // that the task model saw anything. Admissions retain the original
    // event IDs even across a successor segment and a journal-only reopen.
    let mut sampled = false;
    let mut has_input = false;
    let active = active_history(messages, input_turns);
    for (index, entry) in messages.iter().enumerate().rev() {
        // A stop notice can precede the next input. Preserve unseen notices
        // there, but never pull an older task's native batch into this one.
        if index < active.start && (sampled || entry.origin == MessageOrigin::Response) {
            break;
        }
        match entry.origin {
            MessageOrigin::Response if !sampled => {
                if entry
                    .message
                    .blocks
                    .iter()
                    .any(|block| matches!(block, MessageBlock::ToolUse(_)))
                {
                    retained.insert(index);
                }
                sampled = matches!(
                    read_indexed_event(events_path, entry.admitted_at)?.payload,
                    EventPayload::ModelResponse { .. }
                );
            }
            MessageOrigin::ToolResults if !sampled && index >= active.start => {
                retained.insert(index);
            }
            MessageOrigin::Input if input_turns.contains(&entry.turn) => {
                if sampled
                    && matches!(
                        read_indexed_event(events_path, entry.admitted_at)?.payload,
                        EventPayload::MessageUser {
                            source: InputSource::Job(_) | InputSource::Result { .. },
                            ..
                        }
                    )
                {
                    continue;
                }
                retained.insert(index);
                has_input = true;
            }
            MessageOrigin::Runtime if !sampled => {
                retained.insert(index);
            }
            _ => {}
        }
    }
    // A Job can itself have woken an idle Agent, with no other task input.
    if !has_input {
        retained.insert(current_input);
    }
    Ok(())
}

fn excerpt(text: &mut String, limit: usize) -> bool {
    shorten(
        text,
        limit,
        "\n[Additional content remains in the Session]\n",
    )
}

fn shorten(text: &mut String, limit: usize, notice: &str) -> bool {
    if text.len() <= limit.saturating_add(notice.len()) {
        return false;
    }
    let half = limit / 2;
    let head = text.floor_char_boundary(half);
    let tail = text.ceil_char_boundary(text.len() - half);
    text.replace_range(head..tail, notice);
    true
}

#[test]
fn only_a_task_response_consumes_job_and_delegation_results() {
    use crate::context::runtime::ContextCursor;
    use crate::conversation::address::ConversationAddress;
    use crate::event::ModelStopReason;
    use crate::{DelegationStatus, IfUnanswered};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("events.jsonl");
    let mut writer = EventStore::open(&path).unwrap();
    let input = |source| EventPayload::MessageUser {
        turn: 1,
        ts: String::new(),
        conversation: "main".into(),
        source,
        text: "Identical input text".into(),
        delivery: crate::event::types::MessageDelivery {
            command_id: "input".into(),
            steering: false,
            values: Vec::new(),
        },
        images: vec![],
    };
    let result = |request: &str| {
        input(InputSource::Result {
            agent: "worker".into(),
            request: request.into(),
            status: DelegationStatus::Completed,
        })
    };
    let response = |turn, request: &str, reason| EventPayload::ModelResponse {
        conversation: "main".into(),
        turn,
        ts: String::new(),
        request_id: request.into(),
        text: "Candidate".into(),
        thinking: None,
        stop_reason: reason,
        input_tokens_total: None,
        output_tokens_total: None,
    };
    for fact in [
        input(InputSource::User),
        input(InputSource::QuestionReply {
            if_unanswered: IfUnanswered::Wait,
            request: "question".into(),
            turn: 1,
            question: "Which scope?".into(),
        }),
        input(InputSource::Job("consumed".into())),
        result("consumed"),
        response(1, "task", ModelStopReason::EndTurn),
        input(InputSource::Job("pending".into())),
        result("pending"),
        EventPayload::ToolCall {
            turn: 2,
            ts: String::new(),
            conversation: "main".into(),
            tool_call_id: "direct".into(),
            request_id: "harness".into(),
            index: 0,
            tool: "delegate".into(),
            args: serde_json::json!({}),
        },
        EventPayload::ToolResult {
            turn: 2,
            ts: String::new(),
            conversation: "main".into(),
            tool_call_id: "direct".into(),
            status: "ok".into(),
            summary: String::new(),
            model_content: "submitted".into(),
            truncated: false,
            structured: None,
        },
        response(3, "rejected", ModelStopReason::InvalidResponse),
    ] {
        writer.append(fact).unwrap();
    }
    drop(writer);
    let mut cursor = ContextCursor::default();
    cursor.refresh(&path, "main", 1024 * 1024).unwrap();
    let messages = cursor.history(&ConversationAddress::MAIN);
    assert_eq!(9, messages.len());
    let mut retained = HashSet::new();
    retain_pending(&messages, 6, &path, &HashSet::from([1, 3]), &mut retained).unwrap();
    // Keep both user constraints, both unsampled outcomes and the Harness batch.
    assert_eq!(HashSet::from([0, 1, 5, 6, 7, 8]), retained);
}
