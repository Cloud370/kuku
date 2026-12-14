use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};

use super::{App, Job, Modal, PromptKind, Shortcut};
use crate::menu::{ChoiceKind, PickerKind};

impl App {
    pub(super) fn key(&mut self, key: KeyEvent) {
        if !Shortcut::accepts_event(key) {
            return;
        }
        if self.sidebar_key(key) {
            return;
        }
        if matches!(self.modal, Some(Modal::Jobs)) {
            self.jobs_key(key);
            return;
        }
        self.dismiss_confirmation();
        if !Shortcut::UP.matches(key) && !Shortcut::PREVIOUS_PROMPT.matches(key) {
            self.clear_deferred_input_recall();
        }
        if self.modal.is_none() && self.pane().transcript.browsing_edits() {
            self.message_edit_navigation_key(key);
            return;
        }
        if self.modal.is_none() && key.kind == KeyEventKind::Press && Shortcut::JOBS.matches(key) {
            self.open_jobs();
            return;
        }
        if self.modal.is_none() && Shortcut::MEMORY.matches(key) && key.kind == KeyEventKind::Press
        {
            self.open_memory();
            return;
        }
        if self.modal.is_none()
            && Shortcut::PERMISSIONS.matches(key)
            && key.kind == KeyEventKind::Press
        {
            self.open_permissions();
            return;
        }
        if self.modal.is_none()
            && Shortcut::QUESTIONS.matches(key)
            && key.kind == KeyEventKind::Press
            && self.first_question()
        {
            return;
        }
        if self.modal.is_none()
            && Shortcut::REPLY.matches(key)
            && key.kind == KeyEventKind::Press
            && self.open_approvals()
        {
            return;
        }
        if matches!(self.modal, Some(Modal::SendRouteConfirmation(_)))
            && !Shortcut::ESCAPE.matches(key)
            && !Shortcut::ENTER.matches(key)
        {
            self.close_picker();
        }
        if Shortcut::ESCAPE.matches(key)
            || Shortcut::CLEAR.matches(key)
                && (self.modal.is_none() && !self.composer_focused()
                    || matches!(&self.modal, Some(Modal::Picker(picker))
                        if matches!(picker.kind, PickerKind::Messages | PickerKind::MessageActions)))
        {
            self.escape();
            return;
        }
        if self.modal.is_some() {
            self.modal_selection.cancel_drag();
        } else if !(self.opens_command_menu(key)
            || Shortcut::ACTIONS.matches(key)
            || Shortcut::ACTIONS_ALIAS.matches(key)
            || Shortcut::CYCLE_THINKING.matches(key)
            || (Shortcut::ENTER.matches(key) || Shortcut::NEXT_TURN.matches(key))
                && self.bare_exit_draft())
        {
            self.text_selection.cancel_drag();
        }
        self.rewind_armed = None;
        let address = self.active.clone();
        let draft = self.pane().draft.content_revision();
        let from_composer_view = self.modal.is_none();
        match self.modal {
            Some(Modal::Help(_)) if key.code == KeyCode::Char('/') && super::is_text(key) => {
                self.command_menu()
            }
            Some(Modal::Help(ref mut guide)) => guide.key(key),
            Some(Modal::Picker(_)) => self.picker_key(key),
            Some(Modal::Prompt(_)) => self.prompt_key(key),
            Some(Modal::Output(_)) => self.output_key(key),
            Some(Modal::StatusLineEditor(_)) => self.statusline_key(key),
            Some(Modal::Jobs) => unreachable!(),
            Some(Modal::Language(_)) => self.language_event(crossterm::event::Event::Key(key)),
            Some(Modal::Notifications(_)) => self.notification_key(key),
            Some(Modal::Memory(_)) => self.memory_key(key),
            Some(Modal::Permissions(_)) => self.permission_mode_key(key),
            Some(Modal::Approvals(_)) => self.approval_key(key),
            Some(Modal::ExitConfirmation) => self.exit_confirmation_key(key),
            Some(Modal::SendRouteConfirmation(_)) => {
                if Shortcut::ENTER.matches(key) {
                    self.confirm_send_route();
                }
            }

            None => self.composer_key(key),
        }
        if let Some(pane) = self.panes.get_mut(&address) {
            if pane.draft.content_revision() != draft {
                if from_composer_view {
                    self.wait_for_enter_release = false;
                }
                pane.draft_changed();
            }
        }
    }

