use super::{Action, context, row};
use crate::{
    app::{Activity, Address, App},
    i18n::ui,
    text::{shorten, shorten_middle, single_line},
    theme::*,
};
use kuku_client::{AgentSummary, Target};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

pub(super) fn pending(agent: &AgentSummary) -> usize {
    agent.questions.len() + usize::from(agent.permission.is_some())
}

fn target(app: &App, name: &str) -> Target {
    app.target(&Address::new(app.active.session.clone(), name.to_owned()))
}

pub(super) fn move_cursor(app: &mut App, delta: isize) {
    let visible = || {
        app.related_agents
            .roster()
            .filter(|a| !app.sidebar.pending || pending(a) > 0)
    };
    let current = app.sidebar.cursor.as_deref().unwrap_or(&app.active.agent);
    let offset = visible()
        .position(|a| a.address == current)
        .map_or(0, |i| i.saturating_add_signed(delta));
    if let Some(a) = visible().nth(offset) {
        app.sidebar.cursor = Some(a.address.clone());
    }
}

pub(super) fn select(app: &mut App) {
    let name = app.sidebar.cursor.as_deref().unwrap_or(&app.active.agent);
    if app
        .related_agents
        .roster()
        .any(|a| a.address == name && (!app.sidebar.pending || pending(a) > 0))
    {
        app.sidebar_action(Action::Agent(target(app, name)));
    }
}

