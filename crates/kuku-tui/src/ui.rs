use crate::i18n::ui;
use kuku_client::AgentStatus;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Modal};
use crate::editor::{Editor, EditorView};
use crate::keys::Shortcut;
use crate::markup::{render_literal, wrap};
use crate::menu::{ChoiceKind, Picker, PickerKind, Prompt, PromptKind};
use crate::output::OutputViewer;
use crate::selection::{RequestAction, TextSelection};
use crate::text::{shorten, single_line};
use crate::theme::{
    ACCENT, ERROR, MAIN_AGENT, MAX_DRAFT_ROWS, MODEL, MUTED, WARNING, composer_padding, emphasis,
    focused_row, padded_area, panel, panel_padding, session_area, surface,
};

mod activity;
pub(crate) mod background;
mod composer_panel;
mod contextual;
mod delivery;
mod header;
pub(crate) mod help;
mod memory;
mod model_review;
mod questions;
mod rewind_picker;
pub(crate) mod sidebar;
mod transcript_body;
pub(crate) use activity::{ActivityClock, ActivityFrame};

const MAX_BANNER_ROWS: u16 = 5;
const MIN_TRANSCRIPT_ROWS: u16 = 2;
const MIN_ACTIVITY_WIDTH: u16 = 8;
const FOOTER_SPACE_HEIGHT: u16 = 16;
const COMPOSER_SPACE_HEIGHT: u16 = 20;
const COMPOSER_SPACE_WIDTH: usize = 42;

// Build labels and hit regions together. Only fully visible controls can act.
#[derive(Default)]
pub(crate) struct RequestButtons(Vec<(Rect, RequestAction)>);

impl RequestButtons {
    pub(crate) fn push(
        &mut self,
        line: &mut Line<'static>,
        row: usize,
        width: usize,
        label: &'static str,
        action: Option<RequestAction>,
    ) {
        let gap = if line.width() == 0 { "" } else { " · " };
        let x = line.width() + gap.width();
        if x + label.width() > width {
            return;
        }
        if let Some(action) = action {
            self.0.push((
                Rect::new(x as u16, row as u16, label.width() as u16, 1),
                action,
            ));
        }
        line.push_span(Span::styled(gap, Style::new().fg(MUTED)));
        let style = if action.is_some() {
            emphasis(ACCENT)
        } else {
            Style::new().fg(MUTED)
        };
        line.push_span(Span::styled(label, style));
    }

    pub(crate) fn add(&mut self, rect: Rect, action: RequestAction) {
        self.0.push((rect, action));
    }

