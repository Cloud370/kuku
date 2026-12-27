use crate::i18n::ui;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kuku_client::{IfUnanswered, QuestionRequest, Target};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use super::composer_panel::{option_hint, option_row};
use crate::app::{App, KeyboardFocus, Modal};
use crate::editor::EditorView;
use crate::keys::Shortcut;
use crate::markup::{render_literal, wrap, wrap_with_indent};
use crate::menu::PromptKind;
use crate::text::{cap, shorten, single_line};
use crate::theme::{self, ACCENT, MUTED, SURFACE_TEXT, WARNING, emphasis, focused_row};

pub(super) struct QuestionPanel {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) hit: (Target, String),
    inset: u16,
    editor: Option<ReplyField>,
}

struct ReplyField {
    row: u16,
    prefix: u16,
    view: EditorView,
    editing: bool,
    placeholder: Option<&'static str>,
}

fn status(request: &QuestionRequest, now_ms: u64) -> (String, Option<Duration>) {
    match request.if_unanswered {
        IfUnanswered::Wait => (ui().ask_required().into(), None),
        IfUnanswered::Skip => (ui().ask_optional().into(), None),
        IfUnanswered::UseFirst => {
            let left = request
                .deadline_ms
                .unwrap_or_default()
                .saturating_sub(now_ms);
            if left == 0 {
                return (ui().ask_fallback().into(), None);
            }
            let seconds = left.div_ceil(1000);
            (
                ui().ask_expiry(seconds),
                Some(Duration::from_millis((left - 1) % 1000 + 1)),
            )
        }
    }
}

fn answer_option(
    index: usize,
    option: &str,
    width: usize,
    active: bool,
    defaulted: bool,
) -> impl Iterator<Item = Line<'static>> {
    let number_style = if active {
        emphasis(ACCENT)
    } else {
        Style::new().fg(MUTED)
    };
    let number = format!(" {}  ", index + 1);
    let indent = " ".repeat(number.len());
    let mut line = Line::from(vec![
        Span::styled(number, number_style),
        Span::raw(single_line(option)),
    ]);
    if index == 0 {
        let (note, color) = if defaulted {
            (ui().ask_assumed(), WARNING)
        } else {
            (ui().ask_recommended(), ACCENT)
        };
        line.push_span(Span::styled(format!(" {note}"), Style::new().fg(color)));
    }
    wrap_with_indent(vec![line], width.saturating_sub(1), usize::MAX, &indent)
        .into_iter()
        .enumerate()
        .map(move |(i, row)| option_row(row, width, active, i == 0))
}

fn answer_hints(
    actions: &str,
    width: usize,
    room: usize,
    body_rows: usize,
    multiple: bool,
    can_choose: bool,
) -> Vec<Line<'static>> {
    if room < 3 {
        return vec![option_hint(actions, width)];
    }
    let mut nav = Vec::with_capacity(3);
    if multiple {
        nav.push(ui().ask_cycle());
    }
    if can_choose {
        nav.push(ui().ask_select());
    }
    // Reserve the normal shortcuts first. Only advertise paging if the
    // question and choices would actually need to scroll.
    let combined = actions.width() + nav.iter().map(|s| s.width() + 3).sum::<usize>();
    let scroll = body_rows + 1 + usize::from(combined > width) > room;
    if scroll {
        nav.push("PgUp/PgDn");
    }
    let mut nav = nav.join(" · ");
    if nav.width() > width {
        nav = [
            multiple.then_some("Tab"),
            can_choose.then_some("↑↓"),
            scroll.then_some("PgUp/PgDn"),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
    }
    if nav.is_empty() {
        vec![option_hint(actions, width)]
    } else if nav.width() + actions.width() + 3 <= width {
        vec![option_hint(&format!("{nav} · {actions}"), width)]
    } else {
        vec![option_hint(&nav, width), option_hint(actions, width)]
    }
}

