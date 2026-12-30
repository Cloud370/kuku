use crate::i18n::ui;
use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use kuku_client::{
    Action, ApprovalKind, Error, Observation, PendingApproval, PermissionMode, Target,
};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::jobs::{Job, Selection};
use crate::keys::Shortcut;
use crate::markup::{render_literal, wrap_bounded};
use crate::selection::RequestAction;
use crate::theme::{ACCENT, MUTED, emphasis};
use crate::ui::RequestButtons;

use super::{Address, App, KeyboardFocus, Modal};

pub(crate) const MODES: [PermissionMode; 3] = [
    PermissionMode::Full,
    PermissionMode::Ask,
    PermissionMode::ReadOnly,
];

pub(crate) fn mode_name(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Full => ui().perm_full(),
        PermissionMode::Ask => ui().perm_ask(),
        PermissionMode::ReadOnly => ui().perm_read(),
    }
}

pub(crate) fn parse_mode(name: &str) -> Option<PermissionMode> {
    match name {
        "full" => Some(PermissionMode::Full),
        "ask" => Some(PermissionMode::Ask),
        "read-only" => Some(PermissionMode::ReadOnly),
        _ => None,
    }
}

#[derive(Debug)]
pub(crate) struct PermissionEditor {
    selected: usize,
}

impl PermissionEditor {
    pub(crate) fn move_selection(&mut self, amount: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(amount)
            .min(MODES.len() - 1);
    }

    pub(crate) fn render(&self, frame: &mut Frame<'_>, area: Rect, saved: Option<PermissionMode>) {
        let mut lines = vec![Line::raw(ui().perm_all())];
        for (index, mode) in MODES.into_iter().enumerate() {
            let cursor = if index == self.selected { "›" } else { " " };
            let current = if saved == Some(mode) {
                format!(" · {}", ui().perm_current())
            } else {
                String::new()
            };
            let line = format!("{cursor} {}{current}", mode_name(mode));
            lines.push(if index == self.selected {
                Line::styled(line, emphasis(ACCENT))
            } else {
                Line::raw(line)
            });
        }
        lines.push(Line::styled(ui().perm_select(), emphasis(MUTED)));
        frame.render_widget(Paragraph::new(lines), area);
    }
}

impl App {
    pub(crate) fn open_permissions(&mut self) {
        if !self.require_service() {
            return;
        }
        let mode = self.permission_mode.unwrap_or_default();
        let selected = MODES.iter().position(|&item| item == mode).unwrap_or(0);
        self.modal = Some(Modal::Permissions(PermissionEditor { selected }));
    }

    pub(crate) fn permission_mode_key(&mut self, key: KeyEvent) {
        let Some(Modal::Permissions(editor)) = self.modal.as_mut() else {
            return;
        };
        if let Some(offset) = Shortcut::list_offset(key) {
            editor.move_selection(offset);
        } else if Shortcut::ENTER.matches(key) {
            let mode = MODES[editor.selected];
            self.set_permission_mode(mode);
        }
    }

    pub(crate) fn set_permission_mode(&mut self, mode: PermissionMode) {
        if !self.require_service() || self.permission_mode_saving {
            return;
        }
        self.permission_mode_saving = true;
        self.permission_mode_ticket = self.permission_mode_ticket.wrapping_add(1);
        self.modal = None;
        self.effects.push(Job::WorkspacePermission {
            ticket: self.permission_mode_ticket,
            workspace: self.workspace.clone(),
            mode: Some(mode),
        });
    }

    pub(super) fn refresh_workspace_permission(&mut self) {
        self.permission_mode_ticket = self.permission_mode_ticket.wrapping_add(1);
        self.permission_mode_loading = true;
        self.effects.push(Job::WorkspacePermission {
            ticket: self.permission_mode_ticket,
            workspace: self.workspace.clone(),
            mode: None,
        });
    }