    fn place(self, selection: &mut TextSelection, area: Rect) {
        for (mut rect, action) in self.0 {
            if rect.right() <= area.width && rect.bottom() <= area.height {
                rect.x += area.x;
                rect.y += area.y;
                selection.request_hits.push((rect, action));
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn render(frame: &mut Frame<'_>, app: &mut App) {
    let activity = ActivityFrame::test_frame(app, None);
    render_at(frame, frame.area(), app, activity);
}

pub(crate) fn render_at(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &mut App,
    activity_frame: ActivityFrame,
) -> bool {
    app.locale().using(|| {
        if app.model_editor.is_some() && app.showing_link() {
            // Cover the setup form, including any sensitive fields and OSC 8 target.
            if let Some(inner) = render_modal(frame, area, area, area.x, app) {
                app.modal_selection
                    .render(frame.buffer_mut(), &[inner], None);
            }
            return false;
        }
        if let Some(editor) = &mut app.model_editor
            && editor.is_first_run()
        {
            // A blank workspace has no useful context behind the first-run dialog.
            editor.render(frame);
            return false;
        }
        let animate = render_workspace(frame, area, app, activity_frame);
        if let Some(editor) = &mut app.model_editor {
            let backdrop = frame.area();
            frame.buffer_mut().set_style(
                backdrop,
                Style::new()
                    .fg(MUTED)
                    .add_modifier(ratatui::style::Modifier::DIM),
            );
            editor.render(frame);
            return false;
        }
        animate
    })
}

fn render_workspace(
    frame: &mut Frame<'_>,
    outer: Rect,
    app: &mut App,
    activity_frame: ActivityFrame,
) -> bool {
    if let Some(Modal::Language(picker)) = &mut app.modal
        && picker.first
    {
        let width = outer.width.saturating_sub(4).min(66);
        let height = outer.height.min(9);
        let area = Rect::new(
            (outer.width - width) / 2,
            (outer.height - height) / 2,
            width,
            height,
        );
        picker.render(frame, area);
        return false;
    }
    if let Some(repair) = &mut app.credential_repair {
        repair.render(frame);
        return false;
    }
    let outer = sidebar::render(frame, outer, app);
    app.text_selection.request_hits.clear();
    app.modal_selection.request_hits.clear();
    app.text_selection.approval_hit = None;
    app.modal_selection.approval_hit = None;
    app.contextual_hits.clear();
    app.recipient_area = Rect::ZERO;
    app.text_selection.turn_hits = [None; 2];
    app.memory_area = Rect::ZERO;
    if outer.is_empty() {
        app.text_selection.clear();
        app.modal_selection.clear();
        app.delivery_area = Rect::ZERO;
        app.delivery_hits.clear();
        app.request_area = Rect::ZERO;
        app.request_hit = None;
        app.permission_choice_areas = [Rect::ZERO; 2];
        app.reading_area = Rect::ZERO;
        app.composer_area = Rect::ZERO;
        return false;
    }
    let area = session_area(outer);
    let width = usize::from(area.width);
    // The footer can use the full pane for configured fields and service controls.
    let footer_area = padded_area(outer);
    let footer_width = usize::from(footer_area.width);
    let footer = app.displayed_statusline().render_rows(
        app,
        footer_width,
        area.height,
        activity_frame.agent_activity(app),
    );
    let focused_hint = contextual::focused_hint(app, footer_width);
    let status_height = focused_hint.as_ref().map_or(footer.len() as u16, |_| 2);
    let status_gap = u16::from(status_height > 0 && area.height >= FOOTER_SPACE_HEIGHT);
    let below_editor = status_height + status_gap;
    let chrome_rows = if area.height > 3 {
        MIN_TRANSCRIPT_ROWS
    } else {
        0
    };
    let padding = composer_padding(area);
    let padding_rows = padding.top + padding.bottom;
    let composer_gap = u16::from(area.height >= 16);
    let space_above_editor = area
        .height
        .saturating_sub(below_editor + chrome_rows + padding_rows + composer_gap + 2);
    let unobstructed = app.modal.is_none() && app.model_editor.is_none();
    let anchored = app.modal.as_ref().is_some_and(Modal::composer_anchored);
    let browsing_edits = app.pane().transcript.browsing_edits();
    let focused = unobstructed && app.composer_focused() && !browsing_edits;
    let composer_edge = if app.is_subagent() {
        MODEL
    } else if focused || anchored {
        ACCENT
    } else {
        MUTED
    };
    let composer = composer_block(area, composer_edge);
    let composer_content = composer.inner(area);
    let content_width = usize::from(composer_content.width);
    // Leave room for the turn number and the short jump action on phones.
    let hint_limit = content_width
        .saturating_sub(15)
        .clamp(Shortcut::LATEST.label.width(), 70)
        .min(content_width);
    let reading = if browsing_edits {
        let hint = if app.pane().transcript.selected_edit().is_some() {
            ui().hint_edit()
        } else {
            ui().history_loading()
        };
        Some(Line::raw(shorten(hint, hint_limit)))
    } else if app.pane().original_message().is_some() {
        None
    } else {
        contextual::reading_line(app, hint_limit)
    };
    let hint_width = reading.as_ref().map_or(0, Line::width);
    let stats_width = content_width.saturating_sub(hint_width + usize::from(hint_width > 0));
    let expanded_request = app.pane().focused_permission_id().is_some();
    let answering = app.question_prompt().is_some();
    let question = questions::panel(
        app,
        width,
        space_above_editor.min(if answering { 16 } else { 3 }),
    );
    let request = delivery::request_lines(
        app,
        width,
        if question.is_some() {
            0
        } else {
            space_above_editor.min(if expanded_request { 12 } else { 3 })
        },
    );
    let request_height = question
        .as_ref()
        .map_or(request.lines.len(), |panel| panel.lines.len()) as u16;
    app.pane_mut().request_detail_page_size = request.detail_page_size;
    let deliveries = delivery::lines(
        app,
        width,
        space_above_editor.saturating_sub(request_height),
    );
    let delivery_height = deliveries.lines.len() as u16;
    let above_editor = composer_gap + request_height + delivery_height;
    let editor_limit = area
        .height
        .saturating_sub(below_editor + chrome_rows + padding_rows + above_editor);
    let heading_rows = u16::from(editor_limit >= 2);
    let heading_gap = u16::from(
        editor_limit >= 3
            && area.height >= COMPOSER_SPACE_HEIGHT
            && content_width >= COMPOSER_SPACE_WIDTH,
    );
    let draft_limit = usize::from(editor_limit - heading_rows - heading_gap).min(MAX_DRAFT_ROWS);
    let draft = (draft_limit > 0).then(|| app.pane_mut().draft.project(content_width, draft_limit));
    let editor_height = padding_rows
        + heading_rows
        + heading_gap
        + draft.as_ref().map_or(0, |view| view.lines.len() as u16);
    let banner_rows = area
        .height
        .saturating_sub(editor_height + above_editor + below_editor + MIN_TRANSCRIPT_ROWS)
        .min(MAX_BANNER_ROWS);
    let draft_hint = if app.pane().original_message().is_some() {
        Some(if app.wait_for_enter_release {
            ui().hint_edit_tab()
        } else {
            ui().hint_edit_send()
        })
    } else if app.pane().draft.is_recalling() {
        Some(if app.wait_for_enter_release {
            ui().hint_recall_tab()
        } else {
            ui().hint_recall()
        })
    } else if app.guarded_draft() {
        Some(ui().hint_arm())
    } else {
        None
    };
    let hint_rows = u16::from(draft_hint.is_some() && banner_rows > 0);
    let (mut banner, waiting_rows) = banner(app, width, usize::from(banner_rows - hint_rows));
    if let Some(hint) = draft_hint.filter(|_| hint_rows > 0) {
        banner.push(Line::raw(shorten(hint, width)));
    }
    let memory_start = banner.len();
    let remaining = usize::from(banner_rows).saturating_sub(memory_start);
    if remaining > 0 {
        memory::append_banner(app, width, remaining, &mut banner);
    }
    let memory_rows = banner.len() - memory_start;
    let [
        transcript,
        banner_area,
        gap,
        request_area,
        delivery_area,
        editor,
        status_gap_area,
        status,
    ] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(banner.len() as u16),
        Constraint::Length(composer_gap),
        Constraint::Length(request_height),
        Constraint::Length(delivery_height),
        Constraint::Length(editor_height),
        Constraint::Length(status_gap),
        Constraint::Length(status_height),
    ])
    .areas(area);
    let status = Rect {
        x: footer_area.x,
        width: footer_area.width,
        ..status
    };
    let dock_area = if gap.height > 0 {
        gap
    } else {
        Rect::new(
            transcript.x,
            transcript.bottom().saturating_sub(1),
            transcript.width,
            u16::from(transcript.height > 1),
        )
    };
    // On short screens the history control occupies a row of the transcript.
    // Reserve that row before projecting so occluded statistics never count as
    // visible. Showing or hiding dock metrics only changes its contents.
    let transcript_view = if gap.height == 0 && reading.is_some() {
        Rect {
            height: transcript.height.saturating_sub(dock_area.height),
            ..transcript
        }
    } else {
        transcript
    };
    app.request_area = request_area;
    let (transcript_body, row_insets, dock) = render_transcript(
        frame,
        transcript_view,
        composer_content,
        app,
        banner_area.height == 0,
        &activity_frame,
        reading
            .as_ref()
            .filter(|_| !browsing_edits)
            .map(|_| stats_width),
    );
    if memory_rows > 0 {
        app.memory_area = Rect::new(
            banner_area.x,
            banner_area.y + memory_start as u16,
            banner_area.width,
            memory_rows as u16,
        );
    }
    if !waiting_rows.is_empty() {
        app.text_selection.approval_hit = app.first_approval(false);
        for row in waiting_rows {
            let area = Rect::new(
                banner_area.x,
                banner_area.y + row as u16,
                banner[row].width() as u16,
                1,
            );
            app.text_selection
                .request_hits
                .push((area, RequestAction::Review));
        }
    }
    frame.render_widget(Paragraph::new(banner), banner_area);
    let dock_inner = Rect::new(
        composer_content.x,
        dock_area.y,
        composer_content.width,
        dock_area.height,
    );
    let [stats_area, reading_area] =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(hint_width as u16)])
            .areas(dock_inner);
    if dock.is_some() || reading.is_some() {
        frame.render_widget(Block::new().style(panel()), dock_area);
    }
    if let Some((line, edge)) = dock
        && line.width() > 0
        && !stats_area.is_empty()
    {
        // Keep the return-to-latest control independent of the end-of-turn jump.
        let hit = Rect::new(dock_area.x, dock_area.y, reading_area.x - dock_area.x, 1);
        app.text_selection.turn_hits[1] = edge.clickable().then_some((hit, edge));
        frame.render_widget(Paragraph::new(line), stats_area);
    }
    if let Some(line) = reading {
        frame.render_widget(Paragraph::new(line), reading_area);
    }
    app.request_hit = if let Some(panel) = question {
        let hit = panel.hit.clone();
        questions::render(frame, request_area, panel, &mut app.modal_selection);
        Some(hit)
    } else {
        frame.render_widget(Paragraph::new(request.lines), request_area);
        request.buttons.place(&mut app.text_selection, request_area);
        app.pane()
            .pending_request_id()
            .filter(|_| !request_area.is_empty())
            .map(|id| (app.selection().target, id.to_owned()))
    };
    frame.render_widget(Paragraph::new(deliveries.lines), delivery_area);
    if let Some((range, control)) = deliveries.action {
        app.contextual_hits.push(crate::contextual::ContextHit {
            area: Rect::new(
                delivery_area.x.saturating_add(range.start),
                delivery_area.y,
                range.end.saturating_sub(range.start),
                1,
            ),
            control,
        });
    }
    app.delivery_area = delivery_area;
    app.delivery_hits = deliveries.hits;
    app.permission_choice_areas =
        request
            .permission_choices
            .map_or([Rect::ZERO; 2], |(row, deny, allow)| {
                [
                    delivery::choice_area(request_area, row, deny),
                    delivery::choice_area(request_area, row, allow),
                ]
            });
    app.reading_area = reading_area;
    let [heading, _heading_gap, inner] = Layout::vertical([
        Constraint::Length(heading_rows),
        Constraint::Length(heading_gap),
        Constraint::Min(0),
    ])
    .areas(composer.inner(editor));
    frame.render_widget(composer, editor);
    app.editor_width = content_width.max(1);
    app.composer_area = inner;
    let activity_visible =
        unobstructed && heading.width >= MIN_ACTIVITY_WIDTH && !heading.is_empty();
    if !heading.is_empty() {
        let state = if activity_visible {
            activity_frame
        } else {
            activity_frame.still()
        };
        let run_control = app.run_control().filter(|control| {
            app.service_status() == crate::app::ServiceStatus::Connected
                && (matches!(control, crate::contextual::ContextControl::Interrupt { .. })
                    || delivery_height == 0
                        && matches!(
                            control,
                            crate::contextual::ContextControl::ReviewBlocked { .. }
                        ))
        });
        let (area, control) = if let Some(control) = run_control.filter(|_| heading.width >= 48) {
            let chip_width = u16::try_from(contextual::label(app, &control).width())
                .unwrap_or(u16::MAX)
                .min(heading.width);
            let gap = u16::from(chip_width < heading.width);
            let left = Rect {
                width: heading.width.saturating_sub(chip_width + gap),
                ..heading
            };
            let chip = Rect::new(
                heading.x + left.width + gap,
                heading.y,
                chip_width,
                heading.height,
            );
            (left, Some((control, chip)))
        } else {
            (heading, None)
        };
        let (line, recipient) = activity::render_heading(
            app,
            usize::from(area.width),
            state,
            control.is_some(),
            delivery_height > 0,
        );
        frame.render_widget(Paragraph::new(line), area);
        if let Some(range) = recipient.filter(|_| {
            unobstructed
                || matches!(&app.modal, Some(Modal::Picker(p)) if p.kind == PickerKind::Agents)
        }) {
            app.recipient_area =
                Rect::new(area.x + range.start as u16, area.y, range.len() as u16, 1);
        }
        if let Some((control, chip)) = control {
            contextual::render_chip(frame, app, &control, chip);
        }
    }
    if let Some(draft) = draft {
        let pane = app.pane();
        let placeholder =
            (unobstructed && !browsing_edits && pane.draft.text().is_empty()).then(|| {
                if app.setup_required {
                    return shorten(ui().hint_setup(), content_width);
                }
                let paused = pane.snapshot.as_ref().is_some_and(|snapshot| {
                    snapshot.agent.resume_blocked
                        || snapshot.agent.job_needing_review().is_some()
                        || snapshot.cleaning_up
                });
                let send = match (paused, pane.value_attachments.is_empty()) {
                    (true, true) => ui().hint_queue(),
                    (true, false) => ui().hint_queue_values(),
                    (false, true) if app.can_continue() => ui().hint_continue(),
                    (false, true) => ui().hint_send(),
                    (false, false) => ui().hint_send_values(),
                };
                shorten(
                    &ui().shell_compose(send, Shortcut::ACTIONS.label),
                    content_width,
                )
            });
        render_editor_view(frame, inner, draft, focused, placeholder.as_deref());
    }
    if let Some(lines) = focused_hint {
        if matches!(
            app.pane().contextual_focus.cursor,
            Some(crate::contextual::ContextControl::CacheWarning { .. })
        ) && app.pane().contextual_focus.active
            && let Some(action) = lines.get(1)
        {
            contextual::cache_warning_hit(app, status, 1, 0, action.width());
        }
        frame.render_widget(Paragraph::new(lines), status);
    } else {
        let mut service_row = None;
        for (i, row) in footer
            .into_iter()
            .take(usize::from(status.height))
            .enumerate()
        {
            if row.connection {
                service_row = Some((i, row.line.width() as u16));
            }
            if let Some((x, len)) = row.cache {
                contextual::cache_warning_hit(app, status, i, x, len);
            }
            frame.render_widget(
                row.line,
                Rect::new(status.x, status.y + i as u16, status.width, 1),
            );
        }
        if let Some((row, used_width)) = service_row {
            let start = used_width.saturating_add(2).min(status.width);
            contextual::render_service(
                frame,
                app,
                Rect::new(
                    status.x.saturating_add(start),
                    status
                        .y
                        .saturating_add(u16::try_from(row).unwrap_or(u16::MAX)),
                    status.width.saturating_sub(start),
                    1,
                ),
            );
        }
    }
    let main_areas = [
        Rect {
            height: transcript_body.y - transcript.y,
            ..transcript
        },
        transcript_body,
        banner_area,
        request_area,
        delivery_area,
        dock_area,
        heading,
        inner,
        status,
    ];
    if anchored || app.modal.is_none() {
        app.text_selection.render(
            frame.buffer_mut(),
            &main_areas,
            Some((transcript_body, row_insets)),
        );
    }
    let modal_area = if answering {
        Some(request_area)
    } else {
        render_modal(frame, outer, editor, composer_content.x, app)
    };
    if let Some(area) = modal_area {
        app.modal_selection
            .render(frame.buffer_mut(), &[area, app.recipient_area], None);
    }
    composer_panel::render_alias_hint(frame, status_gap_area, editor, composer_content.x, app);
    activity_visible
}

