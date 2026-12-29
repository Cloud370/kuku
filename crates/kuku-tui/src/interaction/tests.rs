use std::path::PathBuf;

use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use kuku_client::{
    Acknowledgement, Action, HistoryEntry, HistoryKind, Input, InputStatus, InputTiming,
    JobSnapshot, JobStatus, NamedValue, NamedValueKind, NamedValueSource, OutputReference, Receipt,
    Timing,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use serde_json::json;

use crate::app::{App, KeyboardFocus, Modal};
use crate::jobs::{
    Job, Update,
    background::{Preview, Request, Response},
};
use crate::menu::{Choice, ChoiceKind, MessageAction, PickerKind, PromptKind};
use crate::transcript::MessageId;

pub(super) fn connected_app() -> App {
    let workspace = PathBuf::from("/workspace");
    let mut app = App::new(workspace.clone(), None);
    app.sidebar.show = Some(false); // Exercise the conversation at the requested width.
    app.update(Update::Connected {
        endpoint: "http://127.0.0.1:6789".into(),
        workspace,
    });
    app.complete_test_permissions();
    app.effects.clear();
    app
}

pub(super) fn press(app: &mut App, code: KeyCode) {
    app.key(KeyEvent::new(code, KeyModifiers::NONE));
}

pub(super) fn command_from_help(app: &mut App, name: &str) {
    app.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    press(app, KeyCode::Char('/'));
    app.paste(name);
    press(app, KeyCode::Enter);
}

fn finish_rewind_source(app: &mut App, event_id: u64, text: &str) {
    let (selection, ticket) = app
        .effects
        .iter()
        .rev()
        .find_map(|job| match job {
            Job::RewindSource(selection, ticket, id) if *id == event_id => {
                Some((selection.clone(), *ticket))
            }
            _ => None,
        })
        .expect("selected message source is requested");
    app.update(Update::RewindSource(
        selection,
        ticket,
        event_id,
        Ok(kuku_client::MessageDraft {
            text: text.into(),
            images: vec![],
        }),
    ));
}

pub(super) fn insert_message(
    app: &mut App,
    id: u64,
    kind: HistoryKind,
    text: &str,
    details: serde_json::Map<String, serde_json::Value>,
) {
    let agent = app.active.agent.clone();
    app.pane_mut().transcript.apply(
        HistoryEntry {
            id,
            agent,
            turn: Some(3),
            kind,
            text: Some(text.to_owned()),
            source: (kind == HistoryKind::User).then_some(kuku_client::InputSource::User),
            turn_summary: None,
            details,
        },
        None,
    );
}

pub(super) fn open_message_actions(app: &mut App, id: MessageId) {
    app.open_messages_picker();
    let Some(Modal::Picker(picker)) = &mut app.modal else {
        panic!("message picker expected")
    };
    let selected = picker
        .visible_choices()
        .iter()
        .position(
            |choice| matches!(&choice.kind, ChoiceKind::MessageEntry(message) if message.id == id),
        )
        .expect("message entry is available");
    picker.selected = selected;
    press(app, KeyCode::Enter);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker))
        if matches!(picker.kind, PickerKind::MessageActions)));
}

pub(super) fn choose_message_action(app: &mut App, action: MessageAction) {
    let Some(Modal::Picker(picker)) = &mut app.modal else {
        panic!("message action picker expected")
    };
    let selected = picker
        .visible_choices()
        .iter()
        .position(|choice| {
            (action == MessageAction::Expand
                && matches!(
                    &choice.kind,
                    ChoiceKind::Detail { message: Some(_), .. }
                ))
                || matches!(&choice.kind, ChoiceKind::MessageAction { action: found, .. } if *found == action)
        })
        .expect("message action is available");
    picker.selected = selected;
    press(app, KeyCode::Enter);
}

pub(super) fn draw(app: &mut App, terminal: &mut Terminal<TestBackend>) -> Buffer {
    terminal
        .draw(|frame| crate::ui::render(frame, app))
        .unwrap();
    terminal.backend().buffer().clone()
}

pub(super) fn screen_position(buffer: &Buffer, text: &str) -> (u16, u16) {
    screen_position_from(buffer, text, 0)
}

pub(super) fn screen_position_from(buffer: &Buffer, text: &str, first: u16) -> (u16, u16) {
    let width = usize::from(buffer.area.width);
    for row in usize::from(first)..usize::from(buffer.area.height) {
        let start = row * width;
        let line = buffer.content[start..start + width]
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        if let Some(column) = line.find(text) {
            return (line[..column].chars().count() as u16, row as u16);
        }
    }
    panic!("screen text not found: {text}");
}

pub(super) fn click_screen(app: &mut App, buffer: &Buffer, point: (u16, u16)) {
    for kind in [
        MouseEventKind::Down(MouseButton::Left),
        MouseEventKind::Up(MouseButton::Left),
    ] {
        app.event(
            Event::Mouse(MouseEvent {
                kind,
                column: point.0,
                row: point.1,
                modifiers: KeyModifiers::NONE,
            }),
            buffer,
        );
    }
}

fn running(agent: &str, id: &str) -> JobSnapshot {
    serde_json::from_value(json!({
        "id":id, "agent":agent, "turn": 1, "tool_call_id":"call-1",
        "tool":"run_command","status":"running","summary":format!("Build {agent}"),
        "title":"cargo build","started_at":6
    }))
    .unwrap()
}

fn listed(app: &mut App, jobs: Vec<JobSnapshot>) {
    let ticket = app.background.list_ticket.unwrap();
    app.update(Update::Browsed(
        ticket,
        app.selection(),
        Ok(Response::List(kuku_client::JobPage {
            jobs,
            next_before: None,
        })),
    ));
}

fn previewed(app: &mut App, ticket: u64, job: JobSnapshot) {
    app.update(Update::Browsed(
        ticket,
        app.selection(),
        Ok(Response::Preview(Box::new(Preview {
            job,
            output: Ok(None),
            unchanged: false,
            range: crate::jobs::background::Range::Tail,
        }))),
    ));
}

fn job_output_page(
    app: &mut App,
    job: &JobSnapshot,
    range: crate::jobs::background::Range,
    output_id: &str,
    offset: u64,
    text: &str,
    total: u64,
) {
    let next = offset + text.len() as u64;
    let output = serde_json::from_value(json!({
        "output_id":output_id, "offset":offset, "next_offset":next, "total_bytes":total,
        "segments":[{"stream":"stdout","offset":offset,"bytes":text.len(),"text":text}],
        "summary":[],"complete":job.finished_at.is_some(),"capture_truncated":false,"cleanup_incomplete":false,
        "lossy_utf8":false,"has_more":next < total
    }))
    .unwrap();
    app.update(Update::Browsed(
        app.background.view_ticket.unwrap(),
        app.selection(),
        Ok(Response::Preview(Box::new(Preview {
            job: job.clone(),
            output: Ok(Some(output)),
            unchanged: false,
            range,
        }))),
    ));
}

