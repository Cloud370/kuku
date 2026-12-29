use crate::i18n::ui;
use crossterm::event::KeyEvent;
use kuku_client::{Error, OutputChunk};

use crate::jobs::{Job, Selection};
use crate::keys::Shortcut;
use crate::transcript::{InlineOutputEffect, ReadingTarget};

use super::{Address, App, Modal};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum KeyboardFocus {
    #[default]
    Composer,
    Queue,
    Request,
    Transcript,
}

impl App {
    pub(crate) fn composer_focused(&self) -> bool {
        let pane = self.pane();
        !pane.contextual_focus.active
            && (pane.keyboard_focus == KeyboardFocus::Composer
                || pane.keyboard_focus == KeyboardFocus::Transcript
                    && !pane.transcript.is_reading())
    }

    pub(crate) fn toggle_transcript_detail(&mut self, key: &crate::transcript::DetailKey) -> bool {
        self.pane_mut().turn_jump = None;
        if let Some((rewind_event_id, action)) = key.rewind_group_action() {
            return self.activate_readonly_rewind_group(rewind_event_id, action);
        }
        let (width, height) = self.transcript_area;
        if key.is_inline_output() {
            let id = self.modal_id();
            let pane = self.pane_mut();
            let Some(effect) = pane
                .transcript
                .activate_inline_output(key, id, width, height)
            else {
                return false;
            };
            if pane.transcript.is_reading() {
                pane.keyboard_focus = KeyboardFocus::Transcript;
            }
            match effect {
                InlineOutputEffect::Render => {}
                InlineOutputEffect::Read {
                    id,
                    output,
                    offset,
                    limit,
                } => {
                    self.effects
                        .push(Job::Output(self.selection(), id, output, offset, limit));
                }
                InlineOutputEffect::Name(output) => self.prompt_value_name(Some(output)),
            }
            return true;
        }
        if let Some(outputs) = self.pane().transcript.detail_outputs(key) {
            self.show_outputs(outputs);
            return true;
        }
        if self.pane().transcript.note_is_open(key) {
            return self.pane_mut().transcript.close_notes();
        }
        if self.pane_mut().transcript.open_notes(key, width, height) {
            self.pane_mut().keyboard_focus = KeyboardFocus::Transcript;
            return true;
        }
        let pane = self.pane_mut();
        let changed = pane.transcript.toggle_in_view(key, width, height);
        if changed && pane.transcript.is_reading() {
            pane.keyboard_focus = KeyboardFocus::Transcript;
        }
        changed
    }

    pub(super) fn output_loaded(
        &mut self,
        selection: Selection,
        id: u64,
        result: Result<OutputChunk, Error>,
    ) {
        if selection.target.workspace != self.workspace {
            return;
        }
        if selection == self.selection() {
            let viewer = match &mut self.modal {
                Some(Modal::Output(viewer)) => Some(viewer),
                Some(Modal::Prompt(prompt)) => match &mut prompt.kind {
                    crate::menu::PromptKind::SaveValue {
                        previous_output, ..
                    } => previous_output.as_mut(),
                    _ => None,
                },
                _ => None,
            };
            if let Some(viewer) = viewer.filter(|viewer| viewer.id == id) {
                match result {
                    Ok(chunk) => viewer.apply(chunk),
                    Err(error) => {
                        viewer.loading = false;
                        viewer.problem = Some(ui().app_output(crate::feedback::message(&error)));
                    }
                }
                return;
            }
        }
        let address = Address {
            session: selection.target.session_id,
            agent: selection.target.agent,
        };
        if let Some(pane) = self.panes.get_mut(&address) {
            pane.transcript
                .apply_inline_output(id, result.map_err(|error| crate::feedback::message(&error)));
        }
    }

    pub(crate) fn focus_composer(&mut self) {
        self.cancel_queue_action();
        let pane = self.pane_mut();
        pane.turn_jump = None;
        pane.keyboard_focus = KeyboardFocus::Composer;
        pane.transcript.set_focused_rewind_group(None);
    }

    pub(crate) fn focus_history(&mut self) {
        let pane = self.pane_mut();
        pane.turn_jump = None;
        pane.keyboard_focus = KeyboardFocus::Transcript;
    }

    pub(crate) fn jump_latest(&mut self) {
        self.pane_mut().transcript.show_latest();
        self.focus_composer();
    }

    pub(crate) fn reading_key(&mut self, key: KeyEvent) -> bool {
        if Shortcut::LATEST.matches(key)
            || Shortcut::READING_BACK.matches(key) && self.pane().transcript.is_reading()
        {
            self.jump_latest();
            return true;
        }
        let page = self.transcript_area.1.saturating_sub(1).max(1) as isize;
        let amount = if Shortcut::PAGE_UP.matches(key) {
            -page
        } else if Shortcut::PAGE_DOWN.matches(key) {
            page
        } else if !self.composer_focused() && Shortcut::UP.matches(key) {
            -1
        } else if !self.composer_focused() && Shortcut::DOWN.matches(key) {
            1
        } else {
            return false;
        };
        self.scroll(amount);
        true
    }

    pub(crate) fn scroll(&mut self, amount: isize) {
        self.navigate_history(ReadingTarget::Rows(amount));
    }

    pub(crate) fn navigate_history(&mut self, mut target: ReadingTarget) {
        let (width, height) = self.transcript_area;
        let pane = self.pane_mut();
        pane.turn_jump = None;
        let request = pane.transcript.navigate(&mut target, width, height);
        let pane = self.pane();
        if !pane.transcript.browsing_edits() && pane.original_message().is_none() {
            if pane.transcript.is_reading() {
                self.focus_history();
            } else {
                self.focus_composer();
            }
        }
        if let Some(request) = request {
            if let ReadingTarget::Turn(edge) = target {
                self.pane_mut().turn_jump = Some(edge);
            }
            if self.pane().history_in_flight.is_none() && self.require_service() {
                self.pane_mut().history_in_flight = Some(request);
                self.effects.push(Job::History(self.selection(), request));
            }
        }
    }
}
