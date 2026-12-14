use crossterm::event::KeyEvent;
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use unicode_width::UnicodeWidthStr;

use crate::{
    i18n::ui,
    keys::Shortcut as Key,
    markup::wrap,
    theme::{ACCENT, MODEL, MUTED, SURFACE_TEXT, emphasis, panel_padding},
};

#[derive(Debug, Default)]
pub(crate) struct Guide {
    top: usize,
    page: usize,
    last: usize,
}

impl Guide {
    pub(crate) fn scroll(&mut self, amount: isize) {
        self.top = self.top.saturating_add_signed(amount).min(self.last);
    }

    pub(crate) fn key(&mut self, key: KeyEvent) {
        let page = self.page.saturating_sub(1).max(1) as isize;
        for (binding, delta) in [
            (Key::UP, -1),
            (Key::DOWN, 1),
            (Key::PAGE_UP, -page),
            (Key::PAGE_DOWN, page),
        ] {
            if binding.matches(key) {
                self.scroll(delta);
                break;
            }
        }
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, outer: Rect) -> Rect {
        let t = ui();
        let mut area = super::reading_area(outer, 100, 42);
        let pad = panel_padding(area);
        let width = usize::from(area.width.saturating_sub(pad.left + pad.right));
        let mut lines = contents(width);
        // Heading, heading gap, footer and vertical padding.
        let height = (lines.len() + 6) as u16;
        if height < area.height {
            area.y += (area.height - height) / 2;
            area.height = height;
        }
        let inner = super::reading_panel(frame, area, t.menu_help());
        let footer = u16::from(inner.height >= 3);
        let body = Rect {
            height: inner.height - footer,
            ..inner
        };
        self.page = usize::from(body.height);
        self.last = lines.len().saturating_sub(self.page);
        self.top = self.top.min(self.last);
        lines.truncate(self.top + self.page);
        frame.render_widget(Paragraph::new(lines.split_off(self.top)), body);
        if footer != 0 {
            let mut hint = Line::default();
            if self.last > 0 {
                hint.push_span(Span::styled(
                    if width >= 40 {
                        t.shell_scroll()
                    } else {
                        "↑↓"
                    },
                    Style::new().fg(MUTED),
                ));
                hint.push_span("   ");
            }
            for (key, action) in [
                (Key::ESCAPE.label, t.actions_close()),
                ("/", t.help_search()),
            ] {
                hint.push_span(Span::styled(key, emphasis(ACCENT)));
                if width >= 32 {
                    hint.push_span(Span::styled(format!(" {action}"), Style::new().fg(MUTED)));
                }
                hint.push_span("   ");
            }
            frame.render_widget(hint, Rect::new(inner.x, body.bottom(), inner.width, 1));
        }
        inner
    }
}

fn contents(width: usize) -> Vec<Line<'static>> {
    let t = ui();
    let groups = [
        (
            t.help_compose(),
            [
                (Key::ENTER.label, t.help_send()),
                (Key::NEW_LINE.label, t.help_newline()),
                (Key::NEXT_TURN.label, t.help_next()),
                (Key::PASTE.label, t.help_paste()),
                ("↑ / ↓", t.help_draft()),
                (Key::ESCAPE.label, t.help_escape()),
            ],
        ),
        (
            t.help_workspace(),
            [
                (Key::REPLY.label, t.help_review()),
                (Key::PERMISSIONS.label, t.help_permission()),
                (Key::MEMORY.label, t.help_memory()),
                (Key::JOBS.label, t.help_jobs()),
                (Key::SIDEBAR.label, t.help_sidebar()),
                (Key::SPLIT.label, t.help_split()),
            ],
        ),
        (
            t.help_navigate(),
            [
                (Key::QUEUE.label, t.help_queue()),
                ("Esc Esc", t.help_edit()),
                ("/messages", t.help_messages()),
                (Key::DETAILS.label, t.help_details()),
                (Key::LATEST.label, t.help_latest()),
                ("↑↓ / Tab", t.help_choose()),
            ],
        ),
        (
            t.help_agents(),
            [
                (Key::MODEL.label, t.help_model()),
                (Key::CYCLE_THINKING.label, t.shell_cycle()),
                ("Alt+←/→", t.help_switch()),
                (Key::QUESTIONS.label, t.help_questions()),
                ("/", t.help_search()),
                ("Ctrl+P / F1", t.help_open()),
            ],
        ),
    ];
    let columns = if width >= 80 { 2 } else { 1 };
    let column = if columns == 2 { (width - 4) / 2 } else { width };
    let mut lines = vec![];
    for pair in groups.chunks(columns) {
        if !lines.is_empty() {
            lines.push(Line::default());
        }
        let start = lines.len();
        for (index, (title, items)) in pair.iter().enumerate() {
            let mut rows = vec![Line::from(Span::styled(*title, emphasis(MODEL)))];
            let indent = if column >= 28 { 13 } else { 0 };
            for &(key, text) in items {
                let mut label = Line::from(Span::styled(key, emphasis(ACCENT)));
                if indent == 0 {
                    rows.push(label);
                    label = Line::default();
                }
                let description = Line::from(Span::styled(text, Style::new().fg(SURFACE_TEXT)));
                for part in wrap(vec![description], column.saturating_sub(indent).max(1)) {
                    label.push_span(" ".repeat(indent.saturating_sub(label.width())));
                    label.extend(part.spans);
                    rows.push(std::mem::take(&mut label));
                }
            }
            lines.resize_with(lines.len().max(start + rows.len()), Line::default);
            for (line, row) in lines[start..].iter_mut().zip(rows) {
                let offset = index * (column + 4);
                if offset > line.width() {
                    line.push_span(" ".repeat(offset - line.width()));
                }
                line.extend(row.spans);
            }
        }
    }
    lines.push(Line::default());
    let ask = if width >= t.help_question().width() {
        t.help_question()
    } else {
        t.help_ask()
    };
    let mut hint = Line::styled(ask, Style::new().fg(MUTED));
    if hint.width() + t.help_docs().width() + 4 <= width {
        hint.push_span(format!("    {}", t.help_docs()));
    } else {
        lines.push(hint);
        hint = Line::styled(" /  kuku-docs", Style::new().fg(MUTED));
    }
    lines.push(hint);
    lines
}