#[test]
fn sidebar_drag_and_job_click_leave_the_composer_intact() {
    let mut app = connected_app();
    app.sidebar.show = None;
    app.pane_mut().exists = true;
    app.paste("work in progress");
    let mut terminal = Terminal::new(TestBackend::new(132, 34)).unwrap();
    draw(&mut app, &mut terminal);
    listed(&mut app, vec![running("worker", "job-3")]);
    let buffer = draw(&mut app, &mut terminal);
    let click = screen_position(&buffer, "job-3");
    assert_eq!(buffer[click].bg, crate::theme::SIDEBAR);
    let owner = screen_position(&buffer, "@worker");
    assert_eq!(buffer[owner].fg, crate::theme::MODEL);
    assert_eq!(buffer[click].fg, crate::theme::SURFACE_TEXT);
    let handle = screen_position(&buffer, "━━━");
    let jobs_tab = screen_position_from(&buffer, "Jobs", handle.1 + 1);
    assert_eq!(buffer[jobs_tab].fg, crate::theme::JOBS);
    click_screen(&mut app, &buffer, click);
    assert!(matches!(&app.modal, Some(Modal::Jobs)));
    assert_eq!(app.background.selected().unwrap().agent, "worker");
    assert_eq!(app.active.agent, "main");
    press(&mut app, KeyCode::Esc);
    let buffer = draw(&mut app, &mut terminal);
    let original = app.composer_area.width;
    let divider = 132 - 132 / 4;
    assert_eq!(buffer[(divider, 3)].bg, crate::theme::SIDEBAR);
    for (kind, column) in [
        (MouseEventKind::Down(MouseButton::Left), divider),
        (MouseEventKind::Drag(MouseButton::Left), 78),
        (MouseEventKind::Up(MouseButton::Left), 78),
    ] {
        app.event(
            Event::Mouse(MouseEvent {
                kind,
                column,
                row: 3,
                modifiers: KeyModifiers::NONE,
            }),
            &buffer,
        );
    }
    let buffer = draw(&mut app, &mut terminal);
    assert!(app.composer_area.width < original);
    screen_position(&buffer, "job-3");
    click_screen(&mut app, &buffer, screen_position(&buffer, "−"));
    draw(&mut app, &mut terminal);
    assert!(!app.background.visible);
    let buffer = draw(&mut app, &mut terminal);
    click_screen(&mut app, &buffer, screen_position(&buffer, "×"));
    draw(&mut app, &mut terminal);
    assert!(app.composer_area.width > original);
    assert_eq!(app.pane().draft.text(), "work in progress");
}

#[test]
fn job_preview_highlights_the_task_and_keeps_literal_arguments_for_expansion() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    app.paste("unsent draft");
    command_from_help(&mut app, "jobs");
    let mut job = running("main", "job-17");
    job.title = "Verify background output".into();
    job.command = Some(
        serde_json::from_value(json!({
            "program": "sh", "args": ["-c", "printf 'ready'; sleep 6; git status --short"]
        }))
        .unwrap(),
    );
    listed(&mut app, vec![job]);
    let mut terminal = Terminal::new(TestBackend::new(144, 42)).unwrap();
    let buffer = draw(&mut app, &mut terminal);
    let (x, y) = screen_position(&buffer, "Verify background output");
    let (sx, sy) = screen_position(&buffer, "◌ Running");
    assert_eq!(y, sy);
    assert!(sx > x + 26);
    assert_eq!(buffer[(x, y)].fg, crate::theme::SURFACE_TEXT);
    assert_eq!(buffer[(sx, sy)].fg, crate::theme::ACCENT);
    assert_eq!(screen_position(&buffer, "job-17  @main"), (x, y + 1));
    assert_eq!(screen_position(&buffer, "sh -c printf").1, y + 2);
    screen_position(&buffer, "unsent draft");
    for (status, symbol, color) in [
        (JobStatus::Completed, "✓", crate::theme::SUCCESS),
        (JobStatus::Failed, "×", crate::theme::ERROR),
    ] {
        app.background.page[0].status = status;
        let view = draw(&mut app, &mut terminal);
        let point = screen_position_from(&view, symbol, y);
        assert_eq!(point.1, y);
        assert_eq!(view[point].fg, color);
    }
    press(&mut app, KeyCode::Enter);
    let expanded = draw(&mut app, &mut terminal);
    screen_position(&expanded, r#"sh ["-c","printf"#);
    let editor = (app.composer_area.x, app.composer_area.y);
    click_screen(&mut app, &expanded, editor);
    assert!(matches!(app.modal, Some(Modal::Jobs)));
    assert!(app.background.zoom);
    press(&mut app, KeyCode::Enter);
    let restored = draw(&mut app, &mut terminal);
    click_screen(&mut app, &restored, editor);
    assert!(app.modal.is_none());
    assert_eq!(app.pane().draft.text(), "unsent draft");
}

#[test]
fn jobs_bind_selection_to_the_owning_agent_and_ignore_late_results() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    app.paste("draft");
    let active = app.selection();
    command_from_help(&mut app, "jobs");
    assert!(
        matches!(app.effects.last(),Some(Job::Browse(_,s,Request::List{current:false,before:None})) if s==&active)
    );
    let first = running("main", "job-9");
    let next = running("review", "job-3");
    listed(&mut app, vec![first.clone(), next.clone()]);
    let late = app.background.view_ticket.unwrap();
    press(&mut app, KeyCode::Down);
    let current = app.background.view_ticket.unwrap();
    previewed(&mut app, current, next.clone());
    previewed(&mut app, late, first);
    assert_eq!(app.background.selected().unwrap().agent, "review");
    press(&mut app, KeyCode::Char('x'));
    assert!(app.background.confirm.is_none());
    press(&mut app, KeyCode::Enter);
    assert!(app.background.zoom);
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert_eq!(active, app.selection());
    assert_eq!(app.pane().draft.text(), "draft");
}

#[test]
fn jobs_searches_summaries_and_holds_identity_when_a_new_job_arrives() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    press(&mut app, KeyCode::Char('/'));
    app.paste("jobs");
    press(&mut app, KeyCode::Enter);
    let main = running("main", "job-9");
    let other = running("docs", "job-8");
    listed(&mut app, vec![main.clone(), other.clone()]);
    press(&mut app, KeyCode::Char('/'));
    for ch in "build docs".chars() {
        press(&mut app, KeyCode::Char(ch));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.background.selected().unwrap().id, "job-8");
    press(&mut app, KeyCode::Char('r'));
    listed(&mut app, vec![running("docs", "job-10"), main, other]);
    assert_eq!(app.background.selected().unwrap().id, "job-8");
    assert_eq!(app.background.matching().count(), 2);
}

