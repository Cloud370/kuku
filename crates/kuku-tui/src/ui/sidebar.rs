//! The two panes share one roster and one paginated Jobs browser. Focus stays
//! on the conversation until an explicit selection opens a job or an Agent.
use super::background::{elapsed, status, title};
use crate::{
    app::{Address, App, Modal, background_jobs::Control},
    i18n::ui,
    jobs::background::Key,
    keys::Shortcut,
    text::{shorten, single_line},
    theme::*,
};
use crossterm::event::{KeyEvent, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use kuku_client::{JobStatus, Target};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

const MIN_WIDTH: u16 = 26;
const MAIN_WIDTH: u16 = 54;
const MIN_HEIGHT: u16 = 10;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Agents,
    Jobs,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Width,
    Height,
}

#[derive(Clone)]
enum Action {
    Toggle,
    Split,
    Pick(usize, Tab),
    Agent(Target),
    Job(Key),
    Scope,
    Browse,
}

pub(crate) struct Sidebar {
    pub(crate) show: Option<bool>,
    split: bool,
    first: Tab,
    width: Option<u16>,
    ratio: u16,
    drag: Option<Drag>,
    screen: Rect,
    area: Rect,
    agents: Rect,
    jobs: Rect,
    agent_top: usize,
    jobs_top: usize,
    separator: Option<u16>,
    hits: Vec<(Rect, Action)>,
    generation: u64,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self {
            show: None,
            split: true,
            first: Tab::Agents,
            width: None,
            ratio: 45,
            drag: None,
            screen: Rect::ZERO,
            area: Rect::ZERO,
            agents: Rect::ZERO,
            jobs: Rect::ZERO,
            agent_top: 0,
            jobs_top: 0,
            separator: None,
            hits: Vec::new(),
            generation: 0,
        }
    }
}

impl Sidebar {
    fn layout(&mut self, screen: Rect, focused: bool, visible: bool) -> Rect {
        self.screen = screen;
        self.hits.clear();
        self.agents = Rect::ZERO;
        self.jobs = Rect::ZERO;
        self.area = Rect::ZERO;
        self.separator = None;
        if !visible || screen.width < MAIN_WIDTH + MIN_WIDTH || screen.height < MIN_HEIGHT {
            self.drag = None;
            return screen;
        }
        let width = self
            .width
            .unwrap_or_else(|| (screen.width / 3).clamp(30, 48))
            .clamp(MIN_WIDTH, screen.width - MAIN_WIDTH);
        self.area = Rect::new(screen.right() - width, screen.y, width, screen.height);
        let mut first = self.area;
        let second = if self.split && screen.height > MIN_HEIGHT * 2 {
            first.height = ((u32::from(first.height) * u32::from(self.ratio) / 100) as u16)
                .clamp(MIN_HEIGHT, screen.height - MIN_HEIGHT - 1);
            self.separator = Some(first.bottom());
            Rect::new(
                first.x,
                first.bottom() + 1,
                width,
                screen.height - first.height - 1,
            )
        } else {
            Rect::ZERO
        };
        if self.first == Tab::Agents && !(second.is_empty() && focused) {
            self.agents = first;
            self.jobs = second;
        } else {
            self.jobs = first;
            self.agents = second;
        }
        Rect::new(screen.x, screen.y, screen.width - width, screen.height)
    }
}

impl App {
    fn can_use_sidebar(&self) -> bool {
        self.modal.is_none() && !self.pane().transcript.browsing_edits()
            || matches!(self.modal, Some(Modal::Jobs))
                && !self.background.zoom
                && self.background.confirm.is_none()
    }

