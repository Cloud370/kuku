use crate::i18n::ui;
use kuku_client::{
    MemoryAction, MemoryMode, MemoryOrigin, MemoryReference, MemoryScope, MemoryStatus,
    MemoryUpdate,
};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::app::App;
use crate::interaction::memory::{
    ChangeLabel, Item, MODES, MemoryBanner, MemoryPanel, Tab, View, action_label, mode_label,
    supplied_count,
};
use crate::markup::{render_literal, wrap};
use crate::text::{shorten, single_line, single_line_path};
use crate::theme::{ACCENT, ERROR, MUTED, WARNING, emphasis, focused_row};

fn scope(value: MemoryScope) -> &'static str {
    match value {
        MemoryScope::Global => ui().memory_private(),
        MemoryScope::Project => ui().memory_project(),
    }
}

fn unavailable(scopes: &[MemoryScope]) -> Option<String> {
    if scopes.is_empty() {
        return None;
    }
    let names = scopes.iter().copied().map(scope).collect::<Vec<_>>();
    Some(ui().memory_unavailable(names.join(", ")))
}

fn change_label(update: ChangeLabel) -> String {
    let status = match update.status {
        MemoryStatus::Saved if !update.has_after => ui().memory_forgotten(),
        MemoryStatus::Saved if update.had_before => ui().memory_corrected(),
        MemoryStatus::Saved => ui().memory_saved(),
        MemoryStatus::Suggested => ui().memory_suggested(),
        MemoryStatus::Rejected => ui().memory_rejected(),
        MemoryStatus::Undone => ui().memory_undone(),
    };
    format!("{status} · {}", scope(update.scope))
}

fn summary(update: &MemoryUpdate) -> String {
    let edit = &update.change.edit;
    let mut text = change_label(update.into());
    if let Some(value) = edit.after.as_ref().or(edit.before.as_ref()) {
        text.push_str(&format!(" · {}", single_line(value)));
    }
    text
}

pub(super) fn append_banner(app: &App, width: usize, rows: usize, lines: &mut Vec<Line<'static>>) {
    let Some(snapshot) = app.pane().snapshot.as_ref() else {
        return;
    };
    let memory = &snapshot.agent.memory;
    let banner = MemoryBanner::from(memory.as_ref());
    #[cfg(feature = "ui-lab")]
    let banner = app.pane().replay_memory.unwrap_or(banner);
    let MemoryBanner { count, latest } = banner;
    if latest.is_none() && count == 0 && memory.unavailable.is_empty() {
        return;
    }
    let mut parts = vec![ui().memory_banner().to_owned()];
    let mut color = ACCENT;
    if let Some(update) = latest {
        match update.status {
            MemoryStatus::Saved => parts[0].push_str(&format!(" / {}", ui().memory_action_undo())),
            MemoryStatus::Suggested => {
                parts[0].push_str(&format!(" / {}", ui().memory_action_review()))
            }
            MemoryStatus::Rejected | MemoryStatus::Undone => {}
        }
    }
    if let Some(problem) = unavailable(&memory.unavailable) {
        parts.push(problem);
        color = WARNING;
    }
    if memory.mode != MemoryMode::Auto {
        parts.push(mode_label(memory.mode).into());
    }
    if count > 0 {
        parts.push(ui().memory_count(count, single_line(&snapshot.agent.address)));
    }
    let mut header = parts.join(" · ");
    if let Some(update) = latest {
        let message = memory
            .updates
            .last()
            .map_or_else(|| change_label(update), summary);
        if rows > 1
            && unicode_width::UnicodeWidthStr::width(header.as_str())
                + 3
                + unicode_width::UnicodeWidthStr::width(message.as_str())
                > width
        {
            lines.push(Line::styled(
                shorten(&header, width),
                Style::new().fg(color),
            ));
            lines.push(Line::styled(
                shorten(&message, width),
                Style::new().fg(MUTED),
            ));
            return;
        }
        header.push_str(" · ");
        header.push_str(&message);
    }
    lines.push(Line::styled(
        shorten(&header, width),
        Style::new().fg(color),
    ));
}

