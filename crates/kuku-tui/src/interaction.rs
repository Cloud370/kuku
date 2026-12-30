use crate::i18n::ui;
use std::ops::Range;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEvent, MouseEventKind,
};
use kuku_client::{Action, AgentConfig, Error, Timing};
use ratatui::buffer::Buffer;

use crate::app::{Address, App, Modal, PendingItem, PendingStage};
use crate::editor::Editor;
use crate::jobs::{Job, Search, Selection};
use crate::keys::{AgentDirection, Shortcut};
use crate::menu::{Choice, ChoiceKind, Picker, PickerKind, Prompt, PromptKind};
use crate::text::{TAB, shorten, single_line};

mod background;
mod commands;
mod contextual;
mod inline;
mod input;
mod inspect;
pub(crate) mod memory;
mod messages;
mod picker;
mod pointer;
mod questions;
mod rewind;
mod rewound;
mod thinking;

const MOUSE_SCROLL_LINES: isize = 3;

impl App {
    pub(crate) fn guard_agent_enter(&mut self) {
        self.wait_for_enter_release = true;
        self.agent_enter_guard = true;
    }

    pub(crate) fn clear_agent_enter_guard(&mut self) {
        if std::mem::take(&mut self.agent_enter_guard) {
            self.wait_for_enter_release = false;
        }
    }