    pub(super) fn observe_workspace_permission(&mut self, mode: Option<PermissionMode>) {
        if self.permission_mode_loading || self.permission_mode_saving {
            self.permission_mode_refresh_pending = true;
        } else {
            self.permission_mode = mode;
        }
    }

    pub(super) fn workspace_permission_loaded(
        &mut self,
        saving: bool,
        result: Result<Option<PermissionMode>, Error>,
    ) {
        if !saving && self.permission_mode_saving {
            return;
        }
        if saving {
            self.permission_mode_saving = false;
        }
        self.permission_mode_loading = false;
        match result {
            Ok(mode) => {
                self.permission_mode = mode;
                if let Some(mode) = mode.filter(|_| saving) {
                    self.confirmation(ui().perm_applied(mode_name(mode)));
                    if let Some((address, request_id)) = self.approval_after_mode_save.take() {
                        if self.approval_available(&address, &request_id) {
                            self.issue(
                                address,
                                Action::ReplyPermission {
                                    request_id,
                                    allow: true,
                                },
                            );
                        } else {
                            self.problem(ui().perm_closed());
                        }
                    }
                } else if mode.is_none() && self.modal.is_none() && !self.pane().exists {
                    self.open_permissions();
                }
            }
            Err(error) => {
                self.approval_after_mode_save = None;
                self.problem(ui().perm_error(crate::feedback::message(&error)));
            }
        }
        if std::mem::take(&mut self.permission_mode_refresh_pending) {
            self.refresh_workspace_permission();
        }
    }

