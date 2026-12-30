use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use kuku::config::ModelRef;

use crate::app::speed::SpeedAction;
use crate::app::{App, Modal};
use crate::keys::Shortcut;
use crate::menu::{ChoiceKind, CommandMenu, MessageAction, PickerKind};

impl App {
    pub(super) fn picker_key(&mut self, key: KeyEvent) {
        if self.model_picker_key(key)
            || self.thinking_picker_key(key)
            || self.rewind_picker_key(key)
        {
            return;
        }
        let page = self.modal_page as isize;
        let details_page = self.modal_info_rows.max(1) as isize;
        let Some(Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        if picker.kind == PickerKind::HistoryJump
            && key.code == KeyCode::Char(' ')
            && key.modifiers.is_empty()
            && key.kind == KeyEventKind::Press
        {
            let ticket = picker.ticket.id;
            if let Some(ChoiceKind::HistoryJumpReview(destination)) = picker.selected_choice()
                && self.rewind_picker_current(ticket)
            {
                self.review_history_jump(destination);
            }
            return;
        }
        if matches!(picker.kind, PickerKind::MessageActions | PickerKind::Images) {
            let offset = match key.code {
                KeyCode::Left if key.modifiers.is_empty() => Some(-1),
                KeyCode::Right if key.modifiers.is_empty() => Some(1),
                _ => None,
            };
            if let Some(offset) = offset {
                picker.cycle_by(offset);
                return;
            }
        }
        let offset = Shortcut::list_offset(key);
        match key {
            key if Shortcut::ENTER.matches(key) => {
                if let Some(choice) = picker.selected_choice() {
                    let kind = picker.kind.clone();
                    let ticket = picker.ticket.id;
                    let recalled = matches!(&choice, ChoiceKind::InputDraft(_));
                    let agent = matches!(&choice, ChoiceKind::Agent { .. })
                        || matches!(&choice, ChoiceKind::Command(CommandMenu::Previous))
                            && self.previous_needs_guard();
                    let session = matches!(&choice, ChoiceKind::Session { .. });
                    let branches = matches!(&choice, ChoiceKind::HistoryJumpReview(_));
                    let editing = matches!(
                        &choice,
                        ChoiceKind::MessageAction {
                            action: MessageAction::Edit,
                            ..
                        }
                    );
                    self.choose(kind, choice, ticket);
                    if agent || session && self.has_composer_draft() {
                        self.guard_agent_enter();
                    } else if recalled || editing && self.pane().loading_message_edit() || branches
                    {
                        self.wait_for_enter_release = true;
                    }
                }
            }
            key if Shortcut::TAB.matches(key) && picker.kind.completes_text() => {
                match (&picker.kind, picker.selected_choice()) {
                    (PickerKind::Commands, Some(ChoiceKind::Command(command))) => {
                        self.complete_command(command);
                    }
                    (
                        PickerKind::Speed,
                        Some(ChoiceKind::Speed(
                            SpeedAction::Apply(Some(tier)) | SpeedAction::Custom(tier),
                        )),
                    ) if picker.query.text() != tier => {
                        picker.query.set_text(tier);
                        self.picker_query_changed();
                    }
                    (PickerKind::Commands, Some(choice @ ChoiceKind::Skill(_)))
                    | (PickerKind::Paths(_), Some(choice @ ChoiceKind::Path(_))) => {
                        let kind = picker.kind.clone();
                        let ticket = picker.ticket.id;
                        self.choose(kind, choice, ticket);
                    }
                    _ => {}
                }
            }
            key if Shortcut::PAGE_UP.matches(key) && picker.kind.scrollable_header() => {
                picker.header_top = picker.header_top.saturating_add_signed(-details_page);
            }
            key if Shortcut::PAGE_DOWN.matches(key) && picker.kind.scrollable_header() => {
                picker.header_top = picker.header_top.saturating_add_signed(details_page);
            }
            key if Shortcut::PAGE_UP.matches(key) => picker.move_by(-page),
            key if Shortcut::PAGE_DOWN.matches(key) => picker.move_by(page),
            _ if let Some(offset) = offset => picker.cycle_by(offset),
            _ if picker.kind.searchable() => {
                let revision = picker.query.content_revision();
                if super::edit(&mut picker.query, key, self.modal_editor_width, false)
                    && picker.query.content_revision() != revision
                {
                    self.picker_query_changed();
                }
            }
            _ => {}
        }
    }

    fn model_picker_key(&mut self, key: KeyEvent) -> bool {
        let Some(Modal::Picker(picker)) = &mut self.modal else {
            return false;
        };
        if picker.kind != PickerKind::Models || self.remote {
            return false;
        }
        let set_default = Shortcut::MODEL_DEFAULT.matches(key);
        let remove = Shortcut::MODEL_REMOVE.matches(key);
        let add = Shortcut::MODEL_ADD.matches(key);
        if !set_default && !remove && !add && !Shortcut::MODEL_EDIT.matches(key) {
            return false;
        }
        if key.kind != KeyEventKind::Press {
            return true;
        }
        if add {
            self.close_picker();
            self.open_model_editor(crate::setup::SetupIntent::Add);
            return true;
        }
        let Some(ChoiceKind::ModelRoute { model, current }) = picker.selected_choice() else {
            return true;
        };
        let route = ModelRef::new(&model.connection, &model.model);
        if remove {
            self.removal_scope(&route);
            return true;
        }
        self.close_picker();
        if set_default {
            self.prepare_model_default((!current).then_some(route));
        } else {
            self.open_model_editor(crate::setup::SetupIntent::Edit(route));
        }
        true
    }

    pub(super) fn picker_query_changed(&mut self) {
        let Some(Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        if picker.kind == PickerKind::Speed {
            self.update_speed_choices();
        } else if picker.kind == PickerKind::Commands && !picker.query.text().starts_with('/') {
            self.close_picker();
            self.focus_composer();
        } else {
            picker.selected = 0;
            self.search(false);
        }
    }
}
