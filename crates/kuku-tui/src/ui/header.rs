use crate::i18n::ui;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, ServiceStatus, StartupSkills};
use crate::keys::Shortcut;
use crate::markup::{render_literal, wrap};
use crate::text::{shorten, shorten_middle, single_line, single_line_path};
use crate::theme::{ACCENT, KUKU_MARK, MODEL, MUTED, TURN_CARD, WARNING, emphasis};

const BRAND: &str = "kuku";
const SEPARATOR: &str = " · ";
const WELCOME_WIDTH: u16 = 52;
const WELCOME_HEIGHT: u16 = 9;
const WELCOME_MAX_WIDTH: u16 = 86;
const WELCOME_LABEL_WIDTH: usize = 11;
const WELCOME_SKILL_ROWS: usize = 2;
const WELCOME_SKILL_INDENT: &str = "  ";
const SESSION_PREFIX_WIDTH: usize = 39;
const TITLE_RESERVE: usize = 9;

pub(super) fn session_rows(app: &App, height: u16) -> u16 {
    #[cfg(feature = "ui-lab")]
    if app.focus_layout() && !app.is_subagent() {
        return 1 + u16::from(height >= 22);
    }
    1 + u16::from(height >= 5 && app.visible_recipient().is_some())
}

pub(super) fn render_session(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &mut App,
    following: bool,
    tool_hint: Option<&str>,
) -> Option<Rect> {
    #[cfg(feature = "ui-lab")]
    if app.focus_layout() && !app.is_subagent() {
        return focus_header(frame, area, app);
    }
    let mut recipient = app.visible_recipient().map(single_line);
    if area.height > 1 {
        if let Some(name) = recipient.take() {
            render_agent(
                frame,
                Rect::new(area.x, area.y + 1, area.width, 1),
                &name,
                app,
            );
        }
    }
    let area = Rect { height: 1, ..area };
    let width = usize::from(area.width);
    let t = ui();
    let messages_label = if width >= 72 {
        format!(" {} ", t.shell_messages())
    } else if width >= 28 {
        format!(" {} ", t.shell_inbox())
    } else {
        String::new()
    };
    let messages_width = messages_label.width();
    let messages_area = (!messages_label.is_empty()).then(|| {
        Rect::new(
            area.x + area.width - messages_width as u16,
            area.y,
            messages_width as u16,
            1,
        )
    });
    let right = messages_area.map_or(area.x.saturating_add(area.width), |messages| {
        messages.x.saturating_sub(1)
    });
    let title_area = Rect {
        width: right.saturating_sub(area.x),
        ..area
    };
    let content_width = usize::from(title_area.width);
    let mut line = wordmark(content_width >= SESSION_PREFIX_WIDTH);
    if let Some(name) = recipient {
        let available = content_width.saturating_sub(line.width() + SEPARATOR.width());
        let prefix = if available < 10 {
            ""
        } else if app.is_subagent() {
            "↳ "
        } else {
            "Agent "
        };
        let name = shorten_middle(&name, available - prefix.width());
        let color = if app.is_subagent() { MODEL } else { ACCENT };
        append(
            &mut line,
            &format!("{prefix}{name}"),
            content_width,
            emphasis(color),
        );
    }
    let id: String = single_line(&app.active.session).chars().take(8).collect();
    let identity = if content_width >= SESSION_PREFIX_WIDTH {
        ui().shell_session(id)
    } else {
        id
    };
    append(
        &mut line,
        &identity,
        content_width,
        Style::default().fg(MUTED),
    );
    let title = single_line(&app.pane().title);
    let room = content_width.saturating_sub(line.width() + TITLE_RESERVE);
    let primary_hint = following.then_some(tool_hint).flatten();
    let switch_hint = ui().hint_agent();
    let navigation = if switch_hint.width() <= room && app.agent_count() > 1 {
        switch_hint
    } else {
        "/agents"
    };
    let hint = match primary_hint {
        Some(primary) => {
            let combined = format!("{primary}{SEPARATOR}{navigation}");
            if combined.width() <= room {
                combined
            } else {
                primary.to_owned()
            }
        }
        None => navigation.to_owned(),
    };
    let hint = (hint.width() <= room).then_some(hint);
    let title_width = content_width - hint.as_ref().map_or(0, |hint| hint.width() + 2);
    append(&mut line, &title, title_width, emphasis(Color::Reset));
    if let Some(hint) = hint {
        line.push_span(" ".repeat(content_width - line.width() - hint.width()));
        line.push_span(Span::styled(hint, Style::default().fg(MUTED)));
    }
    frame.render_widget(Paragraph::new(line), title_area);
    if let Some(messages_area) = messages_area {
        frame.render_widget(
            Paragraph::new(Span::styled(messages_label, emphasis(ACCENT))),
            messages_area,
        );
    }
    messages_area
}

