//! Offline transport and display controls around one production client.
//! The live path can change presentation only.
mod catalog;
mod colors;
mod fixtures;
mod layout;
mod motion;
mod replay;
mod scenes;
mod styles;
mod workspace;
pub(crate) use styles::WorkspaceView;
#[cfg(test)]
mod tests;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use std::io;
use std::time::{Duration, Instant};

use crate::i18n::{Locale, ui};
use crate::keys::Shortcut;
use crate::theme::{ACCENT, MUTED, PANEL, Palette, SIDEBAR, WARNING, emphasis};
use catalog::{Catalog, Destination};
use layout::Viewer;
use replay::Replay;
use workspace::Workspace;

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

pub(crate) struct Lab {
    replay: Replay,
    catalog: Option<Catalog>,
    locale: Locale,
    colors: colors::Colors,
    baseline: Palette,
    help: bool,
    preset: motion::Preset,
    buttons: Vec<(Rect, KeyCode)>,
}

impl Lab {
    pub(crate) fn new(id: Option<&str>, frame: Option<usize>, style: u8) -> io::Result<Self> {
        Ok(Self {
            catalog: None,
            replay: Locale::Zh.using(|| Replay::new(id, frame, style))?,
            locale: Locale::Zh,
            colors: colors::Colors::initial(style),
            baseline: Palette::default(),
            help: false,
            preset: motion::Preset::default(),
            buttons: Vec::new(),
        })
    }

    pub(crate) fn next_frame(&self) -> Option<Duration> {
        if self.catalog.is_some() || self.colors.compare {
            return None;
        }
        if self.replay.host.refresh {
            return Some(Duration::ZERO);
        }
        let motion = self.replay.view().motion.as_ref().and_then(|m| m.wake);
        self.replay
            .deadline
            .into_iter()
            .chain(motion)
            .min()
            .map(|d| d.saturating_duration_since(Instant::now()))
    }

    pub(crate) fn advance(&mut self) {
        let r = &mut self.replay;
        if r.host.refresh {
            r.host.refresh = false;
            return;
        }
        let demo = r.motion_sample();
        if r.view().motion.is_some() && r.deadline.is_none_or(|next| next > Instant::now()) {
            return;
        }
        self.locale.using(|| r.seek(r.cursor + 1));
        if demo && let Some(entry) = r.scene().steps[r.cursor - 1].entry() {
            use kuku_client::HistoryKind;
            match entry.kind {
                HistoryKind::ToolResult => r.view_mut().set_details(true),
                HistoryKind::Assistant => r.view_mut().set_details(false),
                _ => {}
            }
        }
        r.schedule();
    }

    pub(crate) fn input(&mut self, input: &Event, screen: &ratatui::buffer::Buffer) -> bool {
        self.locale.using(|| self.sample_input(input, screen))
    }

    fn open_catalog(&mut self) {
        let r = &mut self.replay;
        r.deadline = None;
        self.help = false;
        self.colors.compare = false;
        self.catalog = Some(Catalog::at(r));
    }