    pub(crate) fn sidebar_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press || !self.can_use_sidebar() {
            return false;
        }
        let action = if Shortcut::SIDEBAR.matches(key) {
            Action::Toggle
        } else if Shortcut::SPLIT.matches(key) {
            Action::Split
        } else {
            return false;
        };
        self.sidebar_action(action);
        true
    }

    pub(crate) fn sidebar_mouse(&mut self, mouse: MouseEvent) -> bool {
        use MouseEventKind::*;
        if !self.can_use_sidebar() {
            self.sidebar.drag = None;
            return false;
        }
        let s = &mut self.sidebar;
        let at = Position::new(mouse.column, mouse.row);
        if let Some(drag) = s.drag {
            match mouse.kind {
                Drag(MouseButton::Left) => {
                    match drag {
                        self::Drag::Width => {
                            s.width = Some(s.screen.right().saturating_sub(at.x).clamp(
                                MIN_WIDTH,
                                s.screen.width.saturating_sub(MAIN_WIDTH).max(MIN_WIDTH),
                            ))
                        }
                        self::Drag::Height => {
                            s.ratio = (100 * u32::from(at.y) / u32::from(s.area.height.max(1)))
                                .min(100) as u16
                        }
                    }
                    return true;
                }
                Up(_) => {
                    s.drag = None;
                    return true;
                }
                Down(_) => s.drag = None,
                _ => {}
            }
        }
        if !s.area.contains(at) {
            return false;
        }
        match mouse.kind {
            Down(MouseButton::Left) if s.area.x == at.x => s.drag = Some(self::Drag::Width),
            Down(MouseButton::Left) if s.separator == Some(at.y) => {
                s.drag = Some(self::Drag::Height)
            }
            Down(MouseButton::Left) => {
                if s.generation == self.generation
                    && let Some((_, action)) = s.hits.iter().find(|(r, _)| r.contains(at))
                {
                    let action = action.clone();
                    self.sidebar_action(action);
                }
            }
            ScrollUp | ScrollDown => {
                let delta = if mouse.kind == ScrollDown { 1 } else { -1 };
                if s.jobs.contains(at) {
                    if matches!(self.modal, Some(Modal::Jobs)) {
                        self.job_control(Control::Move(delta));
                    } else {
                        s.jobs_top = s.jobs_top.saturating_add_signed(delta);
                    }
                } else if s.agents.contains(at) {
                    s.agent_top = s.agent_top.saturating_add_signed(delta);
                }
            }
            _ => {}
        }
        true
    }

    fn sidebar_action(&mut self, action: Action) {
        match action {
            Action::Split | Action::Toggle => {
                let s = &mut self.sidebar;
                if s.screen.width < MIN_WIDTH + MAIN_WIDTH
                    || s.screen.height
                        < if matches!(action, Action::Split) {
                            MIN_HEIGHT * 2 + 1
                        } else {
                            MIN_HEIGHT
                        }
                {
                    self.confirmation(ui().side_tiny());
                    return;
                }
                if matches!(action, Action::Split) {
                    s.split = s.area.is_empty() || !s.split;
                    s.show = Some(true);
                } else {
                    s.show = Some(s.area.is_empty());
                }
            }
            Action::Pick(index, tab) => {
                if self.sidebar.separator.is_none()
                    && tab == Tab::Agents
                    && matches!(self.modal, Some(Modal::Jobs))
                {
                    self.job_control(Control::Close);
                }
                self.sidebar.first = if index == 0 {
                    tab
                } else {
                    match tab {
                        Tab::Agents => Tab::Jobs,
                        Tab::Jobs => Tab::Agents,
                    }
                };
            }
            Action::Agent(target) => {
                if !self
                    .related_agents
                    .roster()
                    .any(|a| a.address == target.agent)
                {
                    return;
                }
                if matches!(self.modal, Some(Modal::Jobs)) {
                    self.job_control(Control::Close);
                }
                self.select_agent(target);
            }
            Action::Job(key) => {
                if self.background.matching().any(|job| key.matches(job)) {
                    self.select_job(key);
                }
            }
            Action::Scope => self.job_control(Control::Scope),
            Action::Browse => self.open_jobs(),
        }
    }
}

pub(super) fn render(frame: &mut Frame<'_>, screen: Rect, app: &mut App) -> Rect {
    let focused = matches!(app.modal, Some(Modal::Jobs));
    let auto_show = screen.width >= 116;
    let visible =
        app.sidebar.show.unwrap_or(auto_show || focused) && !(focused && app.background.zoom);
    let main = app.sidebar.layout(screen, focused, visible);
    app.sync_jobs(!app.sidebar.jobs.is_empty());
    let area = app.sidebar.area;
    if area.is_empty() {
        return main;
    }
    app.sidebar.generation = app.generation;
    let drag = app.sidebar.drag;
    let buffer = frame.buffer_mut();
    buffer.set_style(area, panel().bg(SIDEBAR));
    let line = |kind| {
        Style::new().fg(if drag == Some(kind) {
            ACCENT
        } else {
            TURN_RULE
        })
    };
    for y in area.y..area.bottom() {
        buffer.set_string(area.x, y, "│", line(Drag::Width));
    }
    if let Some(y) = app.sidebar.separator {
        buffer.set_string(
            area.x,
            y,
            format!("├{}", "─".repeat(usize::from(area.width - 1))),
            line(Drag::Height),
        );
        buffer.set_string(
            area.x + area.width / 2 - 2,
            y,
            " ━━━ ",
            emphasis(if drag == Some(Drag::Height) {
                ACCENT
            } else {
                MUTED
            }),
        );
    }
    for (tab, region) in [
        (Tab::Agents, app.sidebar.agents),
        (Tab::Jobs, app.sidebar.jobs),
    ] {
        if region.is_empty() {
            continue;
        }
        let body = header(frame, &mut app.sidebar, region, tab);
        if tab == Tab::Agents {
            agents(frame, app, body);
        } else {
            jobs(frame, app, body, focused);
        }
    }
    main
}

