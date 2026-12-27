//! Paint one layout twice. Comparisons never have a second transcript, clock or reducer.
use super::Replay;
use crate::i18n::ui;
use crate::theme::{ACCENT, Depth, MUTED, Palette, SIDEBAR, Theme, emphasis};
use crossterm::event::KeyCode;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::Line,
};

const DEPTHS: [(&str, Depth); 5] = [
    ("auto", Depth::Auto),
    ("rgb", Depth::Rgb),
    ("256", Depth::Indexed),
    ("16", Depth::Basic),
    ("mono", Depth::Mono),
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scheme {
    #[default]
    Sea,
    Graphite,
    Ink,
}

impl Scheme {
    fn label(self) -> &'static str {
        match self {
            Self::Sea => ui().lab_sea(),
            Self::Graphite => ui().lab_graphite(),
            Self::Ink => ui().lab_ink(),
        }
    }
}

#[derive(Default)]
pub(super) struct Colors {
    scheme: Scheme,
    pub light: bool,
    depth: usize,
    pub compare: bool,
    pub preview: Option<Palette>,
}

impl Colors {
    pub fn initial(style: u8) -> Self {
        let mut colors = Self::default();
        if style == super::layout::FOCUS_STYLE {
            colors.scheme = Scheme::Ink;
            colors.refresh();
        }
        colors
    }

    fn alternate(&self) -> Scheme {
        if self.scheme == Scheme::Ink {
            Scheme::Ink
        } else {
            Scheme::Graphite
        }
    }

    pub fn name(&self) -> &'static str {
        self.scheme.label()
    }
    pub fn depth_label(&self) -> &'static str {
        DEPTHS[self.depth].0
    }
    pub fn cycle(&mut self) {
        self.scheme = match self.scheme {
            Scheme::Sea => Scheme::Graphite,
            Scheme::Graphite => Scheme::Ink,
            Scheme::Ink => Scheme::Sea,
        };
        self.refresh();
    }
    pub fn switch_light(&mut self) {
        self.light = !self.light;
        self.refresh();
    }
    fn refresh(&mut self) {
        self.preview = Some(self.palette(self.scheme));
    }
    fn palette(&self, scheme: Scheme) -> Palette {
        let name = match scheme {
            Scheme::Sea => None,
            Scheme::Graphite => Some("graphite"),
            Scheme::Ink => Some("ink"),
        };
        Theme::sample(name, self.light, DEPTHS[self.depth].1)
            .resolve()
            .expect("valid comparison colors")
    }

    pub fn input(&mut self, key: KeyCode) -> bool {
        use KeyCode::*;
        match key {
            Char('p') => self.compare = !self.compare,
            Char('t') => self.switch_light(),
            Char('c') => self.cycle(),
            Char('d') => {
                self.depth = (self.depth + 1) % DEPTHS.len();
                self.refresh();
            }
            Char(c @ '1'..='2') if self.compare => {
                self.scheme = if c == '2' {
                    self.alternate()
                } else {
                    Scheme::Sea
                };
                self.refresh();
                self.compare = false;
            }
            Esc | Enter if self.compare => self.compare = false,
            _ => return false,
        }
        true
    }

    pub fn board(
        &self,
        frame: &mut Frame<'_>,
        replay: &mut Replay,
        buttons: &mut Vec<(Rect, KeyCode)>,
    ) {
        let area = frame.area();
        let [body, foot] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
        let [mut a, mut b] = if area.width >= 108 {
            let width = body.width.saturating_sub(1) / 2;
            let mut a = body;
            a.width = width;
            [
                a,
                Rect::new(body.right() - width, body.y, width, body.height),
            ]
        } else {
            let height = body.height.saturating_sub(1) / 2;
            let mut a = body;
            a.height = height;
            [
                a,
                Rect::new(body.x, body.bottom() - height, body.width, height),
            ]
        };
        let t = ui();
        let mode = if self.light {
            t.lab_light()
        } else {
            t.lab_dark()
        };
        frame.render_widget(
            Line::styled(
                format!(
                    "  T {mode}    D {}    ↑↓ {}    Esc {}",
                    self.depth_label(),
                    t.lab_scroll(),
                    t.lab_back()
                ),
                Style::new().fg(MUTED),
            ),
            foot,
        );
        if a.is_empty() {
            self.palette(Scheme::Sea).apply(frame.buffer_mut());
            return;
        }
        for tile in [&mut a, &mut b] {
            tile.y += 1;
            tile.height -= 1;
        }
        replay.host.render(frame, a);
        let mut sample = Buffer::empty(a);
        for y in a.y..a.bottom() {
            for x in a.x..a.right() {
                sample[(x, y)] = frame.buffer_mut()[(x, y)].clone();
            }
        }
        // The gutter and footer use the default colors. Resolve the content
        // separately so a terminal index is never read back as a logical slot.
        self.palette(Scheme::Sea).apply(frame.buffer_mut());
        for (i, tile) in [a, b].into_iter().enumerate() {
            let scheme = if i == 1 {
                self.alternate()
            } else {
                Scheme::Sea
            };
            let caption = Rect::new(tile.x, tile.y - 1, tile.width, 1);
            let name = scheme.label();
            let tick = if scheme == self.scheme { "  ✓" } else { "" };
            let mut heading = Buffer::empty(caption);
            heading.set_style(caption, Style::new().bg(SIDEBAR));
            heading.set_stringn(
                caption.x,
                caption.y,
                format!("  {}   {name}{tick}", i + 1),
                usize::from(caption.width),
                emphasis(ACCENT),
            );
            let palette = self.palette(scheme);
            palette.apply(&mut heading);
            frame.buffer_mut().merge(&heading);
            if i == 1 && !tile.is_empty() {
                sample.area = tile;
                palette.apply(&mut sample);
                frame.buffer_mut().merge(&sample);
            }
            buttons.push((
                Rect::new(tile.x, caption.y, tile.width, tile.height + 1),
                KeyCode::Char(if i == 1 { '2' } else { '1' }),
            ));
        }
    }
}
