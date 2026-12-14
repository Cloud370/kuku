//! Three conversations over one set of real Records. Keep selection by tool call, never by row.
use std::collections::VecDeque;

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use kuku_client::{DelegationStatus, InputSource};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::super::{Body, Key, Record, ScriptDetail, Tool, ToolDetails, Transcript, turn_summary};
use crate::i18n::{Locale, ui};
use crate::markup::{conversation_markdown, file_source, render_literal, wrap};
use crate::text::{cap, shorten_middle, single_line};
use crate::theme::{
    ACCENT, BACKGROUND, CODE_BACKGROUND, ERROR, FOCUS, INPUT, MODEL, MUTED, PANEL, SURFACE_TEXT,
    TURN_RULE, USER, WARNING, emphasis,
};

#[derive(Default)]
struct Scroll {
    top: Option<usize>,
    max: usize,
    area: Rect,
}
impl Scroll {
    fn shift(&mut self, by: isize) {
        let pos = self
            .top
            .unwrap_or(self.max)
            .saturating_add_signed(by)
            .min(self.max);
        self.top = (pos != self.max).then_some(pos);
    }
}

#[derive(Clone)]
enum Target {
    Call(Key),
    Section(Key, ScriptDetail),
    Group(Vec<Key>),
}

struct Doc {
    key: Key,
    text: String,
    width: usize,
    locale: Locale,
    lines: Vec<Line<'static>>,
}

#[derive(Default)]
pub(super) struct Viewer {
    pub style: u8,
    live: bool,
    main: Scroll,
    hits: Vec<(Rect, Target)>,
    calls: Vec<(Key, ScriptDetail)>,
    selected: Option<Key>,
    section: Option<(Key, ScriptDetail)>,
    expanded: Vec<Key>,
    all: bool,
    reveal: bool,
    docs: VecDeque<Doc>,
}

impl Viewer {
    pub fn new(style: u8, live: bool) -> Self {
        Self {
            style,
            live,
            ..Self::default()
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.style, self.live);
    }

    pub fn invalidate(&mut self) {
        self.docs.clear();
    }

    pub fn change(&mut self, style: u8) {
        self.style = style;
        self.reveal = self.selected.is_some();
        self.hits.clear();
        self.main.top = None;
        self.invalidate();
    }

    pub fn follow(&mut self) {
        self.main.top = None;
        self.selected = None;
    }