impl Item<'_> {
    fn summary(self) -> String {
        match self {
            Self::Update(update) => summary(update),
            Self::Document(tab, document, entry) => {
                let label = match entry {
                    Some(entry) if entry.stale && tab == Tab::Supplied => {
                        ui().memory_path_only().to_owned()
                    }
                    Some(entry) => single_line(&entry.text),
                    None => "Markdown".into(),
                };
                format!("{} · {label}", scope(document.scope))
            }
        }
    }

    fn actions(self) -> &'static str {
        match self {
            Self::Document(Tab::OnDisk, _, Some(_)) => ui().memory_edit(),
            Self::Document(Tab::OnDisk, _, None) => ui().memory_no_items(),
            Self::Document(..) => ui().memory_supplied_edit(),
            Self::Update(update) => match update.status {
                MemoryStatus::Suggested => ui().memory_review(),
                MemoryStatus::Saved => ui().memory_revert(),
                MemoryStatus::Rejected | MemoryStatus::Undone => "",
            },
        }
    }

    fn details(self, undo: bool) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        match self {
            Self::Document(tab, document, Some(entry)) => {
                if entry.stale {
                    let warning = if tab == Tab::Supplied {
                        ui().memory_stale_supplied()
                    } else {
                        ui().memory_stale()
                    };
                    lines.push(Line::styled(warning, emphasis(WARNING)));
                }
                lines.extend(render_literal(&entry.text, Style::new()));
                source(
                    &mut lines,
                    entry.heading.as_deref(),
                    entry.origin.as_ref(),
                    entry.reference.as_ref(),
                );
                lines.push(Line::raw(
                    ui().memory_version(single_line(&document.version)),
                ));
            }
            Self::Document(_, document, None) => {
                lines.extend(render_literal(&document.content, Style::new()));
            }
            Self::Update(update) => {
                if let Some(detail) = &update.detail {
                    lines.extend(render_literal(detail, emphasis(MUTED)));
                }
                let change = &update.change;
                let edit = &change.edit;
                if undo || update.status == MemoryStatus::Undone {
                    difference(&mut lines, &edit.after, &edit.before);
                } else {
                    difference(&mut lines, &edit.before, &edit.after);
                }
                source(
                    &mut lines,
                    edit.heading.as_deref(),
                    Some(&change.origin),
                    edit.reference.as_ref(),
                );
            }
        }
        lines
    }
}

fn source(
    lines: &mut Vec<Line<'static>>,
    heading: Option<&str>,
    origin: Option<&MemoryOrigin>,
    reference: Option<&MemoryReference>,
) {
    if !lines.is_empty() {
        lines.push(Line::default());
    }
    if let Some(heading) = heading {
        lines.push(Line::raw(ui().memory_section(single_line(heading))));
    }
    if let Some(reference) = reference {
        lines.push(Line::raw(ui().memory_file(
            single_line(&reference.path),
            single_line(&reference.hash),
        )));
    }
    let Some(origin) = origin else {
        lines.push(Line::raw(ui().memory_no_source()));
        return;
    };
    if origin.model == "user" {
        lines.push(Line::raw(ui().memory_user(single_line(&origin.agent))));
    } else {
        lines.push(Line::styled(
            ui().memory_evidence(single_line(&origin.agent), origin.turn, origin.event),
            emphasis(ACCENT),
        ));
        lines.extend(render_literal(&origin.excerpt, Style::new()));
        lines.push(Line::styled(
            ui().memory_proposed(single_line(&origin.model)),
            Style::new().fg(MUTED),
        ));
    }
    lines.push(Line::styled(
        ui().memory_session(single_line(&origin.session)),
        Style::new().fg(MUTED),
    ));
}

fn difference(lines: &mut Vec<Line<'static>>, before: &Option<String>, after: &Option<String>) {
    if let Some(text) = before {
        lines.push(Line::styled(
            format!("− {}", single_line(text)),
            Style::new().fg(ERROR),
        ));
    }
    if let Some(text) = after {
        lines.push(Line::styled(
            format!("+ {}", single_line(text)),
            Style::new().fg(crate::theme::SUCCESS),
        ));
    }
}

