use crate::{
    app::{
        App,
        background_jobs::{Browser, Control, Operation},
    },
    feedback,
    i18n::ui,
    jobs::background::console,
    keys::Shortcut,
    markup::{render_literal, wrap},
    output::chunk_lines,
    text::{format_duration_ms, shorten, single_line, tail_start},
    theme::*,
};
use kuku_client::{JobSnapshot, JobStatus};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

pub(crate) fn status(status: JobStatus) -> (&'static str, &'static str, Color) {
    let t = ui();
    match status {
        JobStatus::Running => (t.job_running(), "◌", ACCENT),
        JobStatus::Completed => (t.job_done(), "✓", SUCCESS),
        JobStatus::Failed => (t.job_failed(), "×", ERROR),
        JobStatus::TimedOut => (t.job_expired(), "!", WARNING),
        JobStatus::Interrupted => (t.job_interrupted(), "!", WARNING),
        JobStatus::Cancelled => (t.job_cancelled(), "−", MUTED),
    }
}

pub(crate) fn title(job: &JobSnapshot) -> String {
    single_line(if job.title.trim().is_empty() {
        &job.tool
    } else {
        &job.title
    })
}

fn command(job: &JobSnapshot) -> String {
    job.command
        .as_ref()
        .map(|cmd| single_line(&crate::transcript::render_invocation(cmd)))
        .unwrap_or_else(|| title(job))
}

// The preview is a one-line label. Expansion and confirmation use the
// exact argument boundaries from the recorded invocation.
fn command_preview(job: &JobSnapshot, width: usize) -> String {
    let Some(cmd) = &job.command else {
        return String::new();
    };
    let mut text = String::new();
    let limit = width.saturating_mul(4);
    for part in std::iter::once(&cmd.program).chain(&cmd.args) {
        if !text.is_empty() {
            text.push(' ');
        }
        if part.is_empty() {
            text.push_str("\"\"");
        } else {
            let prefix = crate::text::cap(part, limit.saturating_sub(text.len()));
            text.push_str(&single_line(prefix));
            if prefix.len() < part.len() {
                text.push('…');
                break;
            }
        }
    }
    shorten(&text, width)
}

pub(crate) fn elapsed(fetched_at: Option<std::time::Instant>, job: &JobSnapshot) -> String {
    let Some(ms) = job.elapsed_ms else {
        return String::new();
    };
    let extra = if job.status == JobStatus::Running {
        fetched_at.map_or(0, |at| at.elapsed().as_secs() * 1000)
    } else {
        0
    };
    format_duration_ms(ms.saturating_add(extra))
}

fn metadata(job: &JobSnapshot) -> Line<'static> {
    let t = ui();
    let mut info = Line::default();
    if let Some(result) = &job.result {
        if let Some(source) = result.stop_source {
            info.push_span(Span::styled(
                format!("{}  ", t.stop_source(source)),
                Style::new().fg(MUTED),
            ));
        }
        if let Some(data) = &result.structured {
            if let Some(signal) = data["signal"].as_i64() {
                info.push_span(Span::styled(t.job_signal(signal), emphasis(ERROR)));
            } else if let Some(code) = data["exit_code"].as_i64() {
                info.push_span(Span::styled(
                    t.job_exit(code),
                    if code == 0 {
                        Style::new().fg(MUTED)
                    } else {
                        emphasis(ERROR)
                    },
                ));
            }
        }
        if result.output_persistence_failed {
            info.push_span(Span::styled(
                format!("  {}", t.job_output_failed()),
                emphasis(WARNING),
            ));
        } else if result
            .structured
            .as_ref()
            .is_some_and(|v| v["capture_complete"] == false)
        {
            info.push_span(Span::styled(
                format!("  {}", t.job_truncated()),
                emphasis(WARNING),
            ));
        }
    }
    if let Some(timeout) = job.timeout_ms
        && job.status == JobStatus::Running
    {
        info.push_span(t.job_limit(format_duration_ms(timeout)));
    }
    if let (Some(bytes), Some(age)) = (job.output_bytes, job.last_output_age_ms) {
        info.push_span(format!(
            "  {}",
            t.job_output_stats(bytes, format_duration_ms(age))
        ));
    }
    info.style(Style::new().fg(MUTED))
}

