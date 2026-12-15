//! Search replays and real components without entering the application's command menu.
use super::scenes::Scene;
use crate::{
    i18n::{Locale, ui},
    text::shorten,
    theme::{ACCENT, FOCUS, MUTED, PANEL, SIDEBAR, SURFACE_TEXT, emphasis},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    Replay,
    Roster,
    Composer,
    Queue,
    Commands,
    Permissions,
    Memory,
    Model,
    Thinking,
    Setup,
    Providers,
    Language,
    Messages,
    Output,
    Status,
    Notifications,
    Help,
    Failure,
}

type Title = fn(Locale) -> &'static str;
#[derive(Clone, Copy)]
pub(super) struct Example {
    pub part: Part,
    pub id: &'static str,
    name: Title,
    shortcut: &'static str,
}

impl Example {
    const fn new(part: Part, id: &'static str, name: Title, shortcut: &'static str) -> Self {
        Self {
            part,
            id,
            name,
            shortcut,
        }
    }

    pub fn title(self) -> &'static str {
        (self.name)(ui())
    }
}

use Part::*;
pub(super) const EXAMPLES: &[Example] = &[
    Example::new(Replay, "sidebar", Locale::lab_part_sidebar, "F6  ·  F7"),
    Example::new(
        Replay,
        "job-view",
        Locale::lab_part_job_view,
        "F5  ·  /jobs",
    ),
    Example::new(
        Replay,
        "job-stop",
        Locale::lab_part_job_stop,
        "/jobs cancel",
    ),
    Example::new(
        Roster,
        "agent-picker",
        Locale::lab_part_agent_picker,
        "/agents",
    ),
    Example::new(Composer, "composer", Locale::lab_part_composer, ""),
    Example::new(Queue, "queue", Locale::lab_part_queue, "Alt+↑"),
    Example::new(Commands, "commands", Locale::lab_part_commands, "/"),
    Example::new(Replay, "question", Locale::lab_part_question, "ask_user"),
    Example::new(Replay, "approval", Locale::lab_part_approval, "F2"),
    Example::new(
        Permissions,
        "permissions",
        Locale::lab_part_permissions,
        "F3  ·  /permissions",
    ),
    Example::new(Memory, "memory", Locale::lab_part_memory, "F4  ·  /memory"),
    Example::new(Model, "model", Locale::lab_part_model, "/model"),
    Example::new(Thinking, "thinking", Locale::lab_part_thinking, "/thinking"),
    Example::new(Setup, "setup", Locale::lab_part_setup, ""),
    Example::new(Providers, "providers", Locale::lab_part_providers, ""),
    Example::new(Language, "language", Locale::lab_part_language, "/language"),
    Example::new(Messages, "messages", Locale::lab_part_messages, "/messages"),
    Example::new(Output, "output", Locale::lab_part_output, ""),
    Example::new(
        Status,
        "statusline",
        Locale::lab_part_statusline,
        "/statusline",
    ),
    Example::new(
        Notifications,
        "notifications",
        Locale::lab_part_notifications,
        "/notifications",
    ),
    Example::new(Help, "help", Locale::lab_part_help, "Ctrl+P  ·  /help"),
    Example::new(Failure, "failure", Locale::lab_part_failure, ""),
];

#[derive(Clone, Copy)]
pub(super) enum Destination {
    Replay(usize),
    Example(Example),
    Close,
}

struct Item<'a> {
    dest: Destination,
    title: &'static str,
    id: &'a str,
    hint: String,
}

#[derive(Default)]
pub(super) struct Catalog {
    query: String,
    stories: bool,
    index: usize,
    hits: Vec<(Rect, Destination)>,
    tabs: Vec<(Rect, bool)>,
}

impl Catalog {
    pub fn at(replay: &super::replay::Replay) -> Self {
        let id = replay.example.map(|e| e.id).or_else(|| {
            replay
                .scene()
                .checkpoints
                .iter()
                .find_map(|&(id, frame)| (frame == replay.cursor).then_some(id))
        });
        let component = id.and_then(|id| EXAMPLES.iter().position(|e| e.id == id));
        Self {
            index: component.unwrap_or(replay.index),
            stories: component.is_none(),
            ..Self::default()
        }
    }