#[test]
fn picker_search_jobs_refresh_reselects_only_when_the_summary_stops_matching() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    command_from_help(&mut app, "jobs");
    let mut first = running("main", "job-9");
    let mut second = running("docs", "job-8");
    first.summary = "job-9 running: cargo build".into();
    second.summary = "job-8 running: cargo build".into();
    listed(&mut app, vec![first.clone(), second.clone()]);
    press(&mut app, KeyCode::Char('/'));
    app.paste("rnng");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.background.selected().unwrap().id, "job-9");

    let finish = |job: &mut JobSnapshot| {
        job.status = JobStatus::Completed;
        job.finished_at = Some(7);
        job.summary = "Build complete".into();
    };
    finish(&mut first);
    press(&mut app, KeyCode::Char('r'));
    let late = app.background.view_ticket.unwrap();
    listed(&mut app, vec![first.clone(), second.clone()]);
    previewed(&mut app, late, first.clone());
    assert_eq!(app.background.matching().count(), 1);
    assert_eq!(app.background.selected().unwrap().id, "job-8");
    let current = app.background.view_ticket.unwrap();
    previewed(&mut app, current, second.clone());

    finish(&mut second);
    press(&mut app, KeyCode::Char('r'));
    listed(&mut app, vec![first, second]);
    assert_eq!(app.background.matching().count(), 0);
    assert!(app.background.selected.is_none());
    assert!(app.background.detail.is_none());
    assert!(app.background.view_ticket.is_none());
}

#[test]
fn job_search_keeps_the_query_tail_and_cursor_visible_on_a_narrow_screen() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    app.open_jobs();
    listed(&mut app, vec![running("main", "job-23")]);
    let mut terminal = Terminal::new(TestBackend::new(32, 21)).unwrap();
    press(&mut app, KeyCode::Char('/'));
    screen_position(&draw(&mut app, &mut terminal), "/▏");
    app.paste("build");
    screen_position(&draw(&mut app, &mut terminal), "/build▏");
    let suffix = format!("{}-42", "远程编译".repeat(12));
    app.paste(&suffix);
    let view = draw(&mut app, &mut terminal);
    let row = screen_position(&view, "/…").1;
    assert_eq!(screen_position(&view, "译").1, row);
    assert_eq!(screen_position(&view, "-42▏").1, row);
    press(&mut app, KeyCode::Enter);
    let view = draw(&mut app, &mut terminal);
    assert_eq!(screen_position(&view, "-42").1, row);
    assert_eq!(app.background.query, format!("build{suffix}"));
}

#[test]
fn job_output_opens_at_tail_and_scrolls_on_a_narrow_screen() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    app.paste("/jobs");
    press(&mut app, KeyCode::Enter);
    let mut job = running("main", "job-23");
    job.output_id = Some("build".into());
    listed(&mut app, vec![job.clone()]);
    let text = format!("first-line\n{}last-line\n", "more output\n".repeat(40));
    job_output_page(
        &mut app,
        &job,
        crate::jobs::background::Range::Tail,
        "build",
        0,
        &text,
        text.len() as u64,
    );
    let mut terminal = Terminal::new(TestBackend::new(38, 21)).unwrap();
    let view = draw(&mut app, &mut terminal);
    screen_position(&view, "job-23");
    screen_position(&view, "last-line");
    for _ in 0..20 {
        press(&mut app, KeyCode::PageUp);
    }
    screen_position(&draw(&mut app, &mut terminal), "first-line");
    assert!(!app.background.follow);
    job.finished_at = Some(42);
    job.status = JobStatus::Completed;
    // A fresh observer can have skipped the finish event during reconnection.
    use kuku_client::HistoryPage;
    let snapshot = serde_json::from_value(json!({
        "session_id": app.active.session,
        "workspace": app.workspace,
        "cursor": 4,
        "pending": [],
        "session_costs":kuku_client::SessionCostSummary::default(), "agents": [],
        "agent": {
            "address": app.active.agent, "creation_event_id": 1, "config": {}, "status": "idle", "pending_inputs": 0,
            "last_output": null,
            "usage": {"model_requests": 0, "unreported_requests": 0},
        }
    }))
    .unwrap();
    let selection = app.selection();
    app.update(Update::Loaded(
        selection,
        Box::new(snapshot),
        HistoryPage {
            entries: Vec::new(),
            rewind_groups: Vec::new(),
            next_before: None,
        },
    ));

    listed(&mut app, vec![job.clone()]);
    assert!(
        matches!(app.effects.last(), Some(Job::Browse(_,_, Request::Preview {known: Some(page), ..})) if page.paused)
    );
    let ticket = app.background.view_ticket.unwrap();
    previewed(&mut app, ticket, job);
    assert_eq!(
        app.background.selected().unwrap().status,
        JobStatus::Completed
    );
    screen_position(&draw(&mut app, &mut terminal), "first-line");
    press(&mut app, KeyCode::End);
    screen_position(&draw(&mut app, &mut terminal), "last-line");
}

#[test]
fn job_page_clicks_match_keys_and_anchor_only_after_the_new_page_arrives() {
    use crate::jobs::background::Range;

    let mut app = connected_app();
    app.pane_mut().exists = true;
    app.open_jobs();
    let mut job = running("main", "job-24");
    job.output_id = Some("build".into());
    listed(&mut app, vec![job.clone()]);
    let earlier = format!("{}previous-end\n", "日志\n".repeat(490));
    let tail = format!(
        "tail-start.....\n{}tail-end.......\n",
        "123456789012345\n".repeat(254)
    );
    assert_eq!(tail.len(), crate::output::OUTPUT_PAGE_BYTES);
    let offset = earlier.len() as u64;
    let total = offset + tail.len() as u64;
    job_output_page(&mut app, &job, Range::Tail, "build", offset, &tail, total);
    let mut terminal = Terminal::new(TestBackend::new(46, 23)).unwrap();
    let view = draw(&mut app, &mut terminal);
    let bottom = app.background.top;
    click_screen(&mut app, &view, screen_position(&view, "PgUp"));
    let moved = app.background.top;
    assert!(moved < bottom);
    let view = draw(&mut app, &mut terminal);
    click_screen(&mut app, &view, screen_position(&view, "Dn"));
    assert_eq!(app.background.top, bottom);
    press(&mut app, KeyCode::PageUp);
    assert_eq!(app.background.top, moved);

    for _ in 0..moved.div_ceil(app.background.page_step() as usize) {
        press(&mut app, KeyCode::PageUp);
    }
    press(&mut app, KeyCode::PageUp);
    assert!(matches!(app.effects.last(),
        Some(Job::Browse(_, _, Request::Preview { range: Range::Before(end), known: Some(page), .. }))
            if *end == offset && page.paused && page.id == "build"));
    screen_position(&draw(&mut app, &mut terminal), "tail-start");
    job_output_page(
        &mut app,
        &job,
        Range::Before(offset),
        "build",
        0,
        &earlier,
        total,
    );
    screen_position(&draw(&mut app, &mut terminal), "previous-end");
    press(&mut app, KeyCode::PageDown);
    assert!(matches!(app.effects.last(),
        Some(Job::Browse(_, _, Request::Preview { range: Range::From(start), .. })) if *start == offset));
    screen_position(&draw(&mut app, &mut terminal), "previous-end");
    job_output_page(
        &mut app,
        &job,
        Range::From(offset),
        "build",
        offset,
        &tail,
        total,
    );
    screen_position(&draw(&mut app, &mut terminal), "tail-start");
}

