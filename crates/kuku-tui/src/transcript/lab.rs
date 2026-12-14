//! A local view over the same transcript reducer as the normal client.
//! Playback has no transport. The live path can change view state only.
mod catalog;
mod colors;
mod components;
mod draft;
mod fixtures;
mod layout;
mod scenes;
mod styles;
pub(crate) use styles::WorkspaceView;
#[cfg(test)]
mod tests;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use std::io;
use std::time::{Duration, Instant};

use super::Transcript;
use crate::i18n::{Locale, ui};
use crate::theme::{ACCENT, MUTED, PANEL, Palette, SIDEBAR, emphasis};
use catalog::{Catalog, Destination, EXAMPLES};
use components::Preview;
use layout::Viewer;
use scenes::{Scene, Step};

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

struct Replay {
    scenes: Vec<Scene>,
    index: usize,
    transcript: Transcript,
    draft: draft::Draft,
    cursor: usize,
    deadline: Option<Instant>,
}

impl Replay {
    fn new(id: Option<&str>, frame: Option<usize>) -> io::Result<Self> {
        let scenes = scenes::all();
        let index = if let Some(id) = id {
            scenes.iter().position(|s| s.id == id).ok_or_else(|| {
                invalid(format!(
                    "--scene {id} · {}",
                    EXAMPLES
                        .iter()
                        .map(|e| e.id)
                        .chain(scenes.iter().map(|s| s.id))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?
        } else {
            0
        };
        let count = scenes[index].steps.len();
        let frame = frame.unwrap_or(count);
        if !(1..=count).contains(&frame) {
            return Err(invalid(format!("--frame {frame} · 1..={count}")));
        }
        let mut out = Self {
            scenes,
            index,
            transcript: Transcript::default(),
            draft: draft::Draft::default(),
            cursor: 0,
            deadline: None,
        };
        out.seek(frame);
        Ok(out)
    }

    fn scene(&self) -> &Scene {
        &self.scenes[self.index]
    }

    fn seek(&mut self, frame: usize) {
        self.deadline = None;
        let frame = frame.clamp(1, self.scene().steps.len());
        if frame < self.cursor {
            self.transcript = Transcript::default();
            self.cursor = 0;
        }
        for step in &self.scenes[self.index].steps[self.cursor..frame] {
            step.apply(&mut self.transcript);
        }
        self.cursor = frame;
    }

    fn schedule(&mut self) {
        if let Some(step) = self.scene().steps.get(self.cursor) {
            let ms = match step {
                Step::Live { event, .. } if event["type"] == "text" => 205,
                Step::Live { .. } => 350,
                Step::Commit(_) => 570,
            };
            self.deadline = Some(Instant::now() + Duration::from_millis(ms));
        }
    }

    fn change(&mut self, index: usize) {
        self.index = index;
        self.cursor = 0;
        self.transcript = Transcript::default();
        self.seek(self.scene().steps.len());
    }

    fn matches(scenes: &[Scene], query: &str) -> Vec<(usize, String)> {
        let q = query.trim().to_lowercase();
        let mut matches = scenes
            .iter()
            .enumerate()
            .filter_map(|(index, s)| {
                let mut names = Vec::new();
                let mut direct = false;
                for step in &s.steps {
                    let Step::Commit(entry) = step else {
                        continue;
                    };
                    if entry.kind == kuku_client::HistoryKind::ToolCall
                        && let Some(name) = entry.details.get("tool").and_then(|v| v.as_str())
                    {
                        direct |= name == q;
                        if !names.contains(&name) {
                            names.push(name);
                        }
                    }
                    if let Some(actions) = entry
                        .details
                        .get("structured")
                        .and_then(|v| v["actions"].as_array())
                    {
                        for action in actions {
                            if let Some(name) = action["tool"].as_str()
                                && !names.contains(&name)
                            {
                                names.push(name);
                            }
                        }
                    }
                }
                names.sort_by_key(|name| !name.contains(&q));
                let list = names.join("  ");
                (list.contains(&q) || s.id.contains(&q) || s.title().to_lowercase().contains(&q))
                    .then_some((s.id != q, !direct, index, list))
            })
            .collect::<Vec<_>>();
        matches.sort_by_key(|(scene, tool, ..)| (*scene, *tool));
        matches
            .into_iter()
            .map(|(_, _, index, list)| (index, list))
            .collect()
    }
}

pub(crate) struct Lab {
    replay: Replay,
    catalog: Option<Catalog>,
    preview: Option<Box<Preview>>,
    view: Viewer,
    locale: Locale,
    colors: colors::Colors,
    baseline: Palette,
    help: bool,
    buttons: Vec<(Rect, KeyCode)>,
}

impl Lab {
    pub(crate) fn new(id: Option<&str>, frame: Option<usize>, style: u8) -> io::Result<Self> {
        let example = EXAMPLES.iter().copied().find(|e| Some(e.id) == id);
        if example.is_some() && frame.is_some() {
            return Err(invalid(ui().lab_no_frame().into()));
        }
        Ok(Self {
            preview: example.map(|e| Locale::Zh.using(|| Preview::new(e))),
            catalog: None,
            replay: Locale::Zh.using(|| Replay::new(id.filter(|_| example.is_none()), frame))?,
            view: Viewer::new(style),
            locale: Locale::Zh,
            colors: colors::Colors::default(),
            baseline: Palette::default(),
            help: false,
            buttons: Vec::new(),
        })
    }

    pub(crate) fn next_frame(&self) -> Option<Duration> {
        if self.catalog.is_some() {
            return None;
        }
        if let Some(preview) = &self.preview {
            return preview.refresh.then_some(Duration::ZERO);
        }
        self.replay
            .deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
    }

    pub(crate) fn advance(&mut self) {
        if let Some(preview) = &mut self.preview {
            preview.refresh = false;
            return;
        }
        let r = &mut self.replay;
        self.locale.using(|| r.seek(r.cursor + 1));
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
        self.catalog = Some(match &self.preview {
            Some(preview) => Catalog::component(preview.example),
            None => Catalog::replay(r.index),
        });
    }

    fn sample_input(&mut self, input: &Event, screen: &ratatui::buffer::Buffer) -> bool {
        use KeyCode::*;
        if matches!(input,Event::Key(k) if k.kind != KeyEventKind::Release && k.modifiers.contains(KeyModifiers::CONTROL) && k.code == Char('c'))
        {
            return false;
        }
        let key = styles::control(input, &self.buttons);
        if self.view.comparing() {
            self.view.compare(key);
            return true;
        }
        if key == Some(F(10)) {
            self.toggle_locale();
            return true;
        }
        if let Some(catalog) = &mut self.catalog {
            let r = &mut self.replay;
            if let Some(dest) = catalog.input(input, &r.scenes) {
                self.catalog = None;
                match dest {
                    Destination::Close => {}
                    Destination::Replay(i) => {
                        self.preview = None;
                        if i != r.index {
                            r.change(i);
                            self.view.reset();
                        }
                    }
                    Destination::Example(e) => {
                        if self
                            .preview
                            .as_ref()
                            .is_none_or(|p| p.example.part != e.part)
                        {
                            self.preview = Some(Preview::new(e));
                        }
                    }
                }
            }
            return true;
        }
        if key == Some(F(8)) {
            self.open_catalog();
            return true;
        }
        if !self.colors.compare
            && self.preview.as_ref().is_none_or(|p| p.has_conversation())
            && self.view.compare(key)
        {
            self.replay.deadline = None;
            self.help = false;
            return true;
        }
        let Some(preview) = &mut self.preview else {
            return self.story_input(input);
        };
        if matches!(input, Event::Mouse(_))
            || matches!(input, Event::Key(k) if k.modifiers == KeyModifiers::ALT)
        {
            match key {
                Some(Char('r')) => {
                    self.preview = Some(Preview::new(preview.example));
                    return true;
                }
                Some(Char('p')) => return self.colors.input(Char('d')),
                Some(k @ Char('c' | 't')) => return self.colors.input(k),
                _ => {}
            }
        }
        if !preview.input(input, screen) {
            self.open_catalog();
        }
        true
    }

    fn toggle_locale(&mut self) {
        self.locale = if self.locale == Locale::Zh {
            Locale::En
        } else {
            Locale::Zh
        };
        if let Some(preview) = &mut self.preview {
            preview.language(self.locale);
        }
        let r = &mut self.replay;
        let cursor = r.cursor;
        r.cursor = 0;
        r.transcript = Transcript::default();
        self.locale.using(|| r.seek(cursor));
        self.view.invalidate();
    }

    fn story_input(&mut self, input: &Event) -> bool {
        use KeyCode::*;
        let r = &mut self.replay;
        if !self.colors.compare && r.draft.input(input) {
            r.deadline = None;
            self.help = false;
            return true;
        }
        let key = match input {
            Event::Key(k) if k.kind != KeyEventKind::Release => k.code,
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let point = Position::new(m.column, m.row);
                if let Some((_, key)) = self.buttons.iter().find(|(area, _)| area.contains(point)) {
                    *key
                } else {
                    if self.colors.compare {
                        return true;
                    }
                    if self.view.mouse(m, Some(&mut r.transcript)) {
                        r.deadline = None;
                    }
                    return true;
                }
            }
            Event::Mouse(m) if self.colors.compare => match m.kind {
                MouseEventKind::ScrollUp => Up,
                MouseEventKind::ScrollDown => Down,
                _ => return true,
            },
            Event::Mouse(m) => {
                if self.view.mouse(m, Some(&mut r.transcript)) {
                    r.deadline = None;
                }
                return true;
            }
            _ => return true,
        };
        let key = match key {
            Char(c) => Char(c.to_ascii_lowercase()),
            key => key,
        };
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
                r.draft.focused = true;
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
                r.change((r.index + if key == Right { 1 } else { n - 1 }) % n);
                self.view.reset();
            }
            Char(' ' | 'r') => {
                if key == Char('r') || r.deadline.is_none() {
                    if key == Char('r') || r.cursor == r.scene().steps.len() {
                        r.seek(1);
                        self.view.reset();
                    }
                    r.schedule();
                } else {
                    r.deadline = None;
                }
            }
            Char('[' | ']') => {
                r.seek(if key == Char('[') {
                    r.cursor.saturating_sub(1)
                } else {
                    r.cursor + 1
                });
                self.view.follow();
            }
            Up | Down if !self.colors.compare && self.view.can_select() => {
                r.deadline = None;
                self.view.key(if key == Up { BackTab } else { Tab }, None);
            }
            _ => {
                r.deadline = None;
                self.view.key(key, Some(&mut r.transcript));
            }
        }
        true
    }

    pub(crate) fn draw_sample(&mut self, frame: &mut Frame<'_>) {
        self.locale.using(|| {
            self.buttons.clear();
            if let Some(catalog) = &mut self.catalog {
                catalog.draw(frame, &self.replay.scenes);
            } else if let Some(preview) = &mut self.preview {
                preview.draw(frame, &self.view, &self.colors, &mut self.buttons);
            } else if self.colors.compare {
                let r = &mut self.replay;
                self.colors
                    .board(frame, &mut self.view, r, &mut self.buttons);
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
        let [content, keys, foot] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(help),
            Constraint::Length(1),
        ])
        .areas(area);
        r.draw_body(frame, content, &mut self.view);
        if self.view.comparing() {
            styles::chooser(
                &mut Strip::new(frame, foot, &mut self.buttons, SIDEBAR),
                self.view.style,
            );
            return;
        }
        if r.draft.focused {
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
                (Char('a'), "A", self.view.all_label()),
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
        strip.button(F(8), format!(" F8 {}  ", t.lab_catalog()), false);
        strip.button(F(9), format!(" F9 {}  ", t.lab_style()), false);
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
        let current = &styles::names()[self.view.style as usize];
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