fn render_transcript(
    frame: &mut Frame<'_>,
    area: Rect,
    composer_content: Rect,
    app: &mut App,
    show_service_problem: bool,
    activity: &ActivityFrame,
    dock_width: Option<usize>,
) -> (
    Rect,
    Vec<crate::selection::TextInsets>,
    Option<(Line<'static>, crate::transcript::TurnEdge)>,
) {
    if area.is_empty() {
        app.text_selection.set_messages_area(None);
        app.transcript_area = (usize::from(area.width).max(1), 1);
        return (area, Vec::new(), None);
    }
    let [_, header, turn_row, body] = Layout::vertical([
        Constraint::Length(u16::from(area.height >= 12)),
        Constraint::Length(header::session_rows(app, area.height)),
        Constraint::Length(u16::from(
            area.height >= 8 || (dock_width.is_some() && area.height >= 4),
        )),
        Constraint::Min(0),
    ])
    .areas(area);
    let (width, height) = (usize::from(body.width), usize::from(body.height));
    app.transcript_area = (width.max(1), height.max(1));
    let question = if !app.request_area.is_empty()
        && let Some(Modal::Prompt(p)) = &app.modal
        && let PromptKind::Question { request, .. } = &p.kind
    {
        Some(request.as_ref())
    } else {
        None
    };
    let transcript = &mut app
        .panes
        .get_mut(&app.active)
        .expect("active pane")
        .transcript;
    let agents = &app.related_agents;
    transcript.sync_agent_activity(
        agents.revision(),
        agents
            .iter()
            .map(|agent| (agent.address, agent.status, agent.preview)),
    );
    let mut view = transcript.project_with_panel(width, height, question);
    let dock = dock_width.zip(view.edges[1]).map(|(width, edge)| {
        (
            transcript.turn_label(
                edge,
                width,
                !view.visible_turn_summaries.contains(&edge.turn),
            ),
            edge,
        )
    });
    if let Some(row) = view.thinking_row {
        view.lines[row] = if app.pane().activity() == crate::app::Activity::Thinking {
            let card = crate::theme::CardFrame::timeline(width);
            card.line(activity.thinking_line(card.content_width()))
        } else {
            crate::theme::CardFrame::timeline(width).line(Line::default())
        };
    }
    if view.following
        && app.pane().activity().executing()
        && let Some(last) = view.turn_rows.last_mut()
        && last.end + 1 >= view.lines.len()
    {
        last.end = height;
    }
    if view.lines.is_empty() && !app.pane().exists {
        app.text_selection.set_messages_area(None);
        let welcome = Rect::new(
            composer_content.x,
            area.y,
            composer_content.width,
            area.height,
        );
        header::render_welcome(frame, welcome, app, show_service_problem);
        return (area, Vec::new(), dock);
    }
    if view.lines.is_empty() && height > 0 {
        view.lines = header::empty_notice(app, width, show_service_problem);
    }
    let header = sidebar::opener(frame, app, header);
    if dock_width.is_some()
        && let Some(edge) = view.edges[0]
        && !turn_row.is_empty()
        && composer_content.width > 0
    {
        let line =
            app.pane()
                .transcript
                .turn_label(edge, usize::from(composer_content.width), false);
        let inner = Rect::new(composer_content.x, turn_row.y, composer_content.width, 1);
        app.text_selection.turn_hits[0] = edge.clickable().then_some((turn_row, edge));
        frame.render_widget(Block::new().style(panel()), turn_row);
        frame.render_widget(Paragraph::new(line), inner);
    }
    let messages_area = header::render_session(
        frame,
        header,
        app,
        view.following,
        view.tool_hint.as_deref(),
    );
    app.text_selection.set_messages_area(messages_area);
    transcript_body::render(frame, body, view.lines, view.turn_rows);
    (body, view.row_insets, dock)
}

fn banner(app: &App, width: usize, height: usize) -> (Vec<Line<'static>>, std::ops::Range<usize>) {
    if height == 0 {
        return (Vec::new(), 0..0);
    }
    let pane = app.pane();
    let mut lines = Vec::new();
    let images = pane.attached_images().count();
    if images > 0 {
        let label = if images == 1 {
            ui().image_single().to_owned()
        } else {
            ui().shell_images(images)
        };
        let transparency = if pane.has_transparent_images() {
            &format!(" · {}", ui().shell_png())[..]
        } else {
            ""
        };
        lines.push(Line::styled(
            shorten(&ui().shell_attach(label, transparency), width),
            Style::new().fg(ACCENT),
        ));
    }
    if let Some(activity) = pane.image_activity() {
        lines.push(Line::styled(
            shorten(activity, width),
            Style::new().fg(MUTED),
        ));
    }
    let stopped_retry = pane
        .retry_metadata()
        .is_some_and(|retry| crate::retry_notice::decision(retry) == Some(false));
    if let Some(retry) = pane.retry_metadata() {
        let color = match crate::retry_notice::decision(retry) {
            Some(false) => ERROR,
            Some(true) | None => WARNING,
        };
        if stopped_retry {
            let notice = if let Some(snapshot) = pane
                .snapshot
                .as_ref()
                .filter(|snapshot| snapshot.agent.status == AgentStatus::Interrupted)
            {
                let action = if app.can_continue() {
                    format!(" · {}", ui().hint_continue())
                } else {
                    String::new()
                };
                let reason = snapshot
                    .agent
                    .last_error
                    .as_deref()
                    .filter(|error| !error.trim().is_empty())
                    .map(single_line)
                    .unwrap_or_else(|| crate::retry_notice::detail(retry));
                if app.has_queued_input() {
                    // The delivery panel owns the state and next action.
                    reason
                } else {
                    ui().shell_paused_why(action, reason)
                }
            } else {
                ui().retry_halted().into()
            };
            lines.push(Line::styled(shorten(&notice, width), emphasis(color)));
        } else {
            lines.push(Line::styled(
                crate::text::shorten_middle(
                    &crate::retry_notice::banner(
                        retry,
                        time::OffsetDateTime::now_utc(),
                        app.composer_focused(),
                    ),
                    width,
                ),
                emphasis(color),
            ));
            let detail_rows = height.saturating_sub(lines.len()).min(2);
            if detail_rows > 0 {
                lines.extend(crate::markup::wrap_bounded(
                    vec![Line::styled(
                        crate::retry_notice::detail(retry),
                        emphasis(color),
                    )],
                    width,
                    detail_rows,
                ));
            }
        }
    }
    let waiting_start = lines.len();
    lines.extend(waiting(app, width));
    let waiting_rows = waiting_start..lines.len().min(height);
    if !pane.value_attachments.is_empty() {
        let names: Vec<_> = pane
            .value_attachments
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        lines.push(Line::styled(
            shorten(&ui().shell_values(names.join(", ")), width),
            Style::new().fg(ACCENT),
        ));
    }
    if let Some(problem) = app.service_problem() {
        lines.extend(
            problem
                .lines()
                .take(2)
                .map(|line| Line::styled(shorten(&single_line(line), width), emphasis(WARNING))),
        );
    }
    if let Some(problem) = pane.model_problem.as_ref() {
        lines.push(Line::styled(
            shorten(&ui().shell_config(single_line(problem)), width),
            emphasis(WARNING),
        ));
    } else if let Some(next) = pane.next_model_label(width) {
        lines.push(Line::styled(
            shorten(&next, width),
            Style::default().fg(ACCENT),
        ));
    }
    if !stopped_retry {
        if let Some(snapshot) = &pane.snapshot {
            if let Some(error) = &snapshot.agent.last_error
                && !snapshot.agent.resume_blocked
            {
                let recovery = if snapshot.agent.status == AgentStatus::Interrupted {
                    ui().shell_interrupted(single_line(error))
                } else {
                    ui().shell_exec_error(single_line(error))
                };
                lines.push(Line::styled(
                    shorten(&recovery, width),
                    Style::default().fg(ERROR),
                ));
            }
        }
    }
    if let Some(notice) = app.notice.as_ref().filter(|notice| !notice.transient()) {
        let color = if notice.error { ERROR } else { ACCENT };
        lines.push(Line::styled(
            shorten(&single_line(&notice.text), width),
            Style::default().fg(color),
        ));
    }
    lines.truncate(height);
    (lines, waiting_rows)
}

fn waiting(app: &App, width: usize) -> Vec<Line<'static>> {
    if !app.approvals().is_empty() && app.available() {
        let count = app.approvals().len();
        return vec![Line::styled(
            shorten(&ui().shell_approve(count, contextual::tab_hint(app)), width),
            emphasis(WARNING),
        )];
    }
    let (action, request) = if let Some(permission) = app.pane().permission() {
        (ui().approval_review(), &permission.summary)
    } else {
        return Vec::new();
    };
    let agent = single_line(&app.active.agent);
    let compact = if app.available() {
        format!("{} {action}", contextual::tab_hint(app))
    } else {
        ui().approval_last().into()
    };
    let title = if app.available() {
        ui().shell_wait_agent(agent, compact.as_str())
    } else {
        format!("{compact} · {agent}")
    };
    let title = if title.width() <= width {
        &title
    } else {
        &compact
    };
    let style = emphasis(WARNING);
    let mut lines = vec![Line::styled(shorten(title, width), style)];
    lines.extend(
        wrap(render_literal(request, style), width)
            .into_iter()
            .take(1),
    );
    lines
}