pub(super) fn render(frame: &mut Frame<'_>, app: &mut App, area: Rect) -> bool {
    let t = ui();
    let width = usize::from(area.width);
    let total = app.agent_count();
    let waiting = app
        .related_agents
        .roster()
        .filter(|a| pending(a) > 0)
        .count();
    let changed = app.sidebar.last_target.as_ref() != Some(&app.active);
    if changed {
        app.sidebar.last_target = Some(app.active.clone());
        app.sidebar.cursor = None;
        app.sidebar.pending = false;
    }
    app.sidebar.pending &= waiting > 0;
    let filtered = app.sidebar.pending;
    let count = if filtered { waiting } else { total };
    let overlay = app.sidebar.overlay;
    let spacious = area.width >= 26 && area.height >= 25;
    let gap = u16::from(area.height >= 14);
    // Keep up to ten agents visible before adding timing rows.
    let spare = area
        .height
        .saturating_sub(2 + gap + count.clamp(1, 10) as u16);
    let facts = if area.height >= 31 {
        6
    } else if area.height >= 10 && spare >= 5 {
        5
    } else if spare >= 3 {
        3
    } else {
        2
    };
    let height = area.height - facts - gap - 2;
    // A single line per conversation takes precedence over scrolling to see
    // the tenth collaborator. On taller screens expose the model and address.
    let stride = if spacious && (count <= usize::from(height) / 2 || height >= 26) {
        2
    } else {
        1
    };
    let limit = usize::from(height / stride);
    let visible = || {
        app.related_agents
            .roster()
            .filter(|a| !filtered || pending(a) > 0)
    };
    let cursor = app.sidebar.cursor.as_deref().unwrap_or(&app.active.agent);
    let selected = visible().position(|a| a.address == cursor);
    let mut top = app.sidebar.agent_top.min(count.saturating_sub(limit));
    if (changed || overlay)
        && let Some(idx) = selected
    {
        top = top.clamp((idx + 1).saturating_sub(limit), idx);
    }
    app.sidebar.agent_top = top;
    let all = format!("{} {}", t.side_all(), total.max(1));
    let left = Rect {
        width: all.width() as u16,
        ..row(area, 0)
    };
    frame.render_widget(Line::styled(all, emphasis(MUTED)), left);
    if total > 0 {
        app.sidebar.hits.push((
            left,
            if filtered {
                Action::Filter(false)
            } else {
                Action::All
            },
        ));
    }
    if waiting > 0 {
        let badge = format!("◆ {}", t.side_pending(waiting));
        let badge = shorten(&badge, width.saturating_sub(usize::from(left.width) + 1));
        let button = Rect::new(
            area.right() - badge.width() as u16,
            area.y,
            badge.width() as u16,
            1,
        );
        let style = if filtered {
            emphasis(WARNING).underlined()
        } else {
            emphasis(WARNING)
        };
        frame.render_widget(Line::styled(badge, style), button);
        app.sidebar.hits.push((button, Action::Filter(!filtered)));
    } else if count > limit {
        let range = format!("{}–{}", top + 1, top + limit);
        frame.render_widget(
            Line::styled(range, Style::new().fg(MUTED)).right_aligned(),
            row(area, 0),
        );
    }
    if total == 0 {
        let label = format!("› @{}", single_line(&app.active.agent));
        frame.render_widget(
            Line::styled(shorten(&label, width), emphasis(MAIN_AGENT)),
            row(area, 1),
        );
        let state = if !app.available() {
            app.service_status().label()
        } else if app.pane().exists {
            app.pane().activity().label()
        } else {
            t.side_new()
        };
        frame.render_widget(
            Line::styled(shorten(state, width), Style::new().fg(MUTED)),
            row(area, 2),
        );
    }
    let mut moving = false;
    for (index, a) in visible().skip(top).take(limit).enumerate() {
        let active = a.address == app.active.agent;
        let highlighted = if overlay {
            selected == Some(index + top)
        } else {
            active
        };
        let y = 1 + index as u16 * stride;
        let area = Rect {
            height: stride,
            ..row(area, y)
        };
        if highlighted {
            frame.buffer_mut().set_style(area, focused_row());
        }
        let activity = app.agent_activity(a);
        let waiting = pending(a);
        let (mark, tone) = if waiting > 0 {
            ("◆", WARNING)
        } else if activity.executing() && app.available() {
            moving = true;
            (if app.sidebar.pulse { "◉" } else { "●" }, ACCENT)
        } else {
            match activity {
                Activity::Failed => ("!", ERROR),
                Activity::Interrupted | Activity::Stopped => ("Ⅱ", WARNING),
                Activity::Finished => ("✓", SUCCESS),
                _ => ("○", MUTED),
            }
        };
        let status = if waiting > 0 {
            t.side_pending(waiting)
        } else if !app.available() {
            t.side_last().to_owned()
        } else if a.pending_inputs > 0
            && !matches!(
                activity,
                Activity::Failed | Activity::Interrupted | Activity::Stopped
            )
        {
            t.side_queue(a.pending_inputs)
        } else {
            activity.label().to_owned()
        };
        let title = a
            .title
            .as_deref()
            .map(single_line)
            .unwrap_or_else(|| format!("@{}", a.address));
        let address = format!("@{}", a.address);
        let auxiliary = if stride == 1 && a.title.is_some() {
            shorten_middle(&address, (width / 3).min(14))
        } else {
            shorten(&status, (width / 3).min(15))
        };
        let room = width.saturating_sub(auxiliary.width() + 5);
        let label = shorten(&title, room);
        let pad = " ".repeat(room - label.width() + 1);
        frame.render_widget(
            Line::from(vec![
                Span::styled(if active { "› " } else { "  " }, emphasis(ACCENT)),
                Span::styled(format!("{mark} "), emphasis(tone)),
                Span::styled(
                    label,
                    if highlighted {
                        emphasis(SURFACE_TEXT)
                    } else {
                        Style::new().fg(SURFACE_TEXT)
                    },
                ),
                Span::raw(pad),
                Span::styled(
                    auxiliary,
                    Style::new().fg(if waiting > 0 { WARNING } else { MUTED }),
                ),
            ]),
            row(area, 0),
        );
        if stride == 2 {
            let model = a
                .model
                .as_deref()
                .map(single_line)
                .unwrap_or_else(|| "—".into());
            let space = width.saturating_sub(4);
            let detail = if a.title.is_some() {
                let id = shorten_middle(&address, space / 2);
                format!(
                    "{} · {id}",
                    shorten_middle(&model, space.saturating_sub(id.width() + 3))
                )
            } else {
                shorten_middle(&model, space)
            };
            frame.render_widget(
                Line::styled(format!("    {detail}"), Style::new().fg(MUTED)),
                row(area, 1),
            );
        }
        let dest = target(app, &a.address);
        app.sidebar.hits.push((area, Action::Agent(dest)));
    }
    let navigation = row(area, height + 1);
    let mut x = area.x;
    let previous = app.previous_agent().map(str::to_owned);
    for (name, label) in [
        ("main", "@main"),
        (previous.as_deref().unwrap_or(""), t.side_previous()),
    ] {
        if name.is_empty() || name == app.active.agent || (name == "main" && x != area.x) {
            continue;
        }
        let label = format!("↩ {label}");
        if x + label.width() as u16 > area.right() {
            continue;
        }
        let rect = Rect::new(x, navigation.y, label.width() as u16, 1);
        frame.render_widget(Line::styled(label, emphasis(ACCENT)), rect);
        let dest = target(app, name);
        app.sidebar.hits.push((rect, Action::Agent(dest)));
        x = rect.right() + 2;
    }
    let usage = Rect::new(area.x, area.bottom() - facts, area.width, facts);
    context::render(frame, app, usage);
    moving
}
