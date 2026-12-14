use crate::i18n::ui;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Modal, ThinkingPicker};
use crate::keys::Shortcut;
use crate::menu::{Choice, ChoiceKind, CommandMenu, Picker, PickerKind};
use crate::text::{effort_label, shorten, with_suffix};
use crate::theme::{
    ACCENT, ERROR, MUTED, WARNING, compact_padding, emphasis, focused_row, surface,
};

use super::{picker_line, reading_area, reading_panel, render_editor};

const MAX_WIDTH: u16 = 76;

pub(super) fn render(
    frame: &mut Frame<'_>,
    editor: Rect,
    text_x: u16,
    app: &mut App,
) -> Option<Rect> {
    if matches!(app.modal, Some(Modal::Jobs)) {
        return Some(super::background::preview(frame, editor, text_x, app));
    }
    let modal = app.modal.as_mut()?;
    let height = match modal {
        Modal::Language(_) => 8,
        Modal::ExitConfirmation => 1,
        Modal::SendRouteConfirmation(review) if review.shows_connections() => 4,
        Modal::SendRouteConfirmation(_) => 3,
        Modal::Picker(picker) => match &picker.thinking {
            Some(thinking) if thinking.confirm.is_some() => 3,
            thinking => {
                let items = picker.visible_choices().len().clamp(
                    1,
                    usize::from((editor.y.saturating_mul(2) / 3).clamp(4, 24)),
                ) as u16;
                let extra = u16::from(
                    thinking
                        .as_ref()
                        .is_some_and(|thinking| thinking.declared.is_some()),
                ) + picker.header.lines().count().min(3) as u16;
                items
                    + 4
                    + extra
                    + u16::from(
                        picker.kind == PickerKind::Models && !app.remote && editor.width < 82,
                    )
            }
        },
        _ => unreachable!("the modal is anchored to the composer"),
    };
    let height = height.min(editor.y.saturating_sub(frame.area().y));
    let area = Rect::new(editor.x, editor.y - height, editor.width, height);
    let max_width = match modal {
        Modal::Picker(picker) if picker.kind == PickerKind::Models => area.width,
        _ => MAX_WIDTH,
    };
    let inner = render_panel(frame, area, text_x, max_width);
    match modal {
        Modal::Language(picker) => picker.render(frame, inner),
        Modal::ExitConfirmation => {
            let line = Line::styled(ui().confirm_exit(), emphasis(ACCENT));
            frame.render_widget(Paragraph::new(line), inner);
        }
        Modal::SendRouteConfirmation(review) => {
            let width = usize::from(inner.width);
            let show_connections = review.shows_connections();
            let label_width = if show_connections {
                width.saturating_sub(2)
            } else {
                width.saturating_sub(3) / 2
            };
            let [previous, next] = review.change_labels().map(|label| {
                crate::text::shorten_middle(&crate::text::single_line(&label), label_width)
            });
            let mut lines = vec![Line::styled(
                shorten(review.title(), width),
                emphasis(crate::theme::WARNING),
            )];
            if show_connections {
                review.labels_visible =
                    inner.height >= 4 && review.has_distinct_labels() && previous != next;
                if inner.height >= 4 {
                    lines.push(Line::raw(format!("← {previous}")));
                    lines.push(Line::raw(format!("→ {next}")));
                }
            } else if inner.height >= 3 {
                lines.push(Line::raw(format!("{previous} → {next}")));
            }
            lines.push(Line::styled(
                shorten(review.send_hint(), width),
                Style::new().fg(MUTED),
            ));
            frame.render_widget(Paragraph::new(lines), inner);
        }
        Modal::Picker(picker) => {
            let confirmation = picker
                .thinking
                .as_ref()
                .and_then(|thinking| thinking.confirm.as_deref().map(|effort| (thinking, effort)));
            if let Some((thinking, effort)) = confirmation {
                render_confirmation(frame, inner, thinking, effort);
                picker.set_rows(Rect::ZERO, 0..0, 1);
            } else {
                let (page, width) = render_choices(frame, inner, picker, app.remote);
                app.modal_page = page;
                app.modal_editor_width = width;
            }
        }
        _ => unreachable!("the modal is anchored to the composer"),
    }
    Some(area)
}

pub(super) fn render_alias_hint(
    frame: &mut Frame<'_>,
    gap: Rect,
    editor: Rect,
    text_x: u16,
    app: &App,
) {
    let Some(hint) = &app.alias_hint else {
        return;
    };
    let width = usize::from(editor.right().saturating_sub(text_x));
    let text = shorten(&hint.text, width);
    let y = if gap.is_empty() { editor.y } else { gap.y };
    let area = Rect::new(text_x, y, text.width() as u16, 1).intersection(frame.area());
    frame.render_widget(Paragraph::new(text).style(Style::new().fg(MUTED)), area);
}

