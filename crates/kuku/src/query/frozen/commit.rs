use std::sync::Arc;

use serde_json::{Value, json};

use crate::event::store::MAX_RECORD_BYTES;
use crate::event::{EventPayload, EventStore};
use crate::{Error, Result};

use super::{ContextCommit, TurnState, now_timestamp};

// The fixed fields, 64-byte Agent address, timestamp, u64s and newline
// together take less than 512 bytes, including the fragment coordinates.
pub(super) const BLOCK_BUDGET: usize = MAX_RECORD_BYTES - 512;

fn append_large_admission(facts: &mut Vec<EventPayload>, mut value: Value) -> Result<()> {
    let budget = match value.get("instructions") {
        Some(notice) => BLOCK_BUDGET.saturating_sub(serde_json::to_vec(notice)?.len()),
        None => BLOCK_BUDGET,
    };
    let blocks = value["message"]["blocks"].take();
    let Value::Array(blocks) = blocks else {
        unreachable!("canonical messages contain an array of blocks")
    };
    value["block_count"] = blocks.len().into();
    let mut group = Vec::new();
    let mut offset = 0;
    let mut bytes = 0;
    for block in blocks {
        let size = serde_json::to_vec(&block)?.len() + 1;
        if !group.is_empty() && bytes + size > budget {
            let mut part = value.clone();
            part["block_offset"] = offset.into();
            offset += group.len();
            part["message"]["blocks"] = Value::Array(std::mem::take(&mut group));
            facts.push(EventPayload::Unknown(part));
            bytes = 0;
        }
        bytes += size;
        group.push(block);
    }
    value["block_offset"] = offset.into();
    value["message"]["blocks"] = Value::Array(group);
    facts.push(EventPayload::Unknown(value));
    Ok(())
}

fn context_batch(
    pending: &TurnState,
    context: &mut ContextCommit,
    mut confirmation: serde_json::Value,
    first_id: u64,
    large: &[usize],
) -> Result<Vec<EventPayload>> {
    let cursor = pending
        .context_cursor
        .as_ref()
        .expect("runtime context cursor exists");
    let mut facts = Vec::new();
    let predecessor = cursor.segment.as_ref().map(|segment| segment.id);
    if context.new_segment {
        Arc::make_mut(&mut context.segment).id = first_id;
        facts.push(EventPayload::Unknown(json!({"kind":"runtime.context_segment","ts":now_timestamp()?,"agent":pending.conversation.as_str(),
            "signature":context.segment.signature,"predecessor":predecessor,"configuration":context.segment.configuration,"reason":context.reason,"checkpointed_messages":context.checkpointed_messages,
            "connection":context.segment.connection,"protocol":context.segment.protocol,"model":context.segment.model,"endpoint":context.segment.endpoint,
            "endpoint_hash":context.segment.endpoint_hash,
            "capabilities":context.segment.capabilities,"route_selectors":context.segment.route_selectors,
            "system_prompt":context.segment.system_prompt,"prelude":context.segment.prelude,"tools":context.segment.tools,"catalog":context.segment.catalog,
            "behavior":context.segment.behavior,"identity_slot":context.segment.identity_slot,
            "policy_date":context.segment.policy_date,"workspace":context.segment.workspace,
            "memory":context.segment.memory, "memory_unavailable":context.segment.memory_unavailable, "memory_reused":context.memory_reused,
            "checkpoint_files":context.segment.checkpoint_files,
            "checkpoint_files_omitted":context.segment.checkpoint_files_omitted})));
        context.checkpoint_file_delta.append_events(
            &mut facts,
            pending.conversation.as_str(),
            first_id,
            &now_timestamp()?,
        )?;
    }
    for (ordinal, admitted) in context
        .messages
        .iter()
        .enumerate()
        .skip(context.prefix_context_head)
    {
        let mut value = json!({"kind":"runtime.context_admitted","ts":now_timestamp()?,"agent":pending.conversation.as_str(),"segment":context.segment.id,
            "ordinal":ordinal,"turn":admitted.turn,"origin":admitted.origin,"source_head":context.source_head,"admitted_at":admitted.admitted_at,"message":admitted.message});
        if let Some(notice) = &admitted.instructions {
            value["instructions"] = serde_json::to_value(notice)?;
        }
        if large.contains(&ordinal) {
            append_large_admission(&mut facts, value)?;
        } else {
            facts.push(EventPayload::Unknown(value));
        }
    }
    if !context.catalog_changes.is_empty() {
        confirmation["catalog_changes"] = json!(context.catalog_changes);
    }
    for (field, current, previous) in [
        (
            "confirmed_skills",
            &context.confirmed_skills,
            &cursor.confirmed_skills,
        ),
        (
            "confirmed_tools",
            &context.confirmed_tools,
            &cursor.confirmed_tools,
        ),
    ] {
        if let Some(catalog) = current
            && (context.new_segment || current != previous)
        {
            confirmation[field] = serde_json::to_value(catalog)?;
        }
    }
    confirmation["segment"] = context.segment.id.into();
    confirmation["context_head"] = context.messages.len().into();
    confirmation["source_head"] = context.source_head.into();
    if (context.new_segment && !context.recent_dirs.is_empty())
        || context.recent_dirs != cursor.recent_dirs
    {
        confirmation["recent_dirs"] = json!(context.recent_dirs);
    }
    facts.push(EventPayload::Unknown(confirmation));
    Ok(facts)
}

