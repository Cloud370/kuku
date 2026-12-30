use crate::i18n::ui;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use kuku_client::{
    Action, MemoryAction, MemoryDocument, MemoryEntry, MemoryMode, MemoryScope, MemorySnapshot,
    MemoryStatus, MemoryUpdate,
};
use ratatui::layout::{Position, Rect};

use crate::app::{App, Modal, PendingStage};
use crate::editor::Editor;
use crate::jobs::{Job, Selection};
use crate::keys::Shortcut;

pub(crate) const MODES: [MemoryMode; 3] = [MemoryMode::Auto, MemoryMode::Suggest, MemoryMode::Off];

#[derive(Debug)]
pub(crate) enum View {
    Browse,
    Edit { new: bool },
    Mode(usize),
    Confirm(MemoryAction),
    Document,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Activity,
    Supplied,
    OnDisk,
}

impl Tab {
    fn switch(self, forward: bool) -> Self {
        match (self, forward) {
            (Self::Activity, true) | (Self::OnDisk, false) => Self::Supplied,
            (Self::Supplied, true) | (Self::Activity, false) => Self::OnDisk,
            (Self::OnDisk, true) | (Self::Supplied, false) => Self::Activity,
        }
    }
}

#[derive(Debug)]
pub(crate) struct MemoryPanel {
    pub(crate) selection: Selection,
    pub(crate) workspace: PathBuf,
    // Keep the exact order and document versions the user opened, even when
    // another Agent supplies evidence or a new request starts in the meantime.
    pub(crate) snapshot: Arc<MemorySnapshot>,
    pub(crate) tab: Tab,
    pub(crate) ticket: u64,
    pub(crate) documents: Option<Result<Vec<MemoryDocument>, String>>,
    pub(crate) changed: bool,
    pub(crate) selected: usize,
    pub(crate) rows: (Rect, usize),
    pub(crate) top: usize,
    pub(crate) page: usize,
    pub(crate) view: View,
    // Keep the exact text and cursor while reviewing or retrying a read.
    pub(crate) editor: Editor,
    // Only an editor opens its confirmation with the same key that saves it.
    pub(crate) wait_for_enter_release: bool,
    // True only after drawing a valid preview for this action.
    pub(crate) review_shown: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Item<'a> {
    Document(Tab, &'a MemoryDocument, Option<&'a MemoryEntry>),
    Update(&'a MemoryUpdate),
}

fn document_rows(document: &MemoryDocument) -> usize {
    // A free-form Markdown document can have content without editable list items.
    document
        .entries
        .len()
        .max(usize::from(!document.content.is_empty()))
}

pub(crate) fn supplied_count(memory: &MemorySnapshot) -> usize {
    memory.supplied.iter().map(document_rows).sum()
}

// Replay needs the same banner metadata without the notes or their evidence.
#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "ui-lab", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct MemoryBanner {
    pub(crate) count: usize,
    pub(crate) latest: Option<ChangeLabel>,
}

impl From<&MemorySnapshot> for MemoryBanner {
    fn from(memory: &MemorySnapshot) -> Self {
        Self {
            count: supplied_count(memory),
            latest: memory.updates.last().map(ChangeLabel::from),
        }
    }
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(feature = "ui-lab", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct ChangeLabel {
    pub(crate) status: MemoryStatus,
    pub(crate) scope: MemoryScope,
    pub(crate) had_before: bool,
    pub(crate) has_after: bool,
}

impl From<&MemoryUpdate> for ChangeLabel {
    fn from(update: &MemoryUpdate) -> Self {
        let edit = &update.change.edit;
        Self {
            status: update.status,
            scope: edit.scope,
            had_before: edit.before.is_some(),
            has_after: edit.after.is_some(),
        }
    }
}

pub(crate) fn mode_label(value: MemoryMode) -> &'static str {
    match value {
        MemoryMode::Auto => ui().memory_auto(),
        MemoryMode::Suggest => ui().memory_suggest(),
        MemoryMode::Off => ui().memory_off(),
    }
}

pub(crate) fn action_label(action: &MemoryAction) -> &'static str {
    match action {
        MemoryAction::SetMode { .. } => ui().memory_mode(),
        MemoryAction::Accept { .. } => ui().memory_accept(),
        MemoryAction::Reject { .. } => ui().memory_reject(),
        MemoryAction::Undo { .. } => ui().memory_undo(),
        MemoryAction::Edit { before: None, .. } => ui().memory_add(),
        MemoryAction::Edit { after: None, .. } => ui().memory_forget(),
        MemoryAction::Edit { .. } => ui().memory_correct(),
    }
}