pub(super) fn render_help(frame: &mut Frame<'_>, area: Rect) -> Rect {
    let area = reading_area(area, 68, 32);
    let inner = reading_panel(frame, area, ui().menu_help());
    let ask = if inner.width >= 24 {
        ui().help_question()
    } else {
        ui().help_ask()
    };
    let discover = if inner.width >= 48 {
        ui().help_docs()
    } else {
        ui().help_docs_short()
    };
    let mut lines = vec![
        Line::raw(ask),
        Line::raw(discover),
        Line::raw(ui().help_send()),
        Line::raw(ui().help_next()),
        Line::raw(ui().help_escape()),
        Line::raw(ui().help_draft()),
        Line::raw(format!(
            "{:<12}{}",
            Shortcut::QUEUE.label,
            ui().shell_queue_keys()
        )),
        Line::raw(ui().help_panel()),
        Line::raw(ui().help_review()),
        Line::raw(ui().help_permission()),
        Line::raw(ui().help_memory()),
        Line::raw(format!(
            "{} Jobs   {} {}   {} {}",
            Shortcut::JOBS.label,
            Shortcut::SIDEBAR.label,
            ui().side_show(),
            Shortcut::SPLIT.label,
            ui().side_split()
        )),
        Line::raw(format!(
            "{:<12}{}",
            Shortcut::CYCLE_THINKING.label,
            ui().shell_cycle()
        )),
        Line::raw(ui().help_open()),
        Line::raw(ui().help_edit()),
        Line::raw(ui().help_messages()),
        Line::raw(ui().help_paste()),
        Line::raw(ui().help_search()),
        Line::default(),
    ];
    let commands = CommandMenu::ALL
        .iter()
        .filter(|command| command.listed())
        .map(|command| format!("/{}", command.name()))
        .collect::<Vec<_>>();
    lines.extend(
        commands
            .chunks(4)
            .map(|labels| Line::raw(labels.join("  "))),
    );
    frame.render_widget(Paragraph::new(lines).style(Style::new().fg(MUTED)), inner);
    inner
}

pub(super) fn render_panel(frame: &mut Frame<'_>, area: Rect, text_x: u16, max_width: u16) -> Rect {
    let indent = text_x.saturating_sub(area.x).min(area.width);
    let mut padding = compact_padding(2, area.height >= 9);
    let mut block = Block::new().style(surface());
    let border = area.width >= 4 && indent > 0;
    if border {
        block = block
            .borders(Borders::LEFT)
            .border_style(Style::new().fg(ACCENT));
    }
    padding.left = indent - u16::from(border);
    let block = block.padding(padding);
    frame.render_widget(Clear, area);
    let mut inner = block.inner(area);
    inner.width = inner.width.min(max_width);
    frame.render_widget(block, area);
    inner
}

