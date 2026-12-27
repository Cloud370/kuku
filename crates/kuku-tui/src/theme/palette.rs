//! Logical colors survive in cached Ratatui rows. Resolve them once at the buffer
//! boundary, after layout and before diffing. Nothing outside this module encodes
//! a terminal's palette or chooses a color depth.

use crate::i18n::ui;
use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier},
};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Base {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Depth {
    #[default]
    Auto,
    Rgb,
    #[serde(rename = "256")]
    Indexed,
    #[serde(rename = "16")]
    Basic,
    Mono,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Theme {
    base: Base,
    depth: Depth,
    colors: std::collections::BTreeMap<String, String>,
}

// Ratatui's index is private to the frame. No terminal palette index is kept
// in a widget or in cached markup.
macro_rules! roles {
    ($($slot:ident $role:ident => $key:literal: $dark:literal, $di:literal, $light:literal, $li:literal, $basic:ident;)+) => {
        #[repr(u8)]
        enum Slot { $($slot,)+ }
        $(pub(crate) const $role: Color = Color::Indexed(Slot::$slot as u8);)+
        const ROLES: &[(&str,u32,u8,u32,u8,Color)]=&[$(($key,$dark,$di,$light,$li,Color::$basic),)+];
    }
}

// Ink defaults, with matching 256-color indices for each base.
roles! {
    Background BACKGROUND => "background": 0x171b20,234,0xfbfaf6,231,Reset;
    SurfaceText SURFACE_TEXT => "text": 0xe1e7ed,254,0x252f36,236,Reset;
    Muted MUTED => "muted": 0x96a5b4,109,0x57666b,241,Reset;
    Accent ACCENT => "accent": 0x72dac2,79,0x006d61,23,Cyan;
    Input INPUT => "input": 0x293139,236,0xe0e7e4,254,Reset;
    SubagentHeader SUBAGENT_HEADER => "agent_header": 0x293139,236,0xe0e7e4,254,Reset;
    Panel PANEL => "panel": 0x20262c,235,0xedefea,255,Reset;
    Sidebar SIDEBAR => "sidebar": 0x0d1217,233,0xd3dad9,188,Reset;
    Jobs JOBS => "jobs": 0xeac284,180,0x8d580b,94,Yellow;
    Focus FOCUS => "selection": 0x34485a,238,0xc1d0cf,251,Reset;
    TurnRule TURN_RULE => "border": 0x46525e,239,0x9eaaa7,248,DarkGray;
    TurnCard TURN_CARD => "turn": 0x171b20,234,0xfbfaf6,231,Reset;
    Surface SURFACE => "surface": 0x20262c,235,0xedefea,255,Reset;
    Success SUCCESS => "success": 0x91d8ac,115,0x166542,23,Green;
    Warning WARNING => "warning": 0xeac284,180,0x8d580b,94,Yellow;
    Error ERROR => "error": 0xff9787,210,0xb13728,130,Red;
    Model MODEL => "model": 0xb8c5df,152,0x415878,60,Magenta;
    MainAgent MAIN_AGENT => "agent": 0x72dac2,79,0x006d61,23,Cyan;
    ActivityMint ACTIVITY_MINT => "activity": 0x91d8ac,115,0x166542,23,Green;
    Execution EXECUTION => "execution": 0x72dac2,79,0x006d61,23,Cyan;
    Thinking THINKING => "thinking": 0x96a5b4,109,0x57666b,241,Reset;
    Usage USAGE => "usage": 0xa4b5c5,146,0x465c66,240,Blue;
    User USER => "user": 0xf1f5f7,255,0x14272b,235,Yellow;
    Assistant ASSISTANT => "assistant": 0x99c5ed,117,0x235582,24,Blue;
    InlineCode INLINE_CODE => "inline_code": 0xb1d4f5,153,0x215687,24,Yellow;
    MarkdownEmphasis MARKDOWN_EMPHASIS => "emphasis": 0xd1c3f3,183,0x69458a,60,Magenta;
    CodeBackground CODE_BACKGROUND => "code_background": 0x080a0d,232,0xdbe0db,253,Reset;
    CodeText CODE_TEXT => "code": 0xdbe6f2,254,0x20323b,236,Reset;
    CodeComment CODE_COMMENT => "comment": 0x8898ac,103,0x566765,241,Reset;
    CodeKeyword CODE_KEYWORD => "keyword": 0xbca6f1,147,0x724899,60,Magenta;
    CodeString CODE_STRING => "string": 0x9cd5b3,151,0x176542,23,Green;
    CodeLiteral CODE_LITERAL => "literal": 0xeab887,180,0x91450e,94,Yellow;
    CodeName CODE_NAME => "field": 0x91c8eb,116,0x27597f,24,Cyan;
    Read READ => "read": 0x96a5b4,109,0x57666b,241,Reset;
    Execute EXECUTE => "execute": 0x96a5b4,109,0x57666b,241,Reset;
    Edit EDIT => "edit": 0x96a5b4,109,0x57666b,241,Reset;
}

#[derive(Debug)]
pub(crate) struct Palette {
    depth: Depth,
    colors: [Color; ROLES.len()],
}

impl Theme {
    pub(crate) fn resolve(&self) -> Result<Palette, String> {
        let term = std::env::var("TERM").unwrap_or_default();
        let hint = std::env::var("COLORTERM").unwrap_or_default();
        let depth = if crossterm::style::Colored::ansi_color_disabled_memoized() || term == "dumb" {
            Depth::Mono
        } else if self.depth != Depth::Auto {
            self.depth
        } else if matches!(hint.to_ascii_lowercase().as_str(), "truecolor" | "24bit")
            || term.ends_with("-direct")
            || std::env::var_os("WT_SESSION").is_some()
        {
            Depth::Rgb
        } else if term.contains("256color") {
            Depth::Indexed
        } else {
            Depth::Basic
        };
        self.palette(depth)
    }

    fn palette(&self, depth: Depth) -> Result<Palette, String> {
        for k in self.colors.keys() {
            if !ROLES.iter().any(|r| r.0 == k) {
                return Err(ui().service_color_role(k.as_str()));
            }
        }
        let mut colors = [Color::Reset; ROLES.len()];
        for (color, &(name, dark, di, light, li, basic)) in colors.iter_mut().zip(ROLES) {
            let (mut rgb, mut index) = match self.base {
                Base::Dark => (dark, di),
                Base::Light => (light, li),
            };
            if let Some(value) = self.colors.get(name) {
                rgb = value
                    .strip_prefix('#')
                    .filter(|v| v.len() == 6 && v.bytes().all(|b| b.is_ascii_hexdigit()))
                    .and_then(|v| u32::from_str_radix(v, 16).ok())
                    .ok_or_else(|| ui().service_color_value(name))?;
                if depth == Depth::Indexed {
                    index = nearest(rgb);
                }
            }
            *color = match depth {
                Depth::Rgb => Color::Rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8),
                Depth::Indexed => Color::Indexed(index),
                Depth::Basic => basic,
                Depth::Mono => Color::Reset,
                Depth::Auto => unreachable!("depth resolved before compiling palette"),
            };
        }
        Ok(Palette { depth, colors })
    }
}

fn nearest(rgb: u32) -> u8 {
    let levels = [0_i32, 95, 135, 175, 215, 255];
    (16..=255u8)
        .min_by_key(|&id| {
            let base = usize::from(id - 16);
            let point = if id >= 232 {
                [8 + 10 * i32::from(id - 232); 3]
            } else {
                [levels[base / 36], levels[base / 6 % 6], levels[base % 6]]
            };
            point
                .into_iter()
                .zip(rgb.to_be_bytes()[1..].iter())
                .map(|(a, b)| (a - i32::from(*b)).pow(2))
                .sum::<i32>()
        })
        .unwrap()
}

impl Default for Palette {
    fn default() -> Self {
        Theme::default()
            .resolve()
            .expect("built-in theme always has valid colors")
    }
}
impl Palette {
    pub(crate) fn apply(&self, buffer: &mut Buffer) {
        if self.depth == Depth::Mono {
            // Crossterm otherwise emits empty SGR parameters that reset text attributes.
            for cell in &mut buffer.content {
                if cell.bg == FOCUS {
                    cell.modifier.insert(Modifier::REVERSED);
                }
                cell.set_fg(Color::Reset).set_bg(Color::Reset);
            }
            return;
        }
        let map = |color: Color, default: Color| match if color == Color::Reset {
            default
        } else {
            color
        } {
            Color::Indexed(slot) => self
                .colors
                .get(usize::from(slot))
                .copied()
                .unwrap_or(Color::Reset),
            color => color,
        };
        for cell in &mut buffer.content {
            if self.depth == Depth::Basic && cell.bg == FOCUS {
                cell.modifier.insert(Modifier::REVERSED);
            }
            cell.fg = map(cell.fg, SURFACE_TEXT);
            cell.bg = map(cell.bg, BACKGROUND);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ink_surfaces_remain_distinct_in_dark_and_light_themes() {
        for base in [Base::Dark, Base::Light] {
            let theme = Theme {
                base,
                ..Theme::default()
            };
            for depth in [Depth::Rgb, Depth::Indexed] {
                let roles = [
                    Color::Reset,
                    SURFACE,
                    INPUT,
                    CODE_BACKGROUND,
                    SIDEBAR,
                    FOCUS,
                ];
                let mut screen =
                    Buffer::empty(ratatui::layout::Rect::new(0, 0, roles.len() as u16, 1));
                for (cell, role) in screen.content.iter_mut().zip(roles) {
                    cell.set_bg(role);
                }
                theme.palette(depth).unwrap().apply(&mut screen);
                for (index, cell) in screen.content.iter().enumerate() {
                    assert!(
                        !screen.content[..index]
                            .iter()
                            .any(|other| other.bg == cell.bg),
                        "{base:?} {depth:?} repeated {:?} at {index}",
                        cell.bg
                    );
                }
            }
        }
    }

    #[test]
    fn role_overrides_and_fallbacks_are_local_to_the_window() {
        let custom: Theme = toml::from_str("base='light'\n[colors]\ninput='#ff0000'").unwrap();
        for (depth, expected) in [
            (Depth::Rgb, Color::Rgb(255, 0, 0)),
            (Depth::Indexed, Color::Indexed(196)),
            (Depth::Basic, Color::Reset),
            (Depth::Mono, Color::Reset),
        ] {
            let mut screen = Buffer::empty(ratatui::layout::Rect::new(0, 0, 3, 1));
            screen.content[0].set_bg(INPUT);
            screen.content[1].set_bg(FOCUS);
            custom.palette(depth).unwrap().apply(&mut screen);
            assert_eq!(screen.content[0].bg, expected);
            assert!(
                screen.content[1].bg != screen.content[2].bg
                    || screen.content[1].modifier.contains(Modifier::REVERSED)
            );
        }
        for bad in ["input='#f00'", "typo='#ffffff'"] {
            assert!(
                toml::from_str::<Theme>(&format!("[colors]\n{bad}"))
                    .unwrap()
                    .palette(Depth::Rgb)
                    .is_err()
            );
        }
    }
}
