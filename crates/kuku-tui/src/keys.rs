use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

#[derive(Debug, Clone, Copy)]
pub(crate) enum AgentDirection {
    Previous,
    Next,
}

impl AgentDirection {
    pub(crate) fn from_key(key: KeyEvent) -> Option<Self> {
        match (key.modifiers, key.code) {
            (KeyModifiers::ALT, KeyCode::Left) => Some(Self::Previous),
            (KeyModifiers::ALT, KeyCode::Right) => Some(Self::Next),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shortcut {
    code: KeyCode,
    modifiers: KeyModifiers,
    pub(crate) label: &'static str,
}

impl Shortcut {
    pub(crate) const ACTIONS: Self = Self::control('p', "Ctrl+P");
    pub(crate) const ACTIONS_ALIAS: Self = Self::plain(KeyCode::F(1), "F1");
    pub(crate) const REPLY: Self = Self::plain(KeyCode::F(2), "F2");
    pub(crate) const QUESTIONS: Self = Self::new(KeyCode::F(2), KeyModifiers::SHIFT, "Shift+F2");
    pub(crate) const PERMISSIONS: Self = Self::plain(KeyCode::F(3), "F3");
    pub(crate) const SIDEBAR: Self = Self::plain(KeyCode::F(6), "F6");
    pub(crate) const SPLIT: Self = Self::plain(KeyCode::F(7), "F7");
    pub(crate) const JOBS: Self = Self::plain(KeyCode::F(5), "F5");
    pub(crate) const MEMORY: Self = Self::plain(KeyCode::F(4), "F4");
    pub(crate) const ESCAPE: Self = Self::plain(KeyCode::Esc, "Esc");
    pub(crate) const ENTER: Self = Self::plain(KeyCode::Enter, "Enter");
    pub(crate) const TAB: Self = Self::plain(KeyCode::Tab, "Tab");
    pub(crate) const UP: Self = Self::plain(KeyCode::Up, "↑");
    pub(crate) const DOWN: Self = Self::plain(KeyCode::Down, "↓");
    pub(crate) const PREVIOUS_PROMPT: Self =
        Self::new(KeyCode::Up, KeyModifiers::CONTROL, "Ctrl+↑");
    pub(crate) const NEXT_PROMPT: Self = Self::new(KeyCode::Down, KeyModifiers::CONTROL, "Ctrl+↓");
    pub(crate) const PAGE_UP: Self = Self::plain(KeyCode::PageUp, "PgUp");
    pub(crate) const PAGE_DOWN: Self = Self::plain(KeyCode::PageDown, "PgDn");
    pub(crate) const REFRESH_OUTPUT: Self = Self::plain(KeyCode::Char('r'), "R");
    pub(crate) const NAME_OUTPUT: Self = Self::plain(KeyCode::Char('s'), "S");
    pub(crate) const NEW_LINE: Self = Self::new(KeyCode::Enter, KeyModifiers::SHIFT, "Shift+Enter");
    pub(crate) const CONTROL_NEW_LINE: Self = Self::control('j', "Ctrl+J");
    pub(crate) const NEXT_TURN: Self = Self::new(KeyCode::Enter, KeyModifiers::ALT, "Alt+Enter");
    pub(crate) const PASTE: Self = Self::control('v', "Ctrl+V");
    pub(crate) const PASTE_IMAGE_ALIAS: Self = Self::new(
        KeyCode::Char('v'),
        KeyModifiers::CONTROL.union(KeyModifiers::ALT),
        "Ctrl+Alt+V",
    );
    pub(crate) const CLEAR: Self = Self::control('c', "Ctrl+C");
    pub(crate) const RECONNECT: Self = Self::control('r', "Ctrl+R");
    pub(crate) const MODEL: Self = Self::control('l', "Ctrl+L");
    pub(crate) const MODEL_DEFAULT: Self =
        Self::new(KeyCode::Char('d'), KeyModifiers::ALT, "Alt+D");
    pub(crate) const MODEL_ADD: Self = Self::new(KeyCode::Char('a'), KeyModifiers::ALT, "Alt+A");
    pub(crate) const MODEL_REMOVE: Self = Self::new(KeyCode::Char('x'), KeyModifiers::ALT, "Alt+X");
    pub(crate) const MODEL_EDIT: Self = Self::new(KeyCode::Char('e'), KeyModifiers::ALT, "Alt+E");
    pub(crate) const CYCLE_THINKING: Self = Self::control('t', "Ctrl+T");
    pub(crate) const DETAILS: Self = Self::control('o', "Ctrl+O");
    pub(crate) const LATEST: Self = Self::new(KeyCode::End, KeyModifiers::CONTROL, "Ctrl+End");
    pub(crate) const READING_BACK: Self = Self::new(KeyCode::Up, KeyModifiers::ALT, "Alt+↑");

    pub(crate) const QUEUE: Self = Self::READING_BACK;

    pub(crate) fn accepts_event(key: KeyEvent) -> bool {
        match key.kind {
            KeyEventKind::Press => true,
            KeyEventKind::Release => false,
            KeyEventKind::Repeat => {
                !matches!(key.code, KeyCode::Esc | KeyCode::Enter) && !Self::CLEAR.matches(key)
            }
        }
    }

    pub(crate) fn tab_offset(key: KeyEvent) -> Option<isize> {
        match (key.code, key.modifiers) {
            (KeyCode::Tab, KeyModifiers::NONE) => Some(1),
            (KeyCode::Tab | KeyCode::BackTab, KeyModifiers::SHIFT)
            | (KeyCode::BackTab, KeyModifiers::NONE) => Some(-1),
            _ => None,
        }
    }

    pub(crate) fn list_offset(key: KeyEvent) -> Option<isize> {
        if Self::UP.matches(key) {
            Some(-1)
        } else if Self::DOWN.matches(key) {
            Some(1)
        } else {
            Self::tab_offset(key)
        }
    }

    pub(crate) fn clipboard_paste(key: KeyEvent) -> bool {
        Self::PASTE.matches(key)
            || Self::PASTE_IMAGE_ALIAS.matches(key)
            || (matches!(key.code, KeyCode::Char('v' | 'V'))
                && key.modifiers == KeyModifiers::CONTROL.union(KeyModifiers::SHIFT))
    }

    pub(crate) fn event(self) -> KeyEvent {
        KeyEvent::new(self.code, self.modifiers)
    }

    pub(crate) fn matches(self, key: KeyEvent) -> bool {
        key.code == self.code && key.modifiers == self.modifiers
    }

    pub(crate) const fn plain(code: KeyCode, label: &'static str) -> Self {
        Self::new(code, KeyModifiers::NONE, label)
    }

    const fn control(character: char, label: &'static str) -> Self {
        Self::new(KeyCode::Char(character), KeyModifiers::CONTROL, label)
    }

    const fn new(code: KeyCode, modifiers: KeyModifiers, label: &'static str) -> Self {
        Self {
            code,
            modifiers,
            label,
        }
    }
}
