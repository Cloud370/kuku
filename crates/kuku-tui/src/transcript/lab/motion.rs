//! One offline run_js recording. Animation ticks never advance the recording.
use super::Strip;
use crate::{
    i18n::ui,
    theme::{ACCENT, MUTED, SURFACE_TEXT},
};
use crossterm::event::KeyCode;
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Preset {
    Still,
    #[default]
    Pulse,
    Sweep,
    Steps,
}

impl Preset {
    pub fn from_key(key: KeyCode) -> Option<Self> {
        match key {
            KeyCode::Char('1') => Some(Self::Still),
            KeyCode::Char('2') => Some(Self::Pulse),
            KeyCode::Char('3') => Some(Self::Sweep),
            KeyCode::Char('4') => Some(Self::Steps),
            _ => None,
        }
    }

    pub fn draw(self, bar: &mut Strip<'_, '_>) {
        let t = ui();
        let wide = bar.space.width >= 78;
        if wide {
            bar.label(format!("  {}    ", t.lab_motion()), SURFACE_TEXT);
        }
        for (key, label) in [
            ('1', t.lab_motion_still()),
            ('2', t.lab_motion_pulse()),
            ('3', t.lab_motion_sweep()),
            ('4', t.lab_motion_steps()),
        ] {
            let text = if wide {
                format!("  {key}  {label}  ")
            } else {
                format!(" {label} ")
            };
            let key = KeyCode::Char(key);
            bar.button(key, text, Self::from_key(key) == Some(self));
        }
        if bar.space.width >= 28 {
            bar.label(format!("     {}", t.lab_motion_play()), MUTED);
        }
    }
}

pub(super) struct Preview {
    preset: Preset,
    pub playing: bool,
    pub sweep: Option<[Color; 32]>,
    pub wake: Option<Instant>,
    // This sample has one immutable script. Only wrapping changes on resize.
    pub script: Vec<Line<'static>>,
    script_width: usize,
    since: Instant,
    last: Instant,
    amount: f32,
}

impl Preview {
    pub fn new(preset: Preset) -> Self {
        let now = Instant::now();
        Self {
            preset,
            playing: false,
            sweep: None,
            wake: None,
            script: Vec::new(),
            script_width: 0,
            since: now,
            last: now,
            amount: 0.0,
        }
    }

    pub fn prepare(&mut self, source: &str, width: usize) {
        if !source.is_empty() && self.script_width != width {
            self.script = crate::markup::CodeLayout::Framed.script(
                source,
                width,
                super::super::MAX_VISUAL_ROWS,
            );
            self.script_width = width;
        }
    }

    /// Animate only the disclosure height. Reversing direction continues
    /// from the last visible fraction instead of jumping to an endpoint.
    pub fn sample(&mut self, now: Instant, open: bool, running: bool) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        let elapsed = now.duration_since(self.last).as_secs_f32();
        self.last = now;
        let (delta, frame_ms) = match self.preset {
            Preset::Still => (1.0, 0),
            Preset::Pulse if open => {
                // Show one frame immediately. Time spent idle before the click
                // must not skip the opening transition.
                let step = if self.amount == 0.0 { 0.016 } else { elapsed };
                (step / 0.096, 16)
            }
            Preset::Pulse => (elapsed.min(0.04) / 0.19, 32),
            Preset::Sweep => (elapsed.min(0.04) / 0.36, 32),
            Preset::Steps => (elapsed.min(0.04) / 0.46, 32),
        };
        self.amount += (target - self.amount).clamp(-delta, delta);
        self.wake = if self.amount != target {
            Some(now + Duration::from_millis(frame_ms))
        } else if self.preset != Preset::Still && running && self.playing {
            let ms = if self.sweep.is_some() { 32 } else { 80 };
            Some(now + Duration::from_millis(ms))
        } else {
            None
        };
        match self.preset {
            Preset::Pulse => 1.0 - (1.0 - self.amount).powi(3),
            Preset::Steps => (self.amount * 4.0).round() / 4.0,
            _ => self.amount,
        }
    }

    pub fn running(&self, line: &mut Line<'static>) -> (&'static str, Color) {
        let elapsed = self.last.duration_since(self.since);
        if let Some(colors) = &self.sweep {
            // Each grapheme takes its tint from the centre of its terminal cells.
            let title = line.to_string();
            let radius = 7.0;
            let centre =
                (elapsed.as_secs_f32() * 19.0) % (title.width() as f32 + 2.0 * radius) - radius;
            let mut column = 0.0;
            *line = Line::from_iter(title.graphemes(true).map(|g| {
                let width = g.width() as f32;
                let distance = (column + width * 0.5 - centre).abs();
                column += width;
                let t = (1.0 - distance / radius).max(0.0);
                let strength = t * t * (3.0 - 2.0 * t);
                let color = colors[(strength * (colors.len() - 1) as f32).round() as usize];
                Span::styled(g.to_owned(), Style::new().fg(color))
            }));
            return ("›", ACCENT);
        }
        let tick = (elapsed.as_millis() / 90) as usize;
        match self.preset {
            Preset::Still => ("…", ACCENT),
            Preset::Pulse | Preset::Sweep => {
                let dots = [
                    "·", "·", "◦", "◦", "○", "○", "●", "●", "●", "○", "○", "◦", "◦", "·",
                ];
                let n = tick % dots.len();
                (dots[n], if (4..=10).contains(&n) { ACCENT } else { MUTED })
            }
            Preset::Steps => {
                let bars = ["▁", "▃", "▅", "▇", "▅", "▃"];
                (bars[(tick / 2) % bars.len()], ACCENT)
            }
        }
    }
}

#[test]
fn sweep_tracks_display_columns_between_character_boundaries() {
    let mut p = Preview::new(Preset::Sweep);
    p.sweep = Some(std::array::from_fn(|i| Color::Rgb(i as u8, 0, 0)));
    // A combining mark and a wide glyph occupy three cells together.
    let frame = |p: &mut Preview, ms| {
        p.sample(p.since + Duration::from_millis(ms), false, true);
        let mut mixed = Line::raw("e\u{301}中test");
        let mut ascii = Line::raw("123test");
        p.running(&mut mixed);
        p.running(&mut ascii);
        assert_eq!(&mixed.spans[2..], &ascii.spans[3..]);
        mixed
    };
    assert_ne!(frame(&mut p, 485), frame(&mut p, 517));
}
