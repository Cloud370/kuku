use crate::i18n::ui;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;
use crate::keys::Shortcut;

const DOUBLE_ESCAPE_WINDOW: Duration = Duration::from_millis(500);

impl App {
    pub(super) fn rewind_escape(&mut self) {
        if !self.composer_focused() {
            self.rewind_armed = None;
            self.deactivate_context_focus();
            self.focus_composer();
            return;
        }
        if self.pane().running_execution().is_some() {
            self.rewind_armed = None;
            self.interrupt_current_turn();
            self.deactivate_context_focus();
            self.focus_composer();
            return;
        }
        if self.pane().busy_or_waiting() {
            self.rewind_armed = None;
            return;
        }
        if !self.pane().draft.text().is_empty() {
            self.rewind_armed = None;
            return;
        }
        let now = Instant::now();
        if self
            .rewind_armed
            .take()
            .is_some_and(|deadline| now <= deadline)
        {
            self.browse_message_edits(None);
        } else {
            self.rewind_armed = Some(now + DOUBLE_ESCAPE_WINDOW);
            self.notice = Some(crate::app::Notice::temporary(
                ui().actions_edit_key(),
                now + DOUBLE_ESCAPE_WINDOW,
            ));
        }
    }

    pub(super) fn message_edit_navigation_key(&mut self, key: KeyEvent) {
        if Shortcut::ESCAPE.matches(key) || Shortcut::CLEAR.matches(key) {
            self.cancel_message_edit();
            return;
        }
        if let Some(offset) = Shortcut::list_offset(key) {
            self.navigate_message_edits(offset < 0);
            return;
        }
        if key.modifiers != KeyModifiers::NONE {
            return;
        }
        match key.code {
            KeyCode::Left => self.navigate_message_edits(true),
            KeyCode::Right => self.navigate_message_edits(false),
            KeyCode::Enter => {
                self.load_message_for_edit();
                if self.pane().loading_message_edit() {
                    self.wait_for_enter_release = true;
                }
            }
            KeyCode::PageUp | KeyCode::PageDown => {
                let page = self.transcript_area.1.saturating_sub(1).max(1) as isize;
                let amount = if key.code == KeyCode::PageUp {
                    -page
                } else {
                    page
                };
                self.scroll(amount);
            }
            _ => {}
        }
    }

    pub(super) fn rewind_picker_key(&mut self, key: KeyEvent) -> bool {
        let amount = if let Some(offset) = Shortcut::list_offset(key) {
            offset
        } else if Shortcut::PAGE_UP.matches(key) {
            -(self.modal_page.max(1) as isize)
        } else if Shortcut::PAGE_DOWN.matches(key) {
            self.modal_page.max(1) as isize
        } else {
            return false;
        };
        self.move_rewind_selection(amount)
    }
}