    fn sample_input(&mut self, input: &Event, screen: &ratatui::buffer::Buffer) -> bool {
        use KeyCode::*;
        if matches!(input,Event::Key(k) if k.kind != KeyEventKind::Release && k.modifiers.contains(KeyModifiers::CONTROL) && k.code == Char('c'))
        {
            return false;
        }
        let key = styles::control(input, &self.buttons);
        if matches!(input, Event::Mouse(m) if matches!(m.kind, MouseEventKind::Up(_))) {
            if self.catalog.is_none() && !self.colors.compare {
                self.replay.host.input(input, screen);
            }
            return true;
        }
        if matches!(
            input,
            Event::Resize(..) | Event::FocusGained | Event::FocusLost
        ) || matches!(input,Event::Key(k) if k.kind==KeyEventKind::Release)
            || matches!(input, Event::Mouse(m) if matches!(m.kind,MouseEventKind::Moved))
        {
            return true;
        }
        if self.replay.view().comparing() {
            self.replay.view_mut().compare(key);
            return true;
        }
        if key == Some(F(10)) {
            self.locale = if self.locale == Locale::Zh {
                Locale::En
            } else {
                Locale::Zh
            };
            self.replay.host.language(self.locale);
            self.replay.view_mut().invalidate();
            return true;
        }
        if let Some(catalog) = &mut self.catalog {
            let r = &mut self.replay;
            if let Some(dest) = catalog.input(input, &r.scenes) {
                self.catalog = None;
                match dest {
                    Destination::Close => {}
                    Destination::Replay(i) => r.change(i, None),
                    Destination::Example(e) => r.change(r.index, Some(e)),
                }
            }
            return true;
        }
        if key == Some(F(8)) {
            self.open_catalog();
            return true;
        }
        let r = &mut self.replay;
        if !self.colors.compare && r.host.has_conversation() && r.view_mut().compare(key) {
            r.deadline = None;
            self.help = false;
            return true;
        }
        let alt = (matches!(input, Event::Mouse(_)) && r.cursor == 0)
            || matches!(input,Event::Key(k) if k.modifiers==KeyModifiers::ALT);
        if alt && r.example.is_some() {
            match key {
                Some(Char('r')) => {
                    r.change(r.index, r.example);
                    return true;
                }
                Some(Char('p')) => return self.colors.input(Char('d')),
                Some(k @ Char('c' | 't')) => return self.colors.input(k),
                _ => {}
            }
        }
        if r.cursor == 0 {
            if !r.host.input(input, screen) {
                self.open_catalog();
            }
            return true;
        }
        let control = key;
        let button = matches!(input, Event::Mouse(_)) && control.is_some();
        if !self.colors.compare
            && r.host.app.modal.is_none()
            && r.host.app.composer_focused()
            && ((button && control == Some(Char('o')))
                || matches!(input, Event::Key(k) if Shortcut::DETAILS.matches(*k)))
        {
            if r.view().style == 0 {
                r.transcript_key(Enter);
            } else {
                r.view_mut().toggle_details();
            }
            // The single-call comparison scripts its own open/close cycle.
            if r.motion_sample() {
                r.deadline = None;
            }
            return true;
        }
        let inspecting = !self.colors.compare
            && !r.editing()
            && r.host.app.modal.is_none()
            && r.host.app.composer_focused()
            && r.view().motion.as_ref().is_some_and(|m| !m.single)
            && r.view().can_select();
        if inspecting
            && !button
            && let Event::Mouse(mouse) = input
            && mouse.kind == MouseEventKind::Down(crossterm::event::MouseButton::Left)
            && r.view_mut().mouse(mouse, None)
        {
            return true;
        }
        let playback = matches!(input,Event::Key(k) if matches!(k.code,Char(' '|'['|']'))
            && k.modifiers.is_empty() && r.playback_keys());
        if !self.colors.compare && !button && !playback && r.workspace_input(input, screen) {
            r.deadline = None;
            self.help = false;
            r.accept_reply();
            return true;
        }
        let key = match input {
            Event::Key(k) if k.kind != KeyEventKind::Release => k.code,
            Event::Mouse(_) if button => control.unwrap(),
            Event::Mouse(m) if self.colors.compare => match m.kind {
                MouseEventKind::ScrollUp => Up,
                MouseEventKind::ScrollDown => Down,
                _ => return true,
            },
            _ => return true,
        };
        let key = match key {
            Char(c) => Char(c.to_ascii_lowercase()),
            key => key,
        };
        let key = if r.motion_sample()
            && !self.colors.compare
            && let Some(preset) = motion::Preset::from_key(key)
        {
            self.preset = preset;
            Char('r')
        } else {
            key
        };
        if key == F(5) || button && key == F(6) {
            r.host.input(&Event::Key(key.into()), screen);
            r.deadline = None;
            return true;
        }
        if self.colors.input(key) {
            r.deadline = None;
            return true;
        }
        if self.colors.compare
            && !matches!(key, Char('q') | Up | Down | PageUp | PageDown | Home | End)
        {
            return true;
        }
        match key {
            Char('e') => {
                r.edit(true);
                self.help = false;
                r.deadline = None;
            }
            Esc if self.help => self.help = false,
            Char('?') => {
                self.help = !self.help;
                r.deadline = None;
            }
            Char('q') => return false,
            Esc | Char('/') => self.open_catalog(),
            Left | Right => {
                let n = r.scenes.len();
                r.change((r.index + if key == Right { 1 } else { n - 1 }) % n, None);
            }
            Char(' ' | ']') if r.stopped => {}
            Char(' ' | 'r') => {
                r.return_to_main();
                if key == Char('r') || r.deadline.is_none() {
                    if key == Char('r') || r.stopped || r.cursor == r.scene().steps.len() {
                        let detailed =
                            r.view().showing_details() && !r.motion_sample() && r.view().style != 0;
                        r.seek(1);
                        r.view_mut().reset();
                        r.view_mut().set_details(detailed);
                    }
                    r.schedule();
                } else {
                    r.deadline = None;
                }
            }
            Char('[' | ']') => {
                r.return_to_main();
                r.seek(if key == Char('[') {
                    r.cursor.saturating_sub(1)
                } else {
                    r.cursor + 1
                });
                r.view_mut().follow();
            }
            _ => {
                let key = match key {
                    Up | Down if !self.colors.compare && r.view().can_select() => {
                        if key == Up {
                            BackTab
                        } else {
                            Tab
                        }
                    }
                    other => other,
                };
                if !inspecting || !matches!(key, Enter | Tab | BackTab) {
                    r.deadline = None;
                }
                r.transcript_key(key);
            }
        }
        true
    }