// Place short decisions and lists immediately above the draft. Only history,
// extensive help and full output need an independent reading surface.
fn render_modal(
    frame: &mut Frame<'_>,
    outer: Rect,
    editor: Rect,
    text_x: u16,
    app: &mut App,
) -> Option<Rect> {
    let t = ui();
    let modal = app.modal.as_mut()?;
    let rows = match modal {
        Modal::Help(guide) => return Some(guide.render(frame, outer)),
        Modal::Output(viewer) => return Some(render_output(frame, padded_area(outer), viewer)),
        Modal::Jobs => return Some(background::preview(frame, outer, editor, text_x, app)),
        Modal::Language(_) | Modal::ExitConfirmation | Modal::SendRouteConfirmation(_) => {
            return composer_panel::render(frame, editor, text_x, app);
        }
        Modal::Picker(p) if p.kind.compact_list() => {
            return composer_panel::render(frame, editor, text_x, app);
        }
        Modal::Picker(p) if matches!(p.kind, PickerKind::Link { .. }) => outer.height.min(15),
        Modal::Picker(p) if matches!(p.kind, PickerKind::Server) => editor.y.min(20),
        Modal::Picker(p) if matches!(p.kind, PickerKind::HistoryJump) => rewind_picker::height(p),
        Modal::Picker(p)
            if matches!(p.kind, PickerKind::ModelDefault | PickerKind::RemovalReview) =>
        {
            editor.y.min(24)
        }
        Modal::Picker(p) if p.kind == PickerKind::Messages => {
            let count = p.choice_count().min(usize::from(editor.y)) as u16;
            count
                .saturating_add(5)
                .clamp(8, editor.y.saturating_mul(3).saturating_div(4).max(8))
        }
        Modal::Picker(p) => {
            let list = (p.choice_count().min(usize::from(editor.y)) as u16).saturating_mul(2);
            let header = (p.header.lines().count().min(6)) as u16;
            list.saturating_add(header + 7)
                .clamp(9, editor.y.saturating_mul(3).saturating_div(4).max(15))
        }
        Modal::Prompt(p) => {
            if matches!(
                p.kind,
                PromptKind::QueuedInput { .. } | PromptKind::SavePaste
            ) {
                editor.y.min(25)
            } else {
                12
            }
        }
        Modal::Approvals(_) => 17,
        Modal::Permissions(_) => 8,
        Modal::Notifications(_) => 9,
        Modal::StatusLineEditor(_) => 20,
        Modal::Memory(panel) => match panel.view {
            crate::interaction::memory::View::Browse => editor.y.clamp(16, 30),
            crate::interaction::memory::View::Document => editor.y,
            crate::interaction::memory::View::Mode(_) => 13,
            crate::interaction::memory::View::Edit { .. } => 10,
            crate::interaction::memory::View::Confirm(_) => 17,
        },
    };
    let area = if modal.composer_anchored() {
        let h = rows.min(editor.y);
        Rect::new(editor.x, editor.y - h, editor.width, h)
    } else {
        reading_area(outer, rewind_picker::WIDTH, rows)
    };
    let anchored = modal.composer_anchored();
    let panel = |frame: &mut Frame<'_>, title: &str| {
        if anchored {
            let inner =
                composer_panel::render_panel(frame, area, text_x, area.width, area.height >= 9);
            panel_heading(frame, inner, title)
        } else {
            reading_panel(frame, area, title)
        }
    };
    if let Some(Modal::Approvals(editor)) = &app.modal {
        let inner = panel(frame, t.approval_tool());
        let buttons = editor.render(frame, inner, app.approvals(), app.permission_mode);
        app.modal_selection.approval_hit = Some(editor.request_hit(app));
        buttons.place(&mut app.modal_selection, inner);
        return Some(inner);
    }
    Some(match app.modal.as_mut()? {
        Modal::Picker(picker) => {
            let inner = panel(frame, picker.kind.title());
            let (width, page, header) = render_picker(frame, inner, picker);
            app.modal_editor_width = width;
            app.modal_page = page;
            app.modal_info_rows = header;
            inner
        }
        Modal::Prompt(prompt) => {
            if matches!(prompt.kind, PromptKind::HistoryJump(_)) {
                let (inner, page) = rewind_picker::render_history_jump(
                    frame,
                    outer,
                    prompt,
                    app.wait_for_enter_release,
                );
                app.modal_info_rows = page;
                return Some(inner);
            }
            let inner = panel(frame, &prompt.title);
            let (width, header) = render_prompt(frame, inner, prompt);
            app.modal_editor_width = width;
            app.modal_info_rows = header;
            inner
        }
        Modal::StatusLineEditor(editor) => {
            let inner = panel(frame, t.menu_statusline());
            editor.render(frame, inner);
            inner
        }
        Modal::Memory(memory) => {
            let title = if memory.changed
                && matches!(memory.view, crate::interaction::memory::View::Browse)
            {
                t.memory_latest()
            } else {
                t.menu_memory()
            };
            let inner = panel(frame, title);
            app.modal_editor_width = usize::from(inner.width);
            memory::render(frame, inner, memory);
            inner
        }
        Modal::Notifications(editor) => {
            let inner = panel(frame, t.menu_notifications());
            editor.render(frame, inner);
            inner
        }
        Modal::Permissions(editor) => {
            let inner = panel(frame, t.menu_permissions());
            editor.render(frame, inner, app.permission_mode);
            inner
        }
        _ => unreachable!("handled before laying out the panel"),
    })
}