    pub(super) fn permission_mode_ready(&mut self) -> bool {
        if self.permission_mode_loading || self.permission_mode_saving {
            self.problem(ui().perm_wait_draft());
            return false;
        }
        if self.permission_mode.is_none() {
            self.open_permissions();
            return false;
        }
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ApprovalChoice {
    Allow,
    Deny,
    Full,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ApprovalAction {
    Select(ApprovalChoice),
    Apply(ApprovalChoice),
    Next,
    Close,
}

#[derive(Debug)]
pub(crate) struct ApprovalEditor {
    address: Address,
    request_id: String,
    selected: ApprovalChoice,
    detail_offset: Cell<usize>,
}

impl ApprovalEditor {
    pub(crate) fn request_hit(&self, app: &App) -> (Target, String) {
        (app.target(&self.address), self.request_id.clone())
    }

    pub(crate) fn scroll(&self, amount: isize) {
        self.detail_offset
            .set(self.detail_offset.get().saturating_add_signed(amount));
    }

    fn choice(&self, can_trust: bool) -> ApprovalChoice {
        match self.selected {
            ApprovalChoice::Full if !can_trust => ApprovalChoice::Deny,
            selected => selected,
        }
    }

    fn can_trust(approval: &PendingApproval, mode: Option<PermissionMode>) -> bool {
        mode == Some(PermissionMode::Ask) && approval.request.source == "permission_mode"
    }

    pub(crate) fn render(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        approvals: &[PendingApproval],
        mode: Option<PermissionMode>,
    ) -> RequestButtons {
        let mut buttons = RequestButtons::default();
        let width = usize::from(area.width);
        let height = usize::from(area.height);
        let (apply, dismiss) = if ui().perm_apply().width() + 3 + ui().perm_close().width() <= width
        {
            (ui().perm_apply(), ui().perm_close())
        } else {
            (ui().perm_apply_short(), ui().actions_close())
        };
        let close = |buttons: &mut RequestButtons, line: &mut Line<'static>, row| {
            buttons.push(
                line,
                row,
                width,
                dismiss,
                Some(RequestAction::Approval(ApprovalAction::Close)),
            );
        };
        let Some(index) = approvals.iter().position(|item| {
            item.request.id == self.request_id
                && item.request.conversation.as_str() == self.address.agent
        }) else {
            let mut line = Line::default();
            close(&mut buttons, &mut line, 0);
            frame.render_widget(
                Paragraph::new(vec![line, Line::raw(ui().approval_closed())]),
                area,
            );
            return buttons;
        };
        let approval = &approvals[index];
        let request = &approval.request;
        let source = if request.source == "permission_mode" {
            ui().perm_ask_mode()
        } else {
            ui().perm_policy()
        };
        let mut lines = vec![Line::raw(ui().perm_counter(
            index + 1,
            approvals.len(),
            request.conversation.as_str(),
            source,
        ))];
        if let Some(job) = &approval.job_id {
            lines.extend(render_literal(&format!("Job {job}"), emphasis(MUTED)));
        }
        let mut details = format!("{} · {}", request.tool, request.summary);
        if let Some(workspace) = &request.workspace {
            details.push('\n');
            details.push_str(&ui().perm_folder(workspace.display().to_string()));
        }
        if !request.candidate.is_empty() {
            details.push('\n');
            details.push_str(&request.candidate);
        }
        if let Some(arguments) = &request.arguments {
            if let Ok(arguments) = serde_json::to_string_pretty(arguments) {
                details.push('\n');
                details.push_str(&arguments);
            }
        }
        let labels = [
            (ApprovalChoice::Allow, ui().perm_once()),
            (ApprovalChoice::Deny, ui().perm_deny()),
            (ApprovalChoice::Full, ui().perm_trust()),
        ];
        let can_trust = Self::can_trust(approval, mode);
        let count = if can_trust { 3 } else { 2 };
        let available = height.saturating_sub(lines.len() + count + 1);
        let rows = available.saturating_sub(1).max(1);
        let offset = self.detail_offset.get();
        let detail_lines = wrap_bounded(
            render_literal(&details, emphasis(MUTED)),
            usize::from(area.width),
            offset.saturating_add(rows + 1),
        );
        let offset = offset.min(detail_lines.len().saturating_sub(rows));
        self.detail_offset.set(offset);
        let scrollable = detail_lines.len() > rows;
        lines.extend(detail_lines.into_iter().skip(offset).take(rows));
        if scrollable && available > rows {
            lines.push(Line::styled(ui().perm_scroll(), emphasis(MUTED)));
        }
        let selected = self.choice(can_trust);
        let mut visible = false;
        for (choice, label) in labels.into_iter().take(count) {
            let active = selected == choice;
            let cursor = if active { "›" } else { " " };
            let len = 2 + label.width();
            if available > 0 && len <= width && lines.len() + 1 < height {
                buttons.add(
                    Rect::new(0, lines.len() as u16, len as u16, 1),
                    RequestAction::Approval(ApprovalAction::Select(choice)),
                );
                visible |= active;
            }
            lines.push(Line::styled(
                format!("{cursor} {label}"),
                if active {
                    emphasis(ACCENT)
                } else {
                    emphasis(MUTED)
                },
            ));
        }
        let mut footer = Line::default();
        lines.truncate(height.saturating_sub(1));
        let row = lines.len();
        if visible && apply.width() + 3 + dismiss.width() <= width {
            buttons.push(
                &mut footer,
                row,
                width,
                apply,
                Some(RequestAction::Approval(ApprovalAction::Apply(selected))),
            );
        }
        close(&mut buttons, &mut footer, row);
        if approvals.len() > 1 {
            buttons.push(
                &mut footer,
                row,
                width,
                ui().perm_requests(),
                Some(RequestAction::Approval(ApprovalAction::Next)),
            );
        }
        buttons.push(&mut footer, row, width, ui().perm_select_choice(), None);
        lines.push(footer);
        frame.render_widget(Paragraph::new(lines), area);
        buttons
    }
}

impl App {
    pub(super) fn invalidate_approval_view(&mut self) {
        self.approvals.clear();
        self.approvals_session = None;
        // An already issued HTTP request may still return the old list.
        // Its response is superseded; keep the in-flight identity until it arrives.
        self.approval_refresh_dirty = self.approval_refresh.is_some();
        if matches!(&self.modal, Some(Modal::Approvals(editor)) if editor.address.session != self.active.session)
        {
            self.modal = None;
        }
    }

    fn approval_available(&self, address: &Address, request_id: &str) -> bool {
        self.approvals().iter().any(|item| {
            item.request.id == request_id
                && item.request.conversation.as_str() == address.agent
                && self.approval_waiting(address, item)
        })
    }

    fn approval_waiting(&self, address: &Address, approval: &PendingApproval) -> bool {
        let request_id = approval.request.id.as_str();
        if address.session != self.active.session || self.request_reply_pending(address, request_id)
        {
            return false;
        }
        if approval.kind == ApprovalKind::Script {
            // Detached scripts do not own an Agent's direct permission slot.
            return true;
        }
        if address == &self.active {
            return self
                .pane()
                .permission()
                .is_some_and(|request| request.id == request_id);
        }
        // A newly refreshed Session snapshot can already know about a closed
        // peer authorization before its commit or approvals response arrives.
        self.pane().snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.agents.iter().any(|agent| {
                agent.address == address.agent
                    && agent.status == kuku_client::AgentStatus::Waiting
                    && agent
                        .permission
                        .as_ref()
                        .is_some_and(|request| request.id == request_id)
            })
        })
    }

