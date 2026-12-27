//! The replay and the display have independent clocks. Only the row the
//! user toggled changes height. Other rows keep their own disclosure state.
use super::{super::Key, Strip};
use crate::{
    app::Activity,
    i18n::ui,
    theme::{ACCENT, MUTED, Palette, SUCCESS, SURFACE_TEXT},
};
use crossterm::event::KeyCode;
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use std::time::{Duration, Instant};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

const STEP_MS: u64 = 180;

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
    playing: bool,
    finished: bool,
    phase: Activity,
    hold_until: Duration,
    colors: Option<[[u8; 3]; 2]>,
    pub wake: Option<Instant>,
    pub single: bool,
    active: Option<Key>,
    elapsed: Duration,
    tick: Instant,
    last: Instant,
    amount: f32,
}

impl Preview {
    pub fn new(comparison: Option<Preset>) -> Self {
        let now = Instant::now();
        Self {
            preset: comparison.unwrap_or_default(),
            playing: false,
            finished: false,
            phase: Activity::Ready,
            hold_until: Duration::ZERO,
            colors: None,
            wake: None,
            single: comparison.is_some(),
            active: None,
            elapsed: Duration::ZERO,
            tick: now,
            last: now,
            amount: 0.0,
        }
    }

    // A repaint, a new tool or a different model phase must not start a
    // fresh cycle. Pause also suspends the clock rather than skipping ahead.
    pub fn frame(&mut self, now: Instant, playing: bool, finished: bool, palette: &Palette) {
        if self.playing {
            self.elapsed += now.saturating_duration_since(self.tick);
        }
        self.tick = now;
        self.playing = playing;
        self.finished = finished;
        self.wake = None;
        self.colors = match self.preset {
            Preset::Pulse | Preset::Sweep => palette.motion_colors(self.preset == Preset::Pulse),
            _ => None,
        };
        if !self.single && self.playing {
            self.next_tick();
        }
    }

    fn next_tick(&mut self) {
        let interval = if self.colors.is_some() { 32 } else { STEP_MS };
        let remaining = interval - (self.elapsed.as_millis() % u128::from(interval)) as u64;
        self.schedule(self.tick, remaining);
    }

    pub fn toggle(&mut self, key: &Key, opening: bool) {
        if self.active.as_ref() != Some(key) {
            self.amount = if opening { 0.0 } else { 1.0 };
            self.last = Instant::now();
            self.active = Some(key.clone());
        }
    }

    pub fn settle(&mut self) {
        self.active = None;
    }

    fn schedule(&mut self, now: Instant, ms: u64) {
        let next = now + Duration::from_millis(ms);
        self.wake = Some(self.wake.map_or(next, |at| at.min(next)));
    }