    pub(crate) fn event(&mut self, event: Event, screen: &Buffer) {
        self.locale()
            .using(|| self.handle_event(event, screen, crate::open_browser));
    }
    pub(crate) fn handle_event(
        &mut self,
        event: Event,
        screen: &Buffer,
        open_link: fn(&str) -> std::io::Result<()>,
    ) {
        if let Event::Key(key) = &event
            && key.kind == KeyEventKind::Release
        {
            if key.code == KeyCode::Enter {
                self.wait_for_enter_release = false;
                self.agent_enter_guard = false;
                if let Some(Modal::Memory(panel)) = &mut self.modal {
                    panel.wait_for_enter_release = false;
                }
            }
            return;
        }
        // Plain terminals report held Enter as successive presses. An Agent
        // selection can expose a request before the composer sees the key.
        // Only guard physical input here, never a button's synthetic Enter.
        if self.agent_enter_guard {
            match &event {
                Event::Key(key)
                    if Shortcut::ENTER.matches(*key) || Shortcut::NEXT_TURN.matches(*key) =>
                {
                    if self.modal.is_some() || !self.composer_focused() {
                        return;
                    }
                }
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    if self.modal.is_none() && Shortcut::TAB.matches(*key) && self.guarded_draft() {
                        // Let the composer consume its advertised Tab before sending.
                        self.agent_enter_guard = false;
                    } else {
                        self.clear_agent_enter_guard();
                    }
                }
                Event::Paste(_) => self.clear_agent_enter_guard(),
                _ => {}
            }
        }
        if matches!(self.modal, Some(Modal::Language(_))) {
            self.language_event(event);
            return;
        }
        if self.model_editor.is_some() && !self.showing_link() {
            self.model_editor_input(event, open_link);
            return;
        }
        if self.credential_repair.is_some() {
            self.credential_repair_input(event);
            return;
        }
        if self.workspace_event(&event) {
            // A drag or release consumed by the sidebar ends a press in the conversation.
            self.text_selection.cancel_drag();
            self.modal_selection.cancel_drag();
            return;
        }
        if matches!(self.modal, Some(Modal::Jobs)) && !matches!(event, Event::Key(_)) {
            self.jobs_event(&event);
            return;
        }
        if self.modal.is_none()
            && self.pane().transcript.browsing_edits()
            && matches!(
                &event,
                Event::Paste(_)
                    | Event::Mouse(MouseEvent {
                        kind: MouseEventKind::Down(_)
                            | MouseEventKind::Up(_)
                            | MouseEventKind::Drag(_),
                        ..
                    })
            )
        {
            return;
        }
        if matches!(
            &event,
            Event::Key(_)
                | Event::Paste(_)
                | Event::FocusLost
                | Event::Mouse(MouseEvent {
                    kind: MouseEventKind::Down(_)
                        | MouseEventKind::ScrollUp
                        | MouseEventKind::ScrollDown,
                    ..
                })
        ) {
            self.cancel_image_countdown();
        }
        match event {
            Event::Key(key) => self.key(key),
            Event::Paste(text) => self.paste_transfer(text),
            Event::Mouse(mouse)
                if matches!(
                    mouse.kind,
                    MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
                ) =>
            {
                self.wheel(mouse)
            }
            Event::Mouse(mouse) => self.pointer(mouse, screen, open_link),
            Event::FocusLost | Event::Resize(_, _) => {
                self.text_selection.cancel_drag();
                self.modal_selection.cancel_drag();
                if matches!(event, Event::Resize(..)) {
                    // The previous frame's option positions are no longer reliable.
                    self.request_hit = None;
                    self.modal_selection.approval_hit = None;
                    if let Some(Modal::Memory(panel)) = &mut self.modal {
                        panel.review_shown = false;
                    }
                }
            }
            Event::FocusGained => {}
        }
        self.clear_model_default_if_closed();
    }

    pub(crate) fn sync_pending_picker(&mut self) {
        if matches!(&self.modal, Some(Modal::Picker(picker)) if matches!(picker.kind, PickerKind::Pending))
        {
            let local = self.pending_choices();
            if let Some(Modal::Picker(picker)) = &mut self.modal {
                picker.set_local(local);
            }
        }
    }

    fn dismiss_confirmation(&mut self) {
        if self
            .notice
            .as_ref()
            .is_some_and(|notice| notice.transient())
        {
            self.notice = None;
        }
    }

    fn wheel(&mut self, mouse: MouseEvent) {
        let amount = if mouse.kind == MouseEventKind::ScrollUp {
            -MOUSE_SCROLL_LINES
        } else {
            MOUSE_SCROLL_LINES
        };
        if self.modal.is_some() {
            self.modal_selection.cancel_drag();
        } else {
            self.text_selection.cancel_drag();
            if self.pane().focused_permission_id().is_some()
                && self.request_area.contains((mouse.column, mouse.row).into())
            {
                self.scroll_permission(amount);
                return;
            }
        }
        if self.move_rewind_selection(amount) {
            return;
        }
        match &mut self.modal {
            Some(Modal::Help(guide)) => guide.scroll(amount),
            Some(Modal::Approvals(editor)) => editor.scroll(amount),
            Some(
                Modal::Jobs
                | Modal::Language(_)
                | Modal::ExitConfirmation
                | Modal::SendRouteConfirmation(_),
            ) => {}
            Some(Modal::Output(viewer)) => {
                if let Some(offset) = viewer.scroll(amount) {
                    self.read_output(offset);
                }
            }
            Some(Modal::Picker(picker)) => {
                if picker.kind.scrollable_header() {
                    picker.header_top = picker.header_top.saturating_add_signed(amount);
                } else if !picker
                    .thinking
                    .as_ref()
                    .is_some_and(|thinking| thinking.confirm.is_some())
                {
                    picker.move_by(amount);
                }
            }
            Some(Modal::Prompt(prompt)) => {
                prompt.instructions_top = prompt.instructions_top.saturating_add_signed(amount)
            }
            Some(Modal::StatusLineEditor(editor)) => editor.move_selection(amount),
            Some(Modal::Memory(panel)) => panel.scroll(amount),
            Some(Modal::Notifications(editor)) => editor.move_selection(amount),
            Some(Modal::Permissions(editor)) => editor.move_selection(amount),
            None => self.scroll(amount),
        }
    }

    fn composer_key(&mut self, key: KeyEvent) {
        if Shortcut::ACTIONS.matches(key) {
            self.show_shortcut_help();
            return;
        }
        if Shortcut::CYCLE_THINKING.matches(key) {
            self.cycle_thinking();
            return;
        }
        if self.opens_command_menu(key) {
            self.command_menu();
            return;
        }
        if self.contextual_key(key) {
            return;
        }
        if Shortcut::RECONNECT.matches(key) {
            self.reconnect();
            return;
        }
        if self.composer_focused() && Shortcut::QUEUE.matches(key) && self.has_queued_input() {
            self.focus_queued();
            return;
        }
        if self.inline_key(key) {
            return;
        }
        if let Some(direction) = AgentDirection::from_key(key) {
            self.cycle_agent(direction);
            return;
        }
        if self.reading_key(key) {
            return;
        }
        if matches!(key.code, KeyCode::Char(_)) && is_text(key)
            || Shortcut::NEW_LINE.matches(key)
            || Shortcut::CONTROL_NEW_LINE.matches(key)
        {
            self.focus_composer();
        }
        let editing = self.composer_focused();
        if editing && self.wait_for_enter_release {
            if Shortcut::ENTER.matches(key) || Shortcut::NEXT_TURN.matches(key) {
                self.confirmation(ui().hint_arm());
                return;
            }
            if Shortcut::TAB.matches(key) {
                if key.kind == KeyEventKind::Press {
                    self.wait_for_enter_release = false;
                }
                return;
            }
        }
        match key {
            key if Shortcut::clipboard_paste(key) => {
                self.wait_for_enter_release = false;
                self.paste_clipboard();
            }
            key if Shortcut::CLEAR.matches(key) => {
                let pane = self.pane_mut();
                let recalling_images = pane.draft.recalled_image_event().is_some();
                let empty = pane.draft.take_text().is_empty()
                    && !recalling_images
                    && pane.value_attachments.is_empty()
                    && pane.clipboard_ticket.is_none();
                pane.value_attachments.clear();
                pane.clear_draft_images();
                if empty && key.kind == KeyEventKind::Press {
                    self.exit();
                }
            }
            key if editing && Shortcut::NEXT_TURN.matches(key) => {
                self.submit_composer(Timing::NextTurn)
            }
            key if editing && Shortcut::ENTER.matches(key) => self.submit_composer(Timing::Steer),
            key if Shortcut::PREVIOUS_PROMPT.matches(key) || Shortcut::NEXT_PROMPT.matches(key) => {
                self.recall_composer_draft(if key.code == KeyCode::Up { -1 } else { 1 });
            }
            key if Shortcut::UP.matches(key) || Shortcut::DOWN.matches(key) => {
                let direction = if key.code == KeyCode::Up { -1 } else { 1 };
                let width = self.editor_width;
                let pane = self.pane_mut();
                if !pane.draft.vertical(width, direction)
                    && (direction < 0 || pane.draft.is_recalling())
                {
                    self.recall_composer_draft(direction);
                }
            }
            key if Shortcut::MODEL.matches(key) => self.open_models(),
            key if Shortcut::DETAILS.matches(key) => {
                let expanded = self.pane_mut().transcript.toggle_details();
                self.confirmation(if expanded {
                    ui().actions_expanded()
                } else {
                    ui().actions_collapsed()
                });
            }
            key if key.code == KeyCode::Char('@')
                && is_text(key)
                && self.pane().draft.completion_range().is_empty() =>
            {
                let offset = self.pane().draft.cursor();
                self.open_paths(offset..offset, String::new());
            }
            key if editing && Shortcut::TAB.matches(key) => {
                let draft = &self.pane().draft;
                let range = draft.completion_range();
                let query = draft.text()[range.clone()]
                    .trim_start_matches('@')
                    .to_owned();
                self.open_paths(range, query);
            }
            _ if editing => {
                let width = self.editor_width;
                edit(&mut self.pane_mut().draft, key, width, true);
            }
            _ => {}
        }
    }

    pub(crate) fn recall_composer_draft(&mut self, direction: isize) {
        if self.pane().original_message().is_some() {
            return;
        }
        self.focus_composer();
        if direction < 0 && !self.pane().draft.is_recalling() && self.defer_input_recall() {
            return;
        }
        let shared = self.input_history.drafts();
        self.pane_mut().recall_draft(direction, &shared);
        if let Some(event_id) = self.pane().draft.recalled_image_event() {
            self.effects
                .push(Job::RecallImageDraft(self.selection(), event_id));
        }
    }

    fn prompt_key(&mut self, key: KeyEvent) {
        let Some(Modal::Prompt(prompt)) = &mut self.modal else {
            return;
        };
        let page = self.modal_info_rows.max(1) as isize;
        if Shortcut::PAGE_UP.matches(key) || Shortcut::PAGE_DOWN.matches(key) {
            let amount = if Shortcut::PAGE_UP.matches(key) {
                -page
            } else {
                page
            };
            prompt.instructions_top = prompt.instructions_top.saturating_add_signed(amount);
            return;
        }
        if matches!(prompt.kind, PromptKind::Question { .. }) {
            self.question_key(key);
            return;
        }
        if matches!(prompt.kind, PromptKind::HistoryJump(_)) {
            if Shortcut::ENTER.matches(key)
                && key.kind == KeyEventKind::Press
                && !self.wait_for_enter_release
            {
                self.confirm_history_jump();
            } else if Shortcut::TAB.matches(key) && key.kind == KeyEventKind::Press {
                self.wait_for_enter_release = false;
            } else if key.code == KeyCode::Char(' ')
                && key.modifiers.is_empty()
                && key.kind == KeyEventKind::Press
            {
                self.toggle_history_jump_files();
            }
            return;
        }
        if let PromptKind::WithdrawAgentInput {
            selection,
            input_command_id,
        } = &prompt.kind
        {
            if Shortcut::ENTER.matches(key) && key.kind == KeyEventKind::Press {
                let (selection, input_command_id) = (selection.clone(), input_command_id.clone());
                self.modal = None;
                self.confirm_agent_input_withdrawal(selection, input_command_id);
            }
            return;
        }
        if Shortcut::ENTER.matches(key) {
            if matches!(prompt.kind, PromptKind::AgentTitle { .. }) {
                self.submit_agent_title();
                return;
            }
            let empty = if matches!(prompt.kind, PromptKind::SavePaste) {
                prompt.editor.text().is_empty()
            } else {
                prompt.editor.text().trim().is_empty()
            };
            if empty {
                return;
            }
            if let PromptKind::SaveValue { output_id, .. } = &prompt.kind {
                let output_id = output_id.clone();
                let name = prompt.editor.text().to_owned();
                if self.save_value(&name, output_id) {
                    self.modal = None;
                }
                return;
            }
            if let PromptKind::QueuedInput {
                input_command_id,
                images,
            } = &prompt.kind
            {
                let id = input_command_id.clone();
                let text = prompt.editor.text().to_owned();
                let draft_images = prompt
                    .editor
                    .image_markers()
                    .into_iter()
                    .filter_map(|marker| {
                        let mut image = images
                            .iter()
                            .find(|image| image.marker.label == marker.label)?
                            .clone();
                        image.marker = marker;
                        Some(image)
                    })
                    .collect();
                if self.replace_queued(id, text, draft_images) {
                    self.modal = None;
                }
                return;
            }
            let Some(Modal::Prompt(prompt)) = self.modal.take() else {
                return;
            };
            let content = prompt.editor.text();
            match prompt.kind {
                PromptKind::Agent => self.begin_agent_setup(content.trim().to_owned()),
                PromptKind::AgentTitle { .. } => unreachable!("agent title handled above"),
                PromptKind::Question { .. } => unreachable!("questions handled inline"),
                PromptKind::SavePaste => self.name_paste(content.to_owned()),
                PromptKind::SaveValue { .. } => unreachable!("saved value handled above"),
                PromptKind::QueuedInput { .. } => unreachable!("queued input edited above"),
                PromptKind::HistoryJump(_) => unreachable!("history switch confirmed above"),
                PromptKind::WithdrawAgentInput { .. } => unreachable!("withdrawal confirmed above"),
            }
        } else {
            let multiline = prompt.kind.multiline();
            edit(&mut prompt.editor, key, self.modal_editor_width, multiline);
        }
    }

    fn output_key(&mut self, key: KeyEvent) {
        let Some(Modal::Output(viewer)) = &mut self.modal else {
            return;
        };
        if Shortcut::NAME_OUTPUT.matches(key) {
            if let Some(id) = viewer.tool.output_id.clone() {
                self.prompt_value_name(Some(id));
            }
            return;
        }
        let page = viewer.page_size() as isize;
        let offset = match key {
            key if Shortcut::PAGE_UP.matches(key) => viewer.scroll(-page),
            key if Shortcut::PAGE_DOWN.matches(key) => viewer.scroll(page),
            key if Shortcut::UP.matches(key) => viewer.scroll(-1),
            key if Shortcut::DOWN.matches(key) => viewer.scroll(1),
            key if Shortcut::REFRESH_OUTPUT.matches(key) => viewer.retry(),
            _ => None,
        };
        if let Some(offset) = offset {
            self.read_output(offset);
        }
    }

    fn opens_command_menu(&self, key: KeyEvent) -> bool {
        key.code == KeyCode::Char('/')
            && is_text(key)
            && self.pane().draft.text().is_empty()
            && self.pane().original_message().is_none()
    }

    fn show_shortcut_help(&mut self) {
        self.modal = Some(Modal::Help(Default::default()));
    }

    pub(crate) fn search(&mut self, first: bool) {
        let available = self.available();
        let current = if first
            && matches!(&self.modal, Some(Modal::Picker(picker)) if picker.kind == PickerKind::Models)
        {
            self.resolved_model_route().ok()
        } else {
            None
        };
        let Some(Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        let query = picker.query.text().trim();
        let request = match &picker.kind {
            PickerKind::Commands | PickerKind::Paths(_) | PickerKind::Sessions if !available => {
                // These results belong to one remote query. Retire its ticket
                // even when the replacement query cannot be sent.
                if picker.loading {
                    self.effects.push(Job::ClosePicker);
                }
                picker.reset_search();
                if picker.kind != PickerKind::Commands {
                    picker.problem = Some(ui().actions_offline().into());
                }
                return;
            }
            PickerKind::Commands => Search::Skills(
                crate::menu::CommandInput::query(query)
                    .skill_query()
                    .to_owned(),
            ),
            PickerKind::Paths(_) => Search::Paths(query.to_owned()),
            PickerKind::Sessions => Search::Sessions(query.to_owned()),
            PickerKind::Models if available && first => Search::Models(current),
            PickerKind::Server if first => Search::Server,
            _ => {
                picker.clamp_selection();
                if !available && picker.kind == PickerKind::Models {
                    picker.problem = Some(ui().actions_offline().into());
                }
                return;
            }
        };
        self.effects.push(Job::Find(picker.begin_search(), request));
    }

    pub(crate) fn picker(&mut self, kind: PickerKind, local: Vec<Choice>) -> &mut Picker {
        let id = self.modal_id();
        self.modal = Some(Modal::Picker(Box::new(Picker::new(kind, id, local))));
        if let Some(Modal::Picker(picker)) = &mut self.modal {
            picker
        } else {
            unreachable!("picker was installed")
        }
    }

    pub(crate) fn prompt(
        &mut self,
        kind: PromptKind,
        title: impl Into<String>,
        instructions: impl Into<String>,
    ) {
        self.modal = Some(Modal::Prompt(Box::new(Prompt {
            kind,
            title: title.into(),
            instructions: instructions.into(),
            instructions_top: 0,
            editor: Editor::default(),
        })));
    }

    pub(crate) fn choose(&mut self, picker: PickerKind, choice: ChoiceKind, ticket: u64) {
        if picker == PickerKind::HistoryJump && !self.rewind_picker_current(ticket) {
            return;
        }
        if matches!(choice, ChoiceKind::OpenHistoryBranches) {
            self.open_history_jump();
            return;
        }
        if let ChoiceKind::HistoryJumpReview(destination) = choice {
            self.switch_history(destination);
            return;
        }
        if let ChoiceKind::Command(command) = choice {
            self.run_picker_command(command);
            return;
        }
        if matches!(
            choice,
            ChoiceKind::Remove(_) | ChoiceKind::CancelRemoval | ChoiceKind::ConfirmRemoval
        ) {
            self.choose_removal(choice, ticket);
            return;
        }
        if let ChoiceKind::Thinking(effort) = choice {
            self.apply_thinking_choice(effort);
            self.close_picker();
            return;
        }
        if let ChoiceKind::Speed(action) = choice {
            self.choose_speed(ticket, action);
            return;
        }
        if let ChoiceKind::AgentSetup(action) = choice {
            self.choose_agent_setup(action);
            return;
        }
        if !matches!(
            &choice,
            ChoiceKind::Tool(_)
                | ChoiceKind::ReadValue(_)
                | ChoiceKind::MessageAction {
                    action: crate::menu::MessageAction::FullOutput,
                    ..
                },
        ) {
            self.close_picker();
        }
        match choice {
            ChoiceKind::Command(_) => unreachable!("commands use the picker query"),
            ChoiceKind::Skill(skill) => {
                let editor = &mut self.pane_mut().draft;
                let insertion = format!("/skill:{skill} ");
                let replace_to = editor
                    .text()
                    .strip_prefix("/skill:")
                    .map(|text| {
                        let end = text.find(char::is_whitespace).unwrap_or(text.len());
                        let separator = text[end..]
                            .chars()
                            .next()
                            .filter(|character| *character != '\n');
                        "/skill:".len() + end + separator.map_or(0, char::len_utf8)
                    })
                    .unwrap_or(0);
                editor.replace(0..replace_to, &insertion);
            }
            ChoiceKind::Path(path) => {
                if let PickerKind::Paths(range) = picker {
                    self.pane_mut().draft.replace(range, &format!("{path} "));
                }
            }
            ChoiceKind::Session { id, title, exists } => {
                self.select(Address::main(id), exists, title);
                // A previous modal (such as memory confirmation) may still
                // guard its own composer on terminals without key releases.
                if !self.has_composer_draft() {
                    self.wait_for_enter_release = false;
                    self.agent_enter_guard = false;
                }
            }
            ChoiceKind::Agent { target, .. } => self.select_agent(target),
            ChoiceKind::RenameAgent => self.rename_agent(),
            ChoiceKind::CreateAgent => self.prompt(
                PromptKind::Agent,
                ui().actions_new(),
                ui().actions_address(),
            ),
            ChoiceKind::AgentSetup(_) => unreachable!("agent setup retains its picker state"),
            ChoiceKind::ModelRoute { model, .. } => self.use_model_route(&model),
            ChoiceKind::Remove(_) | ChoiceKind::CancelRemoval | ChoiceKind::ConfirmRemoval => {
                unreachable!()
            }
            ChoiceKind::Close => {}
            ChoiceKind::ConfirmModelDefault => self.confirm_model_default(ticket),
            ChoiceKind::CancelModelDefault => self.cancel_model_default(ticket),
            ChoiceKind::Speed(_) => unreachable!("service tiers apply to the main Agent"),
            ChoiceKind::Thinking(_) => unreachable!("thinking uses the checked model route"),
            ChoiceKind::OpenHistoryBranches => unreachable!("branch picker opened above"),
            ChoiceKind::HistoryJumpReview(_) => unreachable!("history destination reviewed above"),
            ChoiceKind::InputDraft(draft) => {
                let shared = self.input_history.drafts();
                self.focus_composer();
                self.pane_mut().select_input_history(&shared, &draft);
            }
            ChoiceKind::MessageEntry(message) => self.open_message_actions(message),
            ChoiceKind::MessageAction { message, action } => {
                self.execute_message_action(message, action)
            }
            ChoiceKind::RewindSection => {}
            ChoiceKind::RewindGroup {
                selection,
                rewind_event_id,
                action,
            } => {
                self.activate_selected_readonly_rewind_group(selection, rewind_event_id, action);
            }
            ChoiceKind::Pending(id) => self.open_pending_item(&id),
            ChoiceKind::PendingRetry(id) => self.pending_retry(&id),
            ChoiceKind::PendingCheck(id) => self.pending_check(&id),
            ChoiceKind::PendingDiscard(id) => self.pending_discard(&id),
            ChoiceKind::PendingOpen { target, exists } => self.pending_open(target, exists),
            ChoiceKind::RestoreRejected(id) => self.restore_rejected(&id),
            ChoiceKind::Reconnect => self.reconnect(),
            ChoiceKind::CopyLink(url) => self.copy_text(url),
            ChoiceKind::Detail { key, message } => self.toggle_detail_choice(key, message),
            ChoiceKind::Tool(tool) => self.show_output(tool),
            ChoiceKind::Value(value) => self.open_value(value),
            ChoiceKind::AttachValue(value) => self.attach_value(value),
            ChoiceKind::ReadValue(value) => self.read_value(value),
            ChoiceKind::SendImages {
                original,
                timing,
                route,
            } => {
                self.encode_draft_images(original, timing, route.map(|route| *route));
            }
            ChoiceKind::ClearValues => self.clear_values(),
            ChoiceKind::ConfirmRestart(identity) => self.confirm_restart(*identity),
        }
    }

    pub(crate) fn close_picker(&mut self) {
        self.modal = None;
        self.modal_selection.clear();
        self.effects.push(Job::ClosePicker);
    }

    fn open_paths(&mut self, range: Range<usize>, query: String) {
        let picker = self.picker(PickerKind::Paths(range), Vec::new());
        picker.query.set_text(query);
        self.search(true);
    }

    pub(crate) fn route_config(&self) -> AgentConfig {
        let mut config = self.pane().config().clone();
        config.connection = None;
        config.model = None;
        config.reasoning_effort = None;
        config.service_tier = None;
        config.output = None;
        config.max_output_tokens = None;
        config
    }

    pub(crate) fn copied_reply(
        &mut self,
        selection: Selection,
        id: u64,
        result: Result<String, Error>,
    ) {
        if selection != self.selection() || self.pane().pending_reply_copy != Some(id) {
            return;
        }
        if self.pane().pending_selected_reply_copy == Some(id)
            && !self
                .pane()
                .transcript
                .has_assistant_message(id, &self.active.agent)
        {
            self.pane_mut().pending_reply_copy = None;
            self.pane_mut().pending_selected_reply_copy = None;
            return;
        }
        match result {
            Ok(text) => self.copy_text(text),
            Err(error) => {
                self.pane_mut().pending_reply_copy = None;
                self.pane_mut().pending_selected_reply_copy = None;
                self.problem(ui().actions_copy_failed(error.to_string()));
            }
        }
    }

    fn copy_text(&mut self, text: String) {
        self.pane_mut().pending_reply_copy = None;
        self.pane_mut().pending_selected_reply_copy = None;
        self.effects.push(Job::Copy(text));
    }

    fn open_server(&mut self) {
        let actions = vec![Choice::new(
            ui().shell_reconnect(),
            ui().actions_recheck(),
            ChoiceKind::Reconnect,
        )];
        let status = self.connection_problem.clone().unwrap_or_default();
        self.picker(PickerKind::Server, actions).header = status;
        self.search(true);
    }

    fn open_restart(&mut self) {
        if self.remote {
            self.problem(ui().actions_host());
        } else if !self.restarting && !self.connecting {
            let picker = self.picker(PickerKind::Restart, Vec::new());
            picker.header = ui().actions_checking().into();
            picker.loading = true;
            let ticket = picker.ticket.id;
            self.effects.push(Job::PrepareRestart(ticket));
        }
    }

    fn confirm_restart(&mut self, identity: kuku_client::local::ServiceIdentity) {
        if !self.restarting && !self.connecting && !self.remote {
            self.restarting = true;
            self.message(ui().actions_can_restart());
            self.effects.push(Job::Restart(Box::new(identity)));
        }
    }

    fn pending_choices(&self) -> Vec<Choice> {
        let mut commands: Vec<_> = self
            .pending
            .values()
            .filter(|item| item.stage.needs_recovery())
            .collect();
        commands.sort_by(|left, right| left.command.command_id.cmp(&right.command.command_id));
        commands
            .into_iter()
            .map(|item| {
                let command = &item.command;
                Choice::new(
                    pending_label(item),
                    format!(
                        "{} · {} · {}",
                        item.stage.label(),
                        command.target.agent,
                        command.target.session_id
                    ),
                    ChoiceKind::Pending(command.command_id.clone()),
                )
            })
            .collect()
    }

    fn open_pending_item(&mut self, id: &str) {
        let Some(item) = self.pending.get(id) else {
            return;
        };
        let id = id.to_owned();
        let description = match &item.stage {
            PendingStage::Unknown(error) | PendingStage::Rejected(error) => error.clone(),
            _ => item.stage.label().to_owned(),
        };
        let exists = !matches!(
            &item.command.action,
            Action::Send {
                create: Some(_),
                ..
            }
        );
        let mut choices = Vec::new();
        match &item.stage {
            PendingStage::Missing => {
                if matches!(item.command.action, Action::ReplaceQueued { .. }) {
                    choices.push(Choice::new(
                        ui().actions_copy_edit(),
                        ui().actions_keep_edit(),
                        ChoiceKind::RestoreRejected(id.clone()),
                    ));
                }
                choices.push(Choice::new(
                    ui().actions_retry(),
                    ui().actions_retry_id(),
                    ChoiceKind::PendingRetry(id.clone()),
                ));
                choices.push(Choice::new(
                    ui().actions_discard(),
                    ui().actions_remove(),
                    ChoiceKind::PendingDiscard(id),
                ));
            }
            PendingStage::Unknown(_) => choices.push(Choice::new(
                ui().actions_receipt(),
                ui().actions_lookup(),
                ChoiceKind::PendingCheck(id),
            )),
            PendingStage::Rejected(_) => {
                if matches!(
                    item.command.action,
                    Action::Send { .. } | Action::ReplaceQueued { .. }
                ) {
                    choices.push(Choice::new(
                        ui().actions_append(),
                        ui().actions_keep_draft(),
                        ChoiceKind::RestoreRejected(id.clone()),
                    ));
                }
                choices.push(Choice::new(
                    ui().actions_dismiss(),
                    ui().actions_dismiss_command(),
                    ChoiceKind::PendingDiscard(id),
                ));
            }
            PendingStage::Checking
            | PendingStage::Saving
            | PendingStage::Sending
            | PendingStage::Discarding => {}
        }
        choices.push(Choice::new(
            ui().actions_recipient(),
            ui().actions_review_recipient(),
            ChoiceKind::PendingOpen {
                target: item.command.target.clone(),
                exists,
            },
        ));
        let header = format!("{}\n{description}", pending_label(item));
        self.picker(PickerKind::PendingItem, choices).header = header;
    }

    fn unsent_drafts(&self) -> Vec<Choice> {
        let mut drafts: Vec<_> = self
            .panes
            .iter()
            .filter(|(_, pane)| !pane.exists && !pane.draft.text().trim().is_empty())
            .collect();
        drafts.sort_by(|(first, _), (second, _)| first.session.cmp(&second.session));
        drafts
            .into_iter()
            .map(|(address, pane)| {
                let title = shorten(&single_line(pane.draft.text()), 92);
                Choice::new(
                    ui().actions_draft_title(title.to_string()),
                    ui().actions_unsent(),
                    ChoiceKind::Session {
                        id: address.session.clone(),
                        title,
                        exists: false,
                    },
                )
            })
            .collect()
    }
}