    fn escape(&mut self) {
        if self.modal.is_some() {
            self.rewind_armed = None;
            self.modal_selection.cancel_drag();
            self.escape_modal();
            return;
        }
        if self.text_selection.is_selecting() {
            self.text_selection.cancel_drag();
        } else if self.pane().transcript.focused_rewind_group().is_some() {
            self.deactivate_context_focus();
            self.focus_composer();
        } else if self.composer_focused()
            && (self.cancel_message_edit() || self.pane_mut().cancel_draft_recall())
        {
            self.rewind_armed = None;
        } else if !self.pane_mut().transcript.close_notes() {
            self.rewind_escape();
            return;
        }
        self.rewind_armed = None;
    }

    fn escape_modal(&mut self) {
        if let Some(Modal::Memory(panel)) = &mut self.modal
            && panel.back()
        {
            return;
        }
        if self.back_from_thinking_confirmation()
            || self.back_from_agent_setup()
            || self.back_from_history_jump()
            || self.back_to_output()
            || self.back_to_parent_picker()
        {
            return;
        }
        if let Some(Modal::Picker(picker)) = &self.modal
            && matches!(picker.kind, PickerKind::MessageActions)
            && let Some(
                ChoiceKind::MessageAction { message, .. }
                | ChoiceKind::Detail {
                    message: Some(message),
                    ..
                },
            ) = picker.selected_choice()
        {
            self.back_to_messages(message);
            return;
        }
        self.modal_selection.clear();
        match self.modal.take() {
            Some(Modal::Prompt(prompt)) => {
                if matches!(prompt.kind, PromptKind::Question { .. }) {
                    self.save_question_draft(prompt);
                    self.pane_mut().contextual_focus.cursor = None;
                } else {
                    self.effects.push(Job::ClosePicker);
                }
            }
            Some(Modal::Picker(picker))
                if matches!(
                    picker.kind,
                    PickerKind::RemovalScope | PickerKind::RemovalReview
                ) =>
            {
                self.modal = picker.previous.map(Modal::Picker);
            }
            Some(Modal::Picker(picker)) if matches!(picker.kind, PickerKind::Messages) => {
                self.deactivate_context_focus();
                self.focus_composer();
                self.effects.push(Job::ClosePicker);
            }
            Some(Modal::Help(_) | Modal::ExitConfirmation) | None => {}
            Some(_) => self.effects.push(Job::ClosePicker),
        }
    }

    pub(crate) fn paste(&mut self, text: &str) {
        if matches!(self.modal, Some(Modal::Jobs)) {
            self.jobs_event(&crossterm::event::Event::Paste(text.to_owned()));
            return;
        }
        self.dismiss_confirmation();
        if matches!(self.modal, Some(Modal::SendRouteConfirmation(_))) {
            self.close_picker();
        }
        if self.modal.is_some() {
            self.modal_selection.cancel_drag();
        } else {
            self.text_selection.cancel_drag();
        }
        self.rewind_armed = None;
        if matches!(&self.modal, Some(Modal::Help(_))) || self.pane().transcript.browsing_edits() {
            return;
        }
        let address = self.active.clone();
        let draft = self.pane().draft.content_revision();
        if let Some(Modal::Memory(panel)) = &mut self.modal {
            panel.paste(text);
        } else if let Some(Modal::Picker(picker)) = &mut self.modal {
            if picker.kind.searchable() {
                picker.query.insert(&text.replace(['\r', '\n'], " "));
                self.picker_query_changed();
            }
        } else if let Some(Modal::Prompt(prompt)) = &mut self.modal {
            if matches!(&prompt.kind, PromptKind::WithdrawAgentInput { .. }) {
                return;
            } else if prompt.kind.multiline() {
                prompt.editor.insert(text);
                self.question_edited();
            } else {
                prompt.editor.insert(&text.replace(['\r', '\n'], " "));
            }
        } else if self.modal.is_none() {
            self.deactivate_context_focus();
            self.focus_composer();
            self.pane_mut().draft.insert(text);
        }
        if let Some(pane) = self.panes.get_mut(&address) {
            if pane.draft.content_revision() != draft {
                self.wait_for_enter_release = false;
                pane.draft_changed();
            }
        }
    }
}
