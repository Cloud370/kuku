//! One offline run_js recording. Animation ticks never advance the recording.
use super::Strip;
use crate::{
    i18n::ui,
    theme::{ACCENT, MUTED, SURFACE_TEXT, emphasis},
};
use crossterm::event::KeyCode;
use ratatui::{
    style::{Color, Style},
    text::{Line, Span},
};
use std::time::{Duration, Instant};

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
    pub wake: Option<Instant>,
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
            wake: None,
            since: now,
            last: now,
            amount: 0.0,
        }
    }

    /// Animate only the disclosure height. Reversing direction continues
    /// from the last visible fraction instead of jumping to an endpoint.
    pub fn sample(&mut self, now: Instant, open: bool, running: bool) -> f32 {
        let target = if open { 1.0 } else { 0.0 };
        let seconds = match self.preset {
            Preset::Still => 0.0,
            Preset::Pulse => 0.19,
            Preset::Sweep => 0.36,
            Preset::Steps => 0.46,
        };
        let elapsed = now.duration_since(self.last).as_secs_f32();
        self.last = now;
        let delta = if seconds == 0.0 {
            1.0
        } else {
            elapsed.min(0.04) / seconds
        };
        self.amount += (target - self.amount).clamp(-delta, delta);
        self.wake = if self.amount != target {
            Some(now + Duration::from_millis(32))
        } else if self.preset != Preset::Still && running && self.playing {
            Some(now + Duration::from_millis(80))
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
        let tick = (self.last.duration_since(self.since).as_millis() / 90) as usize;
        match self.preset {
            Preset::Still => ("…", ACCENT),
            Preset::Pulse => {
                let dots = [
                    "·", "·", "◦", "◦", "○", "○", "●", "●", "●", "○", "○", "◦", "◦", "·",
                ];
                let n = tick % dots.len();
                (dots[n], if (4..=10).contains(&n) { ACCENT } else { MUTED })
            }
            Preset::Sweep => {
                let title = line.to_string();
                let head = tick % (title.chars().count() + 6);
                *line = Line::from_iter(title.chars().enumerate().map(|(i, c)| {
                    let style = match head.abs_diff(i + 2) {
                        0 | 1 => emphasis(ACCENT),
                        2 | 3 => emphasis(SURFACE_TEXT),
                        _ => Style::new().fg(MUTED),
                    };
                    Span::styled(c.to_string(), style)
                }));
                ("›", ACCENT)
            }
            Preset::Steps => {
                let bars = ["▁", "▃", "▅", "▇", "▅", "▃"];
                (bars[(tick / 2) % bars.len()], ACCENT)
            }
        }
    }
}
