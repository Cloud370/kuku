//! Alternative layouts over one set of real Records. Keep selection by tool call, never by row.
use std::collections::VecDeque;

use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use kuku_client::{DelegationStatus, InputSource};
use ratatui::Frame;
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use super::super::{Body, Key, Record, Tool, ToolDetails, Transcript, turn_summary};
use crate::i18n::{Locale, ui};
use crate::markup::{CodeLayout, conversation_markdown, file_source, render_literal, wrap};
use crate::text::{cap, shorten, shorten_middle, single_line};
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

#[derive(Clone, PartialEq, Eq)]
enum Target {
    Call(Key),
    Action(Key, usize),
    Group(Vec<Key>),
}

// A disclosure changes the lines below its header. Preserve its screen row
// even if the old viewport was following the end of the conversation.
struct Pin {
    target: Target,
    offset: Option<usize>,
    opening: bool,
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
    pub motion: Option<super::motion::Preview>,
    comparison: Option<(u8, Option<usize>)>,
    main: Scroll,
    hits: Vec<(Rect, Target)>,
    calls: Vec<Key>,
    selected: Option<Key>,
    actions: Vec<(Key, usize)>,
    expanded: Vec<Key>,
    all: bool,
    pin: Option<Pin>,
    docs: VecDeque<Doc>,
}

impl Viewer {
    pub fn new(style: u8) -> Self {
        Self {
            style,
            ..Self::default()
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.style);
    }

    pub fn invalidate(&mut self) {
        self.docs.clear();
    }

    pub fn comparing(&self) -> bool {
        self.comparison.is_some()
    }

    pub fn compare(&mut self, key: Option<KeyCode>) -> bool {
        use KeyCode::*;
        let Some((original, top)) = self.comparison else {
            if key != Some(F(9)) {
                return false;
            }
            self.comparison = Some((self.style, self.main.top));
            return true;
        };
        let count = super::styles::names().len() as u8;
        match key {
            Some(Esc | F(9)) => {
                self.change(original);
                self.main.top = top;
                self.pin = None;
                self.comparison = None;
            }
            Some(Enter) => self.comparison = None,
            Some(Left | Up | BackTab) => self.change((self.style + count - 1) % count),
            Some(Right | Down | Tab) => self.change((self.style + 1) % count),
            Some(Char(c @ '0'..='9')) if c as u8 - b'0' < count => self.change(c as u8 - b'0'),
            _ => {}
        }
        true
    }

    pub fn change(&mut self, style: u8) {
        if self.style == style {
            return;
        }
        self.style = style;
        if let Some(key) = self.selected.clone() {
            self.pin(Target::Call(key), false);
        }
        self.hits.clear();
        self.main.top = None;
        self.invalidate();
    }

