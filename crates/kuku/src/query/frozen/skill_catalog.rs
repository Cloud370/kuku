use std::fmt::Write as _;
use std::sync::Arc;

use crate::Result;
use crate::context::CanonicalMessage;
use crate::context::runtime::{AdmittedMessage, ConfirmedCatalog, FrozenSegment, MessageOrigin};
use crate::skill::model_catalog::{self, CatalogAnchor};
use crate::skill::registry::detect_skill_changes;
use crate::skill::session::read_catalog_id;

use super::{TurnState, admission::input_admissions, insert_runtime_notice};

pub(super) fn is_notice(entry: &AdmittedMessage) -> bool {
    entry.origin == MessageOrigin::Runtime && model_catalog::anchor(&entry.message).is_some()
}

pub(super) struct Update {
    pub(super) index: Option<usize>,
    pub(super) changed: bool,
    pub(super) confirmed: Option<Arc<ConfirmedCatalog>>,
}

pub(super) fn append_notice(
    pending: &TurnState,
    segment: &FrozenSegment,
    messages: &mut Vec<AdmittedMessage>,
    frozen_head: usize,
    confirmed: Option<&Arc<ConfirmedCatalog>>,
) -> Result<Update> {
    let mut update = Update {
        index: None,
        changed: false,
        confirmed: confirmed.cloned(),
    };
    let (Some(registry), Some(current)) =
        (&pending.skill_registry, pending.skill_catalog_id.as_deref())
    else {
        return Ok(update);
    };
    if !segment.tools.iter().any(|tool| {
        matches!(
            tool.name.as_str(),
            "list_skills" | "search_skills" | "use_skill"
        )
    }) {
        return Ok(update);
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
    let mut notice = match known {
        Some(id) if id == current => None,
        Some(id) => {
            let previous = read_catalog_id(&pending.events_path, id)?;
            model_catalog::changes(&previous, registry, id, current)
        }
        None => Some(model_catalog::full(registry, current)),
    };
    // A rebuilt prelude already contains the new catalog. Conversely, a
    // checkpoint can need the old delta again even when nothing changed.
    // Reuse the model diff whenever both comparisons start from the same ID.
    let same = confirmed.is_some_and(|previous| previous.id == current);
    if let Some(previous) = confirmed.filter(|_| !same) {
        if known == Some(previous.id.as_str()) {
            update.changed = notice.is_some();
        } else {
            let old = read_catalog_id(&pending.events_path, &previous.id)?;
            if let Some(changes) = detect_skill_changes(&old, registry) {
                update.changed = true;
                // The rebuilt list contains names and descriptions, but an
                // older body can survive later in history. Mark revisions at
                // the new input without adding a second catalog or delta.
                if notice.is_none() && !changes.updated.is_empty() {
                    let mut text =
                        String::from("Earlier instructions for these Skills are outdated.\n");
                    for name in changes.updated {
                        let _ = writeln!(text, "Updated: {name} (new revision)");
                    }
                    notice = Some(CanonicalMessage::user_text(text));
                }
            }
        }
    }
    if notice.is_none() && same {
        return Ok(update);
    }
    // A retried Turn may reuse its already-persisted input from the interrupted
    // Turn. Bind the notice to that original input so a rewind removes both.
    let admitted_at = input_admissions(messages, pending.turn, pending.resume_input_turn)
        .next()
        .map_or(pending.turn, |entry| entry.admitted_at);
    update.index = notice.as_ref().map(|notice| {
        insert_runtime_notice(
            messages,
            pending.turn,
            notice,
            MessageOrigin::Runtime,
            frozen_head,
            admitted_at,
        )
    });
    if !same {
        update.confirmed = Some(Arc::new(ConfirmedCatalog {
            id: current.to_owned(),
            admitted_at: update
                .index
                .map_or(admitted_at, |index| messages[index].admitted_at),
        }));
    }
    Ok(update)
}