    pub fn all_label(&self) -> &'static str {
        if self.all {
            ui().lab_close()
        } else {
            ui().lab_all()
        }
    }

    fn open(&self, key: &Key) -> bool {
        self.all ^ self.expanded.contains(key)
    }

    fn section(&self, key: &Key, initial: ScriptDetail) -> ScriptDetail {
        self.section
            .as_ref()
            .filter(|(k, _)| k == key)
            .map_or(initial, |(_, section)| *section)
    }

    fn focus(&mut self, key: Key, open: bool) {
        if open {
            if let Some(i) = self.expanded.iter().position(|k| *k == key) {
                self.expanded.remove(i);
            } else {
                self.expanded.push(key.clone());
            }
        }
        self.selected = Some(key);
        self.reveal = true;
    }

    pub fn live_mouse(&mut self, m: &MouseEvent) -> bool {
        let p = Position::new(m.column, m.row);
        if !self.main.area.contains(p) {
            return false;
        }
        // A custom projection never dispatches a link from the native view underneath.
        self.mouse(m, None);
        true
    }

    pub fn mouse(&mut self, m: &MouseEvent, native: Option<&mut Transcript>) -> bool {
        let point = Position::new(m.column, m.row);
        if let MouseEventKind::Down(MouseButton::Left) = m.kind {
            if let Some((_, target)) = self.hits.iter().find(|(area, _)| area.contains(point)) {
                match target.clone() {
                    Target::Call(key) => self.focus(key, true),
                    Target::Section(key, part) => {
                        self.selected = Some(key.clone());
                        let next = if matches!(part, ScriptDetail::Action(_))
                            && self.section.as_ref() == Some(&(key.clone(), part))
                        {
                            ScriptDetail::Source
                        } else {
                            part
                        };
                        self.section = Some((key, next));
                    }
                    Target::Group(keys) => {
                        let expand = !keys.iter().all(|k| self.open(k));
                        self.expanded.retain(|k| !keys.contains(k));
                        if expand != self.all {
                            self.expanded.extend(keys);
                        }
                        self.selected = None;
                    }
                }
                return true;
            }
        } else if matches!(
            m.kind,
            MouseEventKind::ScrollUp | MouseEventKind::ScrollDown
        ) {
            let by = if m.kind == MouseEventKind::ScrollDown {
                3
            } else {
                -3
            };
            if self.main.area.contains(point) {
                self.scroll(by, native);
                return true;
            }
        }
        false
    }

    fn scroll(&mut self, by: isize, native: Option<&mut Transcript>) {
        if self.style == 0
            && let Some(transcript) = native
        {
            let area = self.main.area;
            if by == isize::MAX {
                transcript.show_latest();
            } else {
                transcript.scroll(by.max(-10000), area.width as usize, area.height as usize);
            }
        } else {
            self.main.shift(by);
        }
    }

    fn active(&self) -> Option<&Key> {
        self.selected
            .as_ref()
            .or_else(|| self.calls.last().map(|(key, _)| key))
    }

    fn toggle_section(&mut self, key: &Key) {
        let Some((_, initial)) = self.calls.iter().find(|(k, _)| k == key) else {
            return;
        };
        let next = if self.section(key, *initial) == ScriptDetail::Return {
            ScriptDetail::Source
        } else {
            ScriptDetail::Return
        };
        self.section = Some((key.clone(), next));
    }

    pub fn key(&mut self, key: KeyCode, native: Option<&mut Transcript>) {
        use KeyCode::*;
        let page = isize::try_from(self.main.area.height.saturating_sub(2))
            .unwrap_or(1)
            .max(1);
        match key {
            Char('i') if self.style != 0 => {
                if let Some(key) = self.active().cloned() {
                    self.toggle_section(&key);
                    let expand = !self.open(&key);
                    self.focus(key, expand);
                }
            }
            Tab | BackTab if self.style != 0 && !self.calls.is_empty() => {
                let index = self
                    .calls
                    .iter()
                    .position(|(k, _)| Some(k) == self.selected.as_ref());
                let n = self.calls.len();
                let i = if key == Tab {
                    index.map_or(0, |i| (i + 1) % n)
                } else {
                    index.map_or(n - 1, |i| (i + n - 1) % n)
                };
                self.focus(self.calls[i].0.clone(), false);
            }
            Enter if self.style != 0 => {
                if let Some(k) = self.active() {
                    self.focus(k.clone(), true);
                }
            }
            Char('a') | Enter => {
                if self.style == 0
                    && let Some(native) = native
                {
                    self.all = native.toggle_details();
                } else {
                    self.all = !self.all;
                    self.expanded.clear();
                    self.reveal = true;
                }
            }
            _ => {
                let by = match key {
                    Home => isize::MIN,
                    End => isize::MAX,
                    Up => -1,
                    Down => 1,
                    PageUp => -page,
                    PageDown => page,
                    _ => return,
                };
                self.scroll(by, native);
            }
        }
    }

    fn markdown(&mut self, r: &Record, text: &str, width: usize) -> Vec<Line<'static>> {
        if let Some(doc) = self
            .docs
            .iter()
            .find(|d| d.key == r.key && d.width == width && d.locale == ui() && d.text == text)
        {
            return doc.lines.clone();
        }
        let lines = conversation_markdown(text, width, super::super::MAX_VISUAL_ROWS);
        self.docs.retain(|d| d.key != r.key);
        if self.docs.len() >= 8 {
            self.docs.pop_front();
        }
        self.docs.push_back(Doc {
            key: r.key.clone(),
            text: text.to_owned(),
            width,
            locale: ui(),
            lines: lines.clone(),
        });
        lines
    }

    pub fn draw(&mut self, frame: &mut Frame<'_>, area: Rect, t: &mut Transcript) {
        self.hits.clear();
        self.main.area = area;
        if area.is_empty() {
            return;
        }
        if self.style == 0 {
            let view = t.project(area.width as usize, area.height as usize);
            crate::ui::transcript_body::render(frame, area, view.lines, view.turn_rows);
            return;
        }
        let records: Vec<_> = t
            .recent
            .records
            .iter()
            .filter(|r| {
                r.visible() && (self.all || !r.reasoning_only() || matches!(r.key, Key::Preview(_)))
            })
            .collect();
        self.calls = records
            .iter()
            .filter_map(|r| r.tool().map(|tool| (r.key.clone(), tool.initial_part())))
            .collect();
        self.expanded
            .retain(|k| self.calls.iter().any(|(key, _)| key == k));
        if self
            .selected
            .as_ref()
            .is_some_and(|k| !self.calls.iter().any(|(key, _)| key == k))
        {
            self.selected = None;
        }
        let mut page = Page::new(area, self.style);
        let mut rest = records.as_slice();
        while let Some((r, tail)) = rest.split_first() {
            if r.tool().is_none() {
                self.message(&mut page, r);
                rest = tail;
                continue;
            }
            let count = rest
                .iter()
                .take_while(|record| record.tool().is_some())
                .count();
            let (group, tail) = rest.split_at(count);
            self.activity(&mut page, group);
            rest = tail;
        }
        page.display(frame, &mut self.main, &mut self.hits, self.reveal);
        self.reveal = false;
    }

    fn activity(&self, page: &mut Page, group: &[&Record]) {
        let reader = self.style == READER;
        if reader {
            let expanded = group.iter().all(|r| self.open(&r.key));
            let keys = group.iter().map(|r| r.key.clone()).collect();
            page.mark(Target::Group(keys), false);
            let title = if expanded {
                ui().lab_close()
            } else {
                ui().lab_more()
            };
            page.row(
                if expanded { "⌄" } else { "›" },
                MUTED,
                Line::styled(
                    format!(
                        "{title}  ·  {} {}",
                        group.len(),
                        if group.len() == 1 {
                            ui().history_one_tool()
                        } else {
                            ui().history_tools()
                        }
                    ),
                    Style::new().fg(MUTED),
                ),
                BACKGROUND,
            );
        }
        for &r in group {
            let Some(tool) = r.tool() else { continue };
            let selected = self.selected.as_ref() == Some(&r.key);
            let open = self.open(&r.key);
            let problem = tool.activity_needs_attention();
            let running = tool.activity_running() || tool.activity_result_missing();
            if reader && !(selected || open || running || problem || tool.activity_has_changes()) {
                continue;
            }
            let (status, tone) = tool.status_line();
            let (icon, ink) = if problem {
                ("!", tone)
            } else if running {
                ("…", ACCENT)
            } else {
                ("·", TURN_RULE)
            };
            let bg = if selected && !open { FOCUS } else { BACKGROUND };
            if reader && open {
                page.space();
            }
            page.mark(Target::Call(r.key.clone()), selected);
            let technical = self.style == TERMINAL;
            let mut line = action(tool, page.width, technical);
            if problem || running {
                let state = if problem {
                    status.to_string()
                } else {
                    ui().lab_working().to_owned()
                };
                let available = page.width.saturating_sub(Line::raw(&state).width() + 3);
                if line.width() > available {
                    line = Line::styled(
                        shorten_middle(&line.to_string(), available),
                        Style::new().fg(SURFACE_TEXT),
                    );
                }
                line.push_span(Span::styled(format!("   {state}"), Style::new().fg(ink)));
            }
            let marker = if open {
                "⌄"
            } else if selected {
                "›"
            } else {
                icon
            };
            page.row(marker, if selected { ACCENT } else { ink }, line, bg);
            if open {
                let width = page.width.saturating_sub(2).max(1);
                let part = self.section(&r.key, tool.initial_part());
                let shortcut = if self.live { "Alt+I" } else { "I" };
                for row in tool.inline_rows(width, part, technical, shortcut) {
                    if let Some(part) = row.script_detail {
                        page.mark(Target::Section(r.key.clone(), part), false);
                    }
                    page.detail(row.line, width);
                }
                page.space();
                continue;
            }
            if problem {
                let diagnostic = single_line(cap(tool.activity_diagnostic(), 512));
                if !diagnostic.is_empty() {
                    page.row(
                        "└",
                        TURN_RULE,
                        Line::styled(
                            shorten_middle(&diagnostic, page.width),
                            Style::new().fg(MUTED),
                        ),
                        BACKGROUND,
                    );
                }
            }
            if self.style == TERMINAL && tool.name() == "run_js" {
                let (source, n) = tool.script_input();
                let take = if n <= 5 { n } else { 3 };
                let preview = source.lines().take(take).collect::<Vec<_>>().join("\n");
                for line in crate::markup::wrap_bounded(
                    file_source(cap(&preview, 768), "javascript"),
                    page.width,
                    7,
                ) {
                    page.row("│", TURN_RULE, line, CODE_BACKGROUND);
                }
                if n > take {
                    page.row(
                        "│",
                        TURN_RULE,
                        Line::styled(format!("…  +{}", n - take), Style::new().fg(MUTED)),
                        CODE_BACKGROUND,
                    );
                }
            }
        }
    }

    fn message(&mut self, page: &mut Page, r: &Record) {
        let t = ui();
        let width = page.width;
        match &r.body {
            Body::User { source, text, .. } if source.is_user() => {
                page.space();
                let (mark, bg) = match self.style {
                    FLOW => ("›", INPUT),
                    TERMINAL => ("❯", BACKGROUND),
                    _ => ("▎", PANEL),
                };
                let padded = self.style != TERMINAL && page.area.height >= 26;
                if padded {
                    page.padding(bg);
                }
                for (i, mut line) in wrap(render_literal(text, Style::new()), width)
                    .into_iter()
                    .enumerate()
                {
                    if self.style == TERMINAL {
                        line.style = emphasis(SURFACE_TEXT);
                    }
                    page.row(
                        if i == 0 { mark } else { "" },
                        if self.style == TERMINAL { USER } else { ACCENT },
                        line,
                        bg,
                    );
                }
                if padded {
                    page.padding(bg);
                }
                page.space();
            }
            Body::User { source, text, .. } => {
                page.space();
                let (label, color) = match source {
                    InputSource::Agent(agent) => (
                        format!("@{}  ·  {}", single_line(agent), t.history_message()),
                        MODEL,
                    ),
                    InputSource::Delegation { agent, .. } => (
                        format!("@{}  ·  {}", single_line(agent), t.history_task()),
                        MODEL,
                    ),
                    InputSource::Result { agent, status, .. } => {
                        let (what, color) = match status {
                            DelegationStatus::Completed => (t.history_completed_state(), MODEL),
                            DelegationStatus::Failed => (t.history_failed_state(), ERROR),
                            DelegationStatus::Cancelled => (t.history_cancelled_state(), WARNING),
                            DelegationStatus::Withdrawn => (t.history_withdrawn_state(), MUTED),
                        };
                        (format!("@{}  ·  {what}", single_line(agent)), color)
                    }
                    _ => (crate::text::input_label(source, t.history_user()), MUTED),
                };
                page.row("↳", color, Line::styled(label, emphasis(color)), BACKGROUND);
                let body = if matches!(
                    source,
                    InputSource::Agent(_)
                        | InputSource::Delegation { .. }
                        | InputSource::Result { .. }
                ) {
                    self.markdown(r, text, width)
                } else {
                    wrap(render_literal(text, Style::new()), width)
                };
                page.prose(body, "");
            }
            Body::Assistant(text) if text.trim().is_empty() => {
                if matches!(r.key, Key::Preview(_)) || self.all {
                    let label = if matches!(r.key, Key::Preview(_)) {
                        t.lab_thinking()
                    } else {
                        t.history_thinking_available()
                    };
                    page.notice(label, MUTED);
                    if self.all {
                        page.prose(
                            wrap(
                                render_literal(&r.reasoning_preview, Style::new().fg(MUTED)),
                                width,
                            ),
                            "",
                        );
                    }
                }
            }
            Body::Assistant(text) => {
                page.space();
                let lines = self.markdown(r, text, width);
                page.prose(lines, if self.style == FLOW { "•" } else { "" });
            }
            Body::Interrupted(text) => {
                page.space();
                page.prose(self.markdown(r, text, width), "");
                page.notice(&r.stop_title(t.history_interrupted()), WARNING);
            }
            Body::Notice(kind, text, color) => {
                page.notice(&r.stop_title(kind.title()), *color);
                page.prose(
                    wrap(render_literal(kind.content(text), Style::new()), width),
                    "",
                );
            }
            Body::Job(job) => page.notice(
                &job.text(),
                if matches!(job.color, ERROR | WARNING) {
                    job.color
                } else {
                    MUTED
                },
            ),
            Body::ModelError {
                code, diagnostic, ..
            } => {
                page.notice(code.as_deref().unwrap_or(t.lab_failed()), ERROR);
                page.prose(wrap(render_literal(diagnostic, Style::new()), width), "");
            }
            Body::Compaction(entry) => {
                page.notice(t.lab_compact(), MUTED);
                if self.all {
                    page.prose(
                        entry
                            .render(width, true, None)
                            .into_iter()
                            .map(|row| row.line)
                            .collect(),
                        "",
                    );
                }
            }
            Body::Retry {
                metadata,
                include_detail,
            } => page.notice(
                &crate::retry_notice::history_text(metadata, *include_detail),
                WARNING,
            ),
            Body::TurnSummary => {}
            Body::Tool(_) => unreachable!(),
        }
        if self.all
            && let Some(summary) = &r.turn_summary
        {
            let line = turn_summary::inline(summary, r.turn_number, width).line;
            page.space();
            page.row(
                "",
                MUTED,
                Line::styled(line.to_string(), Style::new().fg(MUTED)),
                BACKGROUND,
            );
        }
    }
}