    pub(super) fn invalidate_replied_approval(&mut self, address: &Address, request_id: &str) {
        if self.approvals_session.as_deref() == Some(&address.session) {
            self.approvals.retain(|item| {
                item.request.id != request_id || item.request.conversation.as_str() != address.agent
            });
        }
        if self.active.session == address.session {
            self.refresh_approvals();
        }
    }

    pub(super) fn observe_approval_transition(&mut self, event: &Observation, last_event: u64) {
        let Observation::Committed {
            id,
            agent,
            entry,
            kind,
            operation,
            ..
        } = event
        else {
            return;
        };
        if *id <= last_event {
            return;
        }
        let operation = operation.as_deref();
        // Peer commits have no HistoryEntry. For those, temporarily remove the
        // affected Agent's matching class of approvals until the list refreshes.
        // A detached script may outlive Turn settlement, so only direct tool
        // approvals are invalidated by a Turn stop/settlement.
        let closed = match operation {
            Some("permission_replied" | "agent_stopped" | "turn_settled") => {
                Some(ApprovalKind::Tool)
            }
            Some("script_permission_replied" | "script_permission_ended") => {
                Some(ApprovalKind::Script)
            }
            _ => None,
        };
        let approvals_tracked = !self.approvals().is_empty() || self.approval_refresh.is_some();
        if let Some(closed) = closed
            && let Some(agent) = agent
            && self.approvals_session.as_deref() == Some(&self.active.session)
        {
            let request_id = entry
                .as_ref()
                .and_then(|entry| entry.details.get("request_id"))
                .and_then(serde_json::Value::as_str);
            self.approvals.retain(|item| {
                item.kind != closed
                    || item.request.conversation.as_str() != agent.as_str()
                    || request_id.is_some_and(|id| item.request.id != id)
            });
        }
        // Steering can release a Job while its script still awaits approval.
        let steered = operation == Some("inputs_accepted")
            && (self.approval_refresh.is_some()
                || self.approvals().iter().any(|item| {
                    item.kind == ApprovalKind::Script
                        && item.blocks_turn
                        && Some(item.request.conversation.as_str()) == agent.as_deref()
                }));
        if steered
            || closed == Some(ApprovalKind::Script)
            || matches!(
                operation,
                Some("permission_replied" | "permission_waiting" | "script_permission_waiting")
            )
            || (closed.is_some() || kind == "tool.result") && approvals_tracked
        {
            self.refresh_approvals();
        }
    }

