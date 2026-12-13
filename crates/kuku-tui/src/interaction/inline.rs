use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use kuku_client::{Action, Error, InputSource, MessageDraft, Target};
use ratatui::style::Style;

use crate::app::{App, KeyboardFocus, PendingStage, QueueAction};
use crate::jobs::{Job, Selection};
use crate::keys::Shortcut;
use crate::markup::{render_literal, wrap_bounded};
use crate::menu::PromptKind;
use crate::text::{shorten, single_line};

impl App {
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
            self.problem("Selected input is no longer queued");
        }
    }

    pub(crate) fn focus_request(&mut self) {
        let Some(id) = self.pending_request_id() else {
            self.problem(if self.pane().request_state_unconfirmed() {
                "Request state is unconfirmed · Ctrl+R to reconnect"
            } else {
                "No request is waiting for this Agent"
            });
            return;
        };
        self.activate_request_id(self.selection().target, id);
    }

    pub(crate) fn activate_request_id(&mut self, target: Target, request_id: String) -> bool {
        if self.selection().target != target
            || self.pending_request_id().as_deref() != Some(request_id.as_str())
        {
            self.problem("This request is no longer waiting for this Agent");
            return false;
        }
        if self.request_reply_pending(&self.active, &request_id) {
            self.problem("A reply to this request is already pending");
            return false;
        }
        if self.open_approval(&request_id) {
            return true;
        }
        if !self.focus_request_id(target, request_id.clone()) {
            return false;
        }
        if self
            .pane()
            .question()
            .is_some_and(|request| request.id == request_id)
        {
            self.answer_question();
        }
        true
    }

    pub(crate) fn focus_request_id(&mut self, target: Target, request_id: String) -> bool {
        let current = self.pending_request_id();
        if self.selection().target != target || current.as_deref() != Some(request_id.as_str()) {
            self.problem("This request is no longer waiting for this Agent");
            return false;
        }
        let pane = self.pane_mut();
        pane.focused_request = Some(request_id);
        pane.permission_choice = None;
        pane.request_scroll = 0;
        pane.selected_queue_input = None;
        pane.keyboard_focus = KeyboardFocus::Request;
        true
    }

    fn pending_request_id(&self) -> Option<String> {
        self.pane().pending_request_id().map(str::to_owned)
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
                self.problem("Selected input is no longer queued");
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
        let focused = self.pane().focused_request.clone();
        let current = self.pending_request_id();
        if focused.is_none() || focused != current {
            self.pane_mut().keyboard_focus = KeyboardFocus::Composer;
            self.problem("This request is no longer waiting for this Agent");
            return true;
        }
        if self.pane().question().is_some() {
            if Shortcut::ENTER.matches(key) {
                self.answer_question();
            }
            return true;
        }
        if key.code == KeyCode::PageUp {
            let page = self.pane().request_detail_page_size.max(1);
            let end = self.request_scroll_end(page);
            let pane = self.pane_mut();
            pane.request_scroll = pane.request_scroll.saturating_sub(page).min(end);
            return true;
        }
        if key.code == KeyCode::PageDown {
            let page = self.pane().request_detail_page_size.max(1);
            let end = self.request_scroll_end(page);
            let pane = self.pane_mut();
            pane.request_scroll = pane.request_scroll.saturating_add(page).min(end);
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
            let request_id = focused.expect("validated request");
            self.issue(
                self.active.clone(),
                Action::ReplyPermission { request_id, allow },
            );
            self.pane_mut().keyboard_focus = KeyboardFocus::Composer;
        }
        true
    }

    fn request_scroll_end(&self, page: usize) -> usize {
        let Some(request) = self.pane().permission() else {
            return 0;
        };
        let details = format!(
            "Summary: {}\nCandidate:\n{}",
            single_line(&request.summary),
            request.candidate
        );
        let total = wrap_bounded(
            render_literal(&details, Style::default()),
            usize::from(self.request_area.width).max(1),
            usize::MAX,
        )
        .len();
        total.saturating_sub(page)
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
                            | Action::Withdraw { input_command_id, .. }
                            if input_command_id == input_id
                    )
            })
    }

    pub(crate) fn withdraw_queued(&mut self, input_id: String) {
        let Some(input) = self
            .listed_queued_input(&input_id)
            .map(|entry| entry.input.clone())
        else {
            self.problem("Selected input is no longer queued");
            return;
        };
        if self.queue_mutation_pending(&input_id) {
            self.problem("A change to this queued input is already pending");
            return;
        }
        if !self.require_service() {
            return;
        }
        match &input.source {
            InputSource::User => {}
            source if kuku_client::can_withdraw_input(source) => {
                let preview = shorten(&single_line(&input.text), 140);
                let source = crate::text::input_label(&input.source, "You");
                let impact = if matches!(input.source, InputSource::Delegation { .. }) {
                    "The task will be removed and the sender notified."
                } else {
                    "The message will not be delivered."
                };
                self.prompt(
                    PromptKind::WithdrawAgentInput {
                        selection: self.selection(),
                        input_command_id: input_id,
                    },
                    "Withdraw queued Agent message?",
                    format!("{source}\n{impact}\n\n{preview}"),
                );
                return;
            }
            _ => {
                self.problem("This input cannot be withdrawn");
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
            self.problem("Selected Agent message is no longer queued");
        } else if self.queue_mutation_pending(&input_id) {
            self.problem("A change to this queued input is already pending");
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
        self.confirmation("Reading queued attachments…");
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
            Err(error) => self.problem(format!("Could not read queued attachments · {error}")),
        }
    }

    fn issue_withdrawal(&mut self, input_id: String, draft: Option<MessageDraft>) {
        self.issue(
            self.active.clone(),
            Action::Withdraw {
                input_command_id: input_id,
                draft,
            },
        );
        let pane = self.pane_mut();
        pane.keyboard_focus = KeyboardFocus::Composer;
        pane.selected_queue_input = None;
    }
}