fn render_picker(frame: &mut Frame<'_>, inner: Rect, picker: &mut Picker) -> (usize, usize, usize) {
    if picker.kind == PickerKind::HistoryJump {
        return rewind_picker::render(frame, inner, picker);
    }
    if picker.kind == PickerKind::RemovalReview && !picker.loading {
        return model_review::render(frame, inner, picker);
    }
    if matches!(picker.kind, PickerKind::ModelDefault)
        && !picker.loading
        && picker.problem.is_none()
    {
        return model_review::render(frame, inner, picker);
    }
    let width = usize::from(inner.width);
    let search_rows = u16::from(picker.kind.searchable() && inner.height >= 3);
    let search_gap = u16::from(search_rows > 0 && inner.height >= 10);
    let header = if picker.header.is_empty() {
        Vec::new()
    } else {
        wrap(
            render_literal(&picker.header, Style::default().fg(MUTED)),
            width,
        )
    };
    let controls = if matches!(picker.kind, PickerKind::Link { .. }) {
        2
    } else {
        3
    };
    let spare = usize::from(inner.height.saturating_sub(search_rows + controls));
    let header_count = if picker.kind.scrollable_header() {
        spare
    } else {
        spare / 2
    };
    let header_rows = header.len().min(header_count);
    let has_more_header = header.len() > header_rows;
    picker.header_top = picker
        .header_top
        .min(header.len().saturating_sub(header_rows));
    let [information, search, _gap, list, footer] = Layout::vertical([
        Constraint::Length(header_rows as u16),
        Constraint::Length(search_rows),
        Constraint::Length(search_gap),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(inner);
    frame.render_widget(
        Paragraph::new(
            header
                .into_iter()
                .skip(picker.header_top)
                .take(header_rows)
                .collect::<Vec<_>>(),
        ),
        information,
    );
    let marker_width = u16::from(search_rows > 0 && search.width >= 8) * 2;
    let [marker, field] =
        Layout::horizontal([Constraint::Length(marker_width), Constraint::Min(0)]).areas(search);
    if search_rows > 0 {
        frame.render_widget(Paragraph::new(Span::styled("/ ", emphasis(ACCENT))), marker);
        render_editor(frame, field, &mut picker.query, true, ui().hint_search());
    }
    let options = picker.visible_choices();
    let cell_height = if list.height >= 6
        && !matches!(picker.kind, PickerKind::AgentSetup(_))
        && picker.kind != PickerKind::Messages
    {
        2
    } else {
        1
    };
    let count = usize::from(list.height / cell_height).max(1);
    let first = picker
        .selected
        .saturating_sub(count - 1)
        .min(options.len().saturating_sub(count));
    let last = (first + count).min(options.len());
    let mut lines = Vec::new();
    for (index, choice) in options.iter().enumerate().skip(first).take(count) {
        let section = matches!(&choice.kind, ChoiceKind::RewindSection);
        let active = index == picker.selected && !section;
        let style = if active {
            focused_row()
        } else if section {
            emphasis(MUTED)
        } else {
            Style::new().fg(crate::theme::SURFACE_TEXT)
        };
        if picker.kind == PickerKind::Messages && width >= 38 && !section {
            lines.push(message_row(choice, width, active, style));
            continue;
        }
        let prefix = if active { "› " } else { "  " };
        let label = single_line(&choice.label);
        let detail = single_line(&choice.detail);
        let label = if cell_height == 1 && !detail.is_empty() {
            format!("{label} · {detail}")
        } else {
            label
        };
        lines.push(picker_label_line(
            prefix,
            &label,
            &choice.kind,
            width,
            active,
            style,
        ));
        if cell_height == 2 {
            lines.push(picker_line(
                &format!("  {detail}"),
                width,
                active,
                if active { style } else { style.fg(MUTED) },
            ));
        }
    }
    if options.is_empty() {
        lines.push(Line::styled(
            if picker.loading {
                ui().label_loading()
            } else {
                ui().label_no_matches()
            },
            Style::default().fg(MUTED),
        ));
    }
    frame.render_widget(Paragraph::new(lines), list);
    picker.set_rows(list, first..last, cell_height);
    let footer_text = if let Some(error) = &picker.problem {
        Line::styled(
            shorten(&single_line(error), width),
            Style::default().fg(ERROR),
        )
    } else if let Some(help) = match picker.kind {
        PickerKind::RemovalScope => Some(ui().models_actions()),
        PickerKind::InputHistory => Some(ui().hint_load()),
        PickerKind::Messages => Some(ui().hint_message()),
        PickerKind::MessageActions => Some(ui().hint_action()),
        PickerKind::AgentSetup(_) => Some(ui().hint_pick()),
        PickerKind::Tools if picker.previous.is_some() => Some(ui().hint_open()),

        _ => None,
    } {
        Line::styled(shorten(help, width), Style::new().fg(MUTED))
    } else if has_more_header && matches!(picker.kind, PickerKind::Link { .. }) {
        let confirm = ui().shell_confirm_keys(Shortcut::ENTER.label, Shortcut::ESCAPE.label);
        let help = format!(
            "{}/{} · {confirm}",
            Shortcut::PAGE_UP.label,
            Shortcut::PAGE_DOWN.label
        );
        Line::styled(shorten(&help, width), Style::new().fg(MUTED))
    } else if width < 32 {
        Line::styled(shorten(ui().hint_short(), width), Style::new().fg(MUTED))
    } else {
        let select = ui().shell_select_keys(Shortcut::UP.label, Shortcut::DOWN.label);
        let confirm = ui().shell_confirm_keys(Shortcut::ENTER.label, Shortcut::ESCAPE.label);
        let help = if picker.kind.completes_text() {
            ui().shell_complete(select, Shortcut::TAB.label, confirm)
        } else if picker.kind.scrollable_header() {
            ui().shell_details(
                Shortcut::PAGE_UP.label,
                Shortcut::PAGE_DOWN.label,
                select,
                confirm,
            )
        } else {
            format!("{select} · {confirm}")
        };
        Line::styled(shorten(&help, width), Style::default().fg(MUTED))
    };
    frame.render_widget(Paragraph::new(footer_text), footer);
    (usize::from(field.width).max(1), count, header_rows)
}

fn message_row(
    choice: &crate::menu::Choice,
    width: usize,
    active: bool,
    style: Style,
) -> Line<'static> {
    use crate::transcript::MessageKind;
    let prefix = if active { "› " } else { "  " };
    // Leave enough room for a tool or Agent and its turn on a 72-column terminal.
    let column = (width * 2 / 5).clamp(15, 32);
    let label = shorten(&single_line(&choice.label), column);
    let color = match &choice.kind {
        ChoiceKind::MessageEntry(entry) => match entry.kind {
            MessageKind::User => crate::theme::USER,
            MessageKind::Assistant => crate::theme::ASSISTANT,
            MessageKind::Agent => MODEL,
            MessageKind::Tool => crate::theme::READ,
        },
        ChoiceKind::OpenHistoryBranches => ACCENT,
        _ => MUTED,
    };
    let detail = shorten(
        &single_line(&choice.detail),
        width.saturating_sub(column + 4),
    );
    let mut line = Line::from(vec![
        Span::styled(
            format!("{prefix}{label}"),
            if active {
                emphasis(crate::theme::SURFACE_TEXT)
            } else {
                Style::new().fg(color)
            },
        ),
        Span::raw(" ".repeat(column + 2 - label.width())),
        Span::styled(
            detail,
            Style::new().fg(if active {
                crate::theme::SURFACE_TEXT
            } else {
                MUTED
            }),
        ),
    ])
    .style(style);
    if active {
        line.push_span(" ".repeat(width.saturating_sub(line.width())));
    }
    line
}

fn picker_line(text: &str, width: usize, selected: bool, style: Style) -> Line<'static> {
    let mut text = shorten(text, width);
    if selected {
        text.push_str(&" ".repeat(width - text.width()));
    }
    Line::styled(text, style)
}

