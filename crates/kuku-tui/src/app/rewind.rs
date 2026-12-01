use kuku_client::{Error, ImageAttachment, MessageDraft, OutputReference};

use super::{App, Pane};
use crate::editor::Editor;
use crate::jobs::{Job, Selection};
use crate::menu::{Choice, ChoiceKind, PickerKind, RewindHistory, RewindLoad, Ticket};
use crate::transcript::HistoryRequest;

pub(crate) const REWIND_PAGE: usize = 12;
const PREFETCH_UP_ROWS: usize = 2;

#[derive(Debug)]
pub(super) struct EditedDraft {
    event_id: u64,
    editor: Editor,
    images: Vec<super::images::DraftImage>,
    recalled_images: Option<Vec<super::images::DraftImage>>,
    values: Vec<(String, OutputReference)>,
}

impl Pane {
    pub(crate) fn original_message(&self) -> Option<u64> {
        self.edited_draft.as_ref().map(|draft| draft.event_id)
    }

    pub(super) fn start_edited_draft(
        &mut self,
        event_id: u64,
        text: &str,
        images: Vec<ImageAttachment>,
    ) {
        self.edited_draft = Some(EditedDraft {
            event_id,
            editor: std::mem::take(&mut self.draft),
            images: std::mem::take(&mut self.draft_images),
            recalled_images: self.recall_images.take(),
            values: std::mem::take(&mut self.value_attachments),
        });
        self.restore_draft_images(text, images);
    }

    pub(super) fn finish_edited_draft(&mut self) -> Option<u64> {
        let previous = self.edited_draft.take()?;
        self.clear_draft_images();
        self.draft = previous.editor;
        self.draft_images = previous.images;
        self.recall_images = previous.recalled_images;
        self.value_attachments = previous.values;
        self.draft_changed();
        Some(previous.event_id)
    }
}

impl App {
    pub(crate) fn browse_message_edits(&mut self) {
        let pane = self.pane();
        if !pane.exists || pane.busy_or_waiting() {
            self.problem("Open an idle Session to edit a past message");
            return;
        }
        if pane.original_message().is_some()
            || pane.clipboard_ticket.is_some()
            || pane.draft.recalled_image_event().is_some()
            || pane.value_saving
            || pane.sending
        {
            self.problem("Finish the current draft action before editing a past message");
            return;
        }
        if !self.require_service() {
            return;
        }
        self.pane_mut().transcript.begin_edit_browsing();
        self.navigate_message_edits(true);
    }

    pub(crate) fn navigate_message_edits(&mut self, older: bool) {
        if self.pane().edit_source.is_some() || self.pane().history_in_flight.is_some() {
            return;
        }
        let agent = self.active.agent.clone();
        let request = self
            .pane_mut()
            .transcript
            .move_edit_selection(&agent, older);
        if let Some(request) = request {
            self.pane_mut().history_in_flight = Some(request);
            self.effects.push(Job::History(self.selection(), request));
        } else if self.pane().transcript.selected_edit().is_none() {
            self.pane_mut().transcript.end_edit_browsing();
            self.problem("No earlier user messages");
        }
    }

    pub(crate) fn scroll_message_edits(&mut self, amount: isize) {
        let (width, height) = self.transcript_area;
        if let Some(request) = self.pane_mut().transcript.scroll(amount, width, height)
            && self.pane().history_in_flight.is_none()
            && self.require_service()
        {
            self.pane_mut().history_in_flight = Some(request);
            self.effects.push(Job::History(self.selection(), request));
        }
    }

    pub(crate) fn cancel_message_edit(&mut self) -> bool {
        let pane = self.pane_mut();
        if pane.transcript.browsing_edits() {
            pane.transcript.end_edit_browsing();
            pane.edit_source = None;
            return true;
        }
        pane.finish_edited_draft().is_some()
    }

    pub(crate) fn load_message_for_edit(&mut self) {
        let Some(event_id) = self.pane().transcript.selected_edit() else {
            return;
        };
        if self.pane().edit_source.is_some() || !self.require_service() {
            return;
        }
        let ticket = Ticket::initial(self.modal_id());
        self.pane_mut().edit_source = Some((ticket, event_id));
        self.effects
            .push(Job::RewindSource(self.selection(), ticket, event_id));
    }