impl MemoryPanel {
    pub(crate) fn documents_failed(&self) -> bool {
        matches!(self.documents, Some(Err(_)))
    }

    pub(crate) fn documents_loaded(&mut self, result: Result<Vec<MemoryDocument>, String>) {
        self.review_shown = false;
        if result.is_err()
            && matches!(
                self.view,
                View::Confirm(MemoryAction::Edit { after: Some(_), .. })
            )
        {
            self.back();
        }
        self.documents = Some(result);
    }

    pub(crate) fn reviewing(&self) -> bool {
        matches!(self.view, View::Confirm(_) | View::Mode(_))
    }

    pub(crate) fn expired_review(&self) -> bool {
        matches!(self.view, View::Confirm(MemoryAction::Accept { .. }))
            && matches!(self.item(self.selected), Some(Item::Update(update)) if self.expired(update))
    }

    pub(super) fn hit(&self, point: Position) -> Option<usize> {
        let (area, start) = self.rows;
        (matches!(self.view, View::Browse) && area.contains(point))
            .then(|| start + usize::from(point.y - area.y))
    }

    pub(crate) fn count(&self) -> usize {
        match self.tab {
            Tab::Activity => self.snapshot.updates.len(),
            Tab::Supplied => supplied_count(&self.snapshot),
            Tab::OnDisk => self.on_disk().iter().map(document_rows).sum(),
        }
    }

    fn on_disk(&self) -> &[MemoryDocument] {
        match &self.documents {
            Some(Ok(docs)) => docs,
            _ => &[],
        }
    }

    pub(crate) fn expired(&self, update: &MemoryUpdate) -> bool {
        update.status == MemoryStatus::Suggested
            && self.on_disk().iter().any(|document| {
                document.scope == update.change.edit.scope && document.version != update.version
            })
    }