fn picker_label_line(
    prefix: &str,
    label: &str,
    kind: &ChoiceKind,
    width: usize,
    selected: bool,
    style: Style,
) -> Line<'static> {
    let ChoiceKind::Agent { target, title } = kind else {
        return picker_line(&format!("{prefix}{label}"), width, selected, style);
    };
    let available = width.saturating_sub(prefix.width());
    let identity = header::agent_identity(
        title.as_deref(),
        &target.agent,
        if available >= 36 {
            available - 12
        } else {
            available
        },
    );
    let identity_style = if target.agent == crate::app::DEFAULT_AGENT {
        style.patch(emphasis(MAIN_AGENT))
    } else {
        style
    };
    let remaining = available.saturating_sub(identity.width());
    let mut line = Line::from(vec![
        Span::styled(shorten(prefix, width), style),
        Span::styled(identity, identity_style),
    ]);
    if remaining > 3 {
        line.push_span(Span::styled(
            shorten(&format!(" · {label}"), remaining),
            style,
        ));
    }
    if selected {
        line.push_span(Span::styled(
            " ".repeat(width.saturating_sub(line.width())),
            style,
        ));
    }
    line
}

fn render_prompt(frame: &mut Frame<'_>, inner: Rect, prompt: &mut Prompt) -> (usize, usize) {
    let width = usize::from(inner.width);
    let instructions = wrap(
        render_literal(&prompt.instructions, Style::default().fg(MUTED)),
        width,
    );
    let withdraw = matches!(&prompt.kind, PromptKind::WithdrawAgentInput { .. });
    let header_rows = instructions.len().min(if withdraw {
        usize::from(inner.height.saturating_sub(1))
    } else {
        usize::from(inner.height.saturating_sub(3)) / 2
    });
    prompt.instructions_top = prompt
        .instructions_top
        .min(instructions.len().saturating_sub(header_rows));
    let [info, editor, help] = Layout::vertical([
        Constraint::Length(header_rows as u16),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .areas(inner);
    frame.render_widget(
        Paragraph::new(
            instructions
                .into_iter()
                .skip(prompt.instructions_top)
                .take(header_rows)
                .collect::<Vec<_>>(),
        ),
        info,
    );
    let hint = if withdraw {
        ui().shell_withdraw(Shortcut::ENTER.label, Shortcut::ESCAPE.label)
    } else {
        render_editor(frame, editor, &mut prompt.editor, true, ui().hint_type());
        ui().shell_prompt_keys(
            Shortcut::ENTER.label,
            Shortcut::CLEAR.label,
            Shortcut::PAGE_UP.label,
            Shortcut::PAGE_DOWN.label,
            Shortcut::ESCAPE.label,
        )
    };
    frame.render_widget(
        Paragraph::new(Line::styled(hint, Style::default().fg(MUTED))),
        help,
    );
    (usize::from(editor.width).max(1), header_rows)
}

fn render_output(frame: &mut Frame<'_>, area: Rect, viewer: &mut OutputViewer) -> Rect {
    let title = if viewer.tool.name.is_empty() {
        ui().menu_details()
    } else {
        &viewer.tool.name
    };
    let inner = reading_panel(frame, area, title);
    let [body, footer] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(inner);
    let lines = viewer.render_lines(usize::from(body.width), usize::from(body.height));
    frame.render_widget(Paragraph::new(lines), body);
    frame.render_widget(Paragraph::new(viewer.footer()), footer);
    body
}

fn render_editor(
    frame: &mut Frame<'_>,
    area: Rect,
    editor: &mut Editor,
    focused: bool,
    placeholder: &str,
) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    let view = editor.project(width, height);
    let placeholder = editor.text().is_empty().then_some(placeholder);
    render_editor_view(frame, area, view, focused, placeholder);
}

fn composer_block(area: Rect, edge: ratatui::style::Color) -> Block<'static> {
    let mut composer = Block::new().style(surface());
    if area.width >= 4 {
        composer = composer
            .borders(Borders::LEFT)
            .border_style(Style::new().fg(edge))
            .padding(composer_padding(area));
    }
    composer
}