fn controls(frame: &mut Frame<'_>, b: &mut Browser, area: Rect, items: &[(Control, &str)]) {
    let keys = |action: Control| match action {
        Control::Move(_) => "↑↓",
        Control::Scroll(_) => "PgUp/Dn",
        _ => action.key(),
    };
    let mut x = area.x;
    let abbreviate = items
        .iter()
        .map(|(c, v)| keys(*c).width() + v.width() + 4)
        .sum::<usize>()
        > usize::from(area.width) + 3;
    for &(action, label) in items {
        let key = keys(action);
        let full =
            !abbreviate || matches!(action, Control::Cancel | Control::Review | Control::Owner);
        let caption = if full {
            format!("{key} {label}")
        } else {
            key.to_owned()
        };
        let len = caption.width() as u16;
        if area.right().saturating_sub(x) < len {
            break;
        }
        let mut hit = Rect::new(x, area.y, len, 1);
        frame.render_widget(
            Paragraph::new(caption).style(Style::new().fg(if action == Control::Cancel {
                WARNING
            } else {
                MUTED
            })),
            hit,
        );
        let previous = match action {
            Control::Move(n) => Some((Shortcut::UP, Control::Move(-n))),
            Control::Scroll(n) => Some((Shortcut::PAGE_UP, Control::Scroll(-n))),
            _ => None,
        };
        if let Some((shortcut, action)) = previous {
            let width = shortcut.label.width() as u16;
            b.hits.push((Rect::new(x, area.y, width, 1), action));
            hit.x += width;
            hit.width -= width;
        }
        b.hits.push((hit, action));
        x = x.saturating_add(len + if abbreviate { 2 } else { 3 });
    }
}

