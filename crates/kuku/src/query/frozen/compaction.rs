use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;

use super::admission::ChannelSelection;
use super::{ContextCommit, MessageOrigin, OwnedRequestBase, model_history};
use crate::context::runtime::{
    AdmittedMessage, CheckpointFileChanges, RecentDirectory, ToolCalls, read_indexed_event,
};
use crate::context::{CanonicalMessage, MessageBlock};
use crate::event::{EventPayload, EventStore};
use crate::execution::OutputReference;
use crate::query::request::estimated_message_tokens;
use crate::query::types::{FailedCompaction, TurnState};
use crate::tool::builtin::run_command::output::validate_output_id;
use crate::{InputSource, Result};

mod instructions;

use instructions::RecentInstructions;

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
        let Some(segment) = super::commit_context(pending, self, completion, None)? else {
            return Ok(false);
        };
        debug_assert_eq!(self.segment.id, segment);
        self.checkpoint_file_delta = Default::default();
        self.new_segment = false;
        self.prefix_context_head = self.messages.len();
        Ok(true)
    }

    fn can_checkpoint(&self, source_end: usize) -> bool {
        let mut open_calls = HashSet::new();
        let mut has_response = false;
        for (index, entry) in self.messages.iter().enumerate() {
            if index == source_end && !open_calls.is_empty() {
                return false;
            }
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
            // A tool call in an interrupted Turn still needs a result, but
            // cannot justify a summary of the empty history before that Turn.
            has_response |= index < source_end && entry.origin == MessageOrigin::Response;
        }
        has_response && open_calls.is_empty()
    }

    /// A shorter summary can omit pending work only when the successor already
    /// carries it. Stop at a complete reply or batch, never inside a tool pair.
    pub(in crate::query) fn settled_prefix(&self, retained: &HashSet<usize>) -> Option<usize> {
        for (index, entry) in self.messages.iter().enumerate().rev() {
            if retained.contains(&index) {
                continue;
            }
            match entry.origin {
                MessageOrigin::Response | MessageOrigin::ToolResults => {
                    let end = index + 1;
                    return (end < self.messages.len() && self.can_checkpoint(end)).then_some(end);
                }
                MessageOrigin::Input | MessageOrigin::Delivery => return None,
                _ => {}
            }
        }
        None
    }

    pub(in crate::query) fn checkpoint_evidence(
        &self,
        source_end: usize,
        retained: &HashSet<usize>,
        preview_bytes: Option<usize>,
    ) -> Vec<CanonicalMessage> {
        let mut calls = ToolCalls::default();
        self.messages[..source_end]
            .iter()
            .enumerate()
            .filter(|(index, entry)| {
                !matches!(
                    entry.origin,
                    MessageOrigin::ProjectInstructions | MessageOrigin::AgentBehavior
                ) && (!retained.contains(index)
                    || matches!(
                        entry.origin,
                        MessageOrigin::Response | MessageOrigin::ToolResults
                    ))
            })
            .filter_map(|(_, entry)| {
                if entry.origin == MessageOrigin::Response {
                    calls = ToolCalls::new(&entry.message.blocks);
                }
                let mut message = entry.message.clone();
                message.blocks.retain_mut(|block| match block {
                    MessageBlock::Thinking(_) | MessageBlock::ProviderReplay { .. } => false,
                    MessageBlock::ToolResult(result) => {
                        if let Some(limit) = preview_bytes {
                            calls.limit_result(entry.turn, result, limit);
                            excerpt(&mut result.summary, limit);
                        }
                        result.structured = None;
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
            .filter(|(index, entry)| retained.contains(index) && entry.origin.is_input())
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
                    // A channel fact may move to a surviving input. It is
                    // not independent material for another summary request.
                    !matches!(
                        entry.origin,
                        MessageOrigin::Checkpoint | MessageOrigin::InputChannel
                    ) && !retained.contains(index)
                })
                .map(|(_, entry)| &entry.message),
        )
    }

    pub(in crate::query) fn retained_at_checkpoint(
        &self,
        pending: &TurnState,
        input_turns: Option<&HashSet<u64>>,
        manual: bool,
    ) -> Result<Option<(HashSet<usize>, usize, RecentInstructions)>> {
        let end = input_turns
            .filter(|_| manual)
            .map_or(self.messages.len(), |turns| {
                active_history(&self.messages, turns).start
            });
        if !self.can_checkpoint(end) {
            return Ok(None);
        }
        let mut permission_mode = None;
        let mut directory = None;
        let mut settings = None;
        let mut behavior = None;
        for (index, entry) in self.messages.iter().enumerate().rev() {
            let latest = match entry.origin {
                MessageOrigin::PermissionMode => &mut permission_mode,
                MessageOrigin::ToolDirectory => &mut directory,
                MessageOrigin::RuntimeSettings => &mut settings,
                MessageOrigin::AgentBehavior => &mut behavior,
                _ => continue,
            };
            latest.get_or_insert(index);
            if permission_mode.is_some()
                && directory.is_some()
                && settings.is_some()
                && behavior.is_some()
            {
                break;
            }
        }
        let mut retained: HashSet<usize> = [
            self.runtime_date_index,
            permission_mode,
            directory,
            settings,
            behavior,
        ]
        .into_iter()
        .flatten()
        .collect();
        // Keep an interrupted Turn out of both summaries. Recompute rules
        // and catalog deltas against what survives the checkpoint.
        retained.extend((end..self.messages.len()).filter(|&index| {
            let entry = &self.messages[index];
            !matches!(
                entry.origin,
                MessageOrigin::ProjectInstructions | MessageOrigin::AgentBehavior
            ) && !super::skill_catalog::is_notice(entry)
        }));

        let recent = retain_pending(
            &self.messages,
            self.current_input,
            &pending.events_path,
            input_turns.filter(|_| !manual),
            &self.recent_dirs,
            &mut retained,
        )?;
        Ok(Some((retained, end, recent)))
    }

    pub(in crate::query) fn record_checkpoint_files(
        &mut self,
        pending: &TurnState,
        source_end: usize,
    ) -> Result<()> {
        use crate::event::tool::{ToolFact, ToolPhase};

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
        let mut sources = HashMap::<_, HashMap<_, Vec<_>>>::new();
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
                        .entry(entry.turn)
                        .or_default()
                        .entry(result.tool_call_id.as_str())
                        .or_default()
                        .push((response..=entry.admitted_at, None));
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
            // The dispatch identifies the actual tool, including call_tool.
            // Resolve it only inside the selected call's own response range.
            if let EventPayload::Unknown(value) = &event.payload
                && let Some(ToolFact {
                    agent: owner,
                    turn,
                    phase: ToolPhase::Dispatched { id, tool },
                }) = ToolFact::read(value)
                && owner == agent
                && let Some(ranges) = sources.get_mut(&turn).and_then(|calls| calls.get_mut(id))
                && let Some((_, name)) = ranges
                    .iter_mut()
                    .find(|(range, _)| range.contains(&event.id))
            {
                *name = Some(tool.to_owned());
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
                    && let Some(ranges) = sources
                        .get_mut(turn)
                        .and_then(|calls| calls.get_mut(tool_call_id.as_str()))
                    && let Some((_, name)) = ranges
                        .iter_mut()
                        .find(|(range, _)| range.contains(&event.id))
                {
                    files.record_result(status, facts);
                    if let Some(tool) = name.take() {
                        record_output_references(files, event.id, &tool, status, facts);
                    }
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
            instructions: None,
        }];
        let mut current_input = 0;
        let mut updates = super::memory::MemoryTools::default();
        let mut channels = ChannelSelection::default();
        // The original request stays available if compaction fails. Copy
        // only the entries that survive into the successor.
        for (index, entry) in self.messages.iter().enumerate() {
            if let Some(notice) = &entry.instructions
                && !notice.scope.is_empty()
                && notice.scope != "."
            {
                // Later admissions supersede earlier ones, including removals.
                let released = notice.has_rules() && !retained.contains(&index);
                for dir in Arc::make_mut(&mut self.recent_dirs) {
                    dir.set_released(&notice.scope, released);
                }
            }
            if entry.origin == MessageOrigin::InputChannel {
                channels.pending = Some(index);
                self.checkpointed_messages += 1;
                continue;
            }
            if retained.contains(&index) || entry.origin == MessageOrigin::Memory {
                if entry.origin == MessageOrigin::Input
                    && let Some(notice) = channels.take_notice(&self.messages, &history)
                {
                    let mut notice = self.messages[notice].clone();
                    notice.turn = entry.turn;
                    notice.admitted_at = entry.admitted_at;
                    history.push(notice);
                    self.checkpointed_messages -= 1;
                }
                // A later dependency reply must not make a required image optional.
                if entry.origin.is_input() && index <= self.current_input {
                    current_input = history.len();
                }
                history.push(entry.clone());
            } else if let Some(correction) = updates.correction(entry) {
                history.push(correction);
            } else {
                self.checkpointed_messages += 1;
            }
        }
        self.messages = Arc::new(history);
        self.current_input = current_input;
        self.new_segment = true;
        self.prefix_context_head = 0;
        self.reason = "compaction";
    }

    pub(in crate::query) fn restore_selected_skills(&mut self, pending: &TurnState) -> Result<()> {
        let restored = super::skill_catalog::append_notice(
            pending,
            &self.segment,
            Arc::make_mut(&mut self.messages),
            0,
            self.confirmed_skills.as_ref(),
        )?
        .index;
        if restored.is_some_and(|index| index <= self.current_input) {
            self.current_input += 1;
        }
        let (selected, repaired) = super::admission::admit_skills(
            pending,
            Arc::make_mut(&mut self.messages),
            &self.segment.prelude,
            true,
            self.confirmed_skills.as_deref(),
        )?;
        if restored.is_some() || repaired {
            self.input_skills.extend(selected);
            self.input_skills.sort();
            self.input_skills.dedup();
        }
        Ok(())
    }

    pub(in crate::query) fn compacted_request(&self, task: &OwnedRequestBase) -> OwnedRequestBase {
        task.with_checkpoint_history(model_history(&self.messages), self.current_input)
    }

    pub(in crate::query) fn fill_checkpoint(&mut self, checkpoint: String) {
        Arc::make_mut(&mut self.messages)[0].message = CanonicalMessage::user_text(checkpoint);
    }

    /// Only an automatic checkpoint can shorten an as-yet unsampled result.
    /// Keep the native assistant, its exact arguments and every matching ID.
    pub(in crate::query) fn limit_pending_results(&mut self, limit: usize) -> bool {
        let mut changed = false;
        let mut calls = ToolCalls::default();
        for entry in Arc::make_mut(&mut self.messages) {
            if entry.origin == MessageOrigin::Response {
                calls = ToolCalls::new(&entry.message.blocks);
                continue;
            }
            if entry.origin != MessageOrigin::ToolResults {
                continue;
            }
            for block in &mut entry.message.blocks {
                let MessageBlock::ToolResult(result) = block else {
                    continue;
                };
                changed |= calls.limit_result(entry.turn, result, limit);
            }
        }
        changed
    }
}

// Take locators only from the same visible receipts as file changes. Script
// return values and arbitrary text are never a source of output identities.
fn record_output_references(
    files: &mut CheckpointFileChanges,
    event: u64,
    tool: &str,
    status: &str,
    facts: &Value,
) {
    let mut record = |reference: OutputReference| {
        if reference.bytes != 0
            && reference.offset.checked_add(reference.bytes).is_some()
            && validate_output_id(&reference.id).is_ok()
        {
            files.record_output(event, reference);
        }
    };
    let script = tool == "run_js" && facts["kind"] == "workspace_script_result";
    let actions = facts["actions"]
        .as_array()
        .filter(|_| script)
        .into_iter()
        .flatten()
        .filter_map(|action| {
            Some((
                action["tool"].as_str()?,
                action["status"].as_str()?,
                &action["result"],
            ))
        });
    for (name, status, result) in actions.chain(std::iter::once((tool, status, facts))) {
        let reference = match name {
            "save_value" if status == "ok" => &result["reference"],
            "run_command" | "fetch_url" => &result["output_ref"],
            "finish_output" if script && status == "ok" => &result["output_ref"],
            "wait_job" | "cancel_job" if status == "ok" && !script => {
                let outputs = &result["result"]["structured"];
                if let Ok(reference) = OutputReference::deserialize(&outputs["console_output_ref"])
                {
                    record(reference);
                }
                &outputs["output_ref"]
            }
            "run_js" if script => {
                if let Ok(reference) = OutputReference::deserialize(&result["console_output_ref"]) {
                    record(reference);
                }
                &result["output_ref"]
            }
            // A later read of the same output provides a more useful byte range.
            "read_output" | "search_output" if status == "ok" => {
                if let (Some(id), Some(offset), Some(end)) = (
                    result["output_id"].as_str(),
                    result["offset"].as_u64(),
                    result["next_offset"].as_u64(),
                ) && end > offset
                {
                    record(OutputReference {
                        id: id.into(),
                        offset,
                        bytes: end - offset,
                    });
                }
                continue;
            }
            // Only the SDK's own capture is authoritative. Adapter data can
            // contain arbitrary output-shaped objects.
            _ if result["kind"] == "host_tool_result"
                && result["tool"] == name
                && result["output_id"] == result["output_ref"]["id"] =>
            {
                &result["output_ref"]
            }
            _ => continue,
        };
        if let Ok(reference) = OutputReference::deserialize(reference) {
            record(reference);
        }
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
    input_turns: Option<&HashSet<u64>>,
    recent_dirs: &[RecentDirectory],
    retained: &mut HashSet<usize>,
) -> Result<RecentInstructions> {
    let active_start = input_turns.map_or(messages.len(), |turns| {
        active_history(messages, turns).start
    });
    let first_rule = messages
        .iter()
        .position(|entry| entry.origin == MessageOrigin::ProjectInstructions);
    // A preparation, rejection, or Harness-issued call is not evidence
    // that the task model saw anything. Admissions retain the original
    // event IDs even across a successor segment and a journal-only reopen.
    let mut last_response = None;
    let start = first_rule.map_or(active_start, |index| index.min(active_start));
    for (index, entry) in messages.iter().enumerate().skip(start).rev() {
        if entry.origin == MessageOrigin::Response
            && matches!(
                read_indexed_event(events_path, entry.admitted_at)?.payload,
                EventPayload::ModelResponse { .. }
            )
        {
            last_response = Some(index);
            break;
        }
    }
    let recent =
        RecentInstructions::select(messages, first_rule, last_response, recent_dirs, retained);
    let Some(input_turns) = input_turns else {
        return Ok(recent);
    };
    let mut has_input = false;
    for (index, entry) in messages.iter().enumerate().rev() {
        let sampled = last_response.is_some_and(|response| index < response);
        // A stop notice can precede the next input. Preserve unseen notices
        // there, but never pull an older task's native batch into this one.
        if index < active_start && (sampled || entry.origin == MessageOrigin::Response) {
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
            }
            MessageOrigin::ToolResults if !sampled && index >= active_start => {
                retained.insert(index);
            }
            origin if origin.is_input() && input_turns.contains(&entry.turn) => {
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
            // A pending delta can depend on a catalog that this checkpoint
            // removes. Rebase the pinned catalog on the surviving prelude in
            // restore_selected_skills instead of retaining a partial chain.
            MessageOrigin::Runtime if !sampled && !super::skill_catalog::is_notice(entry) => {
                retained.insert(index);
            }
            _ => {}
        }
    }
    // A Job can itself have woken an idle Agent, with no other task input.
    if !has_input {
        retained.insert(current_input);
    }
    Ok(recent)
}

fn excerpt(text: &mut String, limit: usize) -> bool {
    let notice = "\n[Additional content remains in the Session]\n";
    if text.len() <= limit.saturating_add(notice.len()) {
        return false;
    }
    let half = limit / 2;
    let head = text.floor_char_boundary(half);
    let tail = text.ceil_char_boundary(text.len() - half);
    text.replace_range(head..tail, notice);
    true
}

#[cfg(test)]
fn checkpoint_fixture(messages: Vec<AdmittedMessage>) -> ContextCommit {
    ContextCommit {
        segment: Arc::new(super::snapshot_fixture().0),
        source_head: messages
            .iter()
            .map(|entry| entry.admitted_at)
            .max()
            .unwrap(),
        current_input: messages
            .iter()
            .rposition(|entry| entry.origin.is_input())
            .unwrap(),
        messages: Arc::new(messages),
        recent_dirs: Default::default(),
        runtime_date_index: None,
        prefix_context_head: 0,
        new_segment: false,
        memory_reused: true,
        reason: "initial",
        checkpointed_messages: 0,
        checkpoint_file_delta: Default::default(),
        estimated_input_tokens: 0,
        context_prepare_us: 0,
        events_read: 0,
        input_skills: vec![],
        confirmed_skills: None,
        confirmed_tools: None,
        catalog_changes: vec![],
    }
}

#[test]
fn a_dependency_reply_keeps_the_unsent_image_required_through_compaction() {
    use crate::context::{ToolResult, ToolUse};

    let entry = |id, origin, message| AdmittedMessage {
        turn: id,
        origin,
        instructions: None,
        admitted_at: id,
        message,
    };
    let call = CanonicalMessage::assistant(vec![MessageBlock::ToolUse(ToolUse {
        id: "old-image".into(),
        name: "view_image".into(),
        args: serde_json::json!({"path": "old.png"}),
    })]);
    let result = ToolResult {
        tool_call_id: "old-image".into(),
        status: "ok".into(),
        summary: "old image".into(),
        model_content: "old image".into(),
        structured: Some(serde_json::json!({"kind": "image_view"})),
        truncated: false,
    };
    let receipt = CanonicalMessage::user(vec![MessageBlock::ToolResult(result.clone())]);
    let mut image = CanonicalMessage::user_text("Describe this.");
    image.blocks.push(MessageBlock::InputImage(
        serde_json::from_value(
            serde_json::json!({"mime":"image/png","digest":"fixture","bytes":8}),
        )
        .unwrap(),
    ));
    let mut context = checkpoint_fixture(vec![
        entry(1, MessageOrigin::Input, CanonicalMessage::user_text("old")),
        entry(1, MessageOrigin::Response, call.clone()),
        entry(1, MessageOrigin::ToolResults, receipt.clone()),
        entry(2, MessageOrigin::Input, image),
        entry(
            3,
            MessageOrigin::Delivery,
            CanonicalMessage::user_text("review result"),
        ),
    ]);
    let selection = super::Preparation::Step {
        pending_image: true,
    };
    let index = selection
        .current_input(&context.messages, 3, &HashSet::from([2]))
        .unwrap();
    assert_eq!(index, 3);
    context.current_input = index;
    let task = OwnedRequestBase::new(
        Arc::clone(&context.segment),
        model_history(&context.messages),
        &context.messages[index].message,
        None,
        index,
    )
    .unwrap();
    context.apply_checkpoint(3, "summary".into(), &HashSet::from([1, 2, 3, 4]), 5);
    let request = context.compacted_request(&task);
    assert_eq!(context.messages[2].message, receipt);
    let history = request.request().history;
    assert_eq!(history[1], call);
    assert_eq!(history[2].blocks, [MessageBlock::ToolResult(result)]);
    assert_eq!(request.current_user_index(), 3);
    assert!(matches!(
        history[3].blocks.last(),
        Some(MessageBlock::InputImage(_))
    ));
    assert_eq!(history[4], CanonicalMessage::user_text("review result"));
}

#[test]
fn isolated_checkpoint_serializes_the_image_without_its_source_directory_or_workspace() {
    use crate::context::runtime::ContextCursor;
    use crate::conversation::address::ConversationAddress;
    use crate::event::StoredEvent;
    use crate::execution::InputImage;

    let root = std::env::temp_dir();
    let identity = serde_json::json!({"mime":"image/png","digest":"fixture","bytes":8});
    let mut image = serde_json::from_value::<InputImage>(identity.clone())
        .unwrap()
        .with_source_dir("private/photos")
        .unwrap();
    image.bind_source(&root);
    let mut cursor = ContextCursor::default();
    let payload = EventPayload::MessageUser {
        turn: 1,
        ts: String::new(),
        conversation: "main".into(),
        source: InputSource::User,
        text: "Describe this image.".into(),
        delivery: crate::event::types::MessageDelivery {
            command_id: "input".into(),
            channel: None,
            steering: false,
            values: Vec::new(),
        },
        images: vec![image],
    };
    cursor
        .observe(StoredEvent { id: 1, payload }, "main", 4096)
        .unwrap();
    assert_eq!(cursor.instruction_dirs(&root).reads, ["private/photos"]);
    let context = checkpoint_fixture(cursor.history(&ConversationAddress::MAIN));
    for limit in [None, Some(256)] {
        let evidence = context.checkpoint_evidence(context.messages.len(), &HashSet::new(), limit);
        let transcript = serde_json::to_value(evidence).unwrap();
        assert_eq!(identity, transcript[0]["blocks"][1]["InputImage"]);
    }
}

#[test]
fn checkpoints_keep_recent_output_locations_across_successors_without_copying_bodies() {
    use serde_json::json;

    let mut first = CheckpointFileChanges::default();
    for event in 1..=6 {
        record_output_references(
            &mut first,
            event,
            "run_command",
            "ok",
            &json!({
                "kind":"command_result", "output_ref":{"id":format!("out_{event}"),"offset":0,"bytes":500},
            }),
        );
    }
    let mut preview = CheckpointFileChanges::default();
    preview.update_preview(&first).unwrap();
    let mut restored: CheckpointFileChanges =
        serde_json::from_slice(&serde_json::to_vec(&preview).unwrap()).unwrap();
    let mut delta = CheckpointFileChanges::default();
    record_output_references(
        &mut delta,
        7,
        "run_js",
        "ok",
        &json!({
            "kind":"workspace_script_result",
            "value":{"output_ref":{"id":"untrusted","offset":0,"bytes":99}},
            "actions":[{"tool":"finish_output","status":"ok","result":{"output_ref":{"id":"script","offset":0,"bytes":120}}}],
            "console_output_ref":{"id":"empty","offset":0,"bytes":0}
        }),
    );
    record_output_references(
        &mut delta,
        8,
        "read_output",
        "ok",
        &json!({
            "output_id":"out_6", "offset":20, "next_offset":50, "segments":[{"text":"raw evidence"}]
        }),
    );
    restored.update_preview(&delta).unwrap();
    let summary = restored.append_to("Work still pending.", false);
    assert!(summary.starts_with("Work still pending."));
    assert_eq!(4, summary.matches("tool.result").count());
    assert_eq!(1, summary.matches("out_6").count());
    assert!(summary.contains(r#"tool.result 8 {"id":"out_6","offset":20,"bytes":30}"#));
    assert!(summary.contains("script") && summary.contains("out_4"));
    for omitted in ["out_3", "untrusted", "empty", "raw evidence"] {
        assert!(!summary.contains(omitted));
    }
    record_output_references(
        &mut restored,
        9,
        "wait_job",
        "ok",
        &json!({
            "kind":"job_wait_result",
            "result":{"structured":{
                "output_ref":{"id":"returned","offset":0,"bytes":30000},
                "console_output_ref":{"id":"console","offset":0,"bytes":12}
            }}
        }),
    );
    let summary = restored.append_to("", false);
    assert!(summary.contains("returned") && summary.contains("console"));
    assert_eq!(4, summary.matches("tool.result").count());
}

#[test]
fn checkpoint_uses_saved_value_receipts_but_never_adapter_data_or_script_returns() {
    use serde_json::json;

    let saved =
        |id| json!({"kind":"text","name":"note","reference":{"id":id,"offset":0,"bytes":5}});
    let mut files = CheckpointFileChanges::default();
    record_output_references(&mut files, 1, "save_value", "ok", &saved("direct"));
    record_output_references(&mut files, 2, "save_value", "error", &saved("failed_save"));
    let script = json!({
        "kind":"workspace_script_result",
        "value":saved("returned"),
        "actions":[
            {"tool":"save_value","status":"ok","result":saved("nested")},
            {"tool":"save_value","status":"unknown","result":saved("unconfirmed")},
            {"tool":"read_file","status":"ok","result":saved("other_tool")},
            {"tool":"helper","status":"ok","result":{"output_ref":{"id":"unverified","offset":0,"bytes":1}}}
        ]
    });
    // A save may have succeeded before a later part of the script failed.
    record_output_references(&mut files, 3, "run_js", "error", &script);
    record_output_references(
        &mut files,
        4,
        "helper",
        "ok",
        &json!({
            "kind":"host_tool_result","tool":"helper","output_id":"captured",
            "output_ref":{"id":"captured","offset":0,"bytes":200},
            "data":{"output_ref":{"id":"forged","offset":0,"bytes":99},"actions":script["actions"]},
        }),
    );
    record_output_references(&mut files, 5, "helper", "ok", &script);
    let summary = files.append_to("", false);
    assert_eq!(3, summary.matches("tool.result").count());
    assert!(summary.contains(r#"tool.result 1 {"id":"direct","offset":0,"bytes":5}"#));
    assert!(summary.contains(r#"tool.result 3 {"id":"nested","offset":0,"bytes":5}"#));
    assert!(summary.contains(r#"tool.result 4 {"id":"captured","offset":0,"bytes":200}"#));
}

#[test]
fn only_a_task_response_consumes_job_and_delegation_results() {
    use crate::DelegationStatus;
    use crate::context::runtime::ContextCursor;
    use crate::conversation::address::ConversationAddress;
    use crate::event::ModelStopReason;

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
            channel: None,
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
            required: true,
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
    retain_pending(
        &messages,
        6,
        &path,
        Some(&HashSet::from([1, 3])),
        &[],
        &mut retained,
    )
    .unwrap();
    // Keep both user constraints, both unsampled outcomes and the Harness batch.
    assert_eq!(HashSet::from([0, 1, 5, 6, 7, 8]), retained);
}