fn render_editor_view(
    frame: &mut Frame<'_>,
    area: Rect,
    view: EditorView,
    focused: bool,
    placeholder: Option<&str>,
) {
    if let Some(placeholder) = placeholder {
        let label = shorten(placeholder, usize::from(area.width));
        frame.render_widget(
            Paragraph::new(Line::styled(label, Style::default().fg(MUTED))),
            area,
        );
    } else {
        frame.render_widget(
            Paragraph::new(view.lines.into_iter().map(Line::raw).collect::<Vec<_>>()),
            area,
        );
        for (row, columns) in view.atoms {
            frame.buffer_mut().set_style(
                Rect::new(
                    area.x + columns.start as u16,
                    area.y + row as u16,
                    columns.len() as u16,
                    1,
                ),
                emphasis(ACCENT),
            );
        }
    }
    if focused {
        frame.set_cursor_position((area.x + view.cursor.0 as u16, area.y + view.cursor.1 as u16));
    }
}

fn reading_panel(frame: &mut Frame<'_>, area: Rect, title: &str) -> Rect {
    frame.render_widget(Clear, area);
    let block = Block::new().style(panel()).padding(panel_padding(area));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    panel_heading(frame, inner, title)
}

fn panel_heading(frame: &mut Frame<'_>, inner: Rect, title: &str) -> Rect {
    if inner.height < 3 {
        return inner;
    }
    let gap = u16::from(inner.height >= 10);
    let [title_area, _gap, content] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(gap),
        Constraint::Min(0),
    ])
    .areas(inner);
    let title = shorten(&single_line(title), usize::from(title_area.width));
    frame.render_widget(
        Paragraph::new(Span::styled(title, emphasis(ACCENT))),
        title_area,
    );
    content
}

fn reading_area(area: Rect, limit_width: u16, limit_height: u16) -> Rect {
    let horizontal = u16::from(area.width > 24) * 2;
    let vertical = u16::from(area.height > 10) * 2;
    let width = limit_width.min(area.width.saturating_sub(horizontal));
    let height = limit_height.min(area.height.saturating_sub(vertical));
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    )
}

#[cfg(test)]
mod tests;
