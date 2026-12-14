use crate::i18n::ui;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::markup::render_literal;
use crate::text::shorten;
use crate::theme::{CardFrame, MUTED, WARNING, emphasis};

use super::window::TurnHeading;
use super::{MAX_VISUAL_ROWS, Row, render_rows};

pub(super) fn from_agent(source: &kuku_client::InputSource) -> bool {
    use kuku_client::InputSource;
    matches!(
        source,
        InputSource::Agent(_) | InputSource::Delegation { .. } | InputSource::Result { .. }
    )
}

pub(super) fn render_user(
    title: &str,
    text: &str,
    width: usize,
    turn: Option<TurnHeading>,
) -> Vec<Row> {
    let frame = CardFrame::timeline(width);
    let title_width = frame.content_width();
    let title = turn.map_or_else(
        || Line::styled(shorten(title, title_width), emphasis(crate::theme::USER)),
        |turn| user_turn_title(turn, title_width),
    );
    let mut rows = vec![Row::plain(title)];
    rows.extend(render_rows(
        render_literal(text, Style::new()),
        frame.content_width(),
        MAX_VISUAL_ROWS,
        0,
    ));
    let mut rows = Row::card(rows, &frame);
    if turn.is_some()
        && frame.bordered()
        && let Some(header) = rows.first_mut()
    {
        let space = width.saturating_sub(header.line.width());
        if space >= 6 {
            header.line.push_span(Span::styled(
                format!("  {}", "─".repeat(space - 2)),
                crate::theme::transcript_background().fg(crate::theme::TURN_RULE),
            ));
            header.right_inset += space as u16;
        }
    }
    rows
}

pub(super) fn render_assistant_source(text: &str, width: usize, interrupted: bool) -> Vec<Row> {
    let (title, short_title, color) = if interrupted {
        (
            ui().history_source_interrupted(),
            ui().activity_interrupted(),
            WARNING,
        )
    } else {
        (
            ui().history_assistant_source(),
            ui().action_source(),
            crate::theme::ASSISTANT,
        )
    };
    render_activity_record(
        if width >= title.width() + 2 {
            title
        } else {
            short_title
        },
        color,
        text,
        width,
    )
}

pub(super) fn render_markdown_record(title: Line<'static>, text: &str, width: usize) -> Vec<Row> {
    let frame = CardFrame::timeline(width);
    let mut rows = vec![Row::plain(Row::fit(title, frame.content_width()))];
    rows.extend(markdown_body(text, frame.content_width()));
    Row::card(rows, &frame)
}

pub(super) fn markdown_body(text: &str, width: usize) -> Vec<Row> {
    let (lines, links) = crate::markup::linked_markdown(text, width, MAX_VISUAL_ROWS);
    render_rows(lines, width, MAX_VISUAL_ROWS, 0)
        .map(|mut row| {
            row.links = links.resolve(&mut row.line);
            row
        })
        .collect()
}

pub(super) fn render_activity_record(
    title: &str,
    color: Color,
    text: &str,
    width: usize,
) -> Vec<Row> {
    let frame = CardFrame::timeline(width);
    Row::card(
        activity_rows(title, color, text, frame.content_width()),
        &frame,
    )
}

pub(super) fn render_compact_status(title: &str, color: Color, width: usize) -> Vec<Row> {
    let inset = if title.width() + usize::from(super::body_inset(width)) <= width {
        super::body_inset(width)
    } else {
        0
    };
    let available = width.saturating_sub(usize::from(inset));
    vec![Row::plain(Line::styled(shorten(title, available), emphasis(color))).indented(inset)]
}

pub(super) fn render_execution_interruption(reason: &str, color: Color, width: usize) -> Vec<Row> {
    let mut rows = render_compact_status(interruption_title(width, false), color, width);
    let reason = reason.trim();
    if reason.is_empty() {
        return rows;
    }
    let reason_rows = render_literal(reason, Style::new().fg(MUTED));
    let title = &mut rows[0];
    if let [reason] = reason_rows.as_slice()
        && title.line.width() + " · ".width() + reason.width() <= width
    {
        title
            .line
            .push_span(Span::styled(" · ", Style::new().fg(MUTED)));
        title.line.extend(reason.spans.clone());
        return rows;
    }
    let inset = title.inset;
    rows.extend(render_rows(reason_rows, width, MAX_VISUAL_ROWS, inset));
    rows
}

