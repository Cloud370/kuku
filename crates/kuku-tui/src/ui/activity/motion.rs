use ratatui::style::{Color, Style};
use ratatui::text::Span;

use crate::theme::{ACCENT, KUKU_MARK};

const ORBIT: [&str; 8] = ["⢌⡱", "⢆⡱", "⢎⡰", "⢎⡡", "⢎⡑", "⢎⠱", "⠎⡱", "⢊⡱"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Ring {
    glyph: &'static str,
    tone: Color,
}

impl Ring {
    pub(super) fn resting(tone: Color) -> Self {
        Self {
            glyph: KUKU_MARK,
            tone,
        }
    }

    pub(super) fn moving(step: u128) -> Self {
        Self {
            glyph: ORBIT[(step % ORBIT.len() as u128) as usize],
            tone: ACCENT,
        }
    }

    pub(super) fn phase(glyph: &'static str, tone: Color, step: Option<u128>) -> Self {
        let tone = if tone == ACCENT && step.is_some_and(|step| step % 8 >= 5) {
            crate::theme::MAIN_AGENT
        } else {
            tone
        };
        Self { glyph, tone }
    }

    pub(super) fn span(self, width: usize) -> Span<'static> {
        if width < 2 {
            return Span::styled(crate::text::shorten("·", width), Style::new().fg(self.tone));
        }
        Span::styled(format!("{:<2}", self.glyph), Style::new().fg(self.tone))
    }
}