    pub fn follow(&mut self) {
        self.main.top = None;
        self.pin = None;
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

    fn pin(&mut self, target: Target, opening: bool) {
        let offset = self
            .hits
            .iter()
            .find(|(_, t)| *t == target)
            .map(|(r, _)| usize::from(r.y.saturating_sub(self.main.area.y)));
        self.pin = Some(Pin {
            target,
            offset,
            opening,
        });
    }

    pub(super) fn viewport(&self) -> Rect {
        self.main.area
    }

    pub fn can_select(&self) -> bool {
        self.style != 0 && !self.calls.is_empty()
    }

    fn focus(&mut self, key: Key, toggle: bool) {
        if toggle && self.motion.as_ref().is_some_and(|m| m.single) {
            self.set_details(!self.open(&key));
            return;
        }
        if toggle {
            if let Some(i) = self.expanded.iter().position(|k| *k == key) {
                self.expanded.remove(i);
            } else {
                self.expanded.push(key.clone());
            }
        }
        let opening = toggle && self.open(&key);
        if toggle && let Some(m) = &mut self.motion {
            m.toggle(&key, opening);
        }
        self.pin(Target::Call(key.clone()), opening);
        self.selected = Some(key);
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
                    Target::Action(key, index) => {
                        let open = !self.actions.contains(&(key.clone(), index));
                        self.actions.retain(|(k, _)| k != &key);
                        if open {
                            self.actions.push((key.clone(), index));
                        }
                        self.pin(Target::Action(key.clone(), index), open);
                        self.selected = Some(key);
                    }
                    Target::Group(keys) => self.toggle_group(keys),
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

    fn toggle_group(&mut self, keys: Vec<Key>) {
        if let Some(motion) = &mut self.motion {
            motion.settle();
        }
        let expand = !keys.iter().all(|k| self.open(k));
        self.pin(Target::Group(keys.clone()), expand);
        self.expanded.retain(|k| !keys.contains(k));
        if expand != self.all {
            self.expanded.extend(keys);
        }
        self.selected = None;
    }

    fn scroll(&mut self, by: isize, native: Option<&mut Transcript>) {
        self.pin = None;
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
        let mut visible = self.hits.iter().filter_map(|(_, target)| match target {
            Target::Call(key) | Target::Action(key, _) => Some(key),
            Target::Group(_) => None,
        });
        self.selected
            .as_ref()
            .or_else(|| visible.clone().find(|k| self.open(k)))
            .or_else(|| visible.next())
            .or_else(|| self.calls.first())
    }

    pub fn showing_details(&self) -> bool {
        self.all
    }

    pub fn toggle_details(&mut self) {
        self.set_details(!self.all);
    }

    pub fn set_details(&mut self, show: bool) {
        if let Some(m) = &mut self.motion {
            m.settle();
        }
        if (self.main.top.is_some()
            || self.selected.is_some()
            || self.motion.as_ref().is_some_and(|m| m.single))
            && let Some(key) = self.active().cloned()
        {
            self.pin(Target::Call(key), show);
        }
        self.all = show;
        self.expanded.clear();
    }

    pub fn key(&mut self, key: KeyCode, native: Option<&mut Transcript>) {
        use KeyCode::*;
        let page = isize::try_from(self.main.area.height.saturating_sub(2))
            .unwrap_or(1)
            .max(1);
        match key {
            Tab | BackTab if self.style != 0 && !self.calls.is_empty() => {
                let index = self
                    .calls
                    .iter()
                    .position(|k| Some(k) == self.selected.as_ref());
                let n = self.calls.len();
                let i = if key == Tab {
                    index.map_or(0, |i| (i + 1) % n)
                } else {
                    index.map_or(n - 1, |i| (i + n - 1) % n)
                };
                self.focus(self.calls[i].clone(), false);
            }
            Enter if self.style != 0 => {
                if self.style == FOCUS_STYLE
                    && self.selected.is_none()
                    && let Some((_, Target::Group(keys))) = self.hits.first()
                {
                    self.toggle_group(keys.clone());
                } else if let Some(k) = self.active() {
                    self.focus(k.clone(), true);
                }
            }
            Enter => {
                if let Some(native) = native {
                    self.all = native.toggle_details();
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

    fn code_layout(&self) -> CodeLayout {
        match self.style {
            TERMINAL => CodeLayout::Numbered,
            READER => CodeLayout::Ruled,
            _ => CodeLayout::Framed,
        }
    }

    fn document(&mut self, r: &Record, text: &str, width: usize) -> &[Line<'static>] {
        if let Some(index) = self
            .docs
            .iter()
            .position(|d| d.key == r.key && d.width == width && d.locale == ui() && d.text == text)
        {
            return &self.docs[index].lines;
        }
        let limit = super::super::MAX_VISUAL_ROWS;
        let layout = self.code_layout();
        let lines = if r.tool().is_some() {
            layout.script(text, width, limit)
        } else {
            conversation_markdown(text, width, limit, layout)
        };
        self.docs.retain(|d| d.key != r.key);
        if self.docs.len() >= 8 {
            self.docs.pop_front();
        }
        self.docs.push_back(Doc {
            key: r.key.clone(),
            text: text.to_owned(),
            width,
            locale: ui(),
            lines,
        });
        &self.docs.back().expect("just inserted").lines
    }

    pub fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        t: &mut Transcript,
        question: Option<&kuku_client::QuestionRequest>,
    ) {
        self.hits.clear();
        self.main.area = area;
        if area.is_empty() {
            return;
        }
        if self.style == 0 {
            let view = t.project_with_panel(area.width as usize, area.height as usize, question);
            crate::ui::transcript_body::render(frame, area, view.lines, view.turn_rows);
            return;
        }
        let records: Vec<_> = t
            .recent
            .records
            .iter()
            .filter(|r| {
                r.visible()
                    && !r.in_reply_panel(question)
                    && (self.all || !r.reasoning_only() || matches!(r.key, Key::Preview(_)))
            })
            .collect();
        self.calls = records
            .iter()
            .filter(|r| r.tool().is_some())
            .map(|r| r.key.clone())
            .collect();
        self.actions.retain(|(k, _)| self.calls.contains(k));
        self.expanded.retain(|k| self.calls.contains(k));
        if self
            .selected
            .as_ref()
            .is_some_and(|k| !self.calls.contains(k))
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
            if self.style == FOCUS_STYLE {
                // Never move an error, edit or pending action behind completed work.
                for run in group.chunk_by(|a, b| routine(a) == routine(b)) {
                    self.activity(&mut page, run);
                }
            } else {
                self.activity(&mut page, group);
            }
            rest = tail;
        }
        page.display(frame, &mut self.main, &mut self.hits, self.pin.as_ref());
        if self.motion.as_ref().is_none_or(|m| m.wake.is_none()) {
            self.pin = None;
        }
    }

    fn activity(&mut self, page: &mut Page, group: &[&Record]) {
        let focus = self.style == FOCUS_STYLE;
        let compact = focus && group.len() > 1 && routine(group[0]);
        let reader = self.style == READER;
        if compact || reader {
            let expanded = group.iter().all(|r| self.open(&r.key));
            let keys = group.iter().map(|r| r.key.clone()).collect();
            page.mark(Target::Group(keys));
            let unit = if group.len() == 1 {
                ui().history_one_tool()
            } else {
                ui().history_tools()
            };
            let count = format!("{} {unit}", group.len());
            let label = if compact && expanded {
                count
            } else if compact {
                let summary = group
                    .iter()
                    .filter_map(|r| r.tool())
                    .take(3)
                    .map(step_title)
                    .collect::<Vec<_>>()
                    .join(" · ");
                let more = if group.len() > 3 { " …" } else { "" };
                shorten(&format!("{count}   {summary}{more}"), page.width)
            } else {
                let title = if expanded {
                    ui().lab_close()
                } else {
                    ui().lab_more()
                };
                format!("{title}  ·  {count}")
            };
            page.row(
                if expanded {
                    "⌄"
                } else if focus {
                    "▸"
                } else {
                    "›"
                },
                MUTED,
                Line::styled(label, Style::new().fg(MUTED)),
                BACKGROUND,
            );
        }
        for &r in group {
            let Some(tool) = r.tool() else { continue };
            let selected = self.selected.as_ref() == Some(&r.key);
            let open = self.open(&r.key);
            let problem = tool.activity_needs_attention();
            let running = tool.activity_running() || tool.activity_result_missing();
            if (reader || compact)
                && !(selected || open || running || problem || tool.activity_has_changes())
            {
                continue;
            }
            let (source, _) = tool.script_input();
            let width = page.width.saturating_sub(2).max(1);
            // Prepare each script once when it arrives, before the first click.
            if self.motion.is_some() && !source.is_empty() && !open {
                self.document(r, source, width);
            }
            let now = std::time::Instant::now();
            let reveal = self
                .motion
                .as_mut()
                .map(|m| m.sample(&r.key, now, open, running));
            let (status, tone) = tool.status_line();
            let mut line = if focus
                && matches!(tool.name(), "run_js" | "run_command")
                && !tool.activity_has_changes()
            {
                let subject = if open {
                    emphasis(SURFACE_TEXT)
                } else if problem || running {
                    Style::new().fg(SURFACE_TEXT)
                } else {
                    Style::new().fg(MUTED)
                };
                let mut title =
                    Line::styled(shorten_middle(&step_title(tool), page.width), subject);
                if open {
                    title.push_span(Span::styled(
                        format!("   {}", tool.name()),
                        Style::new().fg(MUTED),
                    ));
                }
                title
            } else {
                action(tool, page.width, self.style == TERMINAL, open)
            };
            let (icon, ink) = if problem {
                ("!", tone)
            } else if running {
                self.motion
                    .as_ref()
                    .map_or(("…", ACCENT), |m| m.running(&mut line))
            } else if self.motion.as_ref().is_some_and(|m| m.single) {
                ("✓", ACCENT)
            } else {
                ("·", TURN_RULE)
            };
            let bg = if selected && !open { FOCUS } else { BACKGROUND };
            page.mark(Target::Call(r.key.clone()));
            let technical = self.style == TERMINAL;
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
                let state_color = if focus && running && !problem {
                    ACCENT
                } else {
                    ink
                };
                line.push_span(Span::styled(
                    format!("   {state}"),
                    Style::new().fg(state_color),
                ));
            }
            let marker = if running && self.motion.is_some() {
                icon
            } else if open {
                "⌄"
            } else if selected {
                "›"
            } else if focus && !running {
                "▸"
            } else {
                icon
            };
            page.row(marker, if selected { ACCENT } else { ink }, line, bg);
            if reveal.map_or(open, |part| part > 0.) {
                let first = page.lines.len();
                if self.style == FLOW {
                    page.space();
                }
                let action = self
                    .actions
                    .iter()
                    .find(|(k, _)| k == &r.key)
                    .map(|(_, i)| *i);
                let details = self.all || self.motion.is_some();
                for row in tool.inline_rows(width, technical || self.all, details, action) {
                    if let Some(index) = row.script_detail.and_then(|part| part.action()) {
                        page.mark(Target::Action(r.key.clone(), index));
                    }
                    page.detail(row.line, width);
                }
                let mut code = page.lines.len();
                if !source.is_empty() {
                    if self.style == FLOW {
                        page.space();
                    }
                    code = page.lines.len();
                    for line in self.document(r, source, width) {
                        page.detail(line.clone(), width);
                    }
                }
                if let Some(part) = reveal
                    && part < 1.0
                {
                    // Keep the lower edge of the code frame attached through the reveal.
                    let end = page.lines.len();
                    let visible = first + ((end - first) as f32 * part).round() as usize;
                    if visible > code && visible < end {
                        page.lines
                            .drain((visible.saturating_sub(1).max(code + 1))..end - 1);
                    } else {
                        page.lines.truncate(visible);
                    }
                    page.markers.retain(|(n, _)| *n < page.lines.len());
                }
                page.space();
                continue;
            }
            if problem && !focus {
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
                if self.style == FOCUS_STYLE && page.area.height >= 32 && page.lines.len() > 1 {
                    page.row(
                        "",
                        TURN_RULE,
                        Line::styled("─".repeat(page.width), Style::new().fg(TURN_RULE)),
                        BACKGROUND,
                    );
                    page.space();
                }
                let (mark, bg) = match self.style {
                    FOCUS_STYLE => ("▎", BACKGROUND),
                    FLOW => ("›", INPUT),
                    TERMINAL => ("❯", BACKGROUND),
                    _ => ("▎", PANEL),
                };
                let padded = matches!(self.style, FLOW | READER) && page.area.height >= 26;
                if padded {
                    page.padding(bg);
                }
                for (i, mut line) in wrap(render_literal(text, Style::new()), width)
                    .into_iter()
                    .enumerate()
                {
                    if self.style == TERMINAL {
                        line.style = emphasis(SURFACE_TEXT);
                    } else if self.style == FOCUS_STYLE {
                        line.style = emphasis(USER);
                    }
                    page.row(
                        if i == 0 || self.style == FOCUS_STYLE {
                            mark
                        } else {
                            ""
                        },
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
                    self.document(r, text, width).to_vec()
                } else {
                    wrap(render_literal(text, Style::new()), width)
                };
                page.prose(body, "");
            }
            Body::Assistant(text) if text.trim().is_empty() => {
                if self.all || matches!(r.key, Key::Preview(_)) && self.motion.is_none() {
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
                let lines = self.document(r, text, width).to_vec();
                page.prose(
                    lines,
                    match self.style {
                        FLOW => "•",
                        FOCUS_STYLE => "✦",
                        _ => "",
                    },
                );
            }
            Body::Interrupted(text) => {
                page.space();
                page.prose(self.document(r, text, width).to_vec(), "");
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
pub(super) const FOCUS_STYLE: u8 = 4;

fn routine(record: &Record) -> bool {
    record.tool().is_some_and(|t| {
        t.workspace_activity()
            && !t.activity_running()
            && !t.activity_result_missing()
            && !t.activity_needs_attention()
            && !t.activity_has_changes()
    })
}

fn step_title(tool: &Tool) -> String {
    if matches!(tool.name(), "run_js" | "run_command") && !tool.inline_target().is_empty() {
        return single_line(cap(tool.inline_target(), 128));
    }
    super::super::tool::tool_title(tool.name()).into_owned()
}

fn action(tool: &Tool, width: usize, technical: bool, open: bool) -> Line<'static> {
    let program = (technical && !open)
        .then(|| tool.program_preview())
        .flatten();
    let target = program.as_deref().unwrap_or_else(|| tool.inline_target());
    let subject = if open && matches!(tool.name(), "run_js" | "run_command") {
        emphasis(SURFACE_TEXT)
    } else if technical {
        Style::new().fg(SURFACE_TEXT)
    } else {
        Style::new().fg(MUTED)
    };
    if !technical && tool.name() == "run_command" {
        return Line::styled(
            shorten_middle(&single_line(cap(target, 512)), width),
            subject,
        );
    }
    let title = if technical || tool.name() == "run_js" {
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
        line.push_span(Span::styled(target, subject));
    }
    line
}

struct Page {
    area: Rect,
    width: usize,
    lines: Vec<Line<'static>>,
    markers: Vec<(usize, Target)>,
}

pub(super) fn column(mut area: Rect, style: u8) -> Rect {
    let max = match style {
        FLOW => 124,
        TERMINAL => 160,
        READER => 94,
        FOCUS_STYLE => 110,
        _ => area.width,
    };
    let margin = area.width.saturating_sub(max) / 2;
    area.x += margin;
    area.width -= margin * 2;
    area
}

impl Page {
    fn new(area: Rect, style: u8) -> Self {
        let area = column(area, style);
        let width = usize::from(area.width.saturating_sub(6)).max(1);
        let mut page = Self {
            area,
            width,
            lines: vec![],
            markers: vec![],
        };
        if area.height > 12 {
            page.lines.push(Line::default());
        }
        page
    }
    fn mark(&mut self, target: Target) {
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
        pin: Option<&Pin>,
    ) {
        let area = self.area;
        let height = usize::from(area.height);
        let previous = scroll.top.unwrap_or(scroll.max);
        scroll.max = self.lines.len().saturating_sub(height);
        if let Some(pin) = pin
            && let Some(&(line, _)) = self.markers.iter().find(|(_, t)| *t == pin.target)
        {
            let room = if pin.opening { (height / 3).min(4) } else { 0 };
            let last = height.saturating_sub(room + 1);
            let offset = pin.offset.unwrap_or_else(|| line.saturating_sub(previous));
            let top = line.saturating_sub(offset.min(last));
            scroll.top = (top < scroll.max).then_some(top);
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