pub(crate) fn preview(
    frame: &mut Frame<'_>,
    full: Rect,
    editor: Rect,
    text_x: u16,
    app: &mut App,
) -> Rect {
    let t = ui();
    let review = app.can_review_job();
    let active = &app.active.agent;
    let b = &mut app.background;
    let height = (full.height.saturating_mul(3) / 5).max(12).min(editor.y);
    let area = if b.zoom {
        full
    } else {
        Rect::new(editor.x, editor.y - height, editor.width, height)
    };
    b.area = area;
    b.hits.clear();
    if area.is_empty() {
        return area;
    }
    frame.render_widget(Clear, area);
    frame.buffer_mut().set_style(area, panel());
    let indent = if b.zoom {
        horizontal_gutter(area.width) + 1
    } else {
        text_x.saturating_sub(area.x)
    };
    let indent = indent.min(area.width / 5);
    let x = area.x + indent;
    let w = area.width.saturating_sub(indent * 2).max(1);
    let width = usize::from(w);
    let mut y = area.y;
    let bottom = area.bottom() - 1 - u16::from(area.height >= 16);
    if area.height >= 10 {
        y += 1;
    }
    if let Some(c) = &mut b.confirm {
        let question = if c.action == Operation::Cancel {
            t.job_cancel_title(c.key.id.as_str(), c.key.agent.as_str())
        } else {
            format!("{} · {}", t.job_review(), c.key.id)
        };
        let impact = if c.action == Operation::Cancel {
            t.job_cancel_effects()
        } else {
            t.job_cleanup()
        };
        let labels = if c.action == Operation::Cancel {
            [t.job_keep(), t.job_cancel()]
        } else {
            [t.job_pause(), t.job_continue()]
        };
        let lines = wrap(
            vec![Line::styled(question, emphasis(WARNING)), Line::raw(impact)],
            width,
        );
        let available = usize::from(bottom.saturating_sub(y));
        let button_width = labels[0].width() + labels[1].width() + 7;
        if lines.len() > available || button_width > width {
            c.selected = false;
            frame.render_widget(
                Paragraph::new(wrap(
                    vec![Line::styled(t.jobs_resize(), emphasis(WARNING))],
                    width,
                )),
                Rect::new(x, y, w, area.bottom().saturating_sub(y)),
            );
            return area;
        }
        // Keep the target and impact visible. Command details use only spare rows.
        let after = y + lines.len() as u16;
        frame.render_widget(
            Paragraph::new(lines),
            Rect::new(x, y, w, bottom.saturating_sub(y)),
        );
        if after + 1 < bottom
            && let Some(job) = b.detail.as_ref()
        {
            let command = command(job);
            frame.render_widget(
                Paragraph::new(wrap(
                    render_literal(&command, Style::new().fg(MODEL)),
                    width,
                )),
                Rect::new(x, after + 1, w, bottom - after - 1),
            );
        }
        let mut left = x;
        for (n, caption) in labels.into_iter().enumerate() {
            let selected = c.selected == (n == 1);
            let text = format!("{} {caption}", if selected { "›" } else { " " });
            let len = (text.width() as u16).min((x + w).saturating_sub(left));
            let hit = Rect::new(left, bottom, len, 1);
            frame.render_widget(
                Paragraph::new(text).style(if selected {
                    focused_row()
                } else {
                    Style::new()
                }),
                hit,
            );
            b.hits.push((hit, Control::Confirm(n == 1)));
            left = left.saturating_add(len + 3);
        }
        return area;
    }
    let count = b.matching().count();
    let index = b
        .matching()
        .position(|j| b.selected.as_ref().is_some_and(|k| k.matches(j)));
    let mut header = Line::from(vec![
        Span::styled(t.jobs_title(), Style::new().fg(MUTED)),
        Span::styled(
            format!(
                "   {}   ",
                if b.current_only {
                    format!("@{active}")
                } else {
                    t.jobs_all().into()
                }
            ),
            Style::new().fg(MUTED),
        ),
    ]);
    if let Some(i) = index {
        header.push_span(Span::styled(
            format!("{} / {count}", i + 1),
            Style::new().fg(MUTED),
        ));
    }
    if b.previous() || b.next_before.is_some() {
        header.push_span(Span::styled(
            format!(
                "  {} {}",
                if b.previous() { "←" } else { "" },
                if b.next_before.is_some() { "→" } else { "" }
            ),
            emphasis(ACCENT),
        ));
    }
    if b.searching || !b.query.is_empty() {
        let cursor = if b.searching { "▏" } else { "" };
        let room = width.saturating_sub(cursor.width());
        let search = match room {
            0 => cursor.to_owned(),
            1 => format!("/{cursor}"),
            _ if b.query.width() >= room => {
                let (start, _) = tail_start(&b.query, room - 2);
                format!("/…{}{cursor}", &b.query[start..])
            }
            _ => format!("/{}{cursor}", b.query),
        };
        // Keep the query and insertion point visible before scope and counts.
        let available = width.saturating_sub(search.width() + 3);
        if header.width() > available {
            header = Line::styled(shorten(t.jobs_title(), available), Style::new().fg(MUTED));
        }
        if header.width() > 0 {
            header.push_span("   ");
        }
        header.push_span(Span::styled(search, emphasis(ACCENT)));
    }
    let row = |at| Rect::new(x, at, w, 1);
    if y < bottom {
        frame.render_widget(header, row(y));
        y += 1;
    }
    let mut actions = Vec::new();
    let help;
    if let Some(job) = b.selected() {
        let (mut state, symbol, mut color) = status(job.status);
        if b.cancelling.as_ref().is_some_and(|k| k.matches(job)) {
            state = t.job_cancelling();
            color = WARNING;
        }
        let duration = elapsed(b.observed_at.or(b.fetched_at), job);
        if y < bottom {
            y += u16::from(bottom - y >= 13);
            let mut status_line =
                Line::from(Span::styled(format!("{symbol} {state}"), emphasis(color)));
            if !duration.is_empty() && status_line.width() + duration.width() + 12 <= width {
                status_line.push_span(Span::styled(
                    format!("  {duration}"),
                    Style::new().fg(MUTED),
                ));
            }
            let mut line = Line::from(Span::styled(
                shorten(&title(job), width.saturating_sub(status_line.width() + 2)),
                emphasis(SURFACE_TEXT),
            ));
            line.push_span(" ".repeat(width.saturating_sub(line.width() + status_line.width())));
            line.spans.extend(status_line.spans);
            frame.render_widget(line, row(y));
            y += 1;
        }
        let clean = job.result.as_ref().is_some_and(|r| r.cleanup_incomplete)
            || job.status == JobStatus::Interrupted && job.finished_at.is_none();
        let identity = format!("{}  @{}", single_line(&job.id), single_line(&job.agent));
        let detail = metadata(job);
        if y < bottom {
            let mut line = Line::styled(shorten(&identity, width), Style::new().fg(MUTED));
            if detail.width() > 0 && line.width() + 3 + detail.width() <= width {
                line.push_span(" · ");
                line.spans.extend(detail.spans);
            } else if detail.width() > 0 && y + 1 < bottom {
                frame.render_widget(line, row(y));
                y += 1;
                line = detail;
            }
            frame.render_widget(line, row(y));
            y += 1;
        }
        if clean && y < bottom {
            frame.render_widget(Line::styled(t.job_cleanup(), emphasis(WARNING)), row(y));
            y += 1;
        }
        if job.command.is_some() && y + 2 < bottom {
            let prefix = if width > 30 {
                format!("{}  ", t.job_command_label())
            } else {
                String::new()
            };
            let command_width = width.saturating_sub(prefix.width()).max(1);
            let mut heading = if b.zoom {
                wrap(
                    render_literal(&command(job), Style::new().fg(EXECUTE)),
                    command_width,
                )
            } else {
                vec![Line::styled(
                    command_preview(job, command_width),
                    Style::new().fg(MUTED),
                )]
            };
            let max_title = usize::from((area.height / 3).max(1).min(bottom - y - 2));
            if heading.len() > max_title {
                heading.truncate(max_title);
                if let Some(line) = heading.last_mut() {
                    *line = Line::styled(
                        format!(
                            "{}…",
                            shorten(&line.to_string(), command_width.saturating_sub(1))
                        ),
                        Style::new().fg(EXECUTE),
                    );
                }
            }
            for (index, mut line) in heading.into_iter().enumerate() {
                line.spans.insert(
                    0,
                    Span::styled(
                        if index == 0 {
                            prefix.clone()
                        } else {
                            " ".repeat(prefix.width())
                        },
                        Style::new().fg(MUTED),
                    ),
                );
                frame.render_widget(line, row(y));
                y += 1;
            }
        }
        if job.agent != *active {
            help = t.jobs_owner(job.agent.as_str());
            actions.push((Control::Owner, help.as_str()));
        } else if review {
            actions.push((Control::Review, t.job_review()));
        } else if b.can_cancel() && b.cancelling.is_none() {
            actions.push((Control::Cancel, t.job_cancel()));
        }
        if console(job).is_some() {
            actions.push((
                Control::Output,
                if b.console {
                    t.job_output()
                } else {
                    t.job_console()
                },
            ));
        }
    }
    if y + 4 < bottom {
        y += 1;
    }
    if let Some(problem) = &b.problem {
        let mut lines = wrap(
            vec![Line::styled(
                feedback::explanation(problem),
                emphasis(ERROR),
            )],
            width,
        );
        if b.diagnostics {
            lines.extend(wrap(
                render_literal(&feedback::diagnostic(problem), Style::new().fg(MUTED)),
                width,
            ));
        }
        frame.render_widget(
            Paragraph::new(lines),
            Rect::new(x, y, w, bottom.saturating_sub(y)),
        );
        actions.insert(0, (Control::Details, t.jobs_info()));
        actions.insert(0, (Control::Refresh, t.jobs_refresh()));
    } else {
        if b.selected().is_some() && y + 5 < bottom {
            frame.render_widget(Line::styled(t.job_log_label(), emphasis(MUTED)), row(y));
            y += 1;
        }
        let gap = u16::from(bottom.saturating_sub(y) >= 6);
        let log = Rect::new(x, y, w, bottom.saturating_sub(y + gap));
        frame.buffer_mut().set_style(log, code_surface());
        render_log(frame, b, log);
    }
    if count > 1 {
        actions.insert(0, (Control::Move(1), t.jobs_switch()));
    }
    actions.push((
        Control::Expand,
        if b.zoom {
            t.jobs_restore()
        } else {
            t.jobs_expand()
        },
    ));
    actions.push((Control::Scope, t.jobs_scope()));
    if !b.follow {
        actions.push((Control::Tail, t.jobs_tail()));
    }
    if b.rows.len() > b.height || b.chunk.as_ref().is_some_and(|c| c.offset > 0 || c.has_more) {
        actions.push((Control::Scroll(b.page_step()), t.jobs_scroll()));
    }
    actions.push((Control::Close, t.jobs_back()));
    actions.push((Control::Search, t.jobs_search()));
    controls(frame, b, row(bottom), &actions);
    area
}