    pub(crate) fn draw_sample(&mut self, frame: &mut Frame<'_>) {
        self.locale.using(|| {
            self.buttons.clear();
            if let Some(catalog) = &mut self.catalog {
                catalog.draw(frame, &self.replay.scenes);
            } else if self.colors.compare {
                let r = &mut self.replay;
                self.colors.board(frame, r, &mut self.buttons);
                return;
            } else {
                self.draw(frame);
            }
            self.colors
                .preview
                .as_ref()
                .unwrap_or(&self.baseline)
                .apply(frame.buffer_mut());
        });
    }

    fn draw(&mut self, frame: &mut Frame<'_>) {
        use KeyCode::*;
        let r = &mut self.replay;
        let area = frame.area();
        let t = ui();
        let w = area.width;
        let help = if self.help {
            if w < 80 { 6 } else { 3 }
        } else {
            0
        };
        let conversation =
            r.in_conversation() && !r.view().comparing() && r.host.app.modal.is_none();
        let motion = conversation && r.scene().id == "motion";
        let [top, content, keys, foot] = Layout::vertical([
            Constraint::Length(u16::from(motion)),
            Constraint::Fill(1),
            Constraint::Length(help),
            Constraint::Length(1),
        ])
        .areas(area);
        if conversation && matches!(r.scene().id, "review" | "motion") {
            let playing = r.deadline.is_some();
            let finished = r.cursor == r.scene().steps.len();
            let phase = r.host.app.pane().composer_activity();
            let preview = r
                .view_mut()
                .motion
                .get_or_insert_with(|| motion::Preview::new(motion.then_some(self.preset)));
            preview.frame(
                Instant::now(),
                playing,
                finished,
                self.colors.preview.as_ref().unwrap_or(&self.baseline),
            );
            preview.observe(phase);
        } else {
            r.view_mut().motion = None;
        }
        r.host.render(frame, content);
        if motion && !r.editing() {
            let mut bar = Strip::new(frame, top, &mut self.buttons, PANEL);
            bar.label(
                " ".repeat(usize::from(r.view().viewport().x.min(w.saturating_sub(90)))),
                MUTED,
            );
            self.preset.draw(&mut bar);
        }
        if r.view().comparing() {
            styles::chooser(
                &mut Strip::new(frame, foot, &mut self.buttons, SIDEBAR),
                r.view().style,
            );
            return;
        }
        if r.editing() && r.host.app.modal.is_none() {
            frame.render_widget(
                Paragraph::new(format!("  {}", t.lab_editing()))
                    .style(Style::new().fg(MUTED).bg(SIDEBAR)),
                foot,
            );
            return;
        }
        if self.help {
            let mode = if self.colors.light {
                t.lab_light()
            } else {
                t.lab_dark()
            };
            let locale = if self.locale == Locale::Zh {
                "EN"
            } else {
                "中文"
            };
            let shortcuts = [
                (Right, "←→", t.lab_scene()),
                (Char(']'), "[]", t.lab_step()),
                (Char('r'), "R", t.lab_replay()),
                (Char('c'), "C", self.colors.name()),
                (Tab, "↑↓/Tab", t.lab_select()),
                (Enter, "Enter", t.lab_inspect()),
                (Char('o'), Shortcut::DETAILS.label, r.view().all_label()),
                (Char('e'), "E", t.lab_try_draft()),
                (Char('p'), "P", t.lab_compare()),
                (Char('t'), "T", mode),
                (Char('d'), "D", self.colors.depth_label()),
                (F(10), "F10", locale),
            ];
            let count = if w < 80 { 2 } else { 4 };
            frame.buffer_mut().set_style(keys, Style::new().bg(PANEL));
            for (y, row) in shortcuts
                .chunks(count)
                .take(usize::from(keys.height))
                .enumerate()
            {
                let mut strip = Strip::new(
                    frame,
                    Rect::new(keys.x, keys.y + y as u16, w, 1),
                    &mut self.buttons,
                    PANEL,
                );
                for &(key, code, action) in row {
                    strip.button(key, format!("  {code} {action}  "), false);
                }
            }
        }
        let mut strip = Strip::new(frame, foot, &mut self.buttons, SIDEBAR);
        let details = format!(" {} {}  ", Shortcut::DETAILS.label, r.view().all_label());
        if r.cursor > 0
            && r.host.app.focus_layout()
            && r.host.app.modal.is_none()
            && !r.host.blocked
            && !r.stopped
        {
            let column = r.view().viewport();
            if column.width > 0 {
                strip.space = Rect::new(column.x, foot.y, column.width, foot.height);
            }
            let finished = r.cursor == r.scene().steps.len();
            let play = if r.deadline.is_some() {
                t.lab_pause()
            } else if finished {
                t.lab_replay()
            } else {
                t.lab_play()
            };
            let tag = if strip.space.width < 44 {
                format!("{} ", t.lab_offline())
            } else if self.help {
                format!(
                    "{}  {}/{} ",
                    t.lab_offline(),
                    r.cursor,
                    r.scene().steps.len()
                )
            } else {
                format!("{} · {} ", t.lab_offline(), t.lab_focus())
            };
            let reserve = Line::raw(&tag).width();
            for (key, label) in [
                (Char(' '), format!(" Space {play}  ")),
                (F(9), format!(" F9 {}  ", t.lab_style())),
                (F(8), format!(" F8 {}  ", t.lab_catalog())),
                (F(6), format!(" F6 {}  ", t.lab_sidebar())),
                (Char('o'), details),
                (Char('?'), format!(" ? {} ", t.lab_help())),
            ] {
                if key == F(6) && w < 80 {
                    continue;
                }
                if Line::raw(&label).width() + reserve > usize::from(strip.space.width) {
                    break;
                }
                strip.button(key, label, false);
            }
            if let Some(gap) = usize::from(strip.space.width).checked_sub(reserve) {
                strip.label(format!("{}{tag}", " ".repeat(gap)), MUTED);
            }
            return;
        }
        if r.view().motion.is_some() && !r.host.blocked && !r.stopped {
            let play = if r.deadline.is_some() {
                t.lab_pause()
            } else if r.cursor == r.scene().steps.len() {
                t.lab_replay()
            } else {
                t.lab_play()
            };
            strip.button(Char(' '), format!(" Space {play}  "), false);
            for (key, label) in [
                (Char('o'), details),
                (F(8), format!(" F8 {}  ", t.lab_catalog())),
                (F(9), format!(" F9 {}  ", t.lab_style())),
                (Char('?'), format!(" ? {}  ", t.lab_help())),
            ] {
                if Line::raw(&label).width() > usize::from(strip.space.width) {
                    break;
                }
                strip.button(key, label, false);
            }
            let note = if self.help {
                format!("{} {}/{}", t.lab_frame(), r.cursor, r.scene().steps.len())
            } else {
                t.lab_motion_inspect().to_owned()
            };
            let hint = format!(" {}  ·  {note}  ", t.lab_offline());
            let room = usize::from(strip.space.width);
            if let Some(gap) = room.checked_sub(Line::raw(&hint).width()) {
                strip.label(format!("{}{hint}", " ".repeat(gap)), MUTED);
            }
            return;
        }
        strip.button(F(8), format!(" F8 {}  ", t.lab_catalog()), false);
        if r.host.has_conversation() {
            strip.button(F(9), format!(" F9 {}  ", t.lab_style()), false);
        }
        if w >= 40 && !r.host.blocked && !r.stopped && r.cursor != 0 && r.host.app.modal.is_none() {
            strip.button(Char('o'), details, false);
        }
        if r.host.blocked {
            strip.label(format!("  {}", t.lab_limited()), WARNING);
            return;
        }
        if r.stopped {
            strip.label(format!("  {}  ", t.lab_changed()), WARNING);
            strip.button(Char('r'), format!(" R {} ", t.lab_replay()), false);
            return;
        }
        if r.cursor == 0 {
            let example = r.example.expect("static example");
            strip.label(
                format!("  {}  ·  {}  ", t.lab_preview(), example.title()),
                MUTED,
            );
            strip.button(Char('r'), format!(" Alt+R {}  ", t.lab_reset()), false);
            strip.button(
                F(10),
                if self.locale == Locale::Zh {
                    " F10 EN "
                } else {
                    " F10 中文 "
                },
                false,
            );
            if r.host.setup.is_some() {
                strip.label(t.lab_boundary().to_owned(), MUTED);
            }
            return;
        }
        if r.host.app.modal.is_some() {
            let action = if r.deadline.is_some() {
                t.lab_pause()
            } else {
                t.lab_play()
            };
            if r.playback_keys() {
                strip.button(Char(' '), format!(" Space {action}  "), false);
                strip.button(Char('['), " [ ‹ ", false);
                strip.button(Char(']'), " ] ›  ", false);
            }
            strip.label(
                format!(
                    "  {}  ·  {}  ·  {}/{}",
                    t.lab_offline(),
                    r.scene().id,
                    r.cursor,
                    r.scene().steps.len()
                ),
                MUTED,
            );
            return;
        }
        if w >= 54 {
            strip.button(F(5), " F5 Jobs  ", false);
        }
        let n = r.scene().steps.len();
        let play = if r.deadline.is_some() {
            t.lab_pause()
        } else if r.cursor == n {
            t.lab_replay()
        } else {
            t.lab_play()
        };
        let right = format!("  ? {}  ", t.lab_help());
        let play = format!(" Space {play}  ");
        let reserve = Line::raw(&right).width() + Line::raw(&play).width();
        let counter = format!("{} {}/{n}", t.lab_frame(), r.cursor);
        let scene = r.scene();
        let current = &styles::names()[r.view().style as usize];
        for label in [
            format!(
                "  {}  ·  {}  ·  {}  ·  {counter}  ",
                t.lab_offline(),
                scene.id,
                current
            ),
            format!("  {}  ·  {counter}  ", scene.id),
            format!("  {counter}  "),
        ] {
            if Line::raw(&label).width() + reserve <= usize::from(strip.space.width) {
                strip.button(Char('/'), label, false);
                break;
            }
        }
        let gap = usize::from(strip.space.width).saturating_sub(reserve);
        strip.label(" ".repeat(gap), MUTED);
        if usize::from(strip.space.width) >= reserve {
            strip.button(Char(' '), play, false);
        }
        strip.button(Char('?'), right, false);
    }
}