fn pending_label(item: &PendingItem) -> String {
    match &item.command.action {
        Action::Send { text, timing, .. } => {
            let action = if timing == &Timing::NextTurn {
                ui().actions_next_turn()
            } else {
                ui().setup_input()
            };
            format!("{action} · {}", shorten(&single_line(text), 110))
        }
        Action::ReplaceQueued { text, .. } => {
            ui().actions_edit_title(shorten(&single_line(text), 110))
        }
        Action::RewindMessage { text, .. } => text.as_deref().map_or_else(
            || ui().actions_rewind().to_owned(),
            |text| ui().actions_rewind_title(shorten(&single_line(text), 110)),
        ),
        Action::CreateAgent { title, .. } => title.as_deref().map_or_else(
            || ui().app_create().to_owned(),
            |title| format!("{} · {}", ui().app_create(), single_line(title)),
        ),
        Action::RenameAgent { title } => {
            format!("{} · {}", ui().app_agent_rename(), single_line(title))
        }
        Action::Configure { .. } => ui().actions_settings().to_owned(),
        Action::SetContextLimit { .. } => ui().actions_limit().to_owned(),
        Action::ReplyQuestion { .. } => ui().actions_answer().to_owned(),
        Action::ReplyPermission { .. } => ui().actions_approve().to_owned(),
        Action::Withdraw { .. } => ui().actions_unqueue().to_owned(),
        Action::Memory { action } => memory::action_label(action).to_owned(),
        Action::Compact => ui().actions_compact().to_owned(),
        Action::RestoreContext => ui().actions_restore().to_owned(),
        Action::HistoryJump { .. } => ui().actions_switch().to_owned(),
        Action::Advance => ui().actions_continue().to_owned(),
        Action::ReviewJobCleanup { job_id } => ui().actions_cleanup(job_id.to_string()),
        Action::Cancel { .. } => ui().actions_stop().to_owned(),
        Action::Interrupt { .. } => ui().actions_interrupt().to_owned(),
    }
}