    pub(crate) fn approvals(&self) -> &[PendingApproval] {
        if !self.pane().request_state_unconfirmed
            && self.approvals_session.as_deref() == Some(&self.active.session)
        {
            &self.approvals
        } else {
            &[]
        }
    }

    pub(super) fn refresh_approvals(&mut self) {
        if self.endpoint.is_none() || !self.pane().exists || self.pane().request_state_unconfirmed {
            return;
        }
        let selection = self.selection();
        if self.approval_refresh.as_ref() == Some(&selection) {
            self.approval_refresh_dirty = true;
            return;
        }
        self.approval_refresh_dirty = false;
        self.approval_refresh = Some(selection.clone());
        self.effects.push(Job::PendingApprovals(selection));
    }

    pub(super) fn approvals_loaded(
        &mut self,
        selection: Selection,
        result: Result<Vec<PendingApproval>, Error>,
    ) {
        if self.approval_refresh.as_ref() != Some(&selection) {
            return;
        }
        self.approval_refresh = None;
        if selection != self.selection() {
            return;
        }
        // A transition observed while this HTTP request was in flight may
        // already have closed one of the returned approvals. Never revive it.
        if std::mem::take(&mut self.approval_refresh_dirty) {
            self.refresh_approvals();
            return;
        }
        if !self.pane().request_state_unconfirmed
            && let Ok(approvals) = result
        {
            self.approvals_session = Some(selection.target.session_id);
            self.approvals = approvals;
        }
    }

    pub(crate) fn first_approval(&self, current_only: bool) -> Option<(Target, String)> {
        // The visible request takes precedence even while the session list
        // is catching up. In that case both Tab and a click use its inline card.
        if let Some(id) = self.pane().pending_request_id()
            && !self.request_reply_pending(&self.active, id)
        {
            return Some((self.target(&self.active), id.to_owned()));
        }
        self.approvals().iter().find_map(|item| {
            let agent = item.request.conversation.as_str();
            if current_only && agent != self.active.agent {
                return None;
            }
            let address = Address::new(self.active.session.clone(), agent.into());
            self.approval_waiting(&address, item)
                .then(|| (self.target(&address), item.request.id.clone()))
        })
    }

    pub(crate) fn open_approvals(&mut self) -> bool {
        let Some((target, id)) = self.first_approval(false) else {
            return false;
        };
        self.open_approval_for(&target, &id)
    }

    pub(crate) fn open_approval(&mut self, request_id: &str) -> bool {
        self.open_approval_for(&self.selection().target, request_id)
    }

    pub(crate) fn open_approval_for(&mut self, target: &Target, request_id: &str) -> bool {
        let address = Address::from_target(target);
        if target.workspace != self.workspace || !self.approval_available(&address, request_id) {
            return false;
        }
        // Transfer the decision to the editor that will consume Enter.
        let mut selected = ApprovalChoice::Allow;
        if self.active == address && self.pane().focused_permission_id() == Some(request_id) {
            let pane = self.pane_mut();
            if pane.permission_choice.take() == Some(false) {
                selected = ApprovalChoice::Deny;
            }
            pane.focused_request = None;
            pane.keyboard_focus = KeyboardFocus::Composer;
        }
        self.modal_selection.clear();
        self.modal = Some(Modal::Approvals(ApprovalEditor {
            address,
            request_id: request_id.into(),
            selected,
            detail_offset: Cell::default(),
        }));
        true
    }

    // A direction key and Enter can arrive in one frame. Check the option's
    // full label and request identity, not whether its highlight has repainted.
    pub(crate) fn approval_choice_visible(
        &self,
        address: &Address,
        request_id: &str,
        choice: RequestAction,
    ) -> bool {
        let hit = match choice {
            RequestAction::Permission(allow)
                if !self.permission_choice_areas[usize::from(allow)].is_empty() =>
            {
                self.request_hit.as_ref()
            }
            RequestAction::Approval(_)
                if self
                    .modal_selection
                    .request_hits
                    .iter()
                    .any(|(_, action)| *action == choice) =>
            {
                self.modal_selection.approval_hit.as_ref()
            }
            _ => None,
        };
        hit.is_some_and(|(target, id)| {
            id == request_id
                && target.workspace == self.workspace
                && target.session_id == address.session
                && target.agent == address.agent
        })
    }