    pub(crate) fn item(&self, mut index: usize) -> Option<Item<'_>> {
        let documents = match self.tab {
            Tab::Activity => {
                return self
                    .snapshot
                    .updates
                    .iter()
                    .rev()
                    .nth(index)
                    .map(Item::Update);
            }
            Tab::Supplied => &self.snapshot.supplied[..],
            Tab::OnDisk => self.on_disk(),
        };
        for document in documents {
            let count = document_rows(document);
            if index < count {
                return Some(Item::Document(
                    self.tab,
                    document,
                    document.entries.get(index),
                ));
            }
            index -= count;
        }
        None
    }

    pub(crate) fn scroll(&mut self, amount: isize) {
        self.top = self.top.saturating_add_signed(amount);
    }

    pub(crate) fn paste(&mut self, text: &str) {
        if matches!(self.view, View::Edit { .. }) {
            self.editor.insert(&text.replace(['\r', '\n'], " "));
        }
    }

    pub(crate) fn back(&mut self) -> bool {
        if matches!(self.view, View::Browse) {
            return false;
        }
        self.top = 0;
        self.review_shown = false;
        self.wait_for_enter_release = false;
        self.view = match &self.view {
            View::Confirm(MemoryAction::Edit {
                before,
                after: Some(_),
                ..
            }) => View::Edit {
                new: before.is_none(),
            },
            _ => View::Browse,
        };
        true
    }

    fn input(&mut self, key: KeyEvent, width: usize) -> Option<MemoryAction> {
        let enter = Shortcut::ENTER.matches(key) && key.kind == KeyEventKind::Press;
        if enter && self.reviewing() && !self.review_shown {
            return None;
        }
        if Shortcut::PAGE_UP.matches(key) || Shortcut::PAGE_DOWN.matches(key) {
            let page = self.page.max(1) as isize;
            self.scroll(if Shortcut::PAGE_UP.matches(key) {
                -page
            } else {
                page
            });
            return None;
        }
        match &mut self.view {
            View::Confirm(action) => {
                if self.wait_for_enter_release {
                    // A held Enter can keep producing Press events across frames.
                    // On terminals without release events, arm only after review.
                    if self.review_shown
                        && Shortcut::TAB.matches(key)
                        && key.kind == KeyEventKind::Press
                    {
                        self.wait_for_enter_release = false;
                    }
                    return None;
                }
                return enter.then(|| action.clone());
            }
            View::Document => {
                if let Some(amount) = Shortcut::list_offset(key) {
                    self.scroll(amount);
                }
            }
            View::Mode(index) => {
                if let Some(amount) = Shortcut::list_offset(key) {
                    *index = index.saturating_add_signed(amount).min(MODES.len() - 1);
                } else if enter {
                    return Some(MemoryAction::SetMode {
                        workspace: self.workspace.clone(),
                        mode: MODES[*index],
                    });
                }
            }
            View::Edit { new } => {
                if !enter {
                    super::edit(&mut self.editor, key, width, false);
                    return None;
                }
                let after = self.editor.text().trim().to_owned();
                if after.is_empty() || matches!(self.documents, Some(Err(_))) {
                    return None;
                }
                let action = if *new {
                    MemoryAction::Edit {
                        workspace: self.workspace.clone(),
                        scope: MemoryScope::Project,
                        version: String::new(),
                        before: None,
                        after: Some(after),
                    }
                } else {
                    let Item::Document(Tab::OnDisk, document, Some(entry)) =
                        self.item(self.selected)?
                    else {
                        return None;
                    };
                    if after == entry.text {
                        return None;
                    }
                    self.edit_entry(document, entry, Some(after))
                };
                self.view = View::Confirm(action);
                self.wait_for_enter_release = true;
                self.top = 0;
                self.review_shown = false;
            }
            View::Browse => {
                if let Some(offset) = Shortcut::tab_offset(key).or(match key.code {
                    KeyCode::Left => Some(-1),
                    KeyCode::Right => Some(1),
                    _ => None,
                }) {
                    self.tab = self.tab.switch(offset > 0);
                    self.selected = 0;
                } else if let Some(amount) = Shortcut::list_offset(key) {
                    self.selected = self
                        .selected
                        .saturating_add_signed(amount)
                        .min(self.count().saturating_sub(1));
                } else if let KeyCode::Char(code) = key.code
                    && key.kind == KeyEventKind::Press
                    && super::is_text(key)
                {
                    self.choose(code.to_ascii_lowercase());
                } else {
                    return None;
                }
                self.top = 0;
            }
        }
        None
    }

    fn choose(&mut self, key: char) {
        self.view = match (key, self.item(self.selected)) {
            // Both actions target the workspace pinned when the panel opened. They
            // need no document contents, so accept the next key immediately.
            ('m', _) if !self.documents_failed() => View::Mode(
                MODES
                    .iter()
                    .position(|mode| *mode == self.snapshot.mode)
                    .unwrap_or(0),
            ),
            ('n', _) if !self.documents_failed() => {
                self.editor = Editor::default();
                View::Edit { new: true }
            }
            ('v', Some(Item::Document(Tab::Supplied, ..))) => View::Document,
            ('e', Some(Item::Document(Tab::OnDisk, _, Some(entry)))) => {
                let text = entry.text.clone();
                self.editor.set_text(text);
                View::Edit { new: false }
            }
            ('f', Some(Item::Document(Tab::OnDisk, document, Some(entry)))) => {
                View::Confirm(self.edit_entry(document, entry, None))
            }
            (_, Some(Item::Update(update))) => {
                let id = update.id.clone();
                View::Confirm(match (key, update.status) {
                    ('a', MemoryStatus::Suggested) if !self.expired(update) => {
                        MemoryAction::Accept { id }
                    }
                    ('d', MemoryStatus::Suggested) => MemoryAction::Reject { id },
                    ('u', MemoryStatus::Saved) => MemoryAction::Undo { id },
                    _ => return,
                })
            }
            _ => return,
        };
        self.review_shown = false;
    }

    fn edit_entry(
        &self,
        document: &MemoryDocument,
        entry: &MemoryEntry,
        after: Option<String>,
    ) -> MemoryAction {
        MemoryAction::Edit {
            workspace: self.workspace.clone(),
            scope: document.scope,
            version: document.version.clone(),
            before: Some(entry.text.clone()),
            after,
        }
    }
}

fn memory_workspace(snapshot: &kuku_client::Snapshot) -> &Path {
    snapshot
        .agent
        .config
        .workspace
        .as_deref()
        .unwrap_or(&snapshot.workspace)
}

