//! A local editor only. Playback never has a sender or a service connection.
use super::Replay;
use super::layout::{Viewer, column};
use crate::editor::Editor;
use crate::i18n::ui;
use crate::theme::{ACCENT, MAX_DRAFT_ROWS, MUTED, composer_padding, emphasis};
use crate::ui::{composer_block, render_editor_view};
use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::text::Line;

#[derive(Default)]
pub(super) struct Draft {
    editor: Editor,
    pub focused: bool,
    outer: Rect,
    text: Rect,
}

impl Draft {
    pub fn input(&mut self, event: &Event) -> bool {
        let width = usize::from(self.text.width.max(1));
        match event {
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let point = Position::new(m.column, m.row);
                self.focused = self.outer.contains(point);
                if self.focused {
                    self.editor.place_cursor(
                        width,
                        usize::from(point.x.saturating_sub(self.text.x)),
                        usize::from(point.y.saturating_sub(self.text.y)),
                    );
                }
                self.focused
            }
            Event::Paste(text) => {
                self.focused = true;
                self.editor.insert(&crate::text::terminal_text(text));
                true
            }
            Event::Key(k) if k.kind != KeyEventKind::Release && self.focused => {
                if k.code == KeyCode::Esc {
                    self.focused = false;
                } else if k.code == KeyCode::Enter {
                    self.editor.insert("\n");
                } else {
                    crate::interaction::edit(&mut self.editor, *k, width, true);
                }
                true
            }
            _ => false,
        }
    }
}

impl Replay {
    pub(super) fn draw_body(&mut self, frame: &mut Frame<'_>, area: Rect, view: &mut Viewer) {
        let draft = &mut self.draft;
        let mut col = column(area, view.style);
        if area.height < 5 || area.width < 10 {
            draft.outer = Rect::ZERO;
            draft.text = Rect::ZERO;
            view.draw(frame, area, &mut self.transcript);
            return;
        }
        let block = composer_block(col, if draft.focused { ACCENT } else { MUTED });
        let mark = if col.width >= 24 { 8 } else { 2 };
        let width = block.inner(col).width.saturating_sub(mark).max(1);
        let height = MAX_DRAFT_ROWS.min(usize::from(area.height / 3));
        let projection = draft.editor.project(usize::from(width), height);
        let padding = composer_padding(col);
        col.height = projection.lines.len() as u16 + padding.top + padding.bottom;
        col.y = area.bottom() - col.height;
        let gap = u16::from(area.height >= 16);
        view.draw(
            frame,
            Rect {
                height: area.height.saturating_sub(col.height + gap),
                ..area
            },
            &mut self.transcript,
        );
        draft.outer = col;
        let inside = block.inner(col);
        frame.render_widget(block, col);
        frame.render_widget(
            Line::styled(if mark == 8 { "@main" } else { "›" }, emphasis(ACCENT)),
            inside,
        );
        draft.text = Rect::new(inside.x + mark, inside.y, width, inside.height);
        let placeholder = draft.editor.text().is_empty().then(|| {
            if draft.focused {
                ui().lab_type()
            } else {
                ui().lab_draft()
            }
        });
        render_editor_view(frame, draft.text, projection, draft.focused, placeholder);
    }
}