pub(super) fn interruption_title(width: usize, reply: bool) -> &'static str {
    let captions = if reply {
        [
            ui().history_reply_cut(),
            ui().history_reply_stopped(),
            ui().history_reply_short(),
            ui().activity_stopped(),
        ]
    } else {
        [
            ui().history_interrupted(),
            ui().history_run_stop(),
            ui().history_run_cut(),
            ui().activity_stopped(),
        ]
    };
    captions
        .into_iter()
        .find(|caption| caption.width() <= width)
        .unwrap_or(ui().activity_stopped())
}

pub(super) fn render_question(
    title: &str,
    agent: Option<&str>,
    text: &str,
    color: Color,
    width: usize,
    context: Option<&str>,
) -> Vec<Row> {
    let frame = CardFrame::timeline(width);
    let agent = agent.map(crate::text::single_line);
    let label = agent
        .as_ref()
        .map_or_else(|| title.to_owned(), |agent| format!("{title} · {agent}"));
    let title_width = frame.title_width().min(frame.content_width());
    let title_fits = label.width() <= title_width;
    let mut rows = vec![Row::plain(Line::styled(
        shorten(if title_fits { &label } else { title }, title_width),
        emphasis(color),
    ))];
    if !title_fits {
        if let Some(agent) = agent {
            rows.extend(render_rows(
                render_literal(
                    &ui().history_target(agent.to_string()),
                    Style::new().fg(MUTED),
                ),
                frame.content_width(),
                2,
                0,
            ));
        }
    }
    if let Some(question) = context {
        rows.push(Row::plain(Line::styled(
            shorten(&crate::text::single_line(question), frame.content_width()),
            Style::new().fg(MUTED),
        )));
    }
    rows.extend(render_rows(
        render_literal(text, Style::default()),
        frame.content_width(),
        MAX_VISUAL_ROWS,
        0,
    ));
    Row::card(rows, &frame)
}

pub(super) fn activity_rows(title: &str, color: Color, text: &str, width: usize) -> Vec<Row> {
    let mut rows = vec![Row::caption(title, "", color, width)];
    if !text.is_empty() {
        rows.extend(render_rows(
            render_literal(text, Style::default()),
            width,
            MAX_VISUAL_ROWS,
            0,
        ));
    }
    rows
}

fn turn_label(turn: TurnHeading, width: usize) -> String {
    match turn {
        TurnHeading::Numbered(number) if width < 6 => format!("T{number}"),
        TurnHeading::Numbered(number) => ui().shell_turn(number),
        TurnHeading::Unnumbered => ui().history_turn().to_owned(),
    }
}

fn user_turn_title(turn: TurnHeading, width: usize) -> Line<'static> {
    let label = turn_label(turn, width);
    let separator = if width >= ui().shell_you().width() + 5 + label.width() + 2 {
        "  ·  "
    } else {
        " · "
    };
    let mut title = Line::from(vec![
        Span::styled(ui().shell_you(), emphasis(crate::theme::USER)),
        Span::styled(separator, Style::new().fg(MUTED)),
    ]);
    title.push_span(Span::styled(
        shorten(&label, width.saturating_sub(title.width())),
        emphasis(crate::theme::USAGE),
    ));
    title
}

pub(super) fn render_turn(turn: TurnHeading, width: usize) -> Line<'static> {
    let label = turn_label(turn, width);
    let mut line = Line::from(Span::styled(
        shorten(&label, width),
        emphasis(crate::theme::SURFACE_TEXT).bg(crate::theme::TURN_RULE),
    ));
    line.style = Style::new().bg(crate::theme::TURN_CARD);
    if width >= line.width() + 6 {
        let length = width - line.width() - 2;
        line.push_span(Span::styled(
            format!("  {}", "─".repeat(length)),
            Style::new().fg(crate::theme::TURN_RULE),
        ));
    }
    line
}