fn finish_script(job: &mut JobSnapshot) {
    job.status = JobStatus::Completed;
    job.finished_at = Some(42);
    job.result = Some(
        serde_json::from_value(json!({
            "status":"ok","summary":"finished","truncated":false,
            "structured":{"console_output_ref":{"id":"console"}},
            "output_persistence_failed":false,"cleanup_incomplete":false
        }))
        .unwrap(),
    );
}

#[test]
fn job_console_survives_follow_changes_during_a_final_refresh() {
    use crate::jobs::background::Range;

    for paused_first in [true, false] {
        let mut app = connected_app();
        app.pane_mut().exists = true;
        app.open_jobs();
        let mut job = running("main", "job-26");
        job.tool = "run_js".into();
        job.output_id = Some("console".into());
        listed(&mut app, vec![job.clone()]);
        let text = "console line\n".repeat(32);
        let before = text.len() as u64;
        let appended = "final console line\n";
        let total = before + appended.len() as u64;
        job_output_page(&mut app, &job, Range::Tail, "console", 0, &text, before);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        draw(&mut app, &mut terminal);
        if paused_first {
            press(&mut app, KeyCode::PageUp);
        }
        press(&mut app, KeyCode::Char('r'));
        assert!(matches!(app.effects.last(),
            Some(Job::Browse(_, _, Request::Preview { range: Range::Tail, known: Some(k), .. }))
                if k.paused == paused_first && k.id == "console"));
        press(
            &mut app,
            if paused_first {
                KeyCode::PageDown
            } else {
                KeyCode::PageUp
            },
        );
        assert_eq!(app.background.follow, paused_first);
        let top = app.background.top;

        finish_script(&mut job);
        job.output_id = Some("result".into());
        if !paused_first {
            // The tail read followed the new primary output while we paged up.
            job_output_page(&mut app, &job, Range::Tail, "result", 0, "{}", 2);
            assert!(matches!(app.effects.last(),
                Some(Job::Browse(_, _, Request::Preview { range: Range::Measure, console: true, known: Some(k), .. }))
                    if k.paused && k.id == "console" && k.bytes == before));
            screen_position(&draw(&mut app, &mut terminal), "console line");
            assert_eq!(app.background.top, top);
        }
        // A refresh requested while paused already measures the original console.
        job_output_page(&mut app, &job, Range::Measure, "console", 0, "c", total);
        assert!(app.background.view_ticket.is_none());
        assert!(app.background.console);
        assert!(!app.background.follow);
        let chunk = app.background.chunk.as_ref().unwrap();
        assert_eq!(chunk.output_id, "console");
        assert_eq!(chunk.next_offset, before);
        assert_eq!(chunk.total_bytes, total);
        assert!(chunk.complete && chunk.has_more);
        screen_position(&draw(&mut app, &mut terminal), "console line");
        assert_eq!(app.background.top, top);
        if !paused_first {
            press(&mut app, KeyCode::PageDown);
        }
        press(&mut app, KeyCode::PageDown);
        assert!(matches!(app.effects.last(),
            Some(Job::Browse(_, _, Request::Preview { range: Range::From(n), console: true, .. }))
                if *n == before));
        job_output_page(
            &mut app,
            &job,
            Range::From(before),
            "console",
            before,
            appended,
            total,
        );
        screen_position(&draw(&mut app, &mut terminal), "final console line");
    }
}

#[test]
fn job_output_switch_requires_two_distinct_outputs_and_keeps_a_paused_console() {
    use crate::jobs::background::Range;

    let mut app = connected_app();
    app.pane_mut().exists = true;
    app.open_jobs();
    let mut job = running("main", "job-25");
    job.tool = "run_js".into();
    job.output_id = Some("console".into());
    listed(&mut app, vec![job.clone()]);
    let text = "console line\n".repeat(32);
    job_output_page(
        &mut app,
        &job,
        Range::Tail,
        "console",
        0,
        &text,
        text.len() as u64,
    );
    let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
    draw(&mut app, &mut terminal);
    press(&mut app, KeyCode::PageUp);
    let top = app.background.top;
    press(&mut app, KeyCode::Char('o'));
    assert!(app.background.view_ticket.is_none());
    assert!(!app.background.console);
    assert!(app.background.chunk.is_some());

    finish_script(&mut job);
    press(&mut app, KeyCode::Char('r'));
    let ticket = app.background.view_ticket.unwrap();
    previewed(&mut app, ticket, job.clone());
    press(&mut app, KeyCode::Char('o'));
    assert!(app.background.view_ticket.is_none());
    assert!(!app.background.console);

    job.output_id = Some("result".into());
    press(&mut app, KeyCode::Char('r'));
    let ticket = app.background.view_ticket.unwrap();
    previewed(&mut app, ticket, job);
    assert!(app.background.console);
    screen_position(&draw(&mut app, &mut terminal), "console line");
    assert_eq!(app.background.top, top);
    press(&mut app, KeyCode::Char('o'));
    assert!(matches!(
        app.effects.last(),
        Some(Job::Browse(
            _,
            _,
            Request::Preview {
                console: false,
                known: None,
                ..
            }
        ))
    ));
    press(&mut app, KeyCode::Char('o'));
    assert!(matches!(
        app.effects.last(),
        Some(Job::Browse(
            _,
            _,
            Request::Preview {
                console: true,
                known: None,
                ..
            }
        ))
    ));
}

#[test]
fn slash_jobs_cancel_checks_identity_and_completion_before_acting() {
    for pasted in [false, true] {
        let mut app = connected_app();
        app.pane_mut().exists = true;
        let who = app.selection();
        if pasted {
            app.paste("/jobs cancel job-7");
        } else {
            press(&mut app, KeyCode::Char('/'));
            app.paste("jobs cancel job-7");
        }
        press(&mut app, KeyCode::Enter);
        let job = running("main", "job-7");
        let ticket = app.background.view_ticket.unwrap();
        previewed(&mut app, ticket, job.clone());
        assert!(!app.background.confirm.as_ref().unwrap().selected);
        press(&mut app, KeyCode::Enter);
        assert!(
            !app.effects
                .iter()
                .any(|j| matches!(j, Job::CancelBackground(..) | Job::Save(_)))
        );
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        press(&mut app, KeyCode::Char('x'));
        screen_position(&draw(&mut app, &mut terminal), "Files already written");
        press(&mut app, KeyCode::Down);
        let mut tiny = Terminal::new(TestBackend::new(23, 10)).unwrap();
        draw(&mut app, &mut tiny);
        assert!(app.background.hits.is_empty());
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        assert!(
            !app.effects
                .iter()
                .any(|j| matches!(j, Job::CancelBackground(..)))
        );
        press(&mut app, KeyCode::Char('x'));
        screen_position(&draw(&mut app, &mut terminal), "Keep running");
        press(&mut app, KeyCode::Down);
        if pasted {
            let mut done = job;
            done.status = JobStatus::Completed;
            done.finished_at = Some(7);
            listed(&mut app, vec![done]);
            assert!(app.background.confirm.is_none());
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            !pasted,
            app.effects
                .iter()
                .any(|j| matches!(j,Job::CancelBackground(s,id) if s==&who && id=="job-7"))
        );
        assert!(app.pane().draft.text().is_empty());
    }
}

