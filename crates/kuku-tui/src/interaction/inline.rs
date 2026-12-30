use crate::i18n::ui;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use kuku_client::{Action, Error, InputSource, MessageDraft, Target};
use ratatui::style::Style;

use crate::app::{App, KeyboardFocus, PendingStage, QueueAction};
use crate::contextual::ContextControl;
use crate::jobs::{Job, Selection};
use crate::keys::Shortcut;
use crate::markup::{render_literal, wrap_bounded};
use crate::menu::PromptKind;
use crate::selection::RequestAction;
use crate::text::{shorten, single_line};

impl App {
    pub(crate) fn open_current_request(&mut self) -> bool {
        if self.modal.is_some() {
            return false;
        }
        if let Some(id) = self
            .pane()
            .pending_request_id()
            .filter(|id| !self.request_reply_pending(&self.active, id))
            .map(str::to_owned)
        {
            return self.focus_context_control(ContextControl::Request {
                target: self.selection().target,
                request_id: id,
            });
        }
        if let Some((target, id)) = self.first_approval(true) {
            return self.open_approval_for(&target, &id);
        }
        let Some(question) = self
            .question_list()
            .into_iter()
            .find(|request| request.agent == self.active.agent)
        else {
            return false;
        };
        let id = question.id.clone();
        self.answer_question(&self.selection().target, &id)
    }

    pub(super) fn inline_key(&mut self, key: KeyEvent) -> bool {
        match self.pane().keyboard_focus {
            KeyboardFocus::Queue => self.queue_key(key),
            KeyboardFocus::Request => self.request_key(key),
            KeyboardFocus::Composer | KeyboardFocus::Transcript => false,
        }
    }

    pub(crate) fn focus_queued(&mut self) {
        let id = self.queue_input_ids().next_back().map(str::to_owned);
        if let Some(id) = id {
            self.cancel_queue_action();
            let pane = self.pane_mut();
            pane.selected_queue_input = Some(id);
            pane.keyboard_focus = KeyboardFocus::Queue;
        }
    }

    pub(crate) fn focus_queue_input(&mut self, id: String) {
        if self.queue_input_available(&id) {
            self.cancel_queue_action();
            let pane = self.pane_mut();
            pane.selected_queue_input = Some(id);
            pane.keyboard_focus = KeyboardFocus::Queue;
        } else {
            self.problem(ui().shell_queue_gone());
        }
    }

    pub(crate) fn activate_request_id(&mut self, target: Target, request_id: String) -> bool {
        if self
            .question_list()
            .iter()
            .any(|request| request.id == request_id)
        {
            return self.answer_question(&target, &request_id);
        }
        self.focus_permission(target, request_id, None)
    }

    pub(super) fn focus_permission(
        &mut self,
        target: Target,
        request_id: String,
        choice: Option<bool>,
    ) -> bool {
        if self.selection().target != target
            || self.pane().pending_request_id() != Some(request_id.as_str())
        {
            self.problem(ui().actions_gone());
            return false;
        }
        if self.request_reply_pending(&self.active, &request_id) {
            self.problem(ui().app_answer_pending());
            return false;
        }
        let pane = self.pane_mut();
        if choice.is_some() || pane.focused_permission_id() != Some(request_id.as_str()) {
            pane.permission_choice = choice;
        }
        pane.focused_request = Some(request_id.clone());
        pane.request_scroll = 0;
        pane.selected_queue_input = None;
        pane.keyboard_focus = KeyboardFocus::Request;
        self.open_approval(&request_id);
        true
    }

    fn queue_key(&mut self, key: KeyEvent) -> bool {
        if Shortcut::UP.matches(key) || Shortcut::DOWN.matches(key) {
            self.cancel_queue_action();
            let direction = if Shortcut::UP.matches(key) { -1 } else { 1 };
            let ids = self
                .queue_input_ids()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let current = self.pane().selected_queue_input.as_ref();
            let next = current
                .and_then(|id| ids.iter().position(|candidate| candidate == id))
                .map(|index| {
                    let next = (index as isize + direction).rem_euclid(ids.len() as isize);
                    ids[next as usize].clone()
                });
            if current.is_some_and(|id| !ids.contains(id)) {
                self.problem(ui().shell_queue_gone());
                return true;
            }
            if let Some(id) = next {
                self.pane_mut().selected_queue_input = Some(id);
            }
            return true;
        }
        if Shortcut::ENTER.matches(key) {
            if key.kind == KeyEventKind::Press {
                self.continue_paused();
            }
            return true;
        }
        let edit = matches!(key.code, KeyCode::Char('e' | 'E')) && super::is_text(key);
        if edit || key.code == KeyCode::Delete {
            let Some(id) = self.pane().selected_queue_input.clone() else {
                self.pane_mut().keyboard_focus = KeyboardFocus::Composer;
                return true;
            };
            let action = if edit {
                QueueAction::Edit
            } else {
                QueueAction::Withdraw
            };
            self.request_queue_action(id, action);
            return true;
        }
        false
    }