fn control(key: KeyEvent, character: char) -> bool {
    key.code == KeyCode::Char(character)
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && !key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
}

fn is_text(key: KeyEvent) -> bool {
    !key.modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

pub(crate) fn edit(editor: &mut Editor, key: KeyEvent, width: usize, multiline: bool) -> bool {
    if Shortcut::CLEAR.matches(key) {
        return !editor.take_text().is_empty();
    }
    if multiline && (Shortcut::NEW_LINE.matches(key) || Shortcut::CONTROL_NEW_LINE.matches(key)) {
        editor.insert("\n");
        return true;
    }
    match key.code {
        KeyCode::Backspace
            if key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            editor.delete_word()
        }
        KeyCode::Backspace => editor.backspace(),
        KeyCode::Delete => editor.delete(),
        KeyCode::Char('w') if control(key, 'w') => editor.delete_word(),
        KeyCode::Char('d') if control(key, 'd') => editor.delete(),
        KeyCode::Char(character) if is_text(key) => {
            editor.insert(character.encode_utf8(&mut [0; 4]))
        }
        KeyCode::Tab if multiline && Shortcut::TAB.matches(key) => editor.insert(TAB),
        _ => {
            move_cursor(editor, key, width, multiline);
            return false;
        }
    }
    true
}

fn move_cursor(editor: &mut Editor, key: KeyEvent, width: usize, multiline: bool) {
    let words = key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    match key.code {
        KeyCode::Left if words => editor.word_left(),
        KeyCode::Right if words => editor.word_right(),
        KeyCode::Left => editor.left(),
        KeyCode::Right => editor.right(),
        KeyCode::Home => editor.home(),
        KeyCode::End => editor.end(),
        KeyCode::Char('a') if control(key, 'a') => editor.home(),
        KeyCode::Char('e') if control(key, 'e') => editor.end(),
        KeyCode::Up | KeyCode::Down if multiline => {
            editor.vertical(width, if key.code == KeyCode::Up { -1 } else { 1 });
        }
        _ => {}
    }
}

#[cfg(test)]
mod composer_tests;
#[cfg(test)]
#[path = "interaction/message_tests.rs"]
mod message_tests;
#[cfg(test)]
mod rewind_history_tests;
#[cfg(test)]
mod rewound_copy_tests;
#[cfg(test)]
mod rewound_focus_tests;
#[cfg(test)]
#[path = "interaction/rewound_picker_tests.rs"]
mod rewound_picker_tests;
#[cfg(test)]
mod tests;
