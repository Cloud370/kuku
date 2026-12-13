use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use kuku_client::{
    Action, MemoryAction, MemoryDocument, MemoryEntry, MemoryMode, MemoryScope, MemorySnapshot,
    MemoryStatus, MemoryUpdate,
};
use ratatui::layout::{Position, Rect};

use crate::app::{App, Modal, PendingStage};
use crate::editor::Editor;
use crate::jobs::Selection;
use crate::keys::Shortcut;

pub(crate) const MODES: [MemoryMode; 3] = [MemoryMode::Auto, MemoryMode::Suggest, MemoryMode::Off];

#[derive(Debug)]
pub(crate) enum View {
    Browse,
    Edit { new: bool, editor: Box<Editor> },
    Mode(usize),
    Confirm(MemoryAction),
    Document,
}

#[derive(Debug)]
pub(crate) struct MemoryPanel {
    pub(crate) selection: Selection,
    // Keep the exact order and document versions the user opened, even when
    // another Agent supplies evidence or a new request starts in the meantime.
    pub(crate) snapshot: Arc<MemorySnapshot>,
    pub(crate) activity: bool,
    pub(crate) changed: bool,
    pub(crate) selected: usize,
    pub(crate) rows: (Rect, usize),
    pub(crate) top: usize,
    pub(crate) page: usize,
    pub(crate) view: View,
}

#[derive(Clone, Copy)]
pub(crate) enum Item<'a> {
    Supplied(&'a MemoryDocument, Option<&'a MemoryEntry>),
    Update(&'a MemoryUpdate),
}

pub(crate) fn supplied_count(memory: &MemorySnapshot) -> usize {
    memory
        .supplied
        .iter()
        .map(|document| document.entries.len().max(1))
        .sum()
}

pub(crate) fn mode_label(value: MemoryMode) -> &'static str {
    match value {
        MemoryMode::Auto => "Auto-save",
        MemoryMode::Suggest => "Suggest only",
        MemoryMode::Off => "Learning off",
    }
}

pub(crate) fn action_label(action: &MemoryAction) -> &'static str {
    match action {
        MemoryAction::SetMode { .. } => "Change project memory settings",
        MemoryAction::Accept { .. } => "Save suggestion",
        MemoryAction::Reject { .. } => "Reject suggestion",
        MemoryAction::Undo { .. } => "Undo saved change",
        MemoryAction::Retry { .. } => "Retry memory update",
        MemoryAction::Edit { before: None, .. } => "Add project memory",
        MemoryAction::Edit { after: None, .. } => "Forget memory",
        MemoryAction::Edit { .. } => "Correct memory",
    }
}

impl MemoryPanel {
    pub(super) fn hit(&self, point: Position) -> Option<usize> {
        let (area, start) = self.rows;
        (matches!(self.view, View::Browse) && area.contains(point))
            .then(|| start + usize::from(point.y - area.y))
    }

    pub(crate) fn count(&self) -> usize {
        if self.activity {
            self.snapshot.updates.len()
        } else {
            supplied_count(&self.snapshot)
        }
    }