fn header(frame: &mut Frame<'_>, s: &mut Sidebar, area: Rect, tab: Tab) -> Rect {
    let index = usize::from(area.y != s.area.y);
    let mut x = area.x + 2;
    let y = area.y + 1;
    let stripe = Rect::new(area.x + 1, y, area.width - 1, 1);
    frame.buffer_mut().set_style(stripe, panel());
    for (name, value, color) in [("Agent", Tab::Agents, ACCENT), ("Jobs", Tab::Jobs, JOBS)] {
        let rect = Rect::new(x, y, name.width() as u16, 1);
        let style = if tab == value {
            emphasis(color).add_modifier(Modifier::UNDERLINED)
        } else {
            Style::new().fg(MUTED)
        };
        frame.render_widget(Line::styled(name, style), rect);
        s.hits.push((rect, Action::Pick(index, value)));
        x = rect.right() + 2;
    }
    if index == 0 {
        for (n, (button, action)) in [
            (if s.separator.is_some() { "−" } else { "+" }, Action::Split),
            ("×", Action::Toggle),
        ]
        .into_iter()
        .enumerate()
        {
            let rect = Rect::new(area.right() - 6 + n as u16 * 3, y, 2, 1);
            frame.render_widget(Line::styled(button, emphasis(MUTED)), rect);
            s.hits.push((rect, action));
        }
    }
    Rect::new(area.x + 2, y + 2, area.width - 3, area.height - 4)
}

fn row(area: Rect, offset: u16) -> Rect {
    Rect::new(area.x, area.y + offset, area.width, 1)
}

fn agents(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let t = ui();
    let width = usize::from(area.width);
    let limit = usize::from(area.height - 1) / 2;
    let n = app.agent_count();
    app.sidebar.agent_top = app.sidebar.agent_top.min(n.saturating_sub(limit));
    let selected = &app.active.agent;
    if n == 0 {
        frame.render_widget(
            Line::styled(format!("› @{selected}"), emphasis(MAIN_AGENT)),
            row(area, 0),
        );
        let state = if !app.available() {
            app.service_status().label()
        } else if app.pane().exists {
            app.pane().activity().label()
        } else {
            t.side_new()
        };
        frame.render_widget(Line::styled(state, Style::new().fg(MUTED)), row(area, 1));
    }
    for (i, a) in app
        .related_agents
        .roster()
        .skip(app.sidebar.agent_top)
        .take(limit)
        .enumerate()
    {
        let active = a.address == *selected;
        let y = i as u16 * 2;
        let activity = app.agent_activity(a);
        let pending = a.questions.len() + usize::from(a.permission.is_some());
        let (text, color) = if pending > 0 {
            (t.side_pending(pending), WARNING)
        } else if a.pending_inputs > 0
            && matches!(
                activity,
                crate::app::Activity::Stopped
                    | crate::app::Activity::Interrupted
                    | crate::app::Activity::Failed
            )
        {
            (
                t.shell_queued_state(a.pending_inputs, t.shell_paused()),
                WARNING,
            )
        } else if a.pending_inputs > 0 {
            (t.side_queue(a.pending_inputs), MODEL)
        } else {
            (activity.label().into(), MUTED)
        };
        let child = a.address != "main";
        let indent = if child { "↳ " } else { "" };
        let label = format!(
            "{} {indent}@{}",
            if active { "›" } else { " " },
            single_line(&a.address)
        );
        frame.render_widget(
            Line::styled(
                shorten(&label, width),
                if active {
                    emphasis(if child { MODEL } else { ACCENT })
                } else {
                    Style::new().fg(if child { MODEL } else { MAIN_AGENT })
                },
            ),
            row(area, y),
        );
        frame.render_widget(
            Line::styled(
                format!(
                    "  {}{}",
                    " ".repeat(indent.width()),
                    shorten(&text, width.saturating_sub(2 + indent.width()))
                ),
                Style::new().fg(color),
            ),
            row(area, y + 1),
        );
        let address = Address::new(app.active.session.clone(), a.address.clone());
        let target = app.target(&address);
        app.sidebar.hits.push((
            Rect::new(area.x, area.y + y, area.width, 2),
            Action::Agent(target),
        ));
    }
    let hint = if app.available() {
        format!("Alt+←/→  {}", t.side_switch())
    } else {
        t.side_last().into()
    };
    frame.render_widget(
        Line::styled(hint, Style::new().fg(MUTED)),
        row(area, area.height - 1),
    );
}