#[test]
fn naming_a_paste_before_any_prompt_saves_text_and_attaches_the_exact_reference() {
    let mut app = connected_app();
    press(&mut app, KeyCode::Char('/'));
    app.paste("save");
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&app.modal, Some(Modal::Prompt(prompt)) if matches!(prompt.kind, PromptKind::SavePaste))
    );

    let input = "preserve these\n中文 values";
    app.paste(input);
    press(&mut app, KeyCode::Enter);
    app.paste("baseline");
    press(&mut app, KeyCode::Enter);
    let mut jobs = std::mem::take(&mut app.effects);
    let Some(Job::SaveValue(selection, save)) = jobs.pop() else {
        panic!("the paste needs a value save");
    };
    assert!(!jobs.iter().any(|job| matches!(job, Job::Save(_))));
    assert_eq!("baseline", save.name);
    assert_eq!(NamedValueSource::Text(input.into()), save.source);
    assert!(save.create.is_some());
    assert_eq!(input, app.pane().draft.text());

    let reference = OutputReference {
        id: "saved-paste".into(),
        offset: 0,
        bytes: input.len() as u64,
    };
    let value = NamedValue {
        name: save.name,
        kind: NamedValueKind::Text,
        reference: reference.clone(),
    };
    app.update(Update::ValueSaved(
        selection,
        Some(input.into()),
        Ok(value.clone()),
    ));
    assert!(app.pane().exists);
    assert!(app.pane().draft.text().is_empty());

    app.open_value(value);
    press(&mut app, KeyCode::Enter);
    app.paste("Review the attached facts");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.effects.last(), Some(Job::Save(command))
        if matches!(&command.action, Action::Send { text, create: None, values, .. }
            if text == "Review the attached facts" && *values == [reference])));
}

fn queued_receipt_before_snapshot(text: &str) -> (App, Box<kuku_client::Snapshot>) {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    app.paste(text);
    app.send(Timing::NextTurn);
    let Some(Job::Save(command)) = app.effects.pop() else {
        panic!("queued input should be locally pending");
    };
    let receipt = Receipt {
        agent: command.target.agent,
        command_id: command.command_id.clone(),
        event_id: 7,
    };
    app.update(Update::Sent(
        command.command_id.clone(),
        Ok(Acknowledgement {
            receipt: receipt.clone(),
            status: Some(InputStatus::Queued),
            replayed: false,
            warnings: Vec::new(),
        }),
    ));
    let mut input = Input::new(command.command_id, "main", text);
    input.timing = InputTiming::NextTurn;
    let snapshot = serde_json::from_value(json!({
        "session_id":app.active.session,"workspace":app.workspace,"cursor":7,
        "agent":{"address":"main","creation_event_id":1,"status":"running","config":{},"pending_inputs":1,
                 "usage":{"model_requests":0,"unreported_requests":0}},
        "session_costs":kuku_client::SessionCostSummary::default(), "agents":[],
        "pending":[{"receipt":receipt,"input":input}]
    }))
    .unwrap();
    (app, Box::new(snapshot))
}

#[test]
fn queued_input_edit_waits_for_complete_text_in_the_receipt_snapshot() {
    let text = format!("{} complete queued input", "x".repeat(10_000));
    let (mut app, snapshot) = queued_receipt_before_snapshot(&text);
    let input_id = snapshot.pending[0].receipt.command_id.clone();
    let mut terminal = Terminal::new(TestBackend::new(92, 26)).unwrap();
    draw(&mut app, &mut terminal);
    assert!(app.delivery_hits.iter().any(|(_, id)| id == &input_id));
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    assert!(matches!(app.pane().keyboard_focus, KeyboardFocus::Queue));
    assert!(
        !app.pane().deliveries.rows()[0]
            .text
            .contains("complete queued input")
    );
    press(&mut app, KeyCode::Char('e'));
    assert!(app.modal.is_none());
    assert!(app.effects.iter().any(|job| matches!(job, Job::Refresh(_))));
    app.update(Update::Refreshed(app.selection(), Ok(snapshot)));
    assert_eq!(
        Some(input_id.as_str()),
        app.pane().selected_queue_input.as_deref()
    );
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt))
        if matches!(prompt.kind, PromptKind::QueuedInput { .. }) && prompt.editor.text() == text));
}

#[test]
fn deferred_queued_input_actions_do_not_survive_cancel_draft_edits_or_target_changes() {
    enum Invalidation {
        Escape,
        Draft,
        Target,
        Consumed,
    }
    for invalidation in [
        Invalidation::Escape,
        Invalidation::Draft,
        Invalidation::Target,
        Invalidation::Consumed,
    ] {
        let (mut app, mut snapshot) = queued_receipt_before_snapshot("queued text");
        let mut selection = app.selection();
        app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
        press(&mut app, KeyCode::Char('e'));
        app.effects.clear();
        match invalidation {
            Invalidation::Escape => press(&mut app, KeyCode::Esc),
            Invalidation::Draft => app.paste("new independent draft"),
            Invalidation::Target => {
                let original = app.active.clone();
                let address =
                    crate::app::Address::new(app.active.session.clone(), "reviewer".into());
                app.select(address, true, "Reviewer".into());
                app.select(original, true, "Main".into());
                selection = app.selection();
            }
            Invalidation::Consumed => {
                snapshot.cursor += 1;
                snapshot.pending.clear();
                snapshot.agent.pending_inputs = 0;
            }
        }
        app.update(Update::Refreshed(selection, Ok(snapshot)));
        assert!(app.modal.is_none());
        assert!(!app.effects.iter().any(|job| matches!(job, Job::Save(_))));
        if matches!(invalidation, Invalidation::Draft) {
            assert_eq!("new independent draft", app.pane().draft.text());
        }
    }
}

#[test]
fn deferred_queued_withdrawal_uses_the_refreshed_input_identity() {
    let (mut app, snapshot) = queued_receipt_before_snapshot("queued text");
    let id = snapshot.pending[0].receipt.command_id.clone();
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::ALT));
    press(&mut app, KeyCode::Delete);
    app.effects.clear();
    app.update(Update::Refreshed(app.selection(), Ok(snapshot)));
    assert!(app.effects.iter().any(|job| matches!(job, Job::Save(command)
        if matches!(&command.action, Action::Withdraw { input_command_id, .. } if input_command_id == &id))));
}