    /// Animate only the disclosure height. Reversing direction continues
    /// from the last visible fraction instead of jumping to an endpoint.
    pub fn sample(&mut self, key: &Key, now: Instant, open: bool, running: bool) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        if self.single && self.preset != Preset::Still && running && self.playing {
            self.next_tick();
        }
        if !self.single && self.active.as_ref() != Some(key) {
            return target;
        }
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
        if self.amount != target {
            self.schedule(now, frame_ms);
        } else {
            self.active = None;
        }
        match self.preset {
            Preset::Pulse => 1.0 - (1.0 - self.amount).powi(3),
            Preset::Steps => (self.amount * 4.0).round() / 4.0,
            _ => self.amount,
        }
    }

    fn pulse(&self) -> (&'static str, Color) {
        if let Some(colors) = &self.colors {
            // Keep the cell and glyph fixed. A cosine eases through both
            // extremes without discrete changes in size or font weight.
            let phase = (self.elapsed.as_millis() % 1440) as f32 / 1440.0;
            let strength = 0.5 - 0.5 * (std::f32::consts::TAU * phase).cos();
            return ("•", blend(*colors, strength));
        }
        match (self.elapsed.as_millis() / u128::from(STEP_MS)) % 8 {
            0 | 7 => ("·", MUTED),
            1 | 6 => ("◦", MUTED),
            _ => ("•", ACCENT),
        }
    }

    pub fn observe(&mut self, phase: Activity) {
        // Between two dispatches the model may briefly have no active tool.
        // Only debounce that generic label. Always show a new phase immediately.
        if phase != Activity::Running || !self.phase.executing() || self.elapsed >= self.hold_until
        {
            self.phase = phase;
            self.hold_until = self.elapsed + Duration::from_millis(260);
        }
    }

    pub fn status(&self, hide_finished: bool) -> Line<'static> {
        if self.finished && hide_finished {
            return Line::default();
        }
        let ((mark, ink), label) = if self.finished {
            (("✓", SUCCESS), ui().lab_complete())
        } else if self.playing {
            (self.pulse(), self.phase.label())
        } else {
            (("Ⅱ", MUTED), ui().lab_paused())
        };
        Line::from(vec![
            Span::styled(mark, Style::new().fg(ink)),
            Span::styled(format!("  {label}"), Style::new().fg(MUTED)),
        ])
    }

    pub fn running(&self, line: &mut Line<'static>) -> (&'static str, Color) {
        let elapsed = self.elapsed;
        if self.preset == Preset::Sweep
            && let Some(colors) = &self.colors
        {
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
                let color = blend(*colors, strength);
                Span::styled(g.to_owned(), Style::new().fg(color))
            }));
            return ("›", ACCENT);
        }
        match self.preset {
            Preset::Still => ("…", ACCENT),
            Preset::Pulse | Preset::Sweep => self.pulse(),
            Preset::Steps => {
                let bars = ["▁", "▃", "▅", "▇", "▅", "▃"];
                let tick = (elapsed.as_millis() / u128::from(STEP_MS)) as usize;
                (bars[tick % bars.len()], ACCENT)
            }
        }
    }
}

fn blend([start, end]: [[u8; 3]; 2], t: f32) -> Color {
    let [r, g, b] = std::array::from_fn(|index| {
        let a = f32::from(start[index]);
        (a + (f32::from(end[index]) - a) * t).round() as u8
    });
    Color::Rgb(r, g, b)
}

#[test]
fn pulse_uses_play_time_across_events_and_does_not_wake_while_paused() {
    let mut p = Preview::new(None);
    let palette = Palette::default();
    let t = Instant::now();
    let at = |ms| t + Duration::from_millis(ms);
    p.frame(t, true, false, &palette);
    let first = p.wake.unwrap();
    p.frame(at(10), true, false, &palette);
    assert_eq!(p.wake, Some(first));
    p.observe(Activity::RunningTools);
    p.frame(at(220), true, false, &palette);
    p.observe(Activity::Running);
    assert_eq!(p.phase, Activity::RunningTools);
    p.observe(Activity::Streaming);
    assert_eq!(p.phase, Activity::Streaming);
    p.frame(at(425), false, false, &palette);
    let hold = p.pulse();
    assert!(p.wake.is_none());
    p.frame(at(3210), true, false, &palette);
    assert_eq!(p.pulse(), hold);
    assert_eq!(p.elapsed, Duration::from_millis(425));
}

#[test]
fn sweep_tracks_display_columns_between_character_boundaries() {
    let mut p = Preview::new(Some(Preset::Sweep));
    p.colors = Some([[0; 3], [255; 3]]);
    // A combining mark and a wide glyph occupy three cells together.
    let frame = |p: &mut Preview, ms| {
        p.elapsed = Duration::from_millis(ms);
        let mut mixed = Line::raw("e\u{301}中test");
        let mut ascii = Line::raw("123test");
        p.running(&mut mixed);
        p.running(&mut ascii);
        assert_eq!(&mixed.spans[2..], &ascii.spans[3..]);
        mixed
    };
    assert_ne!(frame(&mut p, 485), frame(&mut p, 517));
}