pub(super) fn commit_context(
    pending: &mut TurnState,
    context: &mut ContextCommit,
    confirmation: serde_json::Value,
    request: Option<(&str, u32)>,
) -> Result<Option<u64>> {
    // Reuse the prefix hash's serialization outside the journal lock. Only
    // near-limit messages need block sizing, and only a committed batch may
    // advance the cursor's hash.
    let cursor = pending
        .context_cursor
        .as_ref()
        .expect("runtime context cursor exists");
    let frozen_head = context.prefix_context_head;
    let expected_frozen_head = if context.new_segment {
        0
    } else {
        cursor.admitted.len()
    };
    if frozen_head != expected_frozen_head {
        return Err(Error::InvalidEventStream(
            "prepared history boundary differs from the committed prefix".into(),
        ));
    }
    if context.messages.len() < frozen_head
        || (!Arc::ptr_eq(&context.messages, &cursor.admitted)
            && context.messages[..frozen_head] != cursor.admitted[..frozen_head])
    {
        return Err(Error::InvalidEventStream(
            "prepared context would change its committed prefix without a successor segment".into(),
        ));
    }
    let mut encoding = cursor.staged_encoding(context.new_segment);
    let mut large = Vec::new();
    for (ordinal, admitted) in context
        .messages
        .iter()
        .enumerate()
        .skip(context.prefix_context_head)
    {
        if encoding.append(ordinal, admitted)? > BLOCK_BUDGET && admitted.message.blocks.len() > 1 {
            large.push(ordinal);
        }
    }
    let (session, execution) = (pending.session.clone(), pending.execution);
    let mut batch = None;
    session.commit_model_batch(pending.conversation.as_str(), execution, |first| {
        let payloads = context_batch(pending, context, confirmation, first, &large)?;
        if request.is_none() {
            match EventStore::validate_batch_records(first, &payloads) {
                Err(Error::InvalidArgument(_)) => return Ok(Vec::new()),
                result => result?,
            }
        }
        batch = Some((first, payloads.len() as u64));
        Ok(payloads)
    })?;
    let Some((first, count)) = batch else {
        return Ok(None);
    };
    context.catalog_changes.clear();
    let segment_id = context.segment.id;
    let cursor = pending
        .context_cursor
        .as_mut()
        .expect("runtime context cursor exists");
    cursor.commit(
        context.segment.clone(),
        context.messages.clone(),
        context.source_head,
        encoding,
        request.map(|(id, images)| (pending.turn, id, images)),
    )?;
    cursor.recent_dirs = Arc::clone(&context.recent_dirs);
    cursor
        .confirmed_skills
        .clone_from(&context.confirmed_skills);
    cursor.confirmed_tools.clone_from(&context.confirmed_tools);
    // commit installs the confirmed segment, admissions
    // and source watermark. Never skip an intervening write from another task.
    if cursor.after == context.source_head && first - 1 == cursor.after {
        cursor.after += count;
    }
    Ok(Some(segment_id))
}
