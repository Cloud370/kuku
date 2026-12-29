use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use kuku_client::Target;
use ratatui::buffer::Buffer;
use ratatui::layout::Position;

use crate::app::{App, Modal};
use crate::contextual::ContextControl;
use crate::i18n::ui;
use crate::menu::{Choice, ChoiceKind, PickerKind, PromptKind};
use crate::selection::{ClickTarget, MouseAction, RequestAction};

impl App {
    pub(super) fn pointer(
        &mut self,
        mouse: MouseEvent,
        screen: &Buffer,
        open_link: fn(&str) -> std::io::Result<()>,
    ) {
        // Keep the intent in the hit target so releasing Ctrl cannot open the link.
        let mut mouse = mouse;
        let click = if mouse.modifiers == KeyModifiers::CONTROL {
            match self.click_target(MouseEvent {
                modifiers: KeyModifiers::NONE,
                ..mouse
            }) {
                Some(ClickTarget::Link(url)) => {
                    mouse.modifiers = KeyModifiers::NONE;
                    Some(ClickTarget::InspectLink(url))
                }
                _ => None,
            }
        } else {
            self.click_target(mouse)
        };
        let selection = if self.modal.is_some() {
            &mut self.modal_selection
        } else {
            &mut self.text_selection
        };
        let action = selection.mouse(mouse, screen, click);
        if matches!(&action, Some(MouseAction::Click(_))) {
            self.clear_agent_enter_guard();
        }
        let focus = &self.pane().contextual_focus;
        let dismiss_cache_warning = matches!(&action,
            Some(MouseAction::Click(ClickTarget::Contextual(control @ ContextControl::CacheWarning { .. })))
            if focus.active && focus.cursor.as_ref() == Some(control));
        if matches!(&action, Some(MouseAction::Click(_)))
            && !dismiss_cache_warning
            && !self.modal.as_ref().is_some_and(Modal::composer_anchored)
        {
            self.deactivate_context_focus();
        }
        match action {
            Some(MouseAction::Copy(text)) => self.copy_text(text),
            Some(MouseAction::Click(ClickTarget::Detail(key))) => {
                self.toggle_transcript_detail(&key);
            }
            Some(MouseAction::Click(ClickTarget::RewindGroup { id, action })) => {
                self.activate_readonly_rewind_group(id, action);
            }
            Some(MouseAction::Click(ClickTarget::Shortcut(ticket, index, key))) => {
                if matches!(&self.modal,Some(Modal::Picker(p)) if p.ticket==ticket && p.selected==index)
                {
                    self.key(key.event());
                }
            }
            Some(MouseAction::Click(ClickTarget::Picker(hit))) => {
                if let Some(Modal::Picker(picker)) = &mut self.modal {
                    if let Some(choice) = picker.click(hit) {
                        let kind = picker.kind.clone();
                        let ticket = picker.ticket.id;
                        if kind != crate::menu::PickerKind::HistoryJump {
                            self.choose(kind, choice, ticket);
                        }
                    }
                }
            }
            Some(MouseAction::Click(ClickTarget::Agent(target))) => self.select_agent(target),
            Some(MouseAction::Click(ClickTarget::Recipient)) => self.open_agents(),
            Some(MouseAction::Click(ClickTarget::CloseRecipients(ticket))) => {
                if matches!(&self.modal, Some(Modal::Picker(picker)) if picker.ticket == ticket && picker.kind == PickerKind::Agents)
                {
                    self.close_picker();
                }
            }
            Some(MouseAction::Click(ClickTarget::Request {
                target,
                request_id,
                action,
            })) => {
                self.request_click(target, request_id, action, mouse);
            }
            Some(MouseAction::Click(ClickTarget::Contextual(control))) => {
                if dismiss_cache_warning {
                    self.activate_context_control();
                } else {
                    self.focus_context_control(control);
                }
            }
            Some(MouseAction::Click(ClickTarget::Link(url))) => {
                if open_link(&url).is_err() {
                    self.show_link(url, true);
                }
            }
            Some(MouseAction::Click(ClickTarget::InspectLink(url))) => self.show_link(url, false),
            Some(MouseAction::Click(ClickTarget::QueueInput(id))) => self.focus_queue_input(id),
            Some(MouseAction::Click(ClickTarget::Memory)) => self.open_memory(),
            Some(MouseAction::Click(ClickTarget::MemoryEntry(index))) => {
                if let Some(Modal::Memory(panel)) = &mut self.modal {
                    panel.selected = index;
                    panel.top = 0;
                }
            }
            Some(MouseAction::Click(ClickTarget::Messages)) => self.open_messages_picker(),
            Some(MouseAction::Click(ClickTarget::Transcript)) => self.scroll(0),
            Some(MouseAction::Click(ClickTarget::Composer)) => {
                let area = self.composer_area;
                self.focus_composer();
                self.wait_for_enter_release = false;
                self.pane_mut().draft.place_cursor(
                    usize::from(area.width),
                    usize::from(mouse.column - area.x),
                    usize::from(mouse.row - area.y),
                );
            }
            Some(MouseAction::Click(ClickTarget::Turn(edge))) => {
                self.navigate_history(crate::transcript::ReadingTarget::Turn(edge))
            }
            Some(MouseAction::Click(ClickTarget::JumpLatest)) => self.jump_latest(),
            None => {}
        }
    }