/// Draw and hit-test exactly the same terminal cells, including full-width labels.
struct Strip<'a, 'b> {
    frame: &'a mut Frame<'b>,
    space: Rect,
    buttons: &'a mut Vec<(Rect, KeyCode)>,
}
impl<'a, 'b> Strip<'a, 'b> {
    fn new(
        frame: &'a mut Frame<'b>,
        space: Rect,
        buttons: &'a mut Vec<(Rect, KeyCode)>,
        bg: ratatui::style::Color,
    ) -> Self {
        frame.buffer_mut().set_style(space, Style::new().bg(bg));
        Self {
            frame,
            space,
            buttons,
        }
    }
    fn piece(&mut self, text: String, style: Style) -> Rect {
        let mut area = self.space;
        let line = Line::styled(text, style);
        area.width = area.width.min(line.width() as u16);
        self.frame.render_widget(line, area);
        self.space.x += area.width;
        self.space.width -= area.width;
        area
    }
    fn label(&mut self, text: String, color: ratatui::style::Color) {
        self.piece(text, Style::new().fg(color));
    }
    fn button(&mut self, key: KeyCode, text: impl Into<String>, selected: bool) {
        let style = if selected {
            emphasis(ACCENT).underlined()
        } else {
            Style::new().fg(MUTED)
        };
        let hit = self.piece(text.into(), style);
        self.buttons.push((hit, key));
    }
}
