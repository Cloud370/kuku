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
    Item, MODES, MemoryPanel, View, action_label, mode_label, supplied_count,
};
use crate::markup::{render_literal, wrap};
use crate::text::{shorten, single_line};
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

fn status(update: &MemoryUpdate) -> &'static str {
    match update.status {
        MemoryStatus::Saved => match update.change.as_ref().map(|change| &change.edit) {
            Some(edit) if edit.after.is_none() => "Forgotten",
            Some(edit) if edit.before.is_some() => "Corrected",
            _ => "Saved",
        },
        MemoryStatus::Suggested => "Suggested",
        MemoryStatus::Rejected => "Rejected",
        MemoryStatus::Undone => "Undone",
        MemoryStatus::Failed => "Not saved",
    }
}

fn summary(update: &MemoryUpdate) -> String {
    let mut text = status(update).to_owned();
    if let Some(change) = &update.change {
        let edit = &change.edit;
        text.push_str(&format!(" · {}", scope(edit.scope)));
        if let Some(value) = edit.after.as_ref().or(edit.before.as_ref()) {
            text.push_str(&format!(" · {}", single_line(value)));
        }
    } else if let Some(detail) = &update.detail {
        text.push_str(&format!(" · {}", single_line(detail)));
    }
    text
}

pub(super) fn banner(app: &App, width: usize) -> Option<Line<'static>> {
    let snapshot = app.pane().snapshot.as_ref()?;
    let memory = &snapshot.agent.memory;
    let count = supplied_count(memory);
    let latest = memory.updates.last();
    if !memory.learning && latest.is_none() && count == 0 && memory.unavailable.is_empty() {
        return None;
    }
    let mut parts = vec!["F4 Memory".to_owned()];
    if memory.learning {
        parts.push("Learning…".into());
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
    let mut color = ACCENT;
    if let Some(problem) = unavailable(&memory.unavailable) {
        parts.push(problem);
        color = WARNING;
    }
    if let Some(update) = latest {
        let action = match update.status {
            MemoryStatus::Failed => {
                color = ERROR;
                "Retry"
            }
            MemoryStatus::Saved => "Undo",
            MemoryStatus::Suggested => "Review",
            _ => "",
        };
        if !action.is_empty() {
            parts[0].push_str(&format!(" / {action}"));
        }
        parts.push(summary(update));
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
            Self::Supplied(document, entry) => {
                let label = match entry {
                    Some(entry) if entry.stale => {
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
            Self::Supplied(_, Some(_)) => "E Correct · F Forget · V Supplied text",
            Self::Supplied(_, None) => "V Supplied text",
            Self::Update(update) => match update.status {
                MemoryStatus::Suggested => "A Accept · D Reject",
                MemoryStatus::Saved => "U Undo",
                MemoryStatus::Failed => "R Retry",
                MemoryStatus::Rejected | MemoryStatus::Undone => "",
            },
        }
    }

    fn details(self, undo: bool) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        match self {
            Self::Supplied(document, Some(entry)) => {
                if entry.stale {
                    lines.push(Line::styled("Source changed or unavailable · only the path was supplied. Previous text:", emphasis(WARNING)));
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
            Self::Supplied(document, None) => {
                lines.extend(render_literal(&document.content, Style::new()));
            }
            Self::Update(update) => {
                if let Some(detail) = &update.detail {
                    lines.extend(render_literal(
                        detail,
                        emphasis(if update.status == MemoryStatus::Failed {
                            ERROR
                        } else {
                            MUTED
                        }),
                    ));
                }
                if let Some(change) = &update.change {
                    let edit = &change.edit;
                    if undo {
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
                } else {
                    lines.push(Line::raw(format!(
                        "Turn {} · {}",
                        update.turn,
                        single_line(&update.model)
                    )));
                }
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
            "Organized by {}",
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
            let supplied = format!("Supplied to {agent} ({})", supplied_count(&panel.snapshot));
            let activity = format!("Activity ({})", panel.snapshot.updates.len());
            let (active, next) = if panel.activity {
                (activity, supplied)
            } else {
                (supplied, activity)
            };
            let tabs = Line::from(vec![
                Span::styled(active, emphasis(ACCENT)),
                Span::raw(format!(
                    " · Tab {next} · M {}",
                    mode_label(panel.snapshot.mode)
                )),
            ]);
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
                if !item.actions().is_empty() {
                    footer.push(item.actions().to_owned());
                }
            } else if panel.activity {
                lines.push(Line::raw(if panel.snapshot.learning {
                    "Learning in the background…"
                } else {
                    "No memory changes."
                }));
            } else {
                lines.push(Line::raw("No memory supplied to this Agent."));
            }
            if let Some(problem) = unavailable(&panel.snapshot.unavailable) {
                lines.insert(0, Line::styled(problem, emphasis(WARNING)));
            }
            footer.push(
                "↑↓ Select · Tab Switch · N Add · M Mode · PgUp/Dn Source · Esc Close".into(),
            );
        }
        View::Mode(selected) => {
            lines.push(Line::raw(
                "Background learning for this project · all Agents and models",
            ));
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
            if let Some(Item::Supplied(document, _)) = panel.item(panel.selected) {
                lines.extend(render_literal(&document.content, Style::new()));
            }
            footer.push("Supplied Markdown · ↑↓ Scroll · Esc Back".into());
        }
        View::Confirm(action) => {
            lines.push(Line::styled(action_label(action), emphasis(WARNING)));
            match action {
                MemoryAction::Edit {
                    scope: target,
                    before,
                    after,
                    ..
                } => {
                    lines.push(Line::raw(scope(*target)));
                    difference(&mut lines, before, after);
                }
                _ => {
                    if let Some(item) = panel.item(panel.selected) {
                        let undo = matches!(action, MemoryAction::Undo { .. });
                        if let Item::Update(update) = item
                            && let Some(change) = &update.change
                        {
                            lines.push(Line::raw(scope(change.edit.scope)));
                        }
                        lines.extend(item.details(undo));
                    }
                }
            }
            if !matches!(
                action,
                MemoryAction::Reject { .. } | MemoryAction::Retry { .. }
            ) {
                lines.insert(
                    1,
                    Line::raw("Affects future requests. Already sent context cannot be recalled."),
                );
            }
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