    fn request_click(
        &mut self,
        target: Target,
        request_id: String,
        action: RequestAction,
        mouse: MouseEvent,
    ) {
        match action {
            RequestAction::Open | RequestAction::Review => {
                if action == RequestAction::Open || !self.open_approval_for(&target, &request_id) {
                    self.focus_context_control(ContextControl::Request { target, request_id });
                }
            }
            RequestAction::Permission(allow) => {
                if self.focus_permission(target.clone(), request_id.clone(), Some(allow)) {
                    self.pane_mut().contextual_focus.cursor =
                        Some(ContextControl::Request { target, request_id });
                }
            }
            RequestAction::Inline(key, choice) => {
                if self.modal.is_none()
                    && self.selection().target == target
                    && self.pane().focused_permission_id() == Some(request_id.as_str())
                    && self.pane().permission_choice == choice
                {
                    self.key(key.event());
                }
            }
            RequestAction::Approval(button) => {
                if let Some(key) = self.approval_button(&target, &request_id, button) {
                    self.key(key.event());
                }
            }
            RequestAction::AnswerChoice(_)
            | RequestAction::AnswerField(_)
            | RequestAction::Question(..) => {
                let Some(Modal::Prompt(prompt)) = &mut self.modal else {
                    return;
                };
                let PromptKind::Question {
                    target: current,
                    request,
                    choice,
                } = &mut prompt.kind
                else {
                    return;
                };
                if *current != target || request.id != request_id {
                    return;
                }
                match action {
                    RequestAction::AnswerChoice(index)
                        if prompt.editor.text().is_empty()
                            && index.is_none_or(|i| i < request.options.len()) =>
                    {
                        *choice = index
                    }
                    RequestAction::AnswerField(field) => {
                        *choice = None;
                        prompt.editor.place_cursor(
                            usize::from(field.width),
                            usize::from(mouse.column - field.x),
                            usize::from(mouse.row - field.y),
                        );
                    }
                    RequestAction::Question(key, selected, revision)
                        if *choice == selected && prompt.editor.content_revision() == revision =>
                    {
                        self.key(key.event())
                    }
                    _ => {}
                }
            }
        }
    }

    pub(crate) fn showing_link(&self) -> bool {
        matches!(&self.modal, Some(Modal::Picker(p)) if matches!(p.kind, PickerKind::Link { .. }))
    }

    pub(crate) fn show_link(&mut self, url: String, failed: bool) {
        let copy = Choice::new(
            ui().service_copy_link(),
            "",
            ChoiceKind::CopyLink(url.clone()),
        );
        self.picker(PickerKind::Link { failed }, vec![copy]).header = url;
    }