fn render_confirmation(frame: &mut Frame<'_>, area: Rect, thinking: &ThinkingPicker, effort: &str) {
    let width = usize::from(area.width);
    let level = effort_label(Some(effort));
    let lines = vec![
        Line::styled(
            shorten(&ui().shell_save_reason(level), width),
            emphasis(ACCENT),
        ),
        Line::raw(crate::text::shorten_middle(
            &crate::text::single_line(&thinking.route.model),
            width,
        )),
        Line::styled(ui().hint_save(), Style::new().fg(MUTED)),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_choices(
    frame: &mut Frame<'_>,
    area: Rect,
    picker: &mut Picker,
    remote: bool,
) -> (usize, usize) {
    let commands = picker.kind == PickerKind::Commands;
    let rows = area.height;
    let header_rows = u16::from(rows >= 2);
    let model_tools = picker.kind == PickerKind::Models && !remote;
    let footer_rows = if model_tools && area.width < 76 && rows >= 4 {
        2
    } else {
        u16::from(rows > header_rows + 1)
    };
    let declared = picker
        .thinking
        .as_ref()
        .and_then(|thinking| thinking.declared.as_deref());
    let details = declared.unwrap_or(&picker.header);
    let details_rows = (details.lines().count().min(3) as u16)
        .min(rows.saturating_sub(header_rows + footer_rows + 1));
    let [header, information, list, footer] = Layout::vertical([
        Constraint::Length(header_rows),
        Constraint::Length(details_rows),
        Constraint::Min(0),
        Constraint::Length(footer_rows),
    ])
    .areas(area);
    let width = usize::from(area.width);
    let title_line = match &picker.thinking {
        Some(thinking) => {
            let model = ui().shell_effort(crate::text::single_line(&thinking.route.model));
            let scope = if thinking.pending {
                ui().label_next_request()
            } else {
                ui().label_current()
            };
            if let Some(level) = &thinking.unlisted_current {
                with_suffix(&model, &format!("{scope} · {level}"), width)
            } else if thinking.pending {
                with_suffix(&model, scope, width)
            } else {
                let hint = if thinking.remember {
                    ui().app_effort_scope()
                } else {
                    ui().app_effort_local()
                };
                if model.width() + hint.width() + 3 <= width {
                    format!("{model} · {hint}")
                } else {
                    shorten(&model, width)
                }
            }
        }
        None => picker.kind.title().into(),
    };
    frame.render_widget(
        Paragraph::new(
            details
                .lines()
                .take(usize::from(details_rows))
                .map(|line| {
                    Line::styled(
                        shorten(&crate::text::single_line(line), width),
                        Style::new().fg(MUTED),
                    )
                })
                .collect::<Vec<_>>(),
        ),
        information,
    );
    let field_width = render_header(frame, header, &title_line, picker);
    // An unavailable catalog shouldn't cover the independent Add action.
    let mut list = list;
    if model_tools
        && let Some(problem) = &picker.problem
        && list.height > 0
    {
        list.height -= 1;
        frame.render_widget(
            Line::styled(
                shorten(&crate::text::single_line(problem), width),
                emphasis(ERROR),
            ),
            Rect::new(list.x, list.bottom(), list.width, 1),
        );
    }
    let count = usize::from(list.height).max(1);
    let range = picker.composer_rows(count, picker.visible_choices().len());
    if list.height >= 2
        && let Some(countdown) = &mut picker.image_auto_send
    {
        countdown.begin(std::time::Instant::now());
    }
    let choices = picker.visible_choices();
    let model_column = if picker.kind == PickerKind::Models {
        choices
            .iter()
            .filter(|choice| matches!(choice.kind, ChoiceKind::ModelRoute { .. }))
            .map(|choice| crate::text::single_line(&choice.label).width())
            .max()
            .map(|label_width| label_width.min(width / 3).max(1))
    } else {
        None
    };
    let mut lines = Vec::new();
    for (index, choice) in choices.iter().enumerate().take(range.end).skip(range.start) {
        let active = index == picker.selected;
        lines.push(choice_line(picker, choice, width, active, model_column));
        if active && list.x > 0 {
            let cursor = Rect::new(list.x - 1, list.y + (index - range.start) as u16, 1, 1);
            frame.render_widget(
                Paragraph::new("›").style(focused_row().patch(emphasis(ACCENT))),
                cursor,
            );
        }
    }
    if choices.is_empty() && picker.problem.is_none() {
        let status = if picker.loading {
            ui().label_loading()
        } else {
            ui().label_no_matches()
        };
        lines.push(Line::styled(status, Style::new().fg(MUTED)));
    }
    frame.render_widget(Paragraph::new(lines), list);
    let marker = u16::from(list.x > 0);
    let hit_rows = Rect::new(list.x - marker, list.y, list.width + marker, list.height);
    picker.set_rows(hit_rows, range, 1);
    if model_tools {
        model_actions(frame, footer, picker);
        return (count, field_width);
    }
    let help = if commands {
        ui().hint_command()
    } else if picker
        .thinking
        .as_ref()
        .is_some_and(|thinking| thinking.save.is_some())
    {
        ui().hint_default()
    } else if matches!(picker.kind, PickerKind::Thinking | PickerKind::CustomSpeed) {
        ui().hint_apply()
    } else if picker.kind == PickerKind::Images {
        ui().hint_send_route()
    } else if picker.kind == PickerKind::Speed {
        ui().hint_add()
    } else if picker.kind == PickerKind::Models {
        ui().hint_switch()
    } else {
        ui().hint_choose()
    };
    let countdown = picker
        .image_auto_send
        .as_ref()
        .and_then(|countdown| countdown.seconds(std::time::Instant::now()))
        .map(|seconds| ui().shell_auto(seconds));
    let (hint, color) = picker
        .problem
        .as_ref()
        .map_or((countdown.as_deref().unwrap_or(help), MUTED), |error| {
            (error.as_str(), ERROR)
        });
    frame.render_widget(
        Paragraph::new(shorten(hint, width)).style(Style::new().fg(color)),
        footer,
    );
    (count, field_width)
}

fn model_actions(frame: &mut Frame<'_>, area: Rect, picker: &mut Picker) {
    let t = ui();
    picker.shortcuts.clear();
    let mut x = area.x;
    let mut y = area.y;
    let selected = matches!(
        picker.selected_choice(),
        Some(ChoiceKind::ModelRoute { .. })
    );
    for (i, (key, label)) in [
        (Shortcut::MODEL_ADD, t.models_add()),
        (Shortcut::MODEL_REMOVE, t.models_delete()),
        (Shortcut::MODEL_EDIT, t.models_edit()),
        (Shortcut::MODEL_DEFAULT, t.models_default()),
        (Shortcut::ENTER, t.models_switch()),
    ]
    .into_iter()
    .enumerate()
    {
        if i != 0 && !selected {
            break;
        }
        let text = format!("{} {label}", key.label);
        let width = text.width() as u16;
        if x + width > area.right() {
            y += 1;
            x = area.x;
        }
        if y >= area.bottom() {
            break;
        }
        let hit = Rect::new(x, y, width.min(area.right().saturating_sub(x)), 1);
        let color = if i == 0 {
            ACCENT
        } else if i == 1 {
            WARNING
        } else {
            MUTED
        };
        frame.render_widget(Line::styled(text, Style::new().fg(color)), hit);
        picker.shortcuts.push((hit, key));
        x = hit.right() + 3;
    }
}

fn render_header(frame: &mut Frame<'_>, area: Rect, title: &str, picker: &mut Picker) -> usize {
    let searchable = picker.kind.searchable();
    let title_width = if searchable {
        let preferred = title.width() as u16 + 3;
        if area.width >= preferred + 12 {
            preferred
        } else {
            0
        }
    } else {
        area.width
    };
    let marker_width =
        u16::from(searchable && picker.kind != PickerKind::Commands && area.width >= 4) * 2;
    let [heading, marker, field] = Layout::horizontal([
        Constraint::Length(title_width),
        Constraint::Length(marker_width),
        Constraint::Min(0),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(shorten(title, usize::from(heading.width))).style(emphasis(ACCENT)),
        heading,
    );
    frame.render_widget(Paragraph::new(Span::styled("/ ", emphasis(ACCENT))), marker);
    if searchable && !field.is_empty() {
        let placeholder = if picker.kind == PickerKind::Speed {
            ui().hint_tier()
        } else {
            ui().hint_model()
        };
        render_editor(frame, field, &mut picker.query, true, placeholder);
    }
    usize::from(field.width).max(1)
}

fn choice_line(
    picker: &Picker,
    choice: &Choice,
    width: usize,
    active: bool,
    model_column: Option<usize>,
) -> Line<'static> {
    let model_column =
        model_column.filter(|_| matches!(choice.kind, ChoiceKind::ModelRoute { .. }));
    let mut label = crate::text::single_line(&choice.label);
    if let Some(column) = model_column {
        if label.width() > column {
            label = crate::text::shorten_middle(&label, column);
        }
    }
    let mut detail = choice.detail.as_str();
    let inherited;
    if let (Some(thinking), ChoiceKind::Thinking(effort)) = (&picker.thinking, &choice.kind) {
        if *effort == thinking.current {
            label.push_str(" ✓");
        }
        if effort.is_none() {
            let setting = thinking.inherited.as_deref().unwrap_or(if picker.loading {
                ui().label_loading()
            } else {
                ui().label_unavailable()
            });
            inherited = ui().shell_default_setting(setting);
            detail = &inherited;
        } else if *effort == thinking.current {
            detail = ui().label_override();
        }
    }
    let style = if active { focused_row() } else { surface() };
    if detail.is_empty() || label.width() + 3 >= width {
        return picker_line(&label, width, active, style);
    }
    let separator = if let Some(column) = model_column {
        format!("{} · ", " ".repeat(column.saturating_sub(label.width())))
    } else if picker.kind == PickerKind::Commands {
        " ".repeat(15usize.saturating_sub(label.width()).max(2))
    } else {
        " · ".to_owned()
    };
    let info = format!("{separator}{}", crate::text::single_line(detail));
    let info = shorten(&info, width - label.width());
    let padding = " ".repeat(width - label.width() - info.width());
    Line::from(vec![
        Span::styled(label, style),
        Span::styled(info, style.fg(MUTED)),
        Span::styled(padding, style),
    ])
}