    pub(crate) fn approval_button(
        &mut self,
        target: &Target,
        id: &str,
        action: ApprovalAction,
    ) -> Option<Shortcut> {
        let Some(Modal::Approvals(editor)) = &self.modal else {
            return None;
        };
        if id != editor.request_id || *target != self.target(&editor.address) {
            return None;
        }
        match action {
            ApprovalAction::Close => return Some(Shortcut::ESCAPE),
            ApprovalAction::Next => return Some(Shortcut::TAB),
            _ => {}
        }
        let approval = self.approvals().iter().find(|item| {
            item.request.id == id && item.request.conversation.as_str() == target.agent
        })?;
        let can_trust = ApprovalEditor::can_trust(approval, self.permission_mode);
        match action {
            ApprovalAction::Select(choice) if choice != ApprovalChoice::Full || can_trust => {
                if let Some(Modal::Approvals(editor)) = &mut self.modal {
                    editor.selected = choice;
                }
                None
            }
            // Enter must still mean the decision visible on the last frame.
            ApprovalAction::Apply(choice) if editor.choice(can_trust) == choice => {
                Some(Shortcut::ENTER)
            }
            _ => None,
        }
    }

    pub(crate) fn approval_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        let Some(Modal::Approvals(mut editor)) = self.modal.take() else {
            return;
        };
        if Shortcut::ENTER.matches(key) {
            self.wait_for_enter_release = true;
        }
        if editor.address.session != self.active.session {
            self.problem(ui().perm_done_session());
            return;
        }
        let approvals = self.approvals();
        let Some(index) = approvals.iter().position(|item| {
            item.request.id == editor.request_id
                && item.request.conversation.as_str() == editor.address.agent
        }) else {
            if Shortcut::tab_offset(key).is_some() {
                self.open_approvals();
            } else {
                self.problem(ui().perm_done());
            }
            return;
        };
        let approval = &approvals[index];
        let can_trust = ApprovalEditor::can_trust(approval, self.permission_mode);
        let selected = editor.choice(can_trust);
        let choice = match (key.code, Shortcut::tab_offset(key)) {
            (_, Some(offset)) => {
                let next = (index as isize + offset).rem_euclid(approvals.len() as isize) as usize;
                if next != index {
                    let next = &approvals[next];
                    editor.request_id = next.request.id.clone();
                    editor.address.agent = next.request.conversation.as_str().into();
                    editor.selected = ApprovalChoice::Allow;
                    editor.detail_offset.set(0);
                }
                None
            }
            (KeyCode::Up, None) => {
                editor.selected = match selected {
                    ApprovalChoice::Full => ApprovalChoice::Deny,
                    _ => ApprovalChoice::Allow,
                };
                None
            }
            (KeyCode::Down, None) => {
                editor.selected = match selected {
                    ApprovalChoice::Allow => ApprovalChoice::Deny,
                    _ if can_trust => ApprovalChoice::Full,
                    _ => ApprovalChoice::Deny,
                };
                None
            }
            (KeyCode::PageUp | KeyCode::PageDown, None) => {
                let amount = if key.code == KeyCode::PageUp { -5 } else { 5 };
                editor.scroll(amount);
                None
            }
            (KeyCode::Enter, None) if Shortcut::ENTER.matches(key) => Some(selected),
            (KeyCode::Char(character), None)
                if key.kind == KeyEventKind::Press && key.modifiers == KeyModifiers::NONE =>
            {
                match character {
                    'y' => Some(ApprovalChoice::Allow),
                    'n' => Some(ApprovalChoice::Deny),
                    'a' if can_trust => Some(ApprovalChoice::Full),
                    _ => None,
                }
            }
            _ => None,
        };
        let Some(choice) = choice else {
            self.modal = Some(Modal::Approvals(editor));
            return;
        };
        let address = editor.address.clone();
        let request_id = editor.request_id.clone();
        if !self.approval_available(&address, &request_id) {
            self.problem(ui().perm_submitted());
            return;
        }
        // If trust was revoked, don't silently turn a pending Enter into Deny.
        let action = if Shortcut::ENTER.matches(key) && selected != editor.selected {
            ApprovalAction::Apply(choice)
        } else {
            ApprovalAction::Select(choice)
        };
        if !self.approval_choice_visible(&address, &request_id, RequestAction::Approval(action)) {
            self.modal = Some(Modal::Approvals(editor));
            return;
        }
        match choice {
            ApprovalChoice::Allow | ApprovalChoice::Deny => {
                self.issue(
                    address,
                    Action::ReplyPermission {
                        request_id,
                        allow: matches!(choice, ApprovalChoice::Allow),
                    },
                );
            }
            ApprovalChoice::Full => {
                if self.permission_mode_saving {
                    self.problem(ui().perm_wait());
                    self.modal = Some(Modal::Approvals(editor));
                    return;
                }
                self.set_permission_mode(PermissionMode::Full);
                if self.permission_mode_saving {
                    self.approval_after_mode_save = Some((address, request_id));
                }
            }
        }
    }
}