const FLOW: u8 = 1;
const TERMINAL: u8 = 2;
const READER: u8 = 3;

fn action(tool: &Tool, width: usize, technical: bool) -> Line<'static> {
    let program = technical.then(|| tool.program_preview()).flatten();
    let target = match tool.name() {
        "run_command" => program
            .as_deref()
            .unwrap_or_else(|| tool.command_activity_title()),
        _ if tool.activity_target().is_empty() => tool.summary(),
        _ => tool.activity_target(),
    };
    if !technical && tool.name() == "run_command" {
        return Line::styled(
            shorten_middle(&single_line(cap(target, 512)), width),
            Style::new().fg(MUTED),
        );
    }
    let title = if technical || tool.name() == "run_js" && tool.activity_needs_attention() {
        tool.name().into()
    } else {
        super::super::tool::tool_title(tool.name())
    };
    let padding = if technical && width >= 64 {
        15_usize.saturating_sub(title.len()).max(2)
    } else {
        2
    };
    let mut line = Line::styled(title.into_owned(), Style::new().fg(MUTED));
    line.push_span(Span::raw(" ".repeat(padding)));
    if tool.name() != "run_js"
        && tool.activity_has_changes()
        && let Some(change) = tool
            .render(
                width.saturating_sub(line.width()).max(1),
                ToolDetails::CompactFile,
                true,
                None,
                None,
            )
            .into_iter()
            .next()
    {
        line.extend(change.line.spans);
    } else {
        let target = shorten_middle(
            &single_line(cap(target, 512)),
            width.saturating_sub(line.width()),
        );
        line.push_span(Span::styled(
            target,
            Style::new().fg(if technical { SURFACE_TEXT } else { MUTED }),
        ));
    }
    line
}