    fn click_target(&self, mouse: MouseEvent) -> Option<ClickTarget> {
        if !matches!(
            mouse.kind,
            MouseEventKind::Down(MouseButton::Left) | MouseEventKind::Up(MouseButton::Left)
        ) || !mouse.modifiers.is_empty()
        {
            return None;
        }
        let position = Position::new(mouse.column, mouse.row);
        let selection = if self.modal.is_some() {
            &self.modal_selection
        } else {
            &self.text_selection
        };
        if let Some(&(_, action)) = selection
            .request_hits
            .iter()
            .find(|(area, _)| area.contains(position))
        {
            let (target, request_id) = match action {
                RequestAction::Review | RequestAction::Approval(_) => {
                    selection.approval_hit.as_ref()?
                }
                _ => self.request_hit.as_ref()?,
            };
            return Some(ClickTarget::Request {
                target: target.clone(),
                request_id: request_id.clone(),
                action,
            });
        }
        match &self.modal {
            Some(Modal::Picker(picker)) => {
                if picker.kind == PickerKind::Agents && self.recipient_area.contains(position) {
                    return Some(ClickTarget::CloseRecipients(picker.ticket));
                }
                picker.hit(position).map(ClickTarget::Picker).or_else(|| {
                    picker
                        .shortcuts
                        .iter()
                        .find(|(area, _)| area.contains(position))
                        .map(|(_, key)| ClickTarget::Shortcut(picker.ticket, picker.selected, *key))
                })
            }
            Some(Modal::Memory(panel)) => panel.hit(position).map(ClickTarget::MemoryEntry),
            Some(Modal::Prompt(prompt)) => {
                if !self.request_area.contains(position)
                    || !prompt.editor.text().is_empty()
                    || !matches!(prompt.kind, PromptKind::Question { .. })
                {
                    return None;
                }
                let (target, request_id) = self.request_hit.as_ref()?;
                let row = usize::from(position.y - self.request_area.y);
                let (_, index) = self
                    .questions
                    .option_rows
                    .iter()
                    .find(|(rows, _)| rows.contains(&row))?;
                Some(ClickTarget::Request {
                    target: target.clone(),
                    request_id: request_id.clone(),
                    action: RequestAction::AnswerChoice(*index),
                })
            }
            Some(
                Modal::Help(_)
                | Modal::Jobs
                | Modal::Language(_)
                | Modal::Output(_)
                | Modal::StatusLineEditor(_)
                | Modal::Notifications(_)
                | Modal::Permissions(_)
                | Modal::Approvals(_)
                | Modal::ExitConfirmation
                | Modal::SendRouteConfirmation(_),
            ) => None,
            None => {
                if let Some(hit) = self
                    .contextual_hits
                    .iter()
                    .find(|hit| hit.area.contains(position))
                {
                    Some(ClickTarget::Contextual(hit.control.clone()))
                } else if self
                    .text_selection
                    .messages_area()
                    .is_some_and(|area| area.contains(position))
                {
                    Some(ClickTarget::Messages)
                } else if let Some((_, edge)) = self
                    .text_selection
                    .turn_hits
                    .iter()
                    .flatten()
                    .find(|(area, _)| area.contains(position))
                    && self.pane().transcript.is_reading()
                {
                    Some(ClickTarget::Turn(*edge))
                } else if self.memory_area.contains(position) {
                    Some(ClickTarget::Memory)
                } else if self.reading_area.contains(position)
                    && self.pane().transcript.is_reading()
                {
                    Some(ClickTarget::JumpLatest)
                } else if self.composer_area.contains(position) {
                    Some(ClickTarget::Composer)
                } else if self.recipient_area.contains(position) {
                    Some(ClickTarget::Recipient)
                } else if self.request_area.contains(position) {
                    let (target, request_id) = self.request_hit.as_ref()?;
                    let action = if let Some(index) = self
                        .permission_choice_areas
                        .iter()
                        .position(|area| area.contains(position))
                    {
                        RequestAction::Permission(index == 1)
                    } else if self.pane().focused_permission_id().is_some() {
                        return None;
                    } else {
                        RequestAction::Open
                    };
                    Some(ClickTarget::Request {
                        target: target.clone(),
                        request_id: request_id.clone(),
                        action,
                    })
                } else if self.delivery_area.contains(position) {
                    let row = mouse.row.saturating_sub(self.delivery_area.y);
                    self.delivery_hits
                        .iter()
                        .find(|(range, _)| range.contains(&row))
                        .map(|(_, id)| ClickTarget::QueueInput(id.clone()))
                } else {
                    self.text_selection
                        .transcript_cell(mouse)
                        .map(|(row, column)| {
                            if let Some((id, action)) =
                                self.pane().transcript.rewind_group_action_at(row)
                            {
                                return ClickTarget::RewindGroup { id, action };
                            }
                            if let Some(url) = self.pane().transcript.markdown_link_at(row, column)
                            {
                                return ClickTarget::Link(url.to_owned());
                            }
                            if let Some(agent) = self.pane().transcript.agent_link_at(
                                row,
                                column,
                                self.transcript_area.0,
                            ) {
                                return ClickTarget::Agent(kuku_client::Target {
                                    workspace: self.workspace.clone(),
                                    session_id: self.active.session.clone(),
                                    agent: agent.to_owned(),
                                });
                            }
                            self.pane()
                                .transcript
                                .detail_at(row)
                                .cloned()
                                .map_or(ClickTarget::Transcript, ClickTarget::Detail)
                        })
                }
            }
        }
    }
}
