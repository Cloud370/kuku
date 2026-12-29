//! One workspace for the conversation, its collaborators and background work.
//! A narrow terminal borrows the screen while the workspace is open.
use super::background::{elapsed, status, title};
use crate::{
    app::{Address, App, Modal, background_jobs::Control},
    i18n::ui,
    jobs::background::Key,
    text::{shorten, single_line},
    theme::*,
};
use crossterm::event::{Event, KeyCode, MouseButton, MouseEvent, MouseEventKind};
use kuku_client::{JobStatus, Target};
use ratatui::{
    Frame,
    layout::{Position, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthStr;

mod agents;
mod changes;
mod context;

const MIN_WIDTH: u16 = 30;
const MAIN_WIDTH: u16 = 58;
const MIN_HEIGHT: u16 = 9;
// ConPTY and Unicode width tables disagree on U+2630. One extra cell in a
// full-screen repaint scrolls the viewport and shifts every mouse target.
pub(super) const MENU_ICON: &str = "≡";

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Tab {
    #[default]
    Agents,
    Jobs,
    Changes,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Drag {
    Width,
    Height,
}

#[derive(Clone, PartialEq)]
enum Action {
    Toggle,
    Split,
    Pick(usize, Tab),
    Agent(Target),
    Filter(bool),
    All,
    Job(Key),
    Change(changes::ChangeKey),
    Scope,
    Browse,
}

pub(crate) struct Sidebar {
    pub(crate) show: Option<bool>,
    overlay: bool,
    split: Option<bool>,
    tabs: [Tab; 2],
    width: Option<u16>,
    ratio: u16,
    drag: Option<Drag>,
    pressed: Option<Action>,
    screen: Rect,
    area: Rect,
    panes: [Rect; 2],
    pending: bool,
    cursor: Option<String>,
    agent_top: usize,
    jobs_top: usize,
    changes: changes::Changes,
    hits: Vec<(Rect, Action)>,
    generation: u64,
    last_target: Option<Address>,
    // Only visible running rows request a slow pulse. No background polling.
    pub(crate) deadline: Option<Instant>,
    pulse: bool,
}

impl Default for Sidebar {
    fn default() -> Self {
        Self {
            show: None,
            overlay: false,
            split: None,
            tabs: [Tab::Agents, Tab::Jobs],
            width: None,
            ratio: 64,
            drag: None,
            pressed: None,
            screen: Rect::ZERO,
            area: Rect::ZERO,
            panes: [Rect::ZERO; 2],
            pending: false,
            cursor: None,
            agent_top: 0,
            jobs_top: 0,
            changes: Default::default(),
            hits: Vec::new(),
            generation: 0,
            last_target: None,
            deadline: None,
            pulse: false,
        }
    }
}

fn narrow(screen: Rect) -> bool {
    screen.width < MIN_WIDTH + MAIN_WIDTH
}

impl Sidebar {
    fn layout(&mut self, screen: Rect, focused: bool, has_jobs: bool, enabled: bool) -> Rect {
        self.screen = screen;
        self.hits.clear();
        self.panes = [Rect::ZERO; 2];
        self.area = Rect::ZERO;
        // Opening the drawer takes focus. A resize must never redirect the
        // next Enter to a draft underneath it.
        self.overlay &= enabled;
        let docked = !narrow(screen) && self.show.unwrap_or(screen.width >= 100 || focused);
        if !(docked || self.overlay) || screen.height < MIN_HEIGHT || screen.width < 22 {
            self.drag = None;
            return if self.overlay { Rect::ZERO } else { screen };
        }
        let width = if self.overlay {
            screen.width
        } else {
            self.width
                .unwrap_or_else(|| (screen.width / 4).clamp(MIN_WIDTH, 40))
                .clamp(MIN_WIDTH, screen.width - MAIN_WIDTH)
        };
        self.area = Rect::new(screen.right() - width, screen.y, width, screen.height);
        let (can_split, split) = (self.can_split(), self.split.unwrap_or(has_jobs || focused));
        self.panes[0] = self.area;
        if can_split && split {
            let height = ((u32::from(screen.height) * u32::from(self.ratio) / 100) as u16)
                .clamp(MIN_HEIGHT, screen.height - MIN_HEIGHT - 1);
            self.panes[0].height = height;
            self.panes[1] = Rect::new(
                self.area.x,
                screen.y + height + 1,
                width,
                screen.height - height - 1,
            );
        }
        if focused && self.region(Tab::Jobs).is_empty() {
            self.pick(usize::from(!self.panes[1].is_empty()), Tab::Jobs);
        }
        Rect {
            width: screen.width - width,
            ..screen
        }
    }

    fn can_split(&self) -> bool {
        !self.overlay && self.area.height > MIN_HEIGHT * 2
    }

    pub(super) fn shows_agents(&self) -> bool {
        !self.region(Tab::Agents).is_empty()
    }

    fn region(&self, tab: Tab) -> Rect {
        self.tabs
            .iter()
            .position(|t| *t == tab)
            .map_or(Rect::ZERO, |i| self.panes[i])
    }

    fn pick(&mut self, index: usize, tab: Tab) {
        if self.tabs[1 - index] == tab {
            self.tabs.swap(0, 1);
        } else {
            self.tabs[index] = tab;
        }
    }

    pub(crate) fn tick(&mut self, now: Instant) -> bool {
        if self.deadline.is_some_and(|at| at <= now) {
            self.deadline = None;
            self.pulse = !self.pulse;
            return true;
        }
        false
    }

    fn hit(&self, at: Position) -> Option<&Action> {
        self.hits
            .iter()
            .find(|(rect, _)| rect.contains(at))
            .map(|(_, a)| a)
    }
}

impl App {
    fn can_use_sidebar(&self) -> bool {
        self.modal.is_none() && !self.pane().transcript.browsing_edits()
            || matches!(self.modal, Some(Modal::Jobs))
                && !self.background.zoom
                && self.background.confirm.is_none()
    }

    pub(crate) fn toggle_sidebar(&mut self) {
        let s = &mut self.sidebar;
        if s.overlay || narrow(s.screen) {
            s.overlay = !s.overlay;
            s.cursor = None;
        } else {
            s.show = Some(s.area.is_empty());
        }
    }

    pub(crate) fn workspace_event(&mut self, event: &Event) -> bool {
        if !self.can_use_sidebar() {
            self.sidebar.pressed = None;
            self.sidebar.drag = None;
            return false;
        }
        match event {
            Event::Mouse(mouse) => return self.sidebar_mouse(*mouse),
            Event::Resize(..) | Event::FocusLost => {
                self.sidebar.pressed = None;
                self.sidebar.drag = None;
            }
            Event::Key(key) if self.sidebar.overlay => {
                match key.code {
                    KeyCode::Esc => self.sidebar.overlay = false,
                    _ if self.sidebar.area.is_empty() => {}
                    KeyCode::Enter => match self.sidebar.tabs[0] {
                        Tab::Agents => {
                            agents::select(self);
                            if !self.sidebar.overlay {
                                self.guard_agent_enter();
                            }
                        }
                        Tab::Jobs => self.sidebar_action(Action::Browse),
                        Tab::Changes => self.sidebar.overlay = !changes::open_selected(self),
                    },
                    KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                        let tabs = [Tab::Agents, Tab::Jobs, Tab::Changes];
                        let index = self.sidebar.tabs[0] as usize;
                        let back = matches!(key.code, KeyCode::Left | KeyCode::BackTab);
                        self.sidebar
                            .pick(0, tabs[(index + if back { 2 } else { 1 }) % tabs.len()]);
                    }
                    KeyCode::Up | KeyCode::Down => {
                        self.scroll_panel(
                            self.sidebar.tabs[0],
                            if key.code == KeyCode::Up { -1 } else { 1 },
                        );
                    }
                    _ => {}
                }
                return true;
            }
            Event::Paste(_) if self.sidebar.overlay => return true,
            _ => {}
        }
        false
    }

    fn scroll_panel(&mut self, tab: Tab, delta: isize) {
        match tab {
            Tab::Agents if self.sidebar.overlay => agents::move_cursor(self, delta),
            Tab::Agents => {
                self.sidebar.agent_top = self.sidebar.agent_top.saturating_add_signed(delta)
            }
            Tab::Jobs if matches!(self.modal, Some(Modal::Jobs)) => {
                self.job_control(Control::Move(delta))
            }
            Tab::Jobs => self.sidebar.jobs_top = self.sidebar.jobs_top.saturating_add_signed(delta),
            Tab::Changes => changes::scroll(self, delta),
        }
    }

    fn sidebar_mouse(&mut self, mouse: MouseEvent) -> bool {
        use MouseEventKind::*;
        let s = &mut self.sidebar;
        let at = Position::new(mouse.column, mouse.row);
        let inside = s.overlay || s.area.contains(at);
        if s.generation != self.generation {
            s.pressed = None;
            s.drag = None;
            return inside;
        }
        match mouse.kind {
            Down(MouseButton::Left) => {
                s.pressed = s.hit(at).cloned();
                s.drag = if inside && !s.overlay && s.area.x == at.x {
                    Some(self::Drag::Width)
                } else if inside && !s.panes[1].is_empty() && s.panes[0].bottom() == at.y {
                    Some(self::Drag::Height)
                } else {
                    None
                };
                return inside || s.pressed.is_some();
            }
            Drag(MouseButton::Left) => {
                s.pressed = None;
                match s.drag {
                    Some(self::Drag::Width) => {
                        s.width = Some(s.screen.right().saturating_sub(at.x).clamp(
                            MIN_WIDTH,
                            s.screen.width.saturating_sub(MAIN_WIDTH).max(MIN_WIDTH),
                        ))
                    }
                    Some(self::Drag::Height) => {
                        s.ratio = (100 * u32::from(at.y.saturating_sub(s.area.y))
                            / u32::from(s.area.height.max(1)))
                        .min(100) as u16
                    }
                    None => return inside,
                }
                return true;
            }
            Up(MouseButton::Left) => {
                if s.drag.take().is_some() {
                    return true;
                }
                if let Some(action) = s.pressed.take() {
                    if s.hit(at) == Some(&action) {
                        self.clear_agent_enter_guard();
                        self.sidebar_action(action);
                    }
                    return true;
                }
            }
            ScrollUp | ScrollDown if inside => {
                if let Some(i) = s.panes.iter().position(|p| p.contains(at)) {
                    let tab = s.tabs[i];
                    self.scroll_panel(tab, if mouse.kind == ScrollDown { 1 } else { -1 });
                }
            }
            _ => {}
        }
        inside
    }

    fn sidebar_action(&mut self, action: Action) {
        match action {
            Action::Toggle => self.toggle_sidebar(),
            Action::Split => self.sidebar.split = Some(self.sidebar.panes[1].is_empty()),
            Action::Pick(index, tab) => {
                if tab != Tab::Jobs && matches!(self.modal, Some(Modal::Jobs)) {
                    self.job_control(Control::Close);
                }
                self.sidebar.pick(index, tab);
            }
            Action::Agent(target) => {
                if target.workspace != self.workspace
                    || target.session_id != self.active.session
                    || !self
                        .related_agents
                        .roster()
                        .any(|a| a.address == target.agent)
                {
                    return;
                }
                if matches!(self.modal, Some(Modal::Jobs)) {
                    self.job_control(Control::Close);
                }
                self.sidebar.overlay = false;
                if target.agent == self.active.agent {
                    self.open_current_request();
                } else {
                    self.select_agent(target);
                }
            }
            Action::Filter(pending) => {
                self.sidebar.pending = pending;
                self.sidebar.cursor = self
                    .related_agents
                    .roster()
                    .find(|agent| pending && agents::pending(agent) > 0)
                    .map(|agent| agent.address.clone());
                self.sidebar.agent_top = 0;
            }
            Action::All => {
                self.sidebar.overlay = false;
                self.open_agents();
            }
            Action::Job(key) => {
                if self.background.matching().any(|job| key.matches(job)) {
                    self.sidebar.overlay = false;
                    self.select_job(key);
                }
            }
            Action::Change(key) => {
                self.sidebar.overlay = false;
                changes::select(self, key);
            }
            Action::Scope => self.job_control(Control::Scope),
            Action::Browse => {
                self.sidebar.overlay = false;
                self.open_jobs()
            }
        }
    }
}

pub(super) fn render(frame: &mut Frame<'_>, screen: Rect, app: &mut App) -> Rect {
    let focused = matches!(app.modal, Some(Modal::Jobs));
    let enabled = app.can_use_sidebar() && !focused;
    let main = if focused && app.background.zoom {
        app.sidebar.layout(Rect::ZERO, false, false, false);
        screen
    } else {
        app.sidebar
            .layout(screen, focused, !app.background.page.is_empty(), enabled)
    };
    let s = &mut app.sidebar;
    if s.generation != app.generation {
        s.pressed = None;
        s.drag = None;
        s.generation = app.generation;
    }
    let area = s.area;
    let mut moving = false;
    // An empty lower pane takes no space. Keep its single subscription so a
    // newly started job can reveal itself without another browser.
    let watch = !area.is_empty()
        && (!s.region(Tab::Jobs).is_empty()
            || (s.split.is_none() && s.can_split() && s.tabs[1] == Tab::Jobs));
    app.sync_jobs(watch);
    if app.sidebar.overlay && area.is_empty() {
        frame.render_widget(Line::styled(ui().jobs_resize(), emphasis(WARNING)), screen);
    } else if !area.is_empty() {
        let s = &app.sidebar;
        let buffer = frame.buffer_mut();
        buffer.set_style(area, panel().bg(SIDEBAR));
        let line = |kind| {
            Style::new().fg(if s.drag == Some(kind) {
                ACCENT
            } else {
                TURN_RULE
            })
        };
        if !s.overlay {
            for y in area.y..area.bottom() {
                buffer.set_string(area.x, y, "│", line(Drag::Width));
            }
        }
        if !s.panes[1].is_empty() {
            let y = s.panes[0].bottom();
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
                emphasis(if s.drag == Some(Drag::Height) {
                    ACCENT
                } else {
                    MUTED
                }),
            );
        }
        for (i, region) in app
            .sidebar
            .panes
            .into_iter()
            .enumerate()
            .filter(|(_, p)| !p.is_empty())
        {
            let tab = app.sidebar.tabs[i];
            let body = header(frame, &mut app.sidebar, region, i);
            match tab {
                Tab::Agents => moving = agents::render(frame, app, body),
                Tab::Jobs => jobs(frame, app, body, focused),
                Tab::Changes => changes::render(frame, app, body),
            }
        }
    }
    let s = &mut app.sidebar;
    if moving && enabled && app.model_editor.is_none() {
        s.deadline
            .get_or_insert_with(|| Instant::now() + Duration::from_millis(650));
    } else {
        s.deadline = None;
    }
    main
}

/// Share the existing Session header with the workspace button. Keep the
/// transcript and composer at their original height even on phones.
pub(super) fn opener(frame: &mut Frame<'_>, app: &mut App, area: Rect) -> Rect {
    if !app.sidebar.area.is_empty()
        || app.sidebar.screen.height < MIN_HEIGHT
        || area.width < 22
        || area.is_empty()
    {
        return area;
    }
    let pending = app
        .related_agents
        .roster()
        .filter(|a| agents::pending(a) > 0)
        .count();
    let label = if pending != 0 {
        format!(" {MENU_ICON} {pending}◆ ")
    } else if area.width >= 52 {
        format!(" {MENU_ICON} {} ", ui().side_menu())
    } else {
        format!(" {MENU_ICON} ")
    };
    let width = label.width() as u16;
    let button = Rect::new(area.right() - width, area.y, width, 1);
    let color = if pending == 0 { ACCENT } else { WARNING };
    frame.render_widget(Line::styled(label, emphasis(color).bg(SIDEBAR)), button);
    app.sidebar.hits.push((button, Action::Toggle));
    Rect {
        width: area.width - width - 1,
        ..area
    }
}

fn header(frame: &mut Frame<'_>, s: &mut Sidebar, area: Rect, index: usize) -> Rect {
    let mut x = area.x + if area.width < 24 { 0 } else { 2 };
    let y = area.y + u16::from(index == 0 && area.height >= 13);
    let t = ui();
    let end = if index != 0 {
        area.right()
    } else if s.can_split() {
        area.right() - 6
    } else {
        area.right() - 3
    };
    let tabs = [
        (t.side_team(), Tab::Agents, ACCENT),
        ("Jobs", Tab::Jobs, JOBS),
        (t.side_changes(), Tab::Changes, SUCCESS),
    ];
    let gap = if tabs.iter().map(|t| t.0.width()).sum::<usize>() + 5 <= usize::from(end - x) {
        2
    } else {
        1
    };
    for (name, value, color) in tabs {
        let rect = Rect::new(x, y, (name.width() as u16).min(end.saturating_sub(x)), 1);
        let style = if s.tabs[index] == value {
            emphasis(color).add_modifier(Modifier::UNDERLINED)
        } else {
            Style::new().fg(MUTED)
        };
        frame.render_widget(Line::styled(name, style), rect);
        s.hits.push((rect, Action::Pick(index, value)));
        x = rect.right() + gap;
    }
    if index == 0 {
        if s.can_split() {
            let rect = Rect::new(area.right() - 6, y, 2, 1);
            let button = if s.panes[1].is_empty() { "+" } else { "−" };
            frame.render_widget(Line::styled(button, emphasis(MUTED)), rect);
            s.hits.push((rect, Action::Split));
        }
        let rect = Rect::new(area.right() - 3, y, 2, 1);
        frame.render_widget(Line::styled("×", emphasis(MUTED)), rect);
        s.hits.push((rect, Action::Toggle));
    }
    let top = y + 1 + u16::from(area.height >= 13);
    Rect::new(area.x + 2, top, area.width - 3, area.bottom() - top)
}

fn row(area: Rect, offset: u16) -> Rect {
    Rect::new(area.x, area.y + offset, area.width, 1)
}

fn jobs(frame: &mut Frame<'_>, app: &mut App, area: Rect, focused: bool) {
    let t = ui();
    let b = &app.background;
    #[cfg(feature = "ui-lab")]
    if app.replaying && b.fetched_at.is_none() {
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
        format!("/jobs {}", t.jobs_browse())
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