pub(super) fn panel(app: &mut App, width: usize, limit: u16) -> Option<QuestionPanel> {
    app.questions.schedule_countdown(None);
    app.questions.option_rows.clear();
    if limit == 0
        || width == 0
        || app.pane().keyboard_focus == KeyboardFocus::Request && app.pane().permission().is_some()
    {
        return None;
    }
    let questions = app.question_list();
    let prompt = app.question_prompt();
    let position = match prompt.map(|prompt| &prompt.kind) {
        Some(PromptKind::Question { request, .. }) => {
            questions.iter().position(|item| item.id == request.id)?
        }
        _ => 0,
    };
    let request = *questions.get(position)?;
    let count = questions.len();
    let pending = app.open_questions().count();
    let open = position < pending;
    let (state, tick) = if app.pane().request_state_unconfirmed() {
        (ui().ask_checking().to_owned(), None)
    } else if !open {
        let state = if prompt.is_some_and(|prompt| prompt.editor.text().is_empty()) {
            ui().ask_closed()
        } else {
            ui().ask_kept()
        };
        (state.to_owned(), None)
    } else if !app.available() {
        (ui().ask_last().to_owned(), None)
    } else {
        #[cfg(feature = "ui-lab")]
        let now = app.replay_time.unwrap_or_else(SystemTime::now);
        #[cfg(not(feature = "ui-lab"))]
        let now = SystemTime::now();
        let now = now
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        status(request, u64::try_from(now).unwrap_or(u64::MAX))
    };
    let inset = if width >= 44 { 2 } else { 0 };
    let width = width - inset * 2;
    let mut panel = QuestionPanel {
        lines: Vec::new(),
        hit: (app.question_target(request), request.id.clone()),
        inset: inset as u16,
        editor: None,
    };
    let agent = single_line(&request.agent);
    let title = if open && pending > 1 {
        ui().ask_position(position + 1, pending)
    } else if !open && count > pending + 1 {
        ui().ask_draft_position(position - pending + 1, count - pending)
    } else {
        ui().ask_question().to_owned()
    };
    let limit = usize::from(limit);
    let heading = format!("{title} · {agent}");
    let muted = Style::new().fg(MUTED);
    let status_style =
        if !open || !app.available() || request.if_unanswered == IfUnanswered::UseFirst {
            Style::new().fg(WARNING)
        } else {
            muted
        };
    if prompt.is_none() {
        let key = if app.pane().permission().is_some() || !app.approvals().is_empty() {
            Shortcut::QUESTIONS.label
        } else {
            Shortcut::REPLY.label
        };
        let action = if open {
            ui().ask_reply()
        } else {
            ui().ask_draft()
        };
        let hint = format!("{key} {action}");
        if heading.width() + state.width() + hint.width() + 6 <= width {
            panel.lines.push(Line::from(vec![
                Span::styled(heading, emphasis(ACCENT)),
                Span::styled(format!(" · {state} · "), status_style),
                Span::styled(hint, emphasis(SURFACE_TEXT)),
            ]));
        } else {
            let short = format!("{title} · {hint}");
            let header = if short.width() <= width {
                short
            } else {
                format!("{hint} · {title}")
            };
            panel
                .lines
                .push(Line::styled(shorten(&header, width), emphasis(ACCENT)));
            if limit >= 3 {
                panel.lines.push(Line::styled(
                    shorten(&format!("{agent} · {state}"), width),
                    status_style,
                ));
            }
        }
        if limit > panel.lines.len() && !app.pane().transcript.contains_question(&request.id) {
            panel.lines.push(Line::raw(shorten(
                &single_line(cap(&request.text, width * 8)),
                width,
            )));
        }
        if open
            && limit > panel.lines.len()
            && let Some(first) = request.options.first()
        {
            let preferred = ui().ask_suggest(single_line(cap(first, width * 8)));
            panel.lines.push(option_hint(&preferred, width));
        }
    } else {
        if heading.width() + 3 + state.width() <= width {
            let space = width - heading.width() - state.width();
            panel.lines.push(Line::from(vec![
                Span::styled(heading, emphasis(ACCENT)),
                Span::raw(" ".repeat(space)),
                Span::styled(state, status_style),
            ]));
        } else {
            panel.lines.push(Line::styled(
                shorten(&format!("{agent} · {title}"), width),
                emphasis(ACCENT),
            ));
            if limit > 4 {
                panel
                    .lines
                    .push(Line::styled(shorten(&state, width), status_style));
            }
        }
        let options = &request.options;
        let prompt = prompt?;
        let PromptKind::Question {
            choice, defaulted, ..
        } = prompt.kind
        else {
            return None;
        };
        let mut body = wrap(render_literal(&request.text, emphasis(SURFACE_TEXT)), width);
        let title_rows = body.len();
        let mut option_rows = Vec::with_capacity(options.len());
        for (index, option) in options.iter().enumerate() {
            let active = Some(index) == choice;
            let start = body.len();
            body.extend(answer_option(index, option, width, active, defaulted));
            option_rows.push(start..body.len());
        }

        let available = limit.saturating_sub(panel.lines.len());
        let actions = if open {
            ui().ask_submit()
        } else {
            ui().ask_clear()
        };
        let numbered = !options.is_empty();
        let label = !numbered && available >= 6;
        let can_choose = open && numbered && prompt.editor.text().is_empty();
        let prefix = if numbered && width >= 12 { 5 } else { 0 };
        let field_width = width - prefix;
        let Some(Modal::Prompt(prompt)) = &mut app.modal else {
            return None;
        };
        // Project once, reserving only the rows the answer actually occupies.
        let editor_limit = available.saturating_sub(3 + usize::from(label)).clamp(1, 3);
        let view = prompt.editor.project(field_width, editor_limit);
        let editor_rows = view.lines.len().max(1);
        let room = available.saturating_sub(editor_rows + usize::from(label));
        let hints = answer_hints(actions, width, room, body.len(), count > 1, can_choose);
        let budget = room.saturating_sub(hints.len()).max(1);
        let extra = budget.saturating_sub(body.len());
        if extra >= 1 && numbered {
            body.insert(title_rows, Line::default());
            for span in &mut option_rows {
                span.start += 1;
                span.end += 1;
            }
        }
        if extra >= 3 {
            panel.lines.insert(0, Line::default());
        }
        let rows = budget.min(body.len());
        let end = body.len().saturating_sub(rows);
        if prompt.instructions_top == usize::MAX {
            let selected = choice
                .and_then(|index| option_rows.get(index))
                .map_or(0, |span| span.start);
            prompt.instructions_top = selected.saturating_sub(rows / 2);
        }
        prompt.instructions_top = prompt.instructions_top.min(end);
        app.modal_info_rows = rows;
        app.modal_editor_width = field_width;
        if can_choose {
            let top = prompt.instructions_top;
            let offset = panel.lines.len();
            for (index, span) in option_rows.into_iter().enumerate() {
                let first = span.start.saturating_sub(top);
                let last = span.end.saturating_sub(top).min(rows);
                if first < last {
                    app.questions
                        .option_rows
                        .push((offset + first..offset + last, Some(index)));
                }
            }
        }
        panel
            .lines
            .extend(body.into_iter().skip(prompt.instructions_top).take(rows));
        if label {
            panel
                .lines
                .push(Line::styled(ui().ask_answer(), focused_row().fg(ACCENT)));
        }
        let row = panel.lines.len();
        if can_choose {
            app.questions
                .option_rows
                .push((row..row + editor_rows, None));
        }
        let editing = choice.is_none();
        let placeholder = prompt.editor.text().is_empty().then(|| {
            if editing {
                ui().ask_placeholder()
            } else {
                ui().ask_custom()
            }
        });
        panel.editor = Some(ReplyField {
            row: row as u16,
            prefix: prefix as u16,
            view,
            editing,
            placeholder,
        });
        panel.lines.resize(row + editor_rows, Line::default());
        if prefix > 0 {
            let custom = Line::from(Span::styled(
                " +  ",
                if editing { emphasis(ACCENT) } else { muted },
            ));
            panel.lines[row] = option_row(custom, width, editing, true);
        }
        if extra >= 2 {
            panel.lines.push(Line::default());
        }
        panel.lines.extend(hints);
        if extra >= 4 {
            panel.lines.push(Line::default());
        }
    }
    panel.lines.truncate(limit);
    app.questions
        .schedule_countdown(tick.map(|delay| Instant::now() + delay));
    Some(panel)
}

pub(super) fn render(frame: &mut Frame<'_>, area: Rect, panel: QuestionPanel) {
    frame.buffer_mut().set_style(area, theme::panel());
    let content = Rect::new(
        area.x + panel.inset,
        area.y,
        area.width.saturating_sub(2 * panel.inset),
        area.height,
    );
    frame.render_widget(Paragraph::new(panel.lines), content);
    let Some(editor) = panel.editor else { return };
    let field = Rect::new(
        content.x,
        content.y + editor.row,
        content.width,
        editor.view.lines.len() as u16,
    )
    .intersection(content);
    if field.is_empty() || field.width <= editor.prefix {
        return;
    }
    if editor.editing {
        frame.buffer_mut().set_style(field, focused_row());
    }
    let inner = Rect::new(
        field.x + editor.prefix,
        field.y,
        field.width - editor.prefix,
        field.height,
    );
    super::render_editor_view(
        frame,
        inner,
        editor.view,
        editor.editing,
        editor.placeholder,
    );
}