pub(super) fn render(frame: &mut Frame<'_>, area: Rect, panel: &mut MemoryPanel) {
    panel.rows = (Rect::ZERO, 0);
    panel.review_shown = false;
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let mut footer = vec![];
    let mut lines = Vec::new();
    let mut body = area;
    if let View::Edit { new } = panel.view {
        let title = if new {
            ui().memory_add()
        } else {
            ui().memory_correct()
        };
        let hints = match &panel.documents {
            Some(Err(error)) => vec![
                Line::raw(ui().memory_edit_retry()),
                Line::styled(single_line(error), emphasis(ERROR)),
            ],
            None => vec![
                Line::raw(ui().memory_check()),
                Line::raw(ui().memory_loading()),
            ],
            _ => vec![Line::raw(ui().memory_check())],
        };
        let hints = wrap(hints, width);
        let [label, field, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(hints.len().min(4) as u16),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(title), label);
        super::render_editor(
            frame,
            field,
            &mut panel.editor,
            true,
            ui().memory_placeholder(),
        );
        frame.render_widget(Paragraph::new(hints), help);
        return;
    }
    match &panel.view {
        View::Browse => {
            let agent = single_line(&panel.selection.target.agent);
            let mut tabs = Line::default();
            let mut current = String::new();
            for (tab, title) in [
                (
                    Tab::Activity,
                    ui().memory_activity(panel.snapshot.updates.len()),
                ),
                (
                    Tab::Supplied,
                    ui().memory_supplied(agent.as_str(), supplied_count(&panel.snapshot)),
                ),
                (Tab::OnDisk, ui().memory_disk().to_owned()),
            ] {
                if tab != Tab::Activity {
                    tabs.push_span(Span::raw(" · "));
                }
                tabs.push_span(if panel.tab == tab {
                    current = title;
                    Span::styled(format!("› {current}"), emphasis(ACCENT))
                } else {
                    Span::raw(title)
                });
            }
            tabs.push_span(Span::raw(format!(
                " · M {}",
                mode_label(panel.snapshot.mode)
            )));
            if tabs.width() > width {
                tabs = Line::styled(ui().memory_tab(current.as_str()), emphasis(ACCENT));
            }
            let count = panel.count();
            let rows = (area.height.saturating_sub(4) / 2)
                .min(5)
                .min(u16::try_from(count).unwrap_or(u16::MAX));
            let gap = u16::from(rows > 0 && area.height >= 12);
            let [header, _, list, _, detail] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(gap),
                Constraint::Length(rows),
                Constraint::Length(gap),
                Constraint::Min(0),
            ])
            .areas(area);
            body = detail;
            frame.render_widget(Paragraph::new(tabs), header);
            let start = (panel.selected + 1).saturating_sub(usize::from(rows));
            panel.rows = (list, start);
            let items = (start..start + usize::from(rows))
                .filter_map(|index| {
                    let item = panel.item(index)?;
                    let label = if let Item::Update(update) = item
                        && index == panel.selected
                        && count == 1
                    {
                        change_label(update.into())
                    } else {
                        item.summary()
                    };
                    let text = shorten(
                        &format!(
                            "{} {}  {label}",
                            if index == panel.selected { "›" } else { " " },
                            index + 1
                        ),
                        width,
                    );
                    Some(if index == panel.selected {
                        Line::styled(text, focused_row())
                    } else {
                        Line::raw(text)
                    })
                })
                .collect::<Vec<_>>();
            frame.render_widget(Paragraph::new(items), list);
            if let Some(item) = panel.item(panel.selected) {
                lines = item.details(false);
                if panel.tab == Tab::Supplied {
                    lines.insert(
                        0,
                        Line::styled(ui().memory_initial(), Style::new().fg(MUTED)),
                    );
                }
                if let Item::Update(update) = item
                    && panel.expired(update)
                {
                    lines.insert(0, Line::styled(ui().memory_expired(), emphasis(WARNING)));
                    footer.push(ui().memory_reload().to_owned());
                } else if !item.actions().is_empty() {
                    footer.push(item.actions().to_owned());
                }
            } else {
                lines.push(match panel.tab {
                    Tab::Activity => Line::raw(ui().memory_empty()),
                    Tab::Supplied => Line::raw(ui().memory_none()),
                    Tab::OnDisk => match &panel.documents {
                        None => Line::raw(ui().memory_loading()),
                        Some(Err(error)) => {
                            Line::styled(ui().memory_error(single_line(error)), emphasis(ERROR))
                        }
                        Some(Ok(_)) => Line::raw(ui().memory_disk_empty()),
                    },
                });
            }
            if panel.tab == Tab::Supplied
                && let Some(problem) = unavailable(&panel.snapshot.unavailable)
            {
                lines.insert(0, Line::styled(problem, emphasis(WARNING)));
            }
            let controls = if panel.documents_failed() {
                ui().memory_retry()
            } else {
                ui().memory_controls()
            };
            footer.push(ui().memory_keys(controls));
        }
        View::Mode(_) if !matches!(panel.documents, Some(Ok(_))) => {}
        View::Mode(selected) => {
            lines.push(Line::raw(ui().memory_write()));
            lines.push(Line::raw(single_line_path(&panel.workspace)));
            for (index, value) in MODES.iter().copied().enumerate() {
                let current = if panel.snapshot.mode == value {
                    format!(" · {}", ui().perm_current())
                } else {
                    String::new()
                };
                let marker = if index == *selected { "›" } else { " " };
                let label = format!("{marker} {}{}", mode_label(value), current);
                lines.push(if index == *selected {
                    Line::styled(label, focused_row())
                } else {
                    Line::raw(label)
                });
            }
            lines.push(Line::raw(ui().memory_manual()));
            footer.push(ui().memory_apply().into());
        }
        View::Edit { .. } => unreachable!("rendered above"),
        View::Document => {
            if let Some(Item::Document(Tab::Supplied, document, _)) = panel.item(panel.selected) {
                lines.extend(render_literal(&document.content, Style::new()));
            }
            footer.push(ui().memory_raw().into());
        }
        View::Confirm(action) => {
            lines.push(Line::styled(action_label(action), emphasis(WARNING)));
            match action {
                MemoryAction::Edit {
                    scope: target,
                    workspace,
                    before,
                    after,
                    ..
                } => {
                    if *target == MemoryScope::Project {
                        lines.push(Line::raw(
                            ui().memory_workspace(single_line_path(workspace)),
                        ));
                    } else {
                        lines.push(Line::raw(scope(*target)));
                    }
                    difference(&mut lines, before, after);
                }
                _ => {
                    if let Some(item) = panel.item(panel.selected) {
                        let undo = matches!(action, MemoryAction::Undo { .. });
                        if let Item::Update(update) = item {
                            lines.push(Line::raw(scope(update.change.edit.scope)));
                        }
                        lines.extend(item.details(undo));
                    }
                }
            }
            let effect = match action {
                MemoryAction::Reject { .. } => ui().memory_dismiss(),
                MemoryAction::Edit { before: None, .. } => ui().memory_next(),
                _ => ui().memory_sent(),
            };
            lines.insert(1, Line::raw(effect));
            footer.push(if panel.wait_for_enter_release {
                ui().memory_confirm_guarded().into()
            } else {
                ui().memory_confirm().into()
            });
        }
    }
    if panel.reviewing() {
        let blocked = match &panel.documents {
            None => Some(ui().memory_loading().to_owned()),
            Some(Err(error)) => Some(ui().memory_error(single_line(error))),
            Some(Ok(_)) if panel.expired_review() => Some(ui().memory_expired().to_owned()),
            Some(Ok(_)) => {
                panel.review_shown = true;
                None
            }
        };
        if let Some(message) = blocked {
            footer = vec![message];
        }
    }
    let help = footer
        .into_iter()
        .map(|text| Line::styled(text, Style::new().fg(MUTED)))
        .collect();
    let help = wrap(help, width);
    let hint_rows = help.len().min(4) as u16;
    let [details, hints] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(hint_rows)]).areas(body);
    // A resize can leave room for the title but clip the confirmation prompt.
    panel.review_shown &= !details.is_empty() && hints.height == hint_rows;
    let wrapped = wrap(lines, width);
    panel.page = usize::from(details.height);
    panel.top = panel.top.min(wrapped.len().saturating_sub(panel.page));
    frame.render_widget(
        Paragraph::new(
            wrapped
                .into_iter()
                .skip(panel.top)
                .take(panel.page)
                .collect::<Vec<_>>(),
        ),
        details,
    );
    frame.render_widget(Paragraph::new(help), hints);
}