    pub(crate) fn rewind_picker_current(&mut self, ticket: u64) -> bool {
        let selection = self.selection();
        let Some(super::Modal::Picker(picker)) = &self.modal else {
            return false;
        };
        if picker.kind != PickerKind::HistoryJump || picker.ticket.id != ticket {
            return false;
        }
        let current = picker
            .rewind_history
            .as_ref()
            .is_some_and(|history| history.selection == selection);
        if !current {
            self.modal = None;
            self.effects.push(Job::ClosePicker);
            self.problem("Selected history is no longer current · reopen /tree");
        }
        current
    }

    pub(crate) fn move_rewind_selection(&mut self, amount: isize) -> bool {
        let Some(super::Modal::Picker(picker)) = &self.modal else {
            return false;
        };
        if picker.kind != PickerKind::HistoryJump {
            return false;
        }
        if !self.rewind_picker_current(picker.ticket.id) {
            return true;
        }
        let Some(super::Modal::Picker(picker)) = &mut self.modal else {
            return true;
        };
        let pending_up = amount
            .unsigned_abs()
            .saturating_sub(picker.selected)
            .min(REWIND_PAGE);
        if amount > 0 {
            if let Some(RewindHistory {
                load: RewindLoad::Page { pending_up, .. },
                ..
            }) = &mut picker.rewind_history
            {
                *pending_up = 0;
            }
        }
        picker.move_by(amount);
        if amount < 0
            && (picker.selected == 0
                || picker.selected <= PREFETCH_UP_ROWS && picker.problem.is_none())
        {
            self.load_rewind_history(pending_up);
        }
        true
    }

    pub(super) fn apply_rewind_source_update(
        &mut self,
        selection: Selection,
        ticket: Ticket,
        event_id: u64,
        result: Result<MessageDraft, Error>,
    ) {
        if selection != self.selection() {
            return;
        }
        let pane = self.pane_mut();
        if pane.edit_source != Some((ticket, event_id)) {
            return;
        }
        pane.edit_source = None;
        if !pane.transcript.browsing_edits() {
            return;
        }
        match result {
            Ok(draft) => {
                pane.transcript.end_edit_browsing();
                pane.start_edited_draft(event_id, &draft.text, draft.images);
                self.focus_composer();
            }
            Err(error) => self.problem(format!("Could not load message · {error}")),
        }
    }

    pub(crate) fn refresh_rewind_history(&mut self, commit: u64) {
        if !self.require_service() {
            return;
        }
        let request = HistoryRequest::Recent;
        let selection = self.selection();
        let pane = self.pane_mut();
        if commit <= pane.last_history_change {
            return;
        }
        pane.last_history_change = commit;
        pane.transcript.invalidate_after_rewind();
        if pane.history_in_flight.is_some() {
            pane.history_invalidated = true;
            return;
        }
        pane.history_invalidated = false;
        pane.history_in_flight = Some(request);
        self.effects.push(Job::History(selection, request));
    }

    fn load_rewind_history(&mut self, pending_up: usize) {
        if !self.require_service() {
            return;
        }
        let Some(super::Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        let Some(history) = &mut picker.rewind_history else {
            return;
        };
        match &mut history.load {
            RewindLoad::Page {
                pending_up: queued, ..
            } => {
                *queued = (*queued).max(pending_up);
                return;
            }
            RewindLoad::Idle => {}
        }
        let Some(before) = history.next_before else {
            return;
        };
        history.load = RewindLoad::Page {
            before: Some(before),
            pending_up,
        };
        let selection = history.selection.clone();
        let window_limited = history.window_limited;
        let selected = picker.selected;
        let ticket = picker.begin_search();
        picker.selected = selected;
        picker.header = rewind_history_header(Some(before), true, window_limited);
        self.effects
            .push(Job::HistoryJump(selection, ticket, Some(before)));
    }
}

pub(super) fn rewind_history_header(
    next_before: Option<u64>,
    loading: bool,
    window_limited: bool,
) -> String {
    let status = if loading {
        "Loading earlier turns…"
    } else if next_before.is_some() {
        "↑ at the top loads earlier turns"
    } else {
        "All earlier turns loaded"
    };
    if window_limited {
        format!("{status}\nHistory window limit reached · reopen /tree for recent turns")
    } else {
        status.into()
    }
}

pub(super) fn rewind_event_id(choice: &Choice) -> Option<u64> {
    match &choice.kind {
        ChoiceKind::HistoryJumpReview(destination) => Some(destination.point.event_id),
        _ => None,
    }
}
