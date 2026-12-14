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
    Item, MODES, MemoryPanel, Tab, View, action_label, mode_label, supplied_count,
};
use crate::markup::{render_literal, wrap};
use crate::text::{shorten, single_line, single_line_path};
use crate::theme::{ACCENT, ERROR, MUTED, WARNING, emphasis, focused_row};

fn scope(value: MemoryScope) -> &'static str {
    match value {
        MemoryScope::Global => "Private · All projects",
        MemoryScope::Project => "Project",
    }
}

fn unavailable(scopes: &[MemoryScope]) -> Option<String> {
    if scopes.is_empty() {
        return None;
    }
    let names = scopes.iter().copied().map(scope).collect::<Vec<_>>();
    Some(format!("Could not read memory · {}", names.join(", ")))
}

fn summary(update: &MemoryUpdate) -> String {
    let edit = &update.change.edit;
    let status = match update.status {
        MemoryStatus::Saved if edit.after.is_none() => "Forgotten",
        MemoryStatus::Saved if edit.before.is_some() => "Corrected",
        MemoryStatus::Saved => "Saved",
        MemoryStatus::Suggested => "Suggested",
        MemoryStatus::Rejected => "Rejected",
        MemoryStatus::Undone => "Undone",
    };
    let mut text = format!("{status} · {}", scope(edit.scope));
    if let Some(value) = edit.after.as_ref().or(edit.before.as_ref()) {
        text.push_str(&format!(" · {}", single_line(value)));
    }
    text
}

pub(super) fn banner(app: &App, width: usize) -> Option<Line<'static>> {
    let snapshot = app.pane().snapshot.as_ref()?;
    let memory = &snapshot.agent.memory;
    let count = supplied_count(memory);
    let latest = memory.updates.last();
    if latest.is_none() && count == 0 && memory.unavailable.is_empty() {
        return None;
    }
    let mut parts = vec!["F4 Memory".to_owned()];
    let mut color = ACCENT;
    if let Some(update) = latest {
        match update.status {
            MemoryStatus::Saved => parts[0].push_str(" / Undo"),
            MemoryStatus::Suggested => parts[0].push_str(" / Review"),
            MemoryStatus::Rejected | MemoryStatus::Undone => {}
        }
        parts.push(summary(update));
    }
    if let Some(problem) = unavailable(&memory.unavailable) {
        parts.push(problem);
        color = WARNING;
    }
    if memory.mode != MemoryMode::Auto {
        parts.push(mode_label(memory.mode).into());
    }
    if count > 0 {
        parts.push(format!(
            "{count} supplied to {}",
            single_line(&snapshot.agent.address)
        ));
    }
    Some(Line::styled(
        shorten(&parts.join(" · "), width),
        Style::new().fg(color),
    ))
}