#[test]
fn help_is_read_only_and_slash_opens_actions() {
    let mut app = connected_app();
    app.paste("unsent draft");
    app.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    assert!(matches!(&app.modal, Some(Modal::Help(_))));
    assert_eq!("unsent draft", app.pane().draft.text());
    app.paste("ignored paste");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.modal, Some(Modal::Help(_))));
    assert_eq!("unsent draft", app.pane().draft.text());
    assert!(app.effects.is_empty());
    press(&mut app, KeyCode::Esc);
    assert!(app.effects.is_empty());

    command_from_help(&mut app, "permissions");
    assert!(matches!(&app.modal, Some(Modal::Permissions(_))));
    press(&mut app, KeyCode::Esc);
    assert_eq!("unsent draft", app.pane().draft.text());
    press(&mut app, KeyCode::Char('/'));
    assert_eq!("unsent draft/", app.pane().draft.text());
    assert!(app.modal.is_none());
    app.pane_mut().draft.take_text();
    press(&mut app, KeyCode::Char('/'));
    assert!(matches!(&app.modal,
        Some(Modal::Picker(picker)) if matches!(picker.kind, PickerKind::Commands)
    ));
    assert!(app.pane().draft.text().is_empty());
}

#[test]
fn skill_named_like_an_action_remains_a_distinct_editable_choice() {
    let mut app = connected_app();
    let mut choices = Choice::commands();
    choices.push(Choice::new(
        "/skill:new",
        "Skill · new",
        ChoiceKind::Skill("new".into()),
    ));
    assert!(
        choices.iter().any(|choice| {
            choice.label == "/new" && matches!(choice.kind, ChoiceKind::Command(_))
        })
    );
    assert!(choices.iter().any(|choice| {
        choice.label == "/skill:new" && matches!(choice.kind, ChoiceKind::Skill(_))
    }));
    app.picker(PickerKind::Commands, choices);
    app.paste("/skill:new");
    press(&mut app, KeyCode::Tab);
    assert_eq!("/skill:new ", app.pane().draft.text());
    assert!(app.modal.is_none());
}

#[test]
fn docs_skill_from_slash_menu_inserts_an_editable_question() {
    let mut app = connected_app();
    press(&mut app, KeyCode::Char('/'));
    app.paste("kuku-docs");
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!("slash menu must be open");
    };
    let ticket = picker.ticket;
    app.update(Update::Found(
        ticket,
        Ok((
            vec![Choice::new(
                "/skill:kuku-docs",
                "Get help using kuku",
                ChoiceKind::Skill("kuku-docs".into()),
            )],
            String::new(),
        )),
    ));
    app.effects.clear();
    press(&mut app, KeyCode::Enter);
    assert_eq!("/skill:kuku-docs ", app.pane().draft.text());
    app.paste("How do I resume a Session?");
    assert_eq!(
        "/skill:kuku-docs How do I resume a Session?",
        app.pane().draft.text()
    );
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::Save(_) | Job::Send(_)))
    );
}

#[test]
fn plain_arrows_move_within_the_draft_and_return_from_its_history_boundary() {
    let mut app = connected_app();
    app.pane_mut().draft.remember("Earlier prompt");
    app.paste("first\nsecond");
    press(&mut app, KeyCode::Up);
    assert_eq!("first\nsecond", app.pane().draft.text());
    assert_eq!(5, app.pane().draft.cursor());
    press(&mut app, KeyCode::Left);
    assert_eq!(4, app.pane().draft.cursor());
    press(&mut app, KeyCode::Up);
    assert_eq!("Earlier prompt", app.pane().draft.text());
    press(&mut app, KeyCode::Down);
    assert_eq!("first\nsecond", app.pane().draft.text());
    assert_eq!(4, app.pane().draft.cursor());
    press(&mut app, KeyCode::Right);
    assert_eq!(5, app.pane().draft.cursor());
    press(&mut app, KeyCode::Down);
    assert_eq!("first\nsecond", app.pane().draft.text());
    assert_eq!(11, app.pane().draft.cursor());
    app.key(KeyEvent::new(KeyCode::Up, KeyModifiers::CONTROL));
    assert_eq!("Earlier prompt", app.pane().draft.text());
    app.key(KeyEvent::new(KeyCode::Down, KeyModifiers::CONTROL));
    assert_eq!(11, app.pane().draft.cursor());
}

#[test]
fn repeated_enter_cannot_send_a_loaded_input_until_release_or_tab() {
    for release in [true, false] {
        let mut app = connected_app();
        app.paste("keep this draft if cancelled");
        let draft = std::sync::Arc::new(kuku_client::MessageDraft {
            text: "queued only after a separate action".into(),
            images: Vec::new(),
        });
        app.picker(PickerKind::InputHistory, vec![Choice::input(draft)]);
        press(&mut app, KeyCode::Enter);
        app.effects.clear();
        assert!(app.wait_for_enter_release);
        for _ in 0..3 {
            press(&mut app, KeyCode::Enter);
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(app.effects.is_empty());
        assert_eq!(
            app.pane().draft.text(),
            "queued only after a separate action"
        );

        if release {
            app.event(
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    crossterm::event::KeyEventKind::Release,
                )),
                &Buffer::empty(ratatui::layout::Rect::default()),
            );
        } else {
            press(&mut app, KeyCode::Tab);
        }
        assert!(!app.wait_for_enter_release);
        assert!(app.modal.is_none());
        assert!(app.effects.is_empty());
        press(&mut app, KeyCode::Enter);
        assert!(app.effects.iter().any(|job| matches!(job, Job::Save(_))));
    }
}

#[test]
fn cancelling_loaded_history_and_switching_panes_keeps_enter_guarded() {
    let mut app = connected_app();
    app.paste("original draft");
    let draft = std::sync::Arc::new(kuku_client::MessageDraft {
        text: "recalled draft".into(),
        images: Vec::new(),
    });
    app.picker(PickerKind::InputHistory, vec![Choice::input(draft)]);
    press(&mut app, KeyCode::Enter);
    app.effects.clear();
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.pane().draft.text(), "original draft");
    assert!(app.effects.is_empty());

    let original = app.active.clone();
    app.select(
        crate::app::Address::main("another".into()),
        false,
        String::new(),
    );
    app.select(original, false, String::new());
    app.effects.clear();
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.pane().draft.text(), "original draft");
    assert!(app.effects.is_empty());
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(app.effects.iter().any(|job| matches!(job, Job::Save(_))));
}

#[test]
fn contextual_focus_consumes_alt_enter_and_ctrl_c_keeps_the_draft() {
    let mut app = connected_app();
    app.paste("unsent draft");
    app.connection_problem = Some("offline".into());
    press(&mut app, KeyCode::Tab);
    app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
    assert!(!app.composer_focused());
    assert!(app.modal.is_none());
    assert!(app.effects.is_empty());

    app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.composer_focused());
    assert_eq!(app.pane().draft.text(), "unsent draft");
    assert!(app.effects.is_empty());
}

