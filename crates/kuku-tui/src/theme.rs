//! Shared visual styles for the terminal workspace.
mod frame;
mod palette;
pub(crate) use frame::CardFrame;
pub(crate) use palette::*;

use crate::i18n::ui;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Padding;

pub(crate) const KUKU_MARK: &str = "⢎⡱";

pub(crate) fn emphasis(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

pub(crate) fn surface() -> Style {
    Style::default().fg(SURFACE_TEXT).bg(INPUT)
}

pub(crate) fn selection() -> Style {
    Style::default().add_modifier(Modifier::REVERSED)
}

pub(crate) const TRANSCRIPT_INDENT: u16 = 2;
pub(crate) const MIN_TRANSCRIPT_INDENT_WIDTH: usize = 12;

pub(crate) const MAX_DRAFT_ROWS: usize = 4;

pub(crate) fn panel() -> Style {
    Style::new().fg(SURFACE_TEXT).bg(PANEL)
}

pub(crate) fn focused_row() -> Style {
    panel().bg(FOCUS)
}

pub(crate) fn horizontal_gutter(width: u16) -> u16 {
    match width {
        0..=23 => 0,
        24..=71 => 1,
        72..=109 => 2,
        _ => 3,
    }
}

pub(crate) fn padded_area(outer: Rect) -> Rect {
    outer.inner(Margin::new(horizontal_gutter(outer.width), 0))
}

pub(crate) fn session_area(outer: Rect) -> Rect {
    // Keep up to 110 text columns inside the transcript guides.
    let area = padded_area(outer);
    let width = area.width.min(110 + 2 * TRANSCRIPT_INDENT);
    Rect {
        x: area.x + (area.width - width) / 2,
        width,
        ..area
    }
}

pub(crate) fn card_padding(width: usize) -> Padding {
    let sides = match width {
        0..=11 => 0,
        12..=31 => 1,
        32..=79 => 2,
        _ => 3,
    };
    compact_padding(sides, width >= 24)
}

pub(crate) fn composer_padding(area: Rect) -> Padding {
    if area.width < 4 {
        return Padding::ZERO;
    }
    // Leave space for the picker cursor and its gap beside the shared text column.
    compact_padding(if area.width >= 44 { 3 } else { 1 }, area.height >= 26)
}

pub(crate) fn panel_padding(area: Rect) -> Padding {
    let sides = if area.width >= 60 {
        3
    } else {
        u16::from(area.width >= 22)
    };
    compact_padding(sides, area.height >= 14)
}

pub(crate) fn compact_padding(sides: u16, vertical: bool) -> Padding {
    let sides = (2 * sides + 1) / 3;
    let vertical = u16::from(vertical);
    Padding::new(sides, sides, vertical, vertical)
}

pub(crate) const ACTIVITY_EXCERPT_CELLS: usize = 66;

#[derive(Clone, Copy)]
pub(crate) enum TranscriptTone {
    Text,
    Label,
    Value,
    Warning,
    Error,
}

impl TranscriptTone {
    pub(crate) fn color(self) -> Color {
        match self {
            Self::Text => SURFACE_TEXT,
            Self::Label => MUTED,
            Self::Value => USAGE,
            Self::Warning => WARNING,
            Self::Error => ERROR,
        }
    }

    pub(crate) fn style(self) -> Style {
        Style::new().fg(self.color())
    }

    pub(crate) fn emphasized(self) -> Style {
        self.style().add_modifier(Modifier::BOLD)
    }
}

fn line_count(count: usize) -> Line<'static> {
    Line::from(vec![
        Span::styled(count.to_string(), TranscriptTone::Label.style()),
        Span::styled(
            format!(
                " {}",
                if count == 1 {
                    ui().shell_line()
                } else {
                    ui().shell_lines()
                }
            ),
            TranscriptTone::Label.style(),
        ),
    ])
}

pub(crate) fn append_line_count(title: &mut Line<'static>, width: usize, count: usize) {
    let count = line_count(count);
    let separator = if title.width() == 0 { "" } else { " · " };
    let separator = Span::styled(separator, TranscriptTone::Label.style());
    if title.width() + separator.width() + count.width() <= width {
        title.push_span(separator);
        title.extend(count.spans);
    }
}

pub(crate) fn transcript_background() -> Style {
    Style::new().bg(SURFACE)
}

pub(crate) fn tool_operation_color(name: &str) -> Color {
    match name {
        "write_file" | "edit_file" | "save_value" | "create_output" | "append_output"
        | "finish_output" => EDIT,
        "remove_file" => ERROR,
        "run_js" | "run_command" => EXECUTE,
        _ => READ,
    }
}

pub(crate) fn tool_status(color: Color) -> Style {
    match color {
        ERROR | WARNING => Style::new().fg(color),
        _ => TranscriptTone::Label.style(),
    }
}

pub(crate) fn code_surface() -> Style {
    Style::new().fg(CODE_TEXT).bg(CODE_BACKGROUND)
}
