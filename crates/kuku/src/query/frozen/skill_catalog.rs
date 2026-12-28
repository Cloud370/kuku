use crate::Result;
use crate::context::runtime::{AdmittedMessage, FrozenSegment, MessageOrigin};
use crate::skill::model_catalog::{self, CatalogAnchor};

use super::{TurnState, admission::input_admissions, insert_runtime_notice};

pub(super) fn append_notice(
    pending: &TurnState,
    segment: &FrozenSegment,
    messages: &mut Vec<AdmittedMessage>,
    frozen_head: usize,
) -> Result<Option<usize>> {
    let (Some(registry), Some(current)) = (&pending.skill_registry, &pending.skill_catalog_id)
    else {
        return Ok(None);
    };
    if !segment.tools.iter().any(|tool| {
        matches!(
            tool.name.as_str(),
            "list_skills" | "search_skills" | "use_skill"
        )
    }) {
        return Ok(None);
    }

    let visible = segment
        .prelude
        .iter()
        .chain(
            messages
                .iter()
                .filter(|entry| entry.origin == MessageOrigin::Runtime)
                .map(|entry| &entry.message),
        )
        .filter_map(model_catalog::anchor);
    let mut known = None;
    for anchor in visible {
        match anchor {
            CatalogAnchor::Full(id) => known = Some(id),
            CatalogAnchor::Delta { from, to } if known == Some(from) => known = Some(to),
            CatalogAnchor::Delta { .. } => known = None,
        }
    }
    let notice = match known {
        Some(id) if id == current => return Ok(None),
        Some(id) => {
            let previous = crate::skill::session::read_catalog_id(&pending.events_path, id)?;
            model_catalog::changes(&previous, registry, id, current)
        }
        None => Some(model_catalog::full(registry, current)),
    };
    // A retried Turn may reuse its already-persisted input from the interrupted
    // Turn. Bind the notice to that original input so a rewind removes both.
    let admitted_at = input_admissions(messages, pending.turn, pending.resume_input_turn)
        .next()
        .map_or(pending.turn, |entry| entry.admitted_at);
    Ok(notice.as_ref().map(|notice| {
        insert_runtime_notice(
            messages,
            pending.turn,
            notice,
            MessageOrigin::Runtime,
            frozen_head,
            admitted_at,
        )
    }))
}