#[cfg(feature = "ui-lab")]
fn focus_header(frame: &mut Frame<'_>, area: Rect, app: &App) -> Option<Rect> {
    if area.is_empty() {
        return None;
    }
    let inset = u16::from(area.width >= 32) * 2;
    let row = Rect::new(area.x + inset, area.bottom() - 1, area.width - 2 * inset, 1);
    let mut line = wordmark(row.width >= 24);
    let messages = ui().shell_messages();
    let mut available = usize::from(row.width);
    let target = (row.width >= 32).then(|| {
        available = available.saturating_sub(messages.width() + 3);
        let width = messages.width() as u16;
        let hit = Rect::new(row.right() - width, row.y, width, 1);
        frame.render_widget(Line::styled(messages, Style::new().fg(MUTED)), hit);
        hit
    });
    let muted = Style::new().fg(MUTED);
    if available >= 50
        && let Some(path) = app.workspace.file_name()
    {
        let name = single_line(&path.to_string_lossy());
        line.push_span(Span::styled(
            format!("   {}  /", shorten_middle(&name, 20)),
            muted,
        ));
    }
    let title = if app.pane().title.is_empty() {
        &app.active.session
    } else {
        &app.pane().title
    };
    let room = available.saturating_sub(line.width() + 2);
    if room > 0 {
        line.push_span(Span::styled(
            format!("  {}", shorten(&single_line(title), room)),
            emphasis(Color::Reset),
        ));
    }
    if app.agent_count() > 1 {
        let count = ui().tool_agents(app.agent_count());
        if let Some(gap) = available
            .checked_sub(line.width() + count.width())
            .filter(|g| *g >= 3)
        {
            line.push_span(Span::styled(format!("{}{count}", " ".repeat(gap)), muted));
        }
    }
    frame.render_widget(line, row);
    target
}

fn render_agent(frame: &mut Frame<'_>, area: Rect, name: &str, app: &App) {
    let color = if app.is_subagent() { MODEL } else { ACCENT };
    let width = usize::from(area.width);
    let child = app.is_subagent();
    let prefix = match (child, width) {
        (true, 18..) => format!("↳  {} ", ui().header_subagent()),
        (true, _) => "↳ ".into(),
        (false, 14..) => "│  Agent ".into(),
        _ => "│ ".into(),
    };
    let mut line = Line::styled(shorten(&prefix, width), Style::new().fg(color));
    line.push_span(Span::styled(
        shorten_middle(name, width.saturating_sub(line.width())),
        emphasis(color),
    ));
    if child && let Some(snapshot) = &app.pane().snapshot {
        if let Some(assignment) = &snapshot.agent.assignment {
            append(
                &mut line,
                &ui().header_from(single_line(&assignment.sender)),
                width,
                Style::new().fg(ACCENT),
            );
        }
        if let Some(task) = app
            .pane()
            .task_excerpt
            .as_deref()
            .filter(|task| !task.is_empty())
        {
            append(
                &mut line,
                &format!("{}  {}", ui().history_task(), task),
                width,
                Style::new().fg(MUTED),
            );
        }
    }
    let bg = if child {
        crate::theme::SUBAGENT_HEADER
    } else {
        TURN_CARD
    };
    frame.render_widget(Paragraph::new(line).style(Style::new().bg(bg)), area);
}