fn jobs(frame: &mut Frame<'_>, app: &mut App, area: Rect, focused: bool) {
    let t = ui();
    let b = &app.background;
    #[cfg(feature = "ui-lab")]
    if app.replay_time.is_some() && b.fetched_at.is_none() {
        frame.render_widget(
            Line::styled(t.lab_no_jobs(), Style::new().fg(MUTED)),
            row(area, 0),
        );
        return;
    }
    let width = usize::from(area.width);
    let count = b.matching().count();
    let running = b
        .matching()
        .filter(|j| j.status == JobStatus::Running)
        .count();
    let scope = if b.current_only {
        format!("@{}", app.active.agent)
    } else {
        t.jobs_all().into()
    };
    let scope = if b.query.is_empty() {
        scope
    } else {
        format!("{} /{}", t.jobs_filter(), b.query)
    };
    let extra = if running > 0 {
        t.jobs_active(running)
    } else {
        format!("{count}")
    };
    frame.render_widget(
        Line::from(vec![
            Span::styled(
                shorten(&scope, width.saturating_sub(extra.width() + 2)),
                Style::new().fg(MUTED),
            ),
            Span::styled(format!("  {extra}"), emphasis(JOBS)),
        ]),
        row(area, 0),
    );
    app.sidebar.hits.push((row(area, 0), Action::Scope));
    let limit = usize::from(area.height - 2) / 2;
    let top = &mut app.sidebar.jobs_top;
    if focused
        && let Some(pos) = b
            .matching()
            .position(|j| b.selected.as_ref().is_some_and(|k| k.matches(j)))
    {
        *top = (*top).clamp((pos + 1).saturating_sub(limit), pos);
    }
    *top = (*top).min(count.saturating_sub(limit));
    if count == 0 {
        let msg = if b.problem.is_some() {
            t.jobs_info()
        } else if b.list_ticket.is_some() {
            t.jobs_loading()
        } else if !b.query.is_empty() {
            t.jobs_none()
        } else if b.current_only {
            t.jobs_owner_empty()
        } else {
            t.jobs_empty()
        };
        frame.render_widget(Line::styled(msg, Style::new().fg(MUTED)), row(area, 2));
    }
    for (i, job) in b.matching().skip(*top).take(limit).enumerate() {
        let selected = focused && b.selected.as_ref().is_some_and(|k| k.matches(job));
        let y = 1 + i as u16 * 2;
        let (_, glyph, color) = status(job.status);
        let duration = elapsed(b.fetched_at, job);
        let marker = if selected { "›" } else { glyph };
        let room = width.saturating_sub(duration.width() + marker.width() + 2);
        let id = shorten(&single_line(&job.id), room);
        let owner = shorten(
            &format!("  @{}", single_line(&job.agent)),
            room.saturating_sub(id.width()),
        );
        let pad = width
            .saturating_sub(marker.width() + 1 + id.width() + owner.width() + duration.width());
        let hit = Rect::new(area.x, area.y + y, area.width, 2);
        if selected {
            frame.buffer_mut().set_style(hit, focused_row());
        }
        frame.render_widget(
            Line::from(vec![
                Span::styled(format!("{marker} "), emphasis(color)),
                Span::styled(id, emphasis(SURFACE_TEXT)),
                Span::styled(
                    owner,
                    Style::new().fg(if job.agent == "main" {
                        MAIN_AGENT
                    } else {
                        MODEL
                    }),
                ),
                Span::styled(
                    format!("{}{duration}", " ".repeat(pad)),
                    Style::new().fg(MUTED),
                ),
            ]),
            row(area, y),
        );
        frame.render_widget(
            Line::styled(
                format!("  {}", shorten(&title(job), width - 2)),
                Style::new().fg(if selected { SURFACE_TEXT } else { MUTED }),
            ),
            row(area, y + 1),
        );
        app.sidebar.hits.push((hit, Action::Job(Key::of(job))));
    }
    let footer = row(area, area.height - 1);
    let text = if focused {
        format!("↑↓ {}  A {}", t.jobs_switch(), t.jobs_scope())
    } else {
        format!("{} {}", Shortcut::JOBS.label, t.jobs_browse())
    };
    frame.render_widget(Line::styled(text, Style::new().fg(MUTED)), footer);
    app.sidebar.hits.push((
        footer,
        if focused {
            Action::Scope
        } else {
            Action::Browse
        },
    ));
}