impl Item<'_> {
    fn summary(self) -> String {
        match self {
            Self::Update(update) => summary(update),
            Self::Document(tab, document, entry) => {
                let label = match entry {
                    Some(entry) if entry.stale && tab == Tab::Supplied => {
                        "Source changed or unavailable · path only".to_owned()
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
            Self::Document(Tab::OnDisk, _, Some(_)) => "E Correct · F Forget · F4 Reload",
            Self::Document(Tab::OnDisk, _, None) => "No editable list items · F4 Reload",
            Self::Document(..) => "Tab On disk to edit · V Supplied text",
            Self::Update(update) => match update.status {
                MemoryStatus::Suggested => "A Accept · D Reject",
                MemoryStatus::Saved => "U Undo",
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
                        "Source changed or unavailable · only the path was supplied. Previous text follows."
                    } else {
                        "Source changed or unavailable · check the file before using this note."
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
                lines.push(Line::raw(format!(
                    "Document version · {}",
                    single_line(&document.version)
                )));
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
    if let Some(heading) = heading {
        lines.push(Line::raw(format!("Section · {}", single_line(heading))));
    }
    if let Some(reference) = reference {
        lines.push(Line::raw(format!(
            "File · {} · {}",
            single_line(&reference.path),
            single_line(&reference.hash)
        )));
    }
    let Some(origin) = origin else {
        lines.push(Line::raw("Markdown · no recorded source"));
        return;
    };
    if origin.model == "user" {
        lines.push(Line::raw(format!(
            "Edited directly by you · {}",
            single_line(&origin.agent)
        )));
    } else {
        lines.push(Line::styled(
            format!(
                "Evidence · {} · Turn ID {} · Event {}",
                single_line(&origin.agent),
                origin.turn,
                origin.event
            ),
            emphasis(ACCENT),
        ));
        lines.extend(render_literal(&origin.excerpt, Style::new()));
        lines.push(Line::raw(format!(
            "Proposed by main · {}",
            single_line(&origin.model)
        )));
    }
    lines.push(Line::raw(format!(
        "Session · {}",
        single_line(&origin.session)
    )));
}

fn difference(lines: &mut Vec<Line<'static>>, before: &Option<String>, after: &Option<String>) {
    if let Some(text) = before {
        lines.push(Line::raw(format!("− {}", single_line(text))));
    }
    if let Some(text) = after {
        lines.push(Line::raw(format!("+ {}", single_line(text))));
    }
}

pub(super) fn render(frame: &mut Frame<'_>, area: Rect, panel: &mut MemoryPanel) {
    panel.rows = (Rect::ZERO, 0);
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let mut footer = vec![];
    let mut lines = Vec::new();
    let mut body = area;
    if let View::Edit { new, editor } = &mut panel.view {
        let title = if *new {
            "Add project memory"
        } else {
            "Correct memory"
        };
        let [label, field, help] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .areas(area);
        frame.render_widget(Paragraph::new(title), label);
        super::render_editor(frame, field, editor, true, "One lasting note…");
        frame.render_widget(Paragraph::new("Enter Review · Esc Cancel"), help);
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
                    format!("Activity ({})", panel.snapshot.updates.len()),
                ),
                (
                    Tab::Supplied,
                    format!("Supplied to {agent} ({})", supplied_count(&panel.snapshot)),
                ),
                (Tab::OnDisk, "On disk".to_owned()),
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
                tabs = Line::styled(format!("› {current} · Tab Switch"), emphasis(ACCENT));
            }
            let count = panel.count();
            let rows = (area.height.saturating_sub(4) / 2)
                .min(5)
                .min(u16::try_from(count).unwrap_or(u16::MAX));
            let [header, list, detail] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(rows),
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
                    let text = shorten(&format!("{}  {}", index + 1, item.summary()), width);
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
                        Line::styled(
                            "Initial context · see Activity for later changes.",
                            Style::new().fg(MUTED),
                        ),
                    );
                }
                if let Item::Update(update) = item
                    && panel.expired(update)
                {
                    lines.insert(
                        0,
                        Line::styled(
                            "Suggestion expired · the notes have changed on disk.",
                            emphasis(WARNING),
                        ),
                    );
                    footer.push("D Reject · F4 Reload".to_owned());
                } else if !item.actions().is_empty() {
                    footer.push(item.actions().to_owned());
                }
            } else {
                lines.push(match panel.tab {
                    Tab::Activity => Line::raw("No memory changes."),
                    Tab::Supplied => {
                        Line::raw("No memory supplied to this Agent. Tab On disk to edit.")
                    }
                    Tab::OnDisk => match &panel.documents {
                        None => Line::raw("Loading notes…"),
                        Some(Err(error)) => Line::styled(
                            format!("Could not read notes · {} · F4 Reload", single_line(error)),
                            emphasis(ERROR),
                        ),
                        Some(Ok(_)) => Line::raw("No notes on disk. N Add · F4 Reload"),
                    },
                });
            }
            if panel.tab == Tab::Supplied
                && let Some(problem) = unavailable(&panel.snapshot.unavailable)
            {
                lines.insert(0, Line::styled(problem, emphasis(WARNING)));
            }
            let controls = if panel.documents_failed() {
                "F4 Reload notes"
            } else {
                "N Add · M Mode"
            };
            footer.push(format!(
                "↑↓ Select · Tab Switch · {controls} · PgUp/Dn Source · Esc Close"
            ));
        }
        View::Mode(selected) => {
            lines.push(Line::raw("Agent memory writes in this project"));
            lines.push(Line::raw(single_line_path(&panel.workspace)));
            for (index, value) in MODES.iter().copied().enumerate() {
                let current = if panel.snapshot.mode == value {
                    " · current"
                } else {
                    ""
                };
                let label = format!("{}{}", mode_label(value), current);
                lines.push(if index == *selected {
                    Line::styled(label, focused_row())
                } else {
                    Line::raw(label)
                });
            }
            lines.push(Line::raw("Manual changes remain available in every mode."));
            footer.push("↑↓ Select · Enter Apply · Esc Back".into());
        }
        View::Edit { .. } => unreachable!("rendered above"),
        View::Document => {
            if let Some(Item::Document(Tab::Supplied, document, _)) = panel.item(panel.selected) {
                lines.extend(render_literal(&document.content, Style::new()));
            }
            footer.push("Supplied Markdown · Initial context · ↑↓ Scroll · Esc Back".into());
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
                        lines.push(Line::raw(format!(
                            "Project · {}",
                            single_line_path(workspace)
                        )));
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
                MemoryAction::Reject { .. } => "Dismiss this suggestion without changing notes.",
                MemoryAction::Edit { before: None, .. } => {
                    "New notes are supplied when a new context starts."
                }
                _ => "Already sent context cannot be recalled.",
            };
            lines.insert(1, Line::raw(effect));
            footer.push("Enter Confirm · PgUp/Dn Details · Esc Back".into());
        }
    }
    let help = footer
        .into_iter()
        .map(|text| Line::styled(text, Style::new().fg(MUTED)))
        .collect();
    let help = wrap(help, width);
    let [details, hints] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(help.len().min(4) as u16),
    ])
    .areas(body);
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