pub(super) fn render_welcome(frame: &mut Frame<'_>, area: Rect, app: &App, show_problem: bool) {
    let spacious = area.width >= WELCOME_WIDTH && area.height >= WELCOME_HEIGHT;
    let top = u16::from(spacious);
    let area = Rect {
        y: area.y + top,
        height: area.height - top,
        width: area.width.min(WELCOME_MAX_WIDTH),
        ..area
    };
    let (width, height) = (usize::from(area.width), usize::from(area.height));
    let mut identity = wordmark(width >= 25);
    append(
        &mut identity,
        ui().welcome_new(),
        width,
        emphasis(Color::Reset),
    );
    let mut lines = vec![identity];
    if let Some(notice) = empty_notice(app, width, show_problem).into_iter().next() {
        lines.push(notice);
    }
    let help = if !app.setup_required && lines.len() < height {
        let text = match width {
            42.. => ui().welcome_task(),
            24.. => ui().help_question(),
            _ => ui().help_ask(),
        };
        Some(Line::styled(
            shorten(text, width),
            Style::default().fg(MUTED),
        ))
    } else {
        None
    };
    let actions = if app.setup_required && lines.len() < height {
        vec![Line::from(vec![
            Span::styled("/model", emphasis(ACCENT)),
            Span::styled(
                format!("  {}", ui().models_consent()),
                Style::default().fg(MUTED),
            ),
        ])]
    } else {
        welcome_actions(
            width,
            height.saturating_sub(lines.len() + usize::from(help.is_some())),
        )
    };
    let remaining =
        height.saturating_sub(lines.len() + actions.len() + usize::from(help.is_some()));
    let separated = spacious && remaining >= 4;
    let details_rows = remaining.saturating_sub(2 * usize::from(separated));
    if details_rows >= 2 && width >= 22 {
        if separated {
            lines.push(Line::default());
        }
        lines.extend(welcome_details(app, width, details_rows, separated));
        if separated {
            lines.push(Line::default());
        }
    }
    lines.extend(help);
    lines.extend(actions);
    if !app.setup_required && spacious && lines.len() < height {
        let shortcuts = welcome_shortcuts();
        if shortcuts.width() <= width {
            lines.push(shortcuts);
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn welcome_details(app: &App, width: usize, rows: usize, separated: bool) -> Vec<Line<'static>> {
    let content_width = width.saturating_sub(WELCOME_LABEL_WIDTH);
    let workspace = single_line_path(&app.workspace);
    let mut details = vec![welcome_field(
        ui().welcome_workspace(),
        Line::raw(shorten_middle(&workspace, content_width)),
    )];
    if app.setup_required {
        return details;
    }
    let pane = app.pane();
    let model = pane
        .effective_model_identity()
        .map(|(model, _, _)| model.to_owned())
        .or_else(|| pane.effective_model_label());
    if let Some(model) = model.filter(|_| rows >= 3) {
        details.push(welcome_field(
            ui().welcome_model(),
            Line::styled(
                shorten_middle(&single_line(&model), content_width),
                Style::new().fg(MODEL),
            ),
        ));
    }
    let separate_skills = separated && rows.saturating_sub(details.len()) >= 3;
    if separate_skills {
        details.push(Line::default());
        let mut title = Line::styled("Skills", emphasis(ACCENT));
        if matches!(&app.startup_skills, StartupSkills::Ready(names) if !names.is_empty()) {
            title.push_span(Span::raw("   "));
            title.push_span(Span::styled("/skill:", emphasis(Color::Reset)));
            title.push_span(Span::styled(
                format!(" {}", ui().shell_browse_skill()),
                Style::new().fg(MUTED),
            ));
        }
        details.push(title);
    }
    let slots = rows.saturating_sub(details.len()).min(WELCOME_SKILL_ROWS);
    let names_width = if separate_skills {
        width.saturating_sub(WELCOME_SKILL_INDENT.width())
    } else {
        content_width
    };
    let skills = match &app.startup_skills {
        StartupSkills::Loading if app.available() || app.connecting => ui().label_loading().into(),
        StartupSkills::Loading | StartupSkills::Unavailable => ui().label_unavailable().into(),
        StartupSkills::Ready(names) if names.is_empty() => ui().welcome_no_skills().into(),
        StartupSkills::Ready(names) => names
            .iter()
            .map(|name| single_line(name))
            .collect::<Vec<_>>()
            .join(SEPARATOR),
    };
    let mut skills = wrap(render_literal(&skills, Style::default()), names_width);
    if skills.len() > slots {
        skills.truncate(slots);
        if let Some(last) = skills.last_mut() {
            let suffix = if separate_skills { "" } else { " /skill:" };
            let text = shorten(
                &format!("{} …", last.to_string().trim_end()),
                names_width.saturating_sub(suffix.width()),
            );
            *last = Line::from(vec![
                Span::raw(text),
                Span::styled(suffix, Style::default().fg(MUTED)),
            ]);
        }
    }
    if separate_skills {
        details.extend(skills.into_iter().map(|skill| {
            let mut line = Line::raw(WELCOME_SKILL_INDENT);
            line.extend(skill.spans);
            line
        }));
    } else {
        details.extend(
            skills
                .into_iter()
                .enumerate()
                .map(|(index, value)| welcome_field(if index == 0 { "Skills" } else { "" }, value)),
        );
    }
    details
}

fn welcome_field(label: &str, value: Line<'static>) -> Line<'static> {
    let label = Span::styled(
        format!("{label:<WELCOME_LABEL_WIDTH$}"),
        Style::default().fg(MUTED),
    );
    Line::from(
        std::iter::once(label)
            .chain(value.spans)
            .collect::<Vec<_>>(),
    )
}

pub(super) fn empty_notice(app: &App, width: usize, show_problem: bool) -> Vec<Line<'static>> {
    let (text, color) = if let Some(problem) = app.service_problem() {
        if !show_problem {
            return Vec::new();
        }
        (problem, WARNING)
    } else if app.pane().opening {
        (ui().welcome_opening(), MUTED)
    } else {
        match app.service_status() {
            ServiceStatus::Connecting => (ui().welcome_connecting(), MUTED),
            ServiceStatus::Reconnecting => (ui().welcome_reconnecting(), MUTED),
            ServiceStatus::Restarting => (ui().welcome_restarting(), MUTED),
            ServiceStatus::Connected
            | ServiceStatus::SetupRequired
            | ServiceStatus::Offline
            | ServiceStatus::UpdatesUnavailable => return Vec::new(),
        }
    };
    wrap(render_literal(text, Style::default().fg(color)), width)
}

fn wordmark(mark: bool) -> Line<'static> {
    let mut line = Line::default();
    if mark {
        line.push_span(Span::styled(KUKU_MARK, Style::default().fg(ACCENT)));
        line.push_span("  ");
    }
    line.push_span(Span::styled(BRAND, emphasis(Color::Reset)));
    line
}

fn welcome_actions(width: usize, rows: usize) -> Vec<Line<'static>> {
    if rows == 0 {
        return Vec::new();
    }
    let muted = Style::default().fg(MUTED);
    let action = Style::default().fg(Color::Reset);
    let t = ui();
    let send = format!(
        " {}",
        if width >= 31 {
            t.shell_first()
        } else {
            t.shell_send_short()
        }
    );
    let resume = if width >= 31 {
        format!(" {}", t.shell_resume())
    } else {
        String::new()
    };
    let mut input = Line::from(vec![
        Span::styled(Shortcut::ENTER.label, action),
        Span::styled(send, muted),
    ]);
    let command = Span::styled("/resume", action);
    let caption = Span::styled(resume, muted);
    if input.width() + SEPARATOR.width() + command.width() + caption.width() <= width {
        input.push_span(Span::styled(SEPARATOR, muted));
        input.push_span(command);
        input.push_span(caption);
        vec![input]
    } else if rows <= 1 {
        vec![Line::styled(shorten(ui().welcome_send(), width), muted)]
    } else {
        vec![input, Line::from(vec![command, caption])]
    }
}

fn welcome_shortcuts() -> Line<'static> {
    let muted = Style::new().fg(MUTED);
    let mut line = Line::default();
    for (key, action) in [
        ("/", ui().welcome_actions()),
        (Shortcut::MODEL.label, ui().welcome_model()),
        (Shortcut::CYCLE_THINKING.label, ui().welcome_think()),
        (Shortcut::ACTIONS.label, ui().welcome_help()),
    ] {
        if !line.spans.is_empty() {
            line.push_span(Span::styled(SEPARATOR, muted));
        }
        line.push_span(Span::styled(key, emphasis(Color::Reset)));
        line.push_span(Span::styled(format!(" {action}"), muted));
    }
    line
}

fn append(line: &mut Line<'static>, label: &str, width: usize, style: Style) {
    let available = width.saturating_sub(line.width() + SEPARATOR.width());
    if !label.is_empty() && available > 0 {
        line.push_span(Span::styled(SEPARATOR, Style::default().fg(MUTED)));
        line.push_span(Span::styled(shorten(label, available), style));
    }
}