struct Page {
    area: Rect,
    width: usize,
    lines: Vec<Line<'static>>,
    markers: Vec<(usize, Target)>,
    focus: Option<usize>,
}

impl Page {
    fn new(mut area: Rect, style: u8) -> Self {
        let max = match style {
            FLOW => 124,
            TERMINAL => 160,
            _ => 94,
        };
        let margin = area.width.saturating_sub(max) / 2;
        area.x += margin;
        area.width -= margin * 2;
        let width = usize::from(area.width.saturating_sub(6)).max(1);
        let mut page = Self {
            area,
            width,
            lines: vec![],
            markers: vec![],
            focus: None,
        };
        if area.height > 12 {
            page.lines.push(Line::default());
        }
        page
    }
    fn mark(&mut self, target: Target, active: bool) {
        if active {
            self.focus = Some(self.lines.len());
        }
        self.markers.push((self.lines.len(), target));
    }
    fn space(&mut self) {
        if self.lines.last().is_some_and(|line| !line.spans.is_empty()) {
            self.lines.push(Line::default());
        }
    }
    fn padding(&mut self, bg: Color) {
        self.lines.push(Line::styled(" ", Style::new().bg(bg)));
    }
    fn row(&mut self, icon: &str, color: Color, line: Line<'static>, bg: Color) {
        let mut row = Line::from(Span::styled(format!("  {icon:1} "), emphasis(color)))
            .style(Style::new().bg(bg));
        let base = line.style;
        row.extend(line.spans.into_iter().map(|mut s| {
            s.style = base.patch(s.style);
            s
        }));
        self.lines.push(row);
    }
    fn detail(&mut self, line: Line<'static>, width: usize) {
        let base = line.style;
        let mut row = Line::from(Span::raw("  "));
        let remaining = width.saturating_sub(line.width());
        row.extend(line.spans.into_iter().map(|mut span| {
            span.style = base.patch(span.style);
            span
        }));
        if let Some(bg) = base.bg {
            row.push_span(Span::styled(" ".repeat(remaining), Style::new().bg(bg)));
        }
        self.row("", MUTED, row, BACKGROUND);
    }
    fn prose(&mut self, body: Vec<Line<'static>>, icon: &str) {
        let start = self.lines.len();
        for line in body {
            if line.spans.is_empty() {
                self.space();
                continue;
            }
            self.row(
                if self.lines.len() == start { icon } else { "" },
                ACCENT,
                line,
                BACKGROUND,
            );
        }
    }
    fn notice(&mut self, label: &str, color: Color) {
        let icon = if matches!(color, ERROR | WARNING) {
            "!"
        } else {
            "·"
        };
        for line in wrap(render_literal(label, Style::new().fg(color)), self.width) {
            self.row(icon, color, line, BACKGROUND);
        }
    }
    fn display(
        self,
        frame: &mut Frame<'_>,
        scroll: &mut Scroll,
        hits: &mut Vec<(Rect, Target)>,
        reveal: bool,
    ) {
        let area = self.area;
        let height = usize::from(area.height);
        scroll.max = self.lines.len().saturating_sub(height);
        if reveal && let Some(row) = self.focus {
            scroll.top = Some(row.saturating_sub(2));
        }
        let start = scroll.top.unwrap_or(scroll.max).min(scroll.max);
        for (row, target) in self.markers {
            if (start..start + height).contains(&row) {
                hits.push((
                    Rect::new(area.x, area.y + (row - start) as u16, area.width, 1),
                    target,
                ));
            }
        }
        for (index, line) in self.lines.into_iter().skip(start).take(height).enumerate() {
            let row = Rect::new(area.x, area.y + index as u16, area.width, 1);
            frame.buffer_mut().set_style(row, line.style);
            frame.render_widget(line, row);
        }
    }
}
