//! Shared visual styles for the terminal workspace.
mod frame;
mod palette;
pub(crate) use frame::CardFrame;
pub(crate) use palette::*;

use crate::i18n::ui;
use ratatui::layout::Rect;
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

pub(crate) fn composer_surface(subagent: bool) -> Style {
    surface().bg(if subagent { SUBAGENT_SURFACE } else { INPUT })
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

pub(crate) fn session_area(outer: Rect) -> Rect {
    let gutter = horizontal_gutter(outer.width);
    Rect::new(
        outer.x + gutter,
        outer.y,
        outer.width.saturating_sub(2 * gutter),
        outer.height,
    )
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
    compact_padding(horizontal_gutter(area.width).max(1), area.height >= 26)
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
    Field,
    Type,
    Value,
    Success,
    Warning,
    Error,
}

impl TranscriptTone {
    pub(crate) fn color(self) -> Color {
        match self {
            Self::Text => SURFACE_TEXT,
            Self::Label => MUTED,
            Self::Field => CODE_NAME,
            Self::Type => MODEL,
            Self::Value => USAGE,
            Self::Success => SUCCESS,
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
        Span::styled(count.to_string(), TranscriptTone::Value.emphasized()),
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
    Style::new().fg(color)
}

pub(crate) fn code_surface() -> Style {
    Style::new().fg(CODE_TEXT).bg(CODE_BACKGROUND)
}