#[test]
fn ctrl_c_leaves_queue_focus_before_clearing_the_composer() {
    let mut app = connected_app();
    app.paste("independent draft");
    app.pane_mut().keyboard_focus = KeyboardFocus::Queue;

    app.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.composer_focused());
    assert_eq!(app.pane().draft.text(), "independent draft");
    assert!(app.effects.is_empty());
}

#[test]
fn escape_from_history_focus_returns_to_composer_with_multiline_draft() {
    let mut app = connected_app();
    for id in 1..=20 {
        insert_message(
            &mut app,
            id,
            HistoryKind::User,
            &format!("history {id}"),
            serde_json::Map::new(),
        );
    }
    app.paste("first\nsecond");
    press(&mut app, KeyCode::Left);
    let draft = app.pane().draft.text().to_owned();
    let cursor = app.pane().draft.cursor();

    press(&mut app, KeyCode::PageUp);
    assert!(app.pane().transcript.is_reading());
    assert_eq!(
        crate::app::KeyboardFocus::Transcript,
        app.pane().keyboard_focus
    );
    assert!(!app.composer_focused());

    press(&mut app, KeyCode::Esc);
    assert!(app.composer_focused());
    assert_eq!(
        crate::app::KeyboardFocus::Composer,
        app.pane().keyboard_focus
    );
    assert_eq!(draft, app.pane().draft.text());
    assert_eq!(cursor, app.pane().draft.cursor());
    assert!(app.rewind_armed.is_none());
    assert!(app.modal.is_none());
}

#[test]
fn escape_from_running_history_focus_returns_to_composer_before_interrupting() {
    let mut app = connected_app();
    let snapshot = Box::new(
        serde_json::from_value(json!({
            "session_id": app.active.session,
            "workspace": app.workspace,
            "cursor": 100,
            "session_costs":kuku_client::SessionCostSummary::default(), "agents": [],
            "pending": [],
            "progress": null,
            "agent": {
                "address": app.active.agent,
                "creation_event_id": 1,
                "status": "running",
                "turn": 3,
                "pending_inputs": 0,
                "execution_id": 42,
                "last_error": null,
                "config": {},
                "usage": {"model_requests": 0, "unreported_requests": 0}
            }
        }))
        .unwrap(),
    );
    app.update(Update::Loaded(
        app.selection(),
        snapshot,
        serde_json::from_value(json!({
            "entries": [],
            "rewind_groups": [],
            "rewind_groups": [],
            "next_before": null
        }))
        .unwrap(),
    ));
    app.effects.clear();
    for id in 1..=20 {
        insert_message(
            &mut app,
            id,
            HistoryKind::User,
            &format!("history {id}"),
            serde_json::Map::new(),
        );
    }
    app.paste("first\nsecond");
    press(&mut app, KeyCode::PageUp);
    assert!(app.pane().transcript.is_reading());

    press(&mut app, KeyCode::Esc);
    assert!(app.effects.is_empty());
    assert!(app.composer_focused());
    assert_eq!("first\nsecond", app.pane().draft.text());

    press(&mut app, KeyCode::Esc);
    let Some(Job::Save(command)) = app.effects.pop() else {
        panic!("Escape while running must issue an interrupt")
    };
    assert!(matches!(
        command.action,
        Action::Interrupt {
            execution_id: 42,
            ..
        }
    ));
    assert!(app.composer_focused());
    assert_eq!("first\nsecond", app.pane().draft.text());
}

fn agent_cards(app: &mut App) {
    for (index, mut event) in [
        json!({
            "type":"tool_call", "tool":"delegate", "tool_call_id":"create",
            "args":{"name":"reviewer","task":"Review the CLI\nList failing cases","instructions":"Inspect documentation\nUse precise citations"}
        }),
        json!({
            "type":"tool_result", "tool_call_id":"create", "status":"ok",
            "summary":"session operation committed",
            "structured":{"agent":"reviewer","request":"review-1","result_delivery":"automatic","event_id":1}
        }),
        json!({
            "type":"tool_call", "tool":"list_agents", "tool_call_id":"check",
            "args":{}
        }),
        json!({
            "type":"tool_result", "tool_call_id":"check", "status":"ok",
            "summary":"session operation committed",
            "structured":{"agents":[{"address":"reviewer","status":"running"}],"has_more":false,"next_after":null}
        }),
    ].into_iter().enumerate() {
        event["id"] = json!(index + 1);
        event["agent"] = json!("main");
        event["turn"] = json!(7);
        event["turn_number"] = json!(1);
        app.pane_mut().transcript.apply(serde_json::from_value(event).unwrap(), None);
    }
}

pub(super) fn transcript_text(app: &mut App) -> String {
    app.pane_mut()
        .transcript
        .project(96, 32)
        .lines
        .into_iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn control_o_expands_and_collapses_agent_previews_together() {
    let mut app = connected_app();
    agent_cards(&mut app);
    let automatic = transcript_text(&mut app);
    assert!(automatic.contains("▾ Timeline") && automatic.contains("▸ Delegated"));
    assert!(
        !automatic.contains("Use precise citations") && !automatic.contains("List failing cases")
    );
    let details = KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL);
    app.key(details);
    let expanded = transcript_text(&mut app);
    assert!(expanded.contains("Use precise citations"), "{expanded}");
    assert!(expanded.contains("List failing cases"), "{expanded}");
    app.key(details);
    let collapsed = transcript_text(&mut app);
    assert!(
        collapsed.contains("▸ Timeline") && !collapsed.contains("▸ Delegated"),
        "{collapsed}"
    );
    assert!(
        !collapsed.contains("Use precise citations") && !collapsed.contains("List failing cases")
    );
    app.key(details);
    assert_eq!(expanded, transcript_text(&mut app));
    app.key(details);
    assert_eq!(collapsed, transcript_text(&mut app));
}

#[test]
fn control_c_clears_dialogs_and_exits_only_from_an_empty_composer() {
    let mut app = connected_app();
    let clear = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    app.paste("draft to keep");
    app.command_menu();
    app.paste("resume");
    app.effects.clear();
    app.key(clear);
    assert!(app.modal.is_none());
    assert!(matches!(app.effects.as_slice(), [Job::ClosePicker]));
    assert_eq!("draft to keep", app.pane().draft.text());
    assert!(!app.quit);

    app.prompt(PromptKind::Agent, "New agent", "Enter the address");
    app.paste("reviewer");
    app.key(clear);
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt)) if prompt.editor.text().is_empty()));
    app.key(clear);
    assert!(!app.quit);
    assert_eq!("draft to keep", app.pane().draft.text());
    press(&mut app, KeyCode::Esc);

    app.effects.clear();
    app.key(clear);
    assert!(app.pane().draft.text().is_empty());
    assert!(!app.quit);
    app.key(KeyEvent {
        kind: crossterm::event::KeyEventKind::Repeat,
        ..clear
    });
    assert!(!app.quit);
    app.key(clear);
    assert!(app.quit);
    assert!(app.effects.is_empty());
}

