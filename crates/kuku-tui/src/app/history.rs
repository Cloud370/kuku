use crate::i18n::ui;
use std::collections::BTreeMap;

use kuku_client::{Error, RewindGroupPage};

use crate::jobs::{Job, LoadedHistory, Selection};
use crate::menu::{Choice, ChoiceKind, Picker, RewindLoad, Ticket};
use crate::transcript::{HistoryRequest, MAX_RECORDS, RewindGroupRequest};

use super::App;
use super::rewind::{rewind_event_id, rewind_history_header};

impl App {
    pub(super) fn apply_rewind_page(
        &mut self,
        selection: Selection,
        ticket: Ticket,
        before: Option<u64>,
        result: Result<(Vec<Choice>, Option<u64>), Error>,
    ) {
        if selection != self.selection() {
            return;
        }
        let Some(super::Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        if picker.ticket != ticket {
            return;
        }
        let Some(history) = &mut picker.rewind_history else {
            return;
        };
        let RewindLoad::Page {
            before: expected,
            pending_up,
        } = history.load
        else {
            return;
        };
        if history.selection != selection || expected != before {
            return;
        }
        history.load = RewindLoad::Idle;
        picker.loading = false;
        match result {
            Ok((choices, next_before))
                if before.is_none_or(|cursor| next_before.is_none_or(|next| next < cursor)) =>
            {
                history.next_before = next_before;
                picker.problem = None;
                let limited = merge_rewind_choices(picker, choices, pending_up);
                let history = picker
                    .rewind_history
                    .as_mut()
                    .expect("rewind history exists");
                history.window_limited |= limited;
                picker.header = rewind_history_header(next_before, false, history.window_limited);
            }
            Ok(_) => {
                picker.problem = Some(ui().app_history_stale().into());
                picker.header =
                    rewind_history_header(history.next_before, false, history.window_limited);
            }
            Err(error) => {
                picker.header =
                    rewind_history_header(history.next_before, false, history.window_limited);
                if before.is_none() {
                    picker.set_local(vec![Choice::new(
                        ui().setup_retry(),
                        "",
                        ChoiceKind::OpenHistoryBranches,
                    )]);
                    picker.problem = Some(ui().app_history_enter(crate::feedback::message(&error)));
                } else {
                    picker.problem = Some(ui().app_history_up(crate::feedback::message(&error)));
                }
            }
        }
    }

    #[cfg(feature = "ui-lab")]
    pub(crate) fn accepts_recent_history(&self) -> bool {
        let pane = self.pane();
        pane.history_in_flight == Some(HistoryRequest::Recent) && !pane.history_invalidated
    }

    pub(super) fn apply_history_update(
        &mut self,
        selection: Selection,
        request: HistoryRequest,
        result: Result<LoadedHistory, Error>,
    ) {
        if selection != self.selection() {
            return;
        }
        if self.pane().history_invalidated {
            let request = HistoryRequest::Recent;
            let pane = self.pane_mut();
            pane.history_invalidated = false;
            pane.turn_jump = None;
            pane.history_in_flight = Some(request);
            self.effects.push(Job::History(selection, request));
        } else {
            match result {
                Ok(loaded) => self.apply_loaded_history(request, loaded),
                Err(error) => {
                    self.pane_mut().history_in_flight = None;
                    self.pane_mut().turn_jump = None;
                    self.pane_mut().transcript.edit_page_direction();
                    self.problem(ui().app_history_scroll(crate::feedback::message(&error)));
                }
            }
        }
    }

    // Replays contain only accepted pages. A superseded response that would
    // have cleared the invalidation flag online is deliberately absent.
    pub(crate) fn apply_loaded_history(&mut self, request: HistoryRequest, loaded: LoadedHistory) {
        let pane = self.pane_mut();
        pane.history_in_flight = None;
        pane.history_invalidated = false;
        match loaded {
            LoadedHistory::Before(page) => pane.transcript.apply_page(request, page),
            LoadedHistory::After(page) => pane.transcript.apply_forward_page(request, page),
        }
        let jump = pane.turn_jump.take();
        if let Some(older) = pane.transcript.edit_page_direction() {
            self.navigate_message_edits(older);
        } else if let Some(edge) = jump
            && pane.keyboard_focus == super::KeyboardFocus::Transcript
            && pane.transcript.is_reading()
            && !pane.contextual_focus.active
            && self.modal.is_none()
        {
            // A late page may extend the cache, but only the reader that
            // requested the jump still owns the viewport and keyboard.
            self.navigate_history(crate::transcript::ReadingTarget::Turn(edge));
        }
    }

    pub(super) fn apply_rewind_group_history_update(
        &mut self,
        selection: Selection,
        request: RewindGroupRequest,
        result: Result<RewindGroupPage, Error>,
    ) {
        if selection != self.selection() {
            return;
        }
        let result = result.map_err(|error| crate::feedback::message(&error));
        self.pane_mut()
            .transcript
            .apply_rewind_group_page(&request, result);
    }
}

fn merge_rewind_choices(picker: &mut Picker, earlier: Vec<Choice>, pending_up: usize) -> bool {
    let visible = picker.visible_choices();
    let selected = visible
        .get(picker.selected)
        .and_then(|choice| rewind_event_id(choice));
    let mut choices: BTreeMap<_, _> = visible
        .into_iter()
        .filter_map(|choice| rewind_event_id(choice).map(|id| (id, choice.clone())))
        .collect();
    for choice in earlier {
        if let Some(id) = rewind_event_id(&choice) {
            choices.entry(id).or_insert(choice);
        }
    }
    let mut choices: Vec<_> = choices.into_values().collect();
    let limited = choices.len() > MAX_RECORDS;
    choices.truncate(MAX_RECORDS);
    let anchor = selected
        .and_then(|selected| {
            choices
                .iter()
                .position(|choice| rewind_event_id(choice) == Some(selected))
        })
        .unwrap_or_else(|| choices.len().saturating_sub(1));
    picker.set_older_choices(choices, anchor);
    if selected.is_some() && pending_up > 0 {
        picker.move_by(-(pending_up as isize));
    }
    limited
}