    fn matches<'a>(&self, scenes: &'a [Scene]) -> Vec<Item<'a>> {
        let q = self.query.trim().trim_start_matches('/').to_lowercase();
        let mut rows = Vec::new();
        if !self.stories || !q.is_empty() {
            for &e in EXAMPLES {
                if q.is_empty()
                    || e.id.contains(&q)
                    || e.shortcut.to_lowercase().contains(&q)
                    || [Locale::Zh, Locale::En]
                        .into_iter()
                        .any(|l| (e.name)(l).to_lowercase().contains(&q))
                {
                    rows.push(Item {
                        dest: Destination::Example(e),
                        title: e.title(),
                        id: e.id,
                        hint: e.shortcut.to_owned(),
                    });
                }
            }
        }
        if self.stories || !q.is_empty() {
            for (index, scene) in scenes.iter().enumerate() {
                let mut names = scene
                    .tools
                    .iter()
                    .chain(scene.actions.iter().filter(|a| !scene.tools.contains(a)))
                    .map(String::as_str)
                    .collect::<Vec<_>>();
                names.sort_by_key(|name| !name.contains(&q));
                let hint = names.join("  ");
                if hint.contains(&q)
                    || scene.id.contains(&q)
                    || scene.title().to_lowercase().contains(&q)
                {
                    rows.push(Item {
                        dest: Destination::Replay(index),
                        title: scene.title(),
                        id: scene.id,
                        hint,
                    });
                }
            }
        }
        if !q.is_empty() {
            rows.sort_by_key(|entry| {
                (
                    entry.id != q,
                    !entry.id.starts_with(&q),
                    !matches!(entry.dest,Destination::Replay(i) if scenes[i].tools.contains(&q)),
                )
            });
        }
        rows
    }

    fn section(&mut self, stories: bool) {
        self.stories = stories;
        self.index = 0;
        self.query.clear();
    }

    pub fn input(&mut self, event: &Event, scenes: &[Scene]) -> Option<Destination> {
        use KeyCode::*;
        let key = match event {
            Event::Key(k) if k.kind != KeyEventKind::Release => k.code,
            Event::Mouse(m) => match m.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    let pos = Position::new(m.column, m.row);
                    if let Some(&(_, stories)) =
                        self.tabs.iter().find(|(area, _)| area.contains(pos))
                    {
                        self.section(stories);
                        return None;
                    }
                    return self
                        .hits
                        .iter()
                        .find(|(area, _)| area.contains(pos))
                        .map(|(_, d)| *d);
                }
                MouseEventKind::ScrollDown => Down,
                MouseEventKind::ScrollUp => Up,
                _ => return None,
            },
            _ => return None,
        };
        let page = self.hits.len().max(1);
        match key {
            Esc | F(8) => return Some(Destination::Close),
            Tab | BackTab | Left | Right => self.section(!self.stories),
            Home => self.index = 0,
            End => self.index = usize::MAX,
            Up => self.index = self.index.saturating_sub(1),
            Down => self.index = self.index.saturating_add(1),
            PageUp => self.index = self.index.saturating_sub(page),
            PageDown => self.index = self.index.saturating_add(page),
            Enter => return self.matches(scenes).get(self.index).map(|i| i.dest),
            Backspace => {
                self.query.pop();
                self.index = 0;
            }
            Char(c) if !c.is_control() && self.query.len() < 80 => {
                self.query.push(c);
                self.index = 0;
            }
            _ => {}
        }
        None
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>, scenes: &[Scene]) {
        let screen = frame.area();
        self.tabs.clear();
        self.hits.clear();
        if screen.is_empty() {
            return;
        }
        let t = ui();
        let w = screen.width.min(94);
        let x = (screen.width - w) / 2;
        let entries = self.matches(scenes);
        let title = screen.height >= 10;
        let spare = screen
            .height
            .saturating_sub(EXAMPLES.len().max(scenes.len()) as u16 + 7);
        let pad = (spare / 3).min(4);
        let mut y = pad;
        let row = |y| Rect::new(x, y, w, 1).intersection(screen);
        if title {
            frame.render_widget(
                Line::from(vec![
                    Span::styled("  kuku  /  UI Lab", emphasis(ACCENT)),
                    Span::styled(format!("    {}", t.lab_preview()), Style::new().fg(MUTED)),
                ]),
                row(y),
            );
            y += 1 + u16::from(screen.height > 16);
        }
        let searching = !self.query.is_empty();
        let mut left = x;
        for (stories, label, count) in [
            (false, t.lab_components(), EXAMPLES.len()),
            (true, t.lab_stories(), scenes.len()),
        ] {
            let text = if w >= 44 {
                format!("  {label}  {count}  ")
            } else {
                format!(" {label} ")
            };
            let style = if !searching && self.stories == stories {
                emphasis(ACCENT).underlined()
            } else {
                Style::new().fg(MUTED)
            };
            let line = Line::styled(text, style);
            let area = Rect::new(left, y, line.width() as u16, 1).intersection(row(y));
            self.tabs.push((area, stories));
            frame.render_widget(line, area);
            left += area.width;
        }
        y += 1 + u16::from(screen.height > 16);
        let text = if searching {
            format!("  /  {}▏", self.query)
        } else {
            format!("  /  {}", t.lab_find())
        };
        frame.render_widget(
            Paragraph::new(text).style(
                Style::new()
                    .fg(if searching { SURFACE_TEXT } else { MUTED })
                    .bg(PANEL),
            ),
            row(y),
        );
        y += 1 + u16::from(screen.height > 12);
        let available = usize::from(screen.height.saturating_sub(y + 1));
        let len = entries.len();
        self.index = self.index.min(len.saturating_sub(1));
        let start = self
            .index
            .saturating_sub(available / 2)
            .min(len.saturating_sub(available));
        if len == 0 && available > 0 {
            frame.render_widget(
                Line::styled(
                    format!("  {}", t.label_no_matches()),
                    Style::new().fg(MUTED),
                ),
                row(y),
            );
        }
        for (i, item) in entries.into_iter().enumerate().skip(start).take(available) {
            let active = i == self.index;
            let mark = if active { "›" } else { " " };
            let base = if active {
                emphasis(SURFACE_TEXT).bg(FOCUS)
            } else {
                Style::new().fg(SURFACE_TEXT)
            };
            let mut line = Line::styled(format!("  {mark} "), emphasis(ACCENT));
            let title_w = usize::from(w.saturating_sub(4)).min(if w >= 60 { 32 } else { 23 });
            let name = shorten(item.title, title_w);
            let spaces = title_w.saturating_sub(Line::raw(&name).width());
            line.push_span(Span::styled(name, base));
            let tail = if w >= 56 {
                format!("{:14}  {}", item.id, item.hint)
            } else {
                item.id.to_owned()
            };
            line.push_span(Span::styled(
                format!(
                    "{}  {}",
                    " ".repeat(spaces),
                    shorten(&tail, usize::from(w).saturating_sub(title_w + 6))
                ),
                Style::new().fg(if active { SURFACE_TEXT } else { MUTED }),
            ));
            let area = row(y);
            self.hits.push((area, item.dest));
            frame.render_widget(Paragraph::new(line).style(base), area);
            y += 1;
        }
        let info = format!(
            "  Tab  ·  ↑↓   Enter {}   Esc {}     {}/{}     F10  中文 / EN    Ctrl+C {}",
            t.lab_open(),
            t.lab_back(),
            (self.index + 1).min(len),
            len,
            t.lab_exit()
        );
        frame.render_widget(
            Paragraph::new(info).style(Style::new().fg(MUTED).bg(SIDEBAR)),
            row(screen.height - 1),
        );
    }
}
