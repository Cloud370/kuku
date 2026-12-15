//! Replay owns only playback keys and the local draft. All workspace controls
//! use the same App and pending-effect boundary as individual component samples.
use super::{Replay, Viewer};
use crate::keys::{AgentDirection, Shortcut};
use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{buffer::Buffer, layout::Position};

impl Replay {
    pub(super) fn view(&self) -> &Viewer {
        &self.host.app.lab.as_ref().expect("offline workspace").view
    }

    pub(super) fn view_mut(&mut self) -> &mut Viewer {
        &mut self.host.app.lab.as_mut().expect("offline workspace").view
    }

    pub(super) fn editing(&self) -> bool {
        self.host
            .app
            .lab
            .as_ref()
            .is_some_and(|lab| lab.editing == Some(true))
    }

    pub(super) fn edit(&mut self, enabled: bool) {
        self.host
            .app
            .lab
            .as_mut()
            .expect("offline workspace")
            .editing = Some(enabled);
    }

    pub(super) fn return_to_main(&mut self) {
        if self.host.app.active != self.main {
            self.host.app.select(self.main.clone(), true, String::new());
            self.host.resolve();
        }
    }

    pub(super) fn transcript_key(&mut self, key: KeyCode) {
        let app = &mut self.host.app;
        let pane = app.panes.get_mut(&app.active).expect("active pane");
        let view = &mut app.lab.as_mut().expect("offline workspace").view;
        view.key(key, Some(&mut pane.transcript));
    }

    pub(super) fn workspace_input(&mut self, input: &Event, screen: &Buffer) -> bool {
        if self.host.app.modal.is_some() {
            self.host.input(input, screen);
            return true;
        }
        match input {
            Event::Mouse(m) => {
                if m.kind == MouseEventKind::Down(MouseButton::Left) {
                    let point = Position::new(m.column, m.row);
                    self.edit(self.host.app.composer_area.contains(point));
                }
                self.host.input(input, screen);
            }
            Event::Paste(text) => {
                self.edit(true);
                self.host
                    .app
                    .pane_mut()
                    .draft
                    .insert(&crate::text::terminal_text(text));
            }
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if Shortcut::DETAILS.matches(*k) {
                    self.transcript_key(KeyCode::Char('a'));
                } else if matches!(k.code, KeyCode::F(1..=7))
                    || AgentDirection::from_key(*k).is_some()
                    || Shortcut::ACTIONS.matches(*k)
                    || Shortcut::CYCLE_THINKING.matches(*k)
                {
                    self.host.input(input, screen);
                } else if self.editing() {
                    if k.code == KeyCode::Esc {
                        self.edit(false);
                    } else {
                        let width = self.host.app.editor_width;
                        let draft = &mut self.host.app.pane_mut().draft;
                        if k.code == KeyCode::Enter {
                            draft.insert("\n");
                        } else {
                            crate::interaction::edit(draft, *k, width, true);
                        }
                    }
                } else {
                    return false;
                }
            }
            _ => return false,
        }
        true
    }
}
