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

roles! {
    Background BACKGROUND => "background": 0x292b32,235,0xfcfcfb,231,Reset;
    SurfaceText SURFACE_TEXT => "text": 0xdadce2,253,0x111e28,233,Reset;
    Muted MUTED => "muted": 0xa6adba,248,0x394e59,238,Reset;
    Accent ACCENT => "accent": 0x78d4c9,116,0x005a61,23,Cyan;
    Input INPUT => "input": 0x393f49,237,0xecf3f6,255,Reset;
    SubagentSurface SUBAGENT_SURFACE => "agent_input": 0x3b384c,237,0xe9f1fa,255,Reset;
    Panel PANEL => "panel": 0x32353f,236,0xf0f3f5,255,Reset;
    Focus FOCUS => "selection": 0x465365,24,0xcde5ed,153,Reset;
    TurnRule TURN_RULE => "border": 0x4d5360,240,0x93a7af,248,DarkGray;
    TurnCard TURN_CARD => "turn": 0x292b32,235,0xfcfcfb,231,Reset;
    Surface SURFACE => "surface": 0x2b2e36,235,0xf0f3f5,255,Reset;
    Success SUCCESS => "success": 0x89dba4,114,0x206743,22,Green;
    Warning WARNING => "warning": 0xedc783,222,0x895017,94,Yellow;
    Error ERROR => "error": 0xf79c99,210,0xa63138,124,Red;
    Model MODEL => "model": 0xc3b3ec,183,0x614691,61,Magenta;
    MainAgent MAIN_AGENT => "agent": 0x87d5b9,115,0x005a61,23,Cyan;
    ActivityMint ACTIVITY_MINT => "activity": 0x89dba4,114,0x206743,22,Green;
    Execution EXECUTION => "execution": 0x78d4c9,116,0x005a61,23,Cyan;
    ThinkingGlint THINKING_GLINT => "thinking": 0xb6c5d0,250,0x273945,235,Reset;
    Usage USAGE => "usage": 0x9bbfee,110,0x295792,24,Blue;
    User USER => "user": 0xefb795,216,0x933e1c,130,Yellow;
    Assistant ASSISTANT => "assistant": 0x9ec5fb,117,0x234d96,25,Blue;
    InlineCode INLINE_CODE => "inline_code": 0xe9c699,223,0x8b440e,130,Yellow;
    MarkdownEmphasis MARKDOWN_EMPHASIS => "emphasis": 0xdeb1d0,182,0x614691,61,Magenta;
    CodeBackground CODE_BACKGROUND => "code_background": 0x23252c,234,0xeaf0f2,254,Reset;
    CodeText CODE_TEXT => "code": 0xdadce2,253,0x111e28,233,Reset;
    CodeComment CODE_COMMENT => "comment": 0xa6adba,248,0x394e59,238,Reset;
    CodeKeyword CODE_KEYWORD => "keyword": 0xc9ace1,182,0x754187,90,Magenta;
    CodeString CODE_STRING => "string": 0x96caa8,114,0x206743,22,Green;
    CodeLiteral CODE_LITERAL => "literal": 0xedc783,222,0x895017,94,Yellow;
    CodeName CODE_NAME => "field": 0x94c6d0,110,0x005a61,23,Cyan;
    Read READ => "read": 0x87d5b9,115,0x316768,24,Cyan;
    Execute EXECUTE => "execute": 0xc7a7e3,182,0x614691,61,Magenta;
    Edit EDIT => "edit": 0x9bbfee,110,0x295792,24,Blue;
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