impl App {
    pub(crate) fn open_memory(&mut self) {
        if !self.require_service() {
            return;
        }
        let Some(snapshot) = &self.pane().snapshot else {
            self.confirmation(ui().memory_open());
            return;
        };
        let memory = Arc::clone(&snapshot.agent.memory);
        let workspace = memory_workspace(snapshot).to_owned();
        let tab = match &self.modal {
            Some(Modal::Memory(panel)) if !panel.changed => panel.tab,
            _ if memory.updates.is_empty() => Tab::Supplied,
            _ => Tab::Activity,
        };
        let ticket = self.modal_id();
        let selection = self.selection();
        self.effects
            .push(Job::MemoryDocuments(selection.clone(), ticket));
        self.modal = Some(Modal::Memory(Box::new(MemoryPanel {
            selection,
            workspace,
            ticket,
            documents: None,
            tab,
            changed: false,
            snapshot: memory,
            selected: 0,
            rows: (Rect::ZERO, 0),
            top: 0,
            page: 1,
            view: View::Browse,
            editor: Editor::default(),
            wait_for_enter_release: false,
            review_shown: false,
        })));
    }

    pub(crate) fn refresh_memory_view(&mut self) {
        let Some(Modal::Memory(panel)) = &mut self.modal else {
            return;
        };
        let Some(snapshot) = self.panes[&self.active].snapshot.as_ref() else {
            return;
        };
        if panel.workspace != memory_workspace(snapshot) {
            panel.changed = true;
            return;
        }
        let memory = &snapshot.agent.memory;
        if panel.tab != Tab::OnDisk && panel.count() == 0 && matches!(panel.view, View::Browse) {
            if panel.snapshot.updates.is_empty() && !memory.updates.is_empty() {
                panel.tab = Tab::Activity;
            }
            panel.snapshot = Arc::clone(memory);
        } else {
            panel.changed = &panel.snapshot != memory;
        }
    }

    pub(super) fn memory_key(&mut self, key: KeyEvent) {
        let Some(Modal::Memory(panel)) = &mut self.modal else {
            return;
        };
        let reload = matches!(key.code, KeyCode::Char('r' | 'R'))
            && super::is_text(key)
            && key.kind == KeyEventKind::Press;
        if reload && matches!(panel.view, View::Browse) {
            self.open_memory();
            return;
        }
        let retry = match panel.view {
            View::Edit { .. } => {
                Shortcut::RECONNECT.matches(key) && key.kind == KeyEventKind::Press
            }
            View::Mode(_) | View::Confirm(_) => reload,
            _ => false,
        };
        if panel.documents_failed() && retry {
            let selection = panel.selection.clone();
            if selection != self.selection() || !self.require_service() {
                return;
            }
            let ticket = self.modal_id();
            if let Some(Modal::Memory(panel)) = &mut self.modal {
                panel.ticket = ticket;
                panel.documents = None;
                panel.review_shown = false;
                self.effects.push(Job::MemoryDocuments(selection, ticket));
            }
            return;
        }
        let Some(action) = panel.input(key, self.modal_editor_width) else {
            return;
        };
        // A peer may have acted while this review was open. Keep unrelated
        // updates from moving the selection, but never submit a retired choice.
        if panel.changed
            && let Some(current) = &self.panes[&self.active].snapshot
        {
            let latest = &current.agent.memory;
            let stale = match &action {
                MemoryAction::SetMode { .. } => latest.mode != panel.snapshot.mode,
                MemoryAction::Edit { .. } => false,
                _ => !matches!(panel.item(panel.selected), Some(Item::Update(update))
                    if latest.updates.contains(update)),
            };
            if stale {
                panel.back();
                return;
            }
        }
        let selection = panel.selection.clone();
        let workspace = panel.workspace.clone();
        if selection != self.selection()
            || self.pane().request_state_unconfirmed()
            || self
                .pane()
                .snapshot
                .as_deref()
                .is_none_or(|snapshot| memory_workspace(snapshot) != workspace)
        {
            self.problem(ui().memory_changed());
            return;
        }
        if self.pending.values().any(|item| {
            item.command.target == selection.target
                && matches!(item.command.action, Action::Memory { .. })
                && !matches!(item.stage, PendingStage::Rejected(_))
        }) {
            self.problem(ui().memory_pending());
            return;
        }
        if !self.require_service() {
            return;
        }
        self.close_picker();
        self.wait_for_enter_release = true;
        self.issue(self.active.clone(), Action::Memory { action });
    }
}