fn render_log(frame: &mut Frame<'_>, b: &mut Browser, area: Rect) {
    let t = ui();
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    b.height = height;
    if width == 0 || height == 0 {
        return;
    }
    if b.output_width != width {
        b.rows.clear();
        if let Some(chunk) = &b.chunk {
            let raw = chunk_lines(chunk);
            b.rows = wrap(raw, width.saturating_sub(2).max(1));
        }
        b.output_width = width;
    }
    if b.rows.is_empty() {
        let loading = b.list_ticket.is_some() || b.view_ticket.is_some();
        let summary;
        let text = if loading {
            t.jobs_loading()
        } else if let Some(job) = b.selected() {
            if job.status == JobStatus::Running {
                t.job_awaiting_output()
            } else if !job.summary.is_empty() && job.summary != job.title {
                summary = single_line(&job.summary);
                &summary
            } else {
                t.job_no_output()
            }
        } else if !b.query.is_empty() {
            t.jobs_none()
        } else if b.current_only {
            t.jobs_owner_empty()
        } else {
            t.jobs_empty()
        };
        frame.render_widget(
            Paragraph::new(wrap(render_literal(text, Style::new().fg(MUTED)), width)),
            area,
        );
        return;
    }
    let bottom = b.rows.len().saturating_sub(height);
    b.top = if b.follow { bottom } else { b.top.min(bottom) };
    for (index, line) in b.rows.iter().skip(b.top).take(height).enumerate() {
        let row = area.y + index as u16;
        if width > 2 {
            frame.render_widget(line, Rect::new(area.x + 1, row, area.width - 2, 1));
        }
    }
}