#[test]
fn double_escape_selects_in_place_and_escape_cancels_the_edit() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    let entry: kuku_client::HistoryEntry = serde_json::from_value(serde_json::json!({
        "type": "user","source":{"kind":"user"}, "id": 17, "agent": "main", "turn": 4, "text": "original prompt"
    }))
    .unwrap();
    app.pane_mut()
        .transcript
        .replace_recent(kuku_client::HistoryPage {
            entries: vec![entry],
            rewind_groups: Vec::new(),
            next_before: None,
        });
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert!(app.rewind_armed.is_some());

    app.rewind_armed = Some(std::time::Instant::now() - std::time::Duration::from_secs(1));
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    press(&mut app, KeyCode::Esc);
    assert!(app.modal.is_none());
    assert_eq!(Some(17), app.pane().transcript.selected_edit());
    press(&mut app, KeyCode::Enter);
    finish_rewind_source(&mut app, 17, "original prompt");
    assert!(app.modal.is_none());
    assert_eq!(Some(17), app.pane().original_message());
    assert_eq!("original prompt", app.pane().draft.text());
    assert!(
        app.effects
            .iter()
            .all(|effect| !matches!(effect, Job::Save(_)))
    );
    press(&mut app, KeyCode::Esc);
    assert!(app.pane().draft.text().is_empty());
    assert!(app.pane().original_message().is_none());
}

#[test]
fn tab_completes_a_slash_action_and_enter_runs_it_from_an_empty_draft() {
    let mut app = connected_app();
    press(&mut app, KeyCode::Char('/'));
    app.paste("qui");
    press(&mut app, KeyCode::Tab);
    assert!(app.modal.is_none());
    assert_eq!("/quit", app.pane().draft.text());
    assert!(!app.quit);
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert!(app.quit);
}

#[test]
fn tab_inserts_paths_and_skills_in_the_draft() {
    let mut app = connected_app();
    let path = Choice::new("Cargo.toml", "", ChoiceKind::Path("Cargo.toml".into()));
    app.paste("inspect Car");
    press(&mut app, KeyCode::Tab);
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!("Tab opens path completion when there are no pending actions")
    };
    assert!(matches!(picker.kind, PickerKind::Paths(_)));
    assert_eq!(picker.query.text(), "Car");
    let ticket = picker.ticket;
    app.update(Update::Found(ticket, Ok((vec![path], String::new()))));
    // A new action while completing a path must not steal the next Tab.
    app.connection_problem = Some("offline".into());
    press(&mut app, KeyCode::Tab);
    assert_eq!("inspect Cargo.toml ", app.pane().draft.text());
    assert!(app.modal.is_none());
    assert!(app.composer_focused());
    press(&mut app, KeyCode::Tab);
    assert!(app.pane().contextual_focus.active);
    assert!(app.modal.is_none());
    press(&mut app, KeyCode::Esc);
    assert_eq!("inspect Cargo.toml ", app.pane().draft.text());

    let skill = Choice::new("/skill:review", "", ChoiceKind::Skill("review".into()));
    app.picker(PickerKind::Commands, vec![skill]);
    press(&mut app, KeyCode::Tab);
    assert_eq!("/skill:review inspect Cargo.toml ", app.pane().draft.text());
    assert!(app.modal.is_none());
    assert!(app.pending.is_empty());
}

#[test]
fn obsolete_message_commands_are_absent_from_picker() {
    let commands = Choice::commands();
    for name in ["/copy", "/source", "/notes", "/details", "/tools"] {
        assert!(commands.iter().all(|choice| choice.label != name), "{name}");
    }
}

#[test]
fn restart_requires_confirmation_and_preserves_draft_across_cancel_defer_and_success() {
    use kuku_client::local::ServiceIdentity;

    let mut app = connected_app();
    let selection = app.active.clone();
    app.pane_mut().draft.set_text("draft to keep".into());
    let identity = ServiceIdentity {
        endpoint: app.endpoint.clone().unwrap(),
        instance_id: "observed-instance".into(),
        pid: 1,
        data_dir: "fixture".into(),
        config_path: "fixture/config.toml".into(),
    };
    let confirm_dialog = |app: &mut App| {
        app.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        press(app, KeyCode::Char('/'));
        app.paste("restart-service");
        press(app, KeyCode::Enter);
        let Some(Job::PrepareRestart(ticket)) = app.effects.pop() else {
            panic!("restart must start with the identity check");
        };
        app.update(Update::RestartPrepared(ticket, Ok(identity.clone())));
        assert!(
            matches!(&app.modal, Some(Modal::Picker(picker)) if picker.kind == PickerKind::Restart && picker.selected == 1)
        );
    };
    press(&mut app, KeyCode::BackTab);
    assert!(app.composer_focused());
    assert!(!app.restarting);
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::PrepareRestart(_) | Job::Restart(_)))
    );
    confirm_dialog(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(!app.restarting);
    assert_eq!("draft to keep", app.pane().draft.text());

    for outcome in [
        crate::jobs::Restarted::Busy("active work".into()),
        crate::jobs::Restarted::Ready,
    ] {
        confirm_dialog(&mut app);
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.effects.pop(), Some(Job::Restart(expected)) if *expected == identity));
        assert!(app.restarting);
        app.update(Update::Restarted(Ok(outcome)));
        assert_eq!("draft to keep", app.pane().draft.text());
        assert_eq!(selection, app.active);
        assert!(!app.restarting);
    }
}

#[test]
fn editing_a_message_preserves_the_attachment_and_the_prior_draft() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    let text = "Compare the label [Image #1] with this [Image #1]";
    insert_message(
        &mut app,
        31,
        HistoryKind::User,
        text,
        json!({}).as_object().unwrap().clone(),
    );
    let marker = kuku_client::ImageMarker {
        offset: "Compare the label [Image #1] with this ".len(),
        label: "[Image #1]".into(),
    };
    app.paste("Write this separately");
    app.browse_message_edits(None);
    press(&mut app, KeyCode::Enter);
    let Some(Job::RewindSource(selection, ticket, event_id)) = app.effects.pop() else {
        panic!("enter requests the complete message");
    };
    app.update(Update::RewindSource(
        selection,
        ticket,
        event_id,
        Ok(kuku_client::MessageDraft {
            text: text.into(),
            images: vec![kuku_client::ImageAttachment {
                marker: marker.clone(),
                data: "encoded-fixture".into(),
                transparent: false,
                source_dir: None,
            }],
        }),
    ));
    assert_eq!(
        app.pane().draft.atom_range(&marker.label),
        marker.range_in(text)
    );
    assert_eq!(app.pane().attached_images().count(), 1);
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.pane().attached_images().count(), 0);
    assert!(app.pane().draft.text().contains("[Image #1]"));
    press(&mut app, KeyCode::Esc);
    assert_eq!("Write this separately", app.pane().draft.text());
    assert!(app.pending.is_empty());
}
