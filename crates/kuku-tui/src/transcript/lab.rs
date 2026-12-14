//! A local view over the same transcript reducer as the normal client.
//! Playback has no transport. The live path can change view state only.
mod colors;
mod draft;
mod layout;
mod scenes;
#[cfg(test)]
mod tests;

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use std::io;
use std::time::{Duration, Instant};

use super::Transcript;
use crate::app::Address;
use crate::i18n::{Locale, ui};
use crate::theme::{
    ACCENT, FOCUS, MUTED, PANEL, Palette, SIDEBAR, SURFACE_TEXT, WARNING, emphasis,
};
use layout::Viewer;
use scenes::{Scene, Step};

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[derive(Default)]
struct Search {
    query: String,
    index: usize,
    first: usize,
    hits: Vec<Rect>,
}

struct Replay {
    scenes: Vec<Scene>,
    index: usize,
    transcript: Transcript,
    draft: draft::Draft,
    cursor: usize,
    deadline: Option<Instant>,
    search: Option<Search>,
}

impl Replay {
    fn new(id: Option<&str>, frame: Option<usize>) -> io::Result<Self> {
        let scenes = scenes::all();
        let index = if let Some(id) = id {
            scenes.iter().position(|s| s.id == id).ok_or_else(|| {
                invalid(format!(
                    "--scene {id} · {}",
                    scenes.iter().map(|s| s.id).collect::<Vec<_>>().join(", ")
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
            search: None,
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
        self.search = None;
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
    replay: Option<Replay>,
    view: Viewer,
    address: Option<Address>,
    locale: Locale,
    colors: colors::Colors,
    baseline: Palette,
    help: bool,
    buttons: Vec<(Rect, KeyCode)>,
}

impl Lab {
    pub(crate) fn new(
        live: bool,
        id: Option<&str>,
        frame: Option<usize>,
        style: u8,
    ) -> io::Result<Self> {
        Ok(Self {
            replay: if live {
                None
            } else {
                Some(Locale::Zh.using(|| Replay::new(id, frame))?)
            },
            view: Viewer::new(style),
            address: None,
            locale: Locale::Zh,
            colors: colors::Colors::default(),
            baseline: Palette::default(),
            help: false,
            buttons: Vec::new(),
        })
    }

    pub(crate) fn live_palette(&self) -> Option<&Palette> {
        self.colors.preview.as_ref()
    }

    pub(crate) fn next_frame(&self) -> Option<Duration> {
        self.replay
            .as_ref()?
            .deadline
            .map(|d| d.saturating_duration_since(Instant::now()))
    }

    pub(crate) fn advance(&mut self) {
        let r = self.replay.as_mut().expect("offline playback");
        self.locale.using(|| r.seek(r.cursor + 1));
        r.schedule();
    }

    pub(crate) fn input(&mut self, input: &Event) -> bool {
        self.locale.using(|| self.sample_input(input))
    }

    fn sample_input(&mut self, input: &Event) -> bool {
        use KeyCode::*;
        let r = self.replay.as_mut().unwrap();
        if r.search.is_none() && !self.colors.compare && r.draft.input(input) {
            r.deadline = None;
            self.help = false;
            return true;
        }
        let key = match input {
            Event::Key(k) if k.kind != KeyEventKind::Release => {
                if k.code == Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    return false;
                }
                k.code
            }
            Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                let point = Position::new(m.column, m.row);
                if let Some((_, key)) = self.buttons.iter().find(|(area, _)| area.contains(point)) {
                    *key
                } else {
                    if self.colors.compare {
                        return true;
                    }
                    if let Some(search) = r.search.as_mut() {
                        if let Some(i) = search.hits.iter().position(|area| area.contains(point)) {
                            let row = search.first + i;
                            if let Some((index, _)) =
                                Replay::matches(&r.scenes, &search.query).get(row)
                            {
                                r.change(*index);
                                self.view.reset();
                            }
                        }
                    } else if self.view.mouse(m, Some(&mut r.transcript)) {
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
            Event::Mouse(m) if r.search.is_none() => {
                if self.view.mouse(m, Some(&mut r.transcript)) {
                    r.deadline = None;
                }
                return true;
            }
            Event::Mouse(m) if m.kind == MouseEventKind::ScrollUp => Up,
            Event::Mouse(m) if m.kind == MouseEventKind::ScrollDown => Down,
            _ => return true,
        };
        if let Some(search) = &mut r.search {
            let results = Replay::matches(&r.scenes, &search.query);
            match key {
                Esc => r.search = None,
                Enter if let Some(&(index, _)) = results.get(search.index) => {
                    r.change(index);
                    self.view.reset();
                }
                Up => search.index = search.index.saturating_sub(1),
                Down => search.index = (search.index + 1).min(results.len().saturating_sub(1)),
                Char(c) if search.query.len() < 80 => {
                    search.query.push(c);
                    search.index = 0;
                }
                Backspace => {
                    search.query.pop();
                    search.index = 0;
                }
                _ => {}
            }
            return true;
        }
        let key = match key {
            Char(c) => Char(c.to_ascii_lowercase()),
            key => key,
        };
        if self.colors.input(key) {
            r.deadline = None;
            return true;
        }
        if self.colors.compare
            && !matches!(
                key,
                Char('q' | 'l') | Up | Down | PageUp | PageDown | Home | End
            )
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
            Esc | Char('q') => return false,
            Char(c @ '0'..='3') => {
                r.deadline = None;
                self.view.change(c as u8 - b'0');
            }
            Left | Right => {
                let n = r.scenes.len();
                r.change((r.index + if key == Right { 1 } else { n - 1 }) % n);
                self.view.reset();
            }
            Char('/') => {
                r.deadline = None;
                r.search = Some(Search::default());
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
            Char('l') => {
                self.locale = if self.locale == Locale::Zh {
                    Locale::En
                } else {
                    Locale::Zh
                };
                let cursor = r.cursor;
                r.cursor = 0;
                r.transcript = Transcript::default();
                self.locale.using(|| r.seek(cursor));
                self.view.invalidate();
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

    pub(crate) fn live_input(&mut self, event: &Event) -> bool {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => {
                match key.code {
                    KeyCode::Char('c') if key.modifiers == KeyModifiers::ALT => self.colors.cycle(),
                    KeyCode::Char('t') if key.modifiers == KeyModifiers::ALT => {
                        self.colors.switch_light()
                    }
                    KeyCode::F(8) => self.view.change(self.view.style % 3 + 1),
                    KeyCode::F(9) => self.view.change(0),
                    KeyCode::F(10) if self.view.style != 0 => {
                        self.view.key(KeyCode::Char('a'), None)
                    }
                    _ => return false,
                }
                true
            }
            Event::Mouse(m) if self.view.style != 0 => self.view.live_mouse(m),
            _ => false,
        }
    }

    pub(crate) fn live_header(&mut self, frame: &mut Frame<'_>, area: Rect) -> Rect {
        let [bar, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
        let t = ui();
        let line = Line::from(vec![
            Span::styled(
                format!(" UI LAB  ·  {}   ", t.lab_live()),
                emphasis(WARNING),
            ),
            Span::styled(
                format!(
                    "{} {}   ",
                    self.view.style,
                    styles()[self.view.style as usize]
                ),
                emphasis(ACCENT),
            ),
            Span::raw(format!(
                "F8 {}   F9 {}   Alt+C {}   Alt+T {}   F10 {}",
                t.lab_style(),
                t.lab_original(),
                if self.colors.preview.is_some() {
                    self.colors.name()
                } else {
                    t.lab_palette()
                },
                if self.colors.light {
                    t.lab_light()
                } else {
                    t.lab_dark()
                },
                self.view.all_label()
            )),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(Style::new().fg(MUTED).bg(PANEL)),
            bar,
        );
        body
    }

    pub(crate) fn draw_live(
        &mut self,
        frame: &mut Frame<'_>,
        body: Rect,
        transcript: &mut Transcript,
        active: &Address,
    ) -> bool {
        if self.address.as_ref() != Some(active) {
            self.address = Some(active.clone());
            self.view.reset();
        }
        if self.view.style == 0 || transcript.recent.records.is_empty() {
            return false;
        }
        self.view.draw(frame, body, transcript);
        true
    }

    pub(crate) fn draw_sample(&mut self, frame: &mut Frame<'_>) {
        self.locale.using(|| {
            self.buttons.clear();
            if self.colors.compare {
                let r = self.replay.as_mut().expect("offline comparison");
                self.colors
                    .board(frame, &mut self.view, r, &mut self.buttons);
            } else {
                self.draw(frame);
                self.colors
                    .preview
                    .as_ref()
                    .unwrap_or(&self.baseline)
                    .apply(frame.buffer_mut());
            }
        });
    }

    fn draw(&mut self, frame: &mut Frame<'_>) {
        use KeyCode::*;
        let r = self.replay.as_mut().expect("offline replay");
        let area = frame.area();
        let t = ui();
        let w = area.width;
        let help = if self.help && r.search.is_none() {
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
        if let Some(search) = &mut r.search {
            let entries = Replay::matches(&r.scenes, &search.query);
            let [query, items] =
                Layout::vertical([Constraint::Length(2), Constraint::Fill(1)]).areas(content);
            frame.render_widget(
                Paragraph::new(format!("  /  {}   {}▏", t.lab_find(), search.query))
                    .style(emphasis(ACCENT)),
                query,
            );
            let start = search.index.saturating_sub(usize::from(items.height) / 2);
            let mut lines = vec![];
            search.first = start;
            search.hits.clear();
            for (row, (i, tools)) in entries
                .iter()
                .enumerate()
                .skip(start)
                .take(items.height as usize)
            {
                search.hits.push(Rect::new(
                    items.x,
                    items.y + lines.len() as u16,
                    items.width,
                    1,
                ));
                let s = &r.scenes[*i];
                let picked = row == search.index;
                let label = format!(
                    "  {} {:02}   {:10}  {}    ",
                    if picked { "›" } else { " " },
                    i + 1,
                    s.id,
                    s.title()
                );
                lines.push(
                    Line::from(vec![
                        Span::styled(label, emphasis(if picked { ACCENT } else { SURFACE_TEXT })),
                        Span::styled(tools.clone(), Style::new().fg(MUTED)),
                    ])
                    .style(if picked {
                        Style::new().bg(FOCUS)
                    } else {
                        Style::new()
                    }),
                );
            }
            if entries.is_empty() {
                lines.push(t.label_no_matches().into());
            }
            frame.render_widget(Paragraph::new(lines), items);
            frame.render_widget(
                Paragraph::new(format!(
                    "  ↑↓   Enter {}   Esc {}",
                    t.lab_scene(),
                    t.lab_back()
                ))
                .style(Style::new().fg(MUTED)),
                foot,
            );
            self.buttons.clear();
            return;
        }

        r.draw_body(frame, content, &mut self.view);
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
                (Char('/'), "/", t.lab_find()),
                (Tab, "↑↓/Tab", t.lab_select()),
                (Enter, "Enter", t.lab_inspect()),
                (Char('a'), "A", self.view.all_label()),
                (Char('e'), "E", t.lab_try_draft()),
                (Char('p'), "P", t.lab_compare()),
                (Char('t'), "T", mode),
                (Char('d'), "D", self.colors.depth_label()),
                (Char('l'), "L", locale),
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
        let rname = if w >= 132 {
            format!("{}   {}", t.lab_offline(), r.scene().id)
        } else if w > 67 {
            r.scene().id.to_owned()
        } else {
            String::new()
        };
        if !rname.is_empty() {
            strip.button(Char('/'), format!("  {rname}    "), false);
        }
        for i in [1, 2, 3, 0] {
            let name = styles()[i];
            let text = if w >= 72 {
                format!(" {i} {name}  ")
            } else {
                format!(" {i} ")
            };
            strip.button(
                Char(char::from(b'0' + i as u8)),
                text,
                self.view.style as usize == i,
            );
        }
        if w >= 38 {
            strip.button(Char('c'), format!("  C {}  ", self.colors.name()), false);
        }
        if w >= 114 {
            strip.button(Char('p'), format!("  P {}  ", t.lab_compare()), false);
        }
        let help = format!("  ? {}  ", t.lab_help());
        let quit = format!(" Q {}  ", t.lab_exit());
        let n = r.scene().steps.len();
        let play = if r.deadline.is_some() {
            t.lab_pause()
        } else if r.cursor == n {
            t.lab_replay()
        } else {
            t.lab_play()
        };
        let mut right = vec![(Char('?'), help)];
        if w >= 40 {
            right.push((Char('q'), quit));
        }
        for (key, label) in [
            (Char(' '), format!(" Space {play} ")),
            (
                Char(']'),
                format!("  {} {}/{n}   ", t.lab_frame(), r.cursor),
            ),
            (Char('/'), format!("  / {}  ", t.lab_scene())),
        ] {
            let size: usize = right
                .iter()
                .map(|(_, s)| Line::raw(s.as_str()).width())
                .sum();
            if size + Line::raw(label.as_str()).width() > usize::from(strip.space.width) {
                break;
            }
            right.insert(0, (key, label));
        }
        let size: usize = right
            .iter()
            .map(|(_, s)| Line::raw(s.as_str()).width())
            .sum();
        let free = usize::from(strip.space.width).saturating_sub(size);
        if free > 0 {
            strip.label(" ".repeat(free), MUTED);
        }
        for (key, label) in right {
            strip.button(key, label, false);
        }
    }
}

fn styles() -> [&'static str; 4] {
    let t = ui();
    [
        t.lab_original(),
        t.lab_flow(),
        t.lab_terminal(),
        t.lab_reader(),
    ]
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