#[cfg(test)]
impl App {
    pub(crate) fn complete_test_permissions(&mut self) {
        self.effects
            .retain(|effect| !matches!(effect, Job::WorkspacePermission { mode: None, .. }));
        self.update(crate::jobs::Update::WorkspacePermission {
            ticket: self.permission_mode_ticket,
            saving: false,
            result: Ok(Some(PermissionMode::Full)),
        });
    }
}

#[test]
fn job_promotion_invalidates_the_first_pending_approval_read() {
    use serde_json::json;

    let mut app = App::new("workspace".into(), Some("http://127.0.0.1:6789".into()));
    app.pane_mut().exists = true;
    let selection = app.selection();
    app.refresh_approvals();
    app.effects.clear();
    let promoted: Observation = serde_json::from_value(json!({
        "type":"committed", "id":9, "agent":"worker", "kind":"tool.result", "operation":"job_started"
    }))
    .unwrap();
    app.observe_approval_transition(&promoted, 8);
    let mut approval: PendingApproval = serde_json::from_value(json!({
        "kind":"script",
        "request":{
            "id":"opaque-worker", "conversation":"worker", "turn":5, "tool_call_id":"call",
            "tool":"write_file", "risk":"write", "summary":"Write report", "candidate":"diff", "source":"tool"
        },
        "job_id":null, "blocks_turn":true
    }))
    .unwrap();
    app.approvals_loaded(selection.clone(), Ok(vec![approval.clone()]));
    assert!(app.approvals().is_empty());
    assert!(matches!(app.effects.as_slice(), [Job::PendingApprovals(s)] if *s == selection));
    approval.job_id = Some("job-5".into());
    app.approvals_loaded(selection.clone(), Ok(vec![approval.clone()]));
    assert_eq!(app.approvals()[0].job_id.as_deref(), Some("job-5"));

    app.effects.clear();
    let steering: Observation = serde_json::from_value(json!({
        "type":"committed", "id":10, "agent":"worker", "kind":"runtime.operation",
        "operation":"inputs_accepted"
    }))
    .unwrap();
    app.observe_approval_transition(&steering, 9);
    assert!(matches!(app.effects.as_slice(), [Job::PendingApprovals(s)] if *s == selection));
    approval.blocks_turn = false;
    app.approvals_loaded(selection, Ok(vec![approval]));
    assert!(!app.approvals()[0].blocks_turn);
    assert!(app.first_approval(false).is_some());
}
