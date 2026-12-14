use crate::app::{App, background_jobs::Control};
use crate::keys::Shortcut;
use crossterm::event::{Event, KeyCode, KeyEvent, MouseButton, MouseEventKind};
use ratatui::layout::Position;

impl Control {
    pub(crate) const BINDINGS: &[(Self, Shortcut)] = &[
        (Self::Close, Shortcut::ESCAPE),
        (Self::Expand, Shortcut::ENTER),
        (Self::Move(-1), Shortcut::UP),
        (Self::Move(1), Shortcut::DOWN),
        (Self::Search, Shortcut::plain(KeyCode::Char('/'), "/")),
        (Self::Scope, Shortcut::plain(KeyCode::Char('a'), "A")),
        (Self::Owner, Shortcut::plain(KeyCode::Char('g'), "G")),
        (Self::Cancel, Shortcut::plain(KeyCode::Char('x'), "X")),
        (Self::Review, Shortcut::plain(KeyCode::Char('v'), "V")),
        (Self::Details, Shortcut::plain(KeyCode::Char('d'), "D")),
        (Self::Refresh, Shortcut::REFRESH_OUTPUT),
        (Self::Output, Shortcut::plain(KeyCode::Char('o'), "O")),
        (Self::Page(false), Shortcut::plain(KeyCode::Left, "←")),
        (Self::Page(true), Shortcut::plain(KeyCode::Right, "→")),
        (Self::Tail, Shortcut::plain(KeyCode::End, "End")),
    ];

    pub(crate) fn key(self) -> &'static str {
        Self::BINDINGS
            .iter()
            .find_map(|(action, s)| (*action == self).then_some(s.label))
            .unwrap_or_default()
    }
}

impl App {
    pub(super) fn jobs_event(&mut self, event: &Event) {
        match event {
            Event::Resize(_, _) => {
                self.background.hits.clear();
                if let Some(c) = &mut self.background.confirm {
                    c.selected = false;
                }
            }
            Event::Paste(text) if self.background.searching => {
                self.background.query.extend(
                    text.chars()
                        .filter(|ch| !ch.is_control())
                        .take(128usize.saturating_sub(self.background.query.chars().count())),
                );
                self.filter_jobs();
            }
            Event::Mouse(mouse) => {
                let at = Position::new(mouse.column, mouse.row);
                let b = &self.background;
                if mouse.kind == MouseEventKind::Down(MouseButton::Left) {
                    if let Some((_, action)) = b.hits.iter().find(|(area, _)| area.contains(at)) {
                        if b.confirm.is_none() || matches!(action, Control::Confirm(_)) {
                            self.job_control(*action);
                        }
                    } else if b.confirm.is_none() && self.composer_area.contains(at) {
                        self.job_control(Control::Close);
                    }
                } else if b.confirm.is_none() && b.area.contains(at) {
                    match mouse.kind {
                        MouseEventKind::ScrollUp => self.job_control(Control::Scroll(-3)),
                        MouseEventKind::ScrollDown => self.job_control(Control::Scroll(3)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn jobs_key(&mut self, key: KeyEvent) {
        if !Shortcut::accepts_event(key) {
            return;
        }
        if self.background.confirm.is_some() {
            match key.code {
                KeyCode::Right | KeyCode::Down => self.job_control(Control::Confirm(true)),
                KeyCode::Left | KeyCode::Up => self.job_control(Control::Confirm(false)),
                KeyCode::Esc => self.background.confirm = None,
                _ if Shortcut::ENTER.matches(key) => self.confirm_job_action(),
                _ if Shortcut::CLEAR.matches(key) => self.background.confirm = None,
                _ => {}
            }
            return;
        }
        if self.background.searching {
            match key.code {
                KeyCode::Enter => {
                    self.background.searching = false;
                    return;
                }
                KeyCode::Esc => {
                    self.background.searching = false;
                    self.background.query.clear();
                }
                KeyCode::Char(ch) if super::is_text(key) && self.background.query.len() < 256 => {
                    self.background.query.push(ch)
                }
                KeyCode::Backspace => {
                    self.background.query.pop();
                }
                _ => return,
            }
            self.filter_jobs();
            return;
        }
        if Shortcut::PAGE_UP.matches(key) || Shortcut::PAGE_DOWN.matches(key) {
            let n = self.background.height.saturating_sub(1).max(1) as isize;
            self.job_control(Control::Scroll(if Shortcut::PAGE_UP.matches(key) {
                -n
            } else {
                n
            }));
        } else if Shortcut::CLEAR.matches(key) || Shortcut::JOBS.matches(key) {
            self.job_control(Control::Close);
        } else if let Some((action, _)) = Control::BINDINGS.iter().find(|(_, s)| s.matches(key)) {
            self.job_control(*action);
        }
    }
}
