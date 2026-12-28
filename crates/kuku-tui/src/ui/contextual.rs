use crate::i18n::ui;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::contextual::{ContextControl, ContextHit};
use crate::keys::Shortcut;
use crate::text::{compact_token_count, shorten};
use crate::theme::{ACCENT, MUTED, WARNING, emphasis, focused_row};

pub(super) fn tab_hint(app: &App) -> &'static str {
    if app.guarded_draft() {
        "›"
    } else {
        Shortcut::TAB.label
    }
}

pub(super) fn label(app: &App, control: &ContextControl) -> String {
    if app.guarded_draft() {
        return action_label(control).to_owned();
    }
    match control {
        ContextControl::Request { .. } => ui().shell_request_key().into(),
        ContextControl::RepairCredentials { .. } => ui().shell_repair_key().into(),
        ContextControl::Interrupt { .. } => {
            format!("{} {}", Shortcut::TAB.label, ui().shell_stop())
        }
        ContextControl::ReviewJobCleanup { .. }
        | ContextControl::ReviewBlocked { .. }
        | ContextControl::PendingRecovery { .. } => {
            format!("{} · {}", action_label(control), Shortcut::TAB.label)
        }
        ContextControl::Reconnect { .. } => ui().shell_reconnect_action(Shortcut::RECONNECT.label),
        ContextControl::CacheWarning { .. } => ui().shell_cache_key().into(),
    }
}

pub(super) fn action_label(control: &ContextControl) -> &'static str {
    match control {
        ContextControl::Request { .. } => ui().shell_request(),
        ContextControl::RepairCredentials { .. } => ui().shell_repair(),
        ContextControl::Interrupt { .. } => ui().shell_stop(),
        ContextControl::ReviewJobCleanup { .. } => ui().shell_cleanup(),
        ContextControl::ReviewBlocked { .. } => ui().shell_blocked(),
        ContextControl::PendingRecovery { .. } if control.is_send_recovery() => {
            ui().shell_pending_send()
        }
        ContextControl::PendingRecovery { .. } if control.is_interrupt_recovery() => {
            ui().shell_stop_receipt()
        }
        ContextControl::PendingRecovery { .. } => ui().shell_saved_commands(),
        ContextControl::Reconnect { .. } => ui().shell_reconnect(),
        ContextControl::CacheWarning { .. } => ui().shell_warn_cache(),
    }
}

pub(super) fn reading_line(app: &App, width: usize) -> Option<Line<'static>> {
    let unseen = app.pane().transcript.history_hint()?;
    let back = Shortcut::LATEST.label;
    let focus = if app.composer_focused() {
        ui().shell_edit()
    } else {
        ui().shell_scroll()
    };
    let content = if unseen {
        format!(" · {}", ui().shell_unseen())
    } else {
        String::new()
    };
    let normal = ui().shell_history_long(focus, back, content);
    let compact = if unseen {
        ui().shell_history_new(back)
    } else {
        ui().shell_history_back(back)
    };
    let medium = format!("{} · {back}", ui().shell_history());
    let text = if normal.width() <= width {
        normal
    } else if !unseen && medium.width() <= width {
        medium
    } else if compact.width() <= width {
        compact
    } else {
        back.to_owned()
    };
    let mut line = Line::styled(shorten(&text, width), Style::new().fg(MUTED));
    if let Some(rest) = text.strip_prefix(ui().shell_history()) {
        line = Line::from(vec![
            Span::styled(ui().shell_history(), emphasis(ACCENT)),
            Span::styled(rest.to_owned(), Style::new().fg(MUTED)),
        ]);
    }
    Some(line)
}

pub(super) fn focused_hint(app: &App, width: usize) -> Option<Vec<Line<'static>>> {
    if app.pane().transcript.focused_rewind_group().is_some() {
        return Some(vec![
            Line::styled(shorten(ui().shell_rewound(), width), focused_row()),
            Line::styled(
                key_hint(ui().shell_browse(), ui().shell_browse_short(), width),
                Style::new().fg(MUTED),
            ),
        ]);
    }
    if !app.pane().contextual_focus.active {
        return None;
    }
    if let (Some(ContextControl::CacheWarning { since_turn }), Some(warning)) = (
        app.pane().contextual_focus.cursor.as_ref(),
        app.cache_warning(),
    ) {
        if *since_turn == warning.since_turn {
            let detail = ui().shell_cache_detail(
                compact_token_count(warning.read_tokens),
                compact_token_count(warning.input_tokens),
            );
            return Some(vec![
                Line::styled(shorten(&detail, width), Style::new().fg(WARNING)),
                Line::styled(shorten(ui().shell_dismiss_keys(), width), focused_row()),
            ]);
        }
    }
    let action = app
        .pane()
        .contextual_focus
        .cursor
        .as_ref()
        .map_or(ui().shell_context_action(), action_label);
    let escape = key_hint(ui().shell_act_keys(), ui().shell_act_short(), width);
    Some(vec![
        Line::styled(shorten(&format!("▶ {action}"), width), focused_row()),
        Line::styled(escape, Style::new().fg(MUTED)),
    ])
}

pub(super) fn cache_warning_hit(app: &mut App, status: Rect, row: usize, x: usize, len: usize) {
    let Some(since_turn) = app.cache_warning().map(|w| w.since_turn) else {
        return;
    };
    if row < usize::from(status.height) && x + len <= usize::from(status.width) {
        app.contextual_hits.push(ContextHit {
            area: Rect::new(status.x + x as u16, status.y + row as u16, len as u16, 1),
            control: ContextControl::CacheWarning { since_turn },
        });
    }
}

pub(super) fn render_chip(
    frame: &mut Frame<'_>,
    app: &mut App,
    control: &ContextControl,
    area: Rect,
) {
    if area.is_empty() {
        return;
    }
    let text = shorten(&label(app, control), usize::from(area.width));
    let focused = app.pane().contextual_focus.active
        && app.pane().contextual_focus.cursor.as_ref() == Some(control);
    let style = if focused {
        focused_row()
    } else {
        emphasis(ACCENT)
    };
    frame.render_widget(Paragraph::new(Span::styled(text, style)), area);
    app.contextual_hits.push(ContextHit {
        area,
        control: control.clone(),
    });
}

pub(super) fn service_controls(app: &App) -> Vec<ContextControl> {
    app.contextual_controls()
        .into_iter()
        .filter(ContextControl::is_service)
        .collect()
}

pub(super) fn render_service(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    let controls = service_controls(app);
    if area.is_empty() {
        return;
    }
    let mut x = area.x;
    for control in controls {
        let remaining = area.right().saturating_sub(x);
        if remaining == 0 {
            break;
        }
        let width = u16::try_from(label(app, &control).width())
            .unwrap_or(u16::MAX)
            .min(remaining);
        render_chip(
            frame,
            app,
            &control,
            Rect::new(x, area.y, width, area.height),
        );
        x = x.saturating_add(width).saturating_add(1);
    }
}

fn key_hint(full: &str, compact: &str, width: usize) -> String {
    if UnicodeWidthStr::width(full) <= width {
        full.to_owned()
    } else {
        shorten(compact, width)
    }
}