    fn request_key(&mut self, key: KeyEvent) -> bool {
        if Shortcut::ENTER.matches(key) {
            self.wait_for_enter_release = true;
        }
        let Some(focused) = self.pane().focused_permission_id() else {
            self.pane_mut().keyboard_focus = KeyboardFocus::Composer;
            self.problem(ui().actions_gone());
            return true;
        };
        if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
            let page = self.pane().request_detail_page_size.max(1) as isize;
            self.scroll_permission(if key.code == KeyCode::PageUp {
                -page
            } else {
                page
            });
            return true;
        }
        if Shortcut::UP.matches(key) || Shortcut::DOWN.matches(key) {
            let pane = self.pane_mut();
            pane.permission_choice = Some(
                pane.permission_choice
                    .map_or_else(|| Shortcut::DOWN.matches(key), |allow| !allow),
            );
        } else if key.code == KeyCode::Left {
            self.pane_mut().permission_choice = Some(false);
        } else if key.code == KeyCode::Right {
            self.pane_mut().permission_choice = Some(true);
        } else if Shortcut::ENTER.matches(key) {
            let Some(allow) = self.pane().permission_choice else {
                return true;
            };
            if !self.approval_choice_visible(
                &self.active,
                focused,
                RequestAction::Permission(allow),
            ) {
                return true;
            }
            let request_id = focused.to_owned();
            self.issue(
                self.active.clone(),
                Action::ReplyPermission { request_id, allow },
            );
            self.pane_mut().keyboard_focus = KeyboardFocus::Composer;
        }
        true
    }

    pub(super) fn scroll_permission(&mut self, amount: isize) {
        let Some(request) = self.pane().permission() else {
            return;
        };
        let page = self.pane().request_detail_page_size.max(1);
        let offset = self.pane().request_scroll.saturating_add_signed(amount);
        let details =
            ui().actions_summary(single_line(&request.summary), request.candidate.as_str());
        let total = wrap_bounded(
            render_literal(&details, Style::default()),
            usize::from(self.request_area.width).max(1),
            offset.saturating_add(page),
        )
        .len();
        self.pane_mut().request_scroll = offset.min(total.saturating_sub(page));
    }

    pub(crate) fn queue_mutation_pending(&self, input_id: &str) -> bool {
        let target = self.selection().target;
        self.queued_draft_reads
            .contains(&(target.clone(), input_id.to_owned()))
            || self.pending.values().any(|item| {
                item.command.target == target
                    && !matches!(item.stage, PendingStage::Rejected(_))
                    && matches!(
                        &item.command.action,
                        Action::ReplaceQueued { input_command_id, .. }
                            | Action::Withdraw { input_command_id }
                            if input_command_id == input_id
                    )
            })
    }

    pub(crate) fn withdraw_queued(&mut self, input_id: String) {
        let Some(input) = self
            .listed_queued_input(&input_id)
            .map(|entry| entry.input.clone())
        else {
            self.problem(ui().shell_queue_gone());
            return;
        };
        if self.queue_mutation_pending(&input_id) {
            self.problem(ui().app_change_pending());
            return;
        }
        if !self.require_service() {
            return;
        }
        match &input.source {
            InputSource::User => {}
            source if kuku_client::can_withdraw_input(source) => {
                let preview = shorten(&single_line(&input.text), 140);
                let source = crate::text::input_label(&input.source, ui().shell_you());
                let impact = if matches!(input.source, InputSource::Delegation { .. }) {
                    ui().actions_withdraw_task()
                } else {
                    ui().actions_withdraw_message()
                };
                self.prompt(
                    PromptKind::WithdrawAgentInput {
                        selection: self.selection(),
                        input_command_id: input_id,
                    },
                    ui().actions_withdraw(),
                    format!("{source}\n{impact}\n\n{preview}"),
                );
                return;
            }
            _ => {
                self.problem(ui().actions_cannot_withdraw());
                return;
            }
        }
        if self.pane().draft.text().is_empty() && !input.images.is_empty() {
            self.read_queued_draft(input_id, QueueAction::Withdraw);
            return;
        }
        let draft = self.pane().draft.text().is_empty().then(|| MessageDraft {
            text: input.text.clone(),
            images: Vec::new(),
        });
        self.issue_withdrawal(input_id, draft);
    }

    pub(super) fn confirm_agent_input_withdrawal(
        &mut self,
        selection: Selection,
        input_id: String,
    ) {
        if selection != self.selection()
            || !self.listed_queued_input(&input_id).is_some_and(|entry| {
                !entry.input.source.is_user()
                    && kuku_client::can_withdraw_input(&entry.input.source)
            })
        {
            self.problem(ui().actions_agent_gone());
        } else if self.queue_mutation_pending(&input_id) {
            self.problem(ui().app_change_pending());
        } else if self.require_service() {
            self.issue_withdrawal(input_id, None);
        }
    }

    pub(crate) fn read_queued_draft(&mut self, input_id: String, action: QueueAction) {
        let selection = self.selection();
        self.queued_draft_reads
            .insert((selection.target.clone(), input_id.clone()));
        self.effects
            .push(Job::QueuedDraft(selection, input_id, action));
        self.confirmation(ui().actions_attachments());
    }

    pub(crate) fn queued_draft_loaded(
        &mut self,
        selection: Selection,
        input_id: String,
        action: QueueAction,
        result: Result<MessageDraft, Error>,
    ) {
        if !self
            .queued_draft_reads
            .remove(&(selection.target.clone(), input_id.clone()))
            || selection != self.selection()
        {
            return;
        }
        match result {
            Ok(draft) if !self.queue_mutation_pending(&input_id) => match action {
                QueueAction::Withdraw => self.issue_withdrawal(input_id, Some(draft)),
                QueueAction::Edit if self.modal.is_none() => {
                    self.open_queued_editor(input_id, draft)
                }
                QueueAction::Edit => {}
            },
            Ok(_) => {}
            Err(error) => self.problem(ui().actions_attachments_failed(error.to_string())),
        }
    }

    fn issue_withdrawal(&mut self, input_id: String, draft: Option<MessageDraft>) {
        self.issue_with_recovery(
            self.active.clone(),
            Action::Withdraw {
                input_command_id: input_id,
            },
            draft.map(kuku_client::DraftRecovery::Withdraw),
        );
        let pane = self.pane_mut();
        pane.keyboard_focus = KeyboardFocus::Composer;
        pane.selected_queue_input = None;
    }
}
