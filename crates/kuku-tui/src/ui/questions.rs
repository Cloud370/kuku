use crate::i18n::ui;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kuku_client::{IfUnanswered, QuestionRequest, Target};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, KeyboardFocus, Modal};
use crate::keys::Shortcut;
use crate::markup::{render_literal, wrap, wrap_with_indent};
use crate::menu::PromptKind;
use crate::text::{cap, shorten, single_line};
use crate::theme::{ACCENT, MUTED, WARNING, emphasis, focused_row};

pub(super) struct QuestionPanel {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) hit: (Target, String),
    editor: Option<(u16, u16)>,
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

pub(super) fn panel(app: &mut App, width: usize, limit: u16) -> Option<QuestionPanel> {
    app.questions.schedule_countdown(None);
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
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        status(request, u64::try_from(now).unwrap_or(u64::MAX))
    };
    let mut panel = QuestionPanel {
        lines: Vec::new(),
        hit: (app.question_target(request), request.id.clone()),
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
    let title_style = emphasis(WARNING);
    let limit = usize::from(limit);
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
        let full = format!("{title} · {agent} · {state} · {hint}");
        if full.width() <= width {
            panel.lines.push(Line::styled(full, title_style));
        } else {
            let short = format!("{title} · {hint}");
            let header = if short.width() <= width {
                short
            } else {
                format!("{hint} · {title}")
            };
            panel
                .lines
                .push(Line::styled(shorten(&header, width), title_style));
            if limit >= 3 {
                panel.lines.push(Line::styled(
                    shorten(&format!("{agent} · {state}"), width),
                    title_style,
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
            panel.lines.push(Line::styled(
                shorten(&preferred, width),
                Style::new().fg(MUTED),
            ));
        }
    } else {
        let header = format!("{title} · {agent} · {state}");
        if header.width() <= width {
            panel.lines.push(Line::styled(header, title_style));
        } else {
            panel.lines.push(Line::styled(
                shorten(&format!("{agent} · {title}"), width),
                title_style,
            ));
            if limit > 4 {
                panel
                    .lines
                    .push(Line::styled(shorten(&state, width), title_style));
            }
        }
        let options = &request.options;
        let PromptKind::Question {
            choice, defaulted, ..
        } = prompt?.kind
        else {
            return None;
        };
        let mut body = wrap(render_literal(&request.text, Style::default()), width);
        let mut selected = 0;
        for (index, option) in options.iter().enumerate() {
            let (prefix, style) = if Some(index) == choice {
                selected = body.len();
                ("›", focused_row())
            } else {
                (" ", Style::default())
            };
            let recommended = if index != 0 {
                String::new()
            } else {
                let t = ui();
                format!(
                    " {}",
                    if defaulted {
                        t.ask_assumed()
                    } else {
                        t.ask_recommended()
                    }
                )
            };
            let text = format!(
                "{prefix} {}  {}{recommended}",
                index + 1,
                single_line(option)
            );
            body.extend(wrap_with_indent(
                render_literal(&text, style),
                width,
                usize::MAX,
                "     ",
            ));
        }
        let available = limit.saturating_sub(panel.lines.len());
        let actions = if open {
            ui().ask_submit()
        } else {
            ui().ask_clear()
        };
        let change = if count > 1 {
            format!("{} · ", ui().ask_cycle())
        } else {
            String::new()
        };
        let mut nav = if open {
            format!("{change}{}", ui().ask_select())
        } else {
            format!("{change}PgUp/PgDn")
        };
        if nav.width() > width && count > 1 {
            nav = ui().ask_switch().to_owned();
        }
        let combined = format!("{nav} · {actions}");
        let hints = if combined.width() <= width {
            vec![combined]
        } else if available >= 5 {
            vec![nav, actions.to_owned()]
        } else {
            vec![actions.to_owned()]
        };
        let label = available >= 6;
        let room = available.saturating_sub(hints.len() + usize::from(label));
        let editor_rows = room.saturating_sub(body.len()).clamp(1, 3);
        let rows = room.saturating_sub(editor_rows).max(1).min(body.len());
        let end = body.len().saturating_sub(rows);
        let Some(Modal::Prompt(prompt)) = &mut app.modal else {
            return None;
        };
        if prompt.instructions_top == usize::MAX {
            prompt.instructions_top = selected.saturating_sub(rows / 2);
        }
        prompt.instructions_top = prompt.instructions_top.min(end);
        app.modal_info_rows = rows;
        app.modal_editor_width = width;
        panel
            .lines
            .extend(body.into_iter().skip(prompt.instructions_top).take(rows));
        if label {
            panel.lines.push(Line::styled(
                if choice.is_some() {
                    ui().ask_selected()
                } else {
                    ui().ask_answer()
                },
                focused_row().fg(ACCENT),
            ));
        }
        let editor_start = panel.lines.len();
        panel.editor = Some((editor_start as u16, editor_rows as u16));
        panel
            .lines
            .resize(editor_start + editor_rows, Line::default());
        for hint in hints {
            panel.lines.push(Line::styled(
                shorten(&hint, width),
                Style::default().fg(MUTED),
            ));
        }
    }
    panel.lines.truncate(limit);
    app.questions
        .schedule_countdown(tick.map(|delay| Instant::now() + delay));
    Some(panel)
}

pub(super) fn render(frame: &mut Frame<'_>, area: Rect, app: &mut App, panel: QuestionPanel) {
    frame.render_widget(Paragraph::new(panel.lines), area);
    if let Some((start, height)) = panel.editor
        && let Some(Modal::Prompt(prompt)) = &mut app.modal
    {
        let inner = Rect::new(area.x, area.y + start, area.width, height).intersection(area);
        frame.render_widget(Block::new().style(focused_row()), inner);
        let placeholder = if let PromptKind::Question {
            choice: Some(choice),
            ..
        } = prompt.kind
        {
            ui().ask_custom(choice + 1)
        } else {
            ui().ask_placeholder().to_owned()
        };
        super::render_editor(frame, inner, &mut prompt.editor, true, &placeholder);
    }
}