    pub(crate) fn item(&self, mut index: usize) -> Option<Item<'_>> {
        if self.activity {
            return self
                .snapshot
                .updates
                .iter()
                .rev()
                .nth(index)
                .map(Item::Update);
        }
        for document in &self.snapshot.supplied {
            let count = document.entries.len().max(1);
            if index < count {
                return Some(Item::Supplied(document, document.entries.get(index)));
            }
            index -= count;
        }
        None
    }

    pub(crate) fn scroll(&mut self, amount: isize) {
        self.top = self.top.saturating_add_signed(amount);
    }

    pub(crate) fn paste(&mut self, text: &str) {
        if let View::Edit { editor, .. } = &mut self.view {
            editor.insert(&text.replace(['\r', '\n'], " "));
        }
    }

    pub(crate) fn back(&mut self) -> bool {
        if matches!(self.view, View::Browse) {
            return false;
        }
        self.top = 0;
        self.view = match &self.view {
            View::Confirm(MemoryAction::Edit {
                before,
                after: Some(text),
                ..
            }) => {
                let mut editor = Box::<Editor>::default();
                editor.set_text(text.clone());
                View::Edit {
                    new: before.is_none(),
                    editor,
                }
            }
            _ => View::Browse,
        };
        true
    }

    fn input(&mut self, key: KeyEvent, width: usize) -> Option<MemoryAction> {
        let enter = Shortcut::ENTER.matches(key) && key.kind == KeyEventKind::Press;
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
            View::Confirm(action) => return enter.then(|| action.clone()),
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
                        mode: MODES[*index],
                    });
                }
            }
            View::Edit { new, editor } => {
                if !enter {
                    super::edit(editor, key, width, false);
                    return None;
                }
                let after = editor.text().trim().to_owned();
                if after.is_empty() {
                    return None;
                }
                let action = if *new {
                    MemoryAction::Edit {
                        scope: MemoryScope::Project,
                        version: String::new(),
                        before: None,
                        after: Some(after),
                    }
                } else {
                    let Item::Supplied(document, Some(entry)) = self.item(self.selected)? else {
                        return None;
                    };
                    if after == entry.text {
                        return None;
                    }
                    edit_entry(document, entry, Some(after))
                };
                self.view = View::Confirm(action);
                self.top = 0;
            }
            View::Browse => {
                if Shortcut::tab_offset(key).is_some()
                    || matches!(key.code, KeyCode::Left | KeyCode::Right)
                {
                    self.activity = !self.activity;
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
            ('m', _) => View::Mode(
                MODES
                    .iter()
                    .position(|mode| *mode == self.snapshot.mode)
                    .unwrap_or(0),
            ),
            ('n', _) => View::Edit {
                new: true,
                editor: Box::default(),
            },
            ('v', Some(Item::Supplied(..))) => View::Document,
            ('e', Some(Item::Supplied(_, Some(entry)))) => {
                let mut editor = Box::<Editor>::default();
                editor.set_text(entry.text.clone());
                View::Edit { new: false, editor }
            }
            ('f', Some(Item::Supplied(document, Some(entry)))) => {
                View::Confirm(edit_entry(document, entry, None))
            }
            (_, Some(Item::Update(update))) => {
                let id = update.id.clone();
                View::Confirm(match (key, update.status) {
                    ('a', MemoryStatus::Suggested) => MemoryAction::Accept { id },
                    ('d', MemoryStatus::Suggested) => MemoryAction::Reject { id },
                    ('u', MemoryStatus::Saved) => MemoryAction::Undo { id },
                    ('r', MemoryStatus::Failed) => MemoryAction::Retry { id },
                    _ => return,
                })
            }
            _ => return,
        };
    }
}

fn edit_entry(
    document: &MemoryDocument,
    entry: &MemoryEntry,
    after: Option<String>,
) -> MemoryAction {
    MemoryAction::Edit {
        scope: document.scope,
        version: document.version.clone(),
        before: Some(entry.text.clone()),
        after,
    }
}

impl App {
    pub(crate) fn open_memory(&mut self) {
        if !self.require_service() {
            return;
        }
        let Some(snapshot) = &self.pane().snapshot else {
            self.confirmation("Open a conversation to review memory · F4");
            return;
        };
        let memory = Arc::clone(&snapshot.agent.memory);
        self.modal = Some(Modal::Memory(Box::new(MemoryPanel {
            selection: self.selection(),
            activity: !memory.updates.is_empty() || memory.learning && memory.supplied.is_empty(),
            changed: false,
            snapshot: memory,
            selected: 0,
            rows: (Rect::ZERO, 0),
            top: 0,
            page: 1,
            view: View::Browse,
        })));
    }

    pub(crate) fn refresh_memory_view(&mut self) {
        let Some(Modal::Memory(panel)) = &mut self.modal else {
            return;
        };
        let Some(snapshot) = self.panes[&self.active].snapshot.as_ref() else {
            return;
        };
        let memory = &snapshot.agent.memory;
        if panel.count() == 0 && matches!(panel.view, View::Browse) {
            panel.snapshot = Arc::clone(memory);
        } else {
            panel.changed = &panel.snapshot != memory;
        }
    }

    pub(super) fn memory_key(&mut self, key: KeyEvent) {
        let Some(Modal::Memory(panel)) = &mut self.modal else {
            return;
        };
        if Shortcut::MEMORY.matches(key) && matches!(panel.view, View::Browse) {
            self.open_memory();
            return;
        }
        let Some(action) = panel.input(key, self.modal_editor_width) else {
            return;
        };
        let selection = panel.selection.clone();
        self.close_picker();
        if selection != self.selection() || self.pane().request_state_unconfirmed() {
            self.problem("Memory view changed · F4 to review again");
            return;
        }
        if self.pending.values().any(|item| {
            item.command.target == selection.target
                && matches!(item.command.action, Action::Memory { .. })
                && !matches!(item.stage, PendingStage::Rejected(_))
        }) {
            self.problem("A memory change is still pending · check delivery recovery");
            return;
        }
        self.issue(self.active.clone(), Action::Memory { action });
    }
}
