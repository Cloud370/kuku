use crossterm::event::{KeyCode, KeyModifiers};
use kuku_client::{
    Action, ForwardHistoryPage, HistoryEntry, HistoryKind, HistoryPage, RewindGroup,
};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

use super::{app, click, key, render, screen, snapshot};
use crate::app::App;
use crate::jobs::{Job, LoadedHistory, Update};
use crate::transcript::HistoryRequest;

fn load_snapshot(app: &mut App, status: &str) {
    let state = snapshot(app, status, json!(null), json!(null));
    app.update(Update::Loaded(
        app.selection(),
        state,
        HistoryPage {
            entries: Vec::new(),
            rewind_groups: Vec::new(),
            next_before: None,
        },
    ));
    app.effects.clear();
}

fn open_thinking_notes(app: &mut App) -> crate::transcript::DetailKey {
    let agent = app.active.agent.clone();
    app.pane_mut().transcript.apply(
        HistoryEntry {
            id: 11,
            agent,
            turn: Some(1),
            kind: HistoryKind::Assistant,
            text: Some("answer".into()),
            source: None,
            turn_summary: None,
            details: [("reasoning_preview".into(), json!("published thought"))]
                .into_iter()
                .collect(),
        },
        None,
    );
    app.pane_mut().transcript.project(82, 20);
    let key = app.pane().transcript.latest_notes().unwrap();
    assert!(app.toggle_transcript_detail(&key));
    key
}

#[test]
fn escape_closes_thinking_notes_before_running_interrupt_or_idle_rewind() {
    let mut running = app();
    load_snapshot(&mut running, "running");
    let running_notes = open_thinking_notes(&mut running);
    running.effects.clear();
    key(&mut running, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!running.pane().transcript.note_is_open(&running_notes));
    assert!(!running.effects.iter().any(|job| matches!(job,
        Job::Save(command) if matches!(command.action, Action::Cancel { .. } | Action::Interrupt { .. })
    )));
    assert!(running.rewind_armed.is_none());

    key(&mut running, KeyCode::Esc, KeyModifiers::NONE);
    assert!(running.effects.iter().any(|job| matches!(job,
        Job::Save(command) if matches!(command.action, Action::Interrupt { execution_id: 49, .. })
    )));

    let mut idle = app();
    load_snapshot(&mut idle, "idle");
    let idle_notes = open_thinking_notes(&mut idle);
    idle.effects.clear();
    key(&mut idle, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!idle.pane().transcript.note_is_open(&idle_notes));
    assert!(idle.effects.is_empty());
    assert!(idle.rewind_armed.is_none());
}

#[test]
fn history_metrics_dock_tracks_the_actual_visible_summary_row_across_scroll_and_resize() {
    let mut app = app();
    load_snapshot(&mut app, "idle");
    let first = (1..=28)
        .map(|n| format!("First reply paragraph {n:02}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    for value in [
        json!({"id":1,"agent":"main","type":"user","source":{"kind":"user"},"turn":1,"turn_number":1,"text":"First task"}),
        json!({"id":2,"agent":"main","type":"assistant","turn":1,"turn_number":1,"text":first}),
        json!({"id":3,"agent":"main","type":"turn_summary","turn":1,"turn_number":1,"turn_summary":{"tool_calls":17}}),
        json!({"id":4,"agent":"main","type":"user","source":{"kind":"user"},"turn":2,"turn_number":2,"text":"Second task"}),
        json!({"id":5,"agent":"main","type":"assistant","turn":2,"turn_number":2,"text":"Second reply"}),
        json!({"id":6,"agent":"main","type":"turn_summary","turn":2,"turn_number":2,"turn_summary":{"tool_calls":29}}),
    ] {
        app.pane_mut()
            .transcript
            .apply(serde_json::from_value(value).unwrap(), None);
    }
    let history_row = |painted: &str| {
        painted
            .lines()
            .find(|row| row.contains("Reading history"))
            .expect("history hint stays available")
            .to_owned()
    };
    let initial = screen(&mut app, 128, 90);
    assert_eq!(1, initial.matches("17 tools").count());
    assert_eq!(1, initial.matches("29 tools").count());
    assert!(!initial.contains("Reading history"));

    // Both turns fit, but scrolling up explicitly selects history mode.
    app.scroll(-100);
    let at_top = app.pane().transcript.reading_anchor().cloned();
    let short = screen(&mut app, 128, 14);
    assert!(history_row(&short).contains("17 tools"), "{short}");
    assert_eq!(1, short.matches("17 tools").count());
    assert!(!short.contains("29 tools"));
    let tall = screen(&mut app, 128, 90);
    assert!(!history_row(&tall).contains("17 tools"), "{tall}");
    assert_eq!(1, tall.matches("17 tools").count());
    assert_eq!(1, tall.matches("29 tools").count());
    assert_eq!(at_top.as_ref(), app.pane().transcript.reading_anchor());
    assert_eq!(short, screen(&mut app, 128, 14));
    assert_eq!(at_top.as_ref(), app.pane().transcript.reading_anchor());

    // Cross the exact row boundary, including when the stats row would have
    // been hidden underneath the overlaid dock on this short screen.
    let mut visible_footer = false;
    for _ in 0..80 {
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        let painted = screen(&mut app, 128, 14);
        assert!(app.pane().transcript.is_reading());
        assert_eq!(1, painted.matches("17 tools").count(), "{painted}");
        if !history_row(&painted).contains("17 tools") {
            visible_footer = true;
            break;
        }
    }
    assert!(
        visible_footer,
        "scroll should bring the first summary into view"
    );
    let footer_anchor = app.pane().transcript.reading_anchor().cloned();
    assert!(!history_row(&screen(&mut app, 128, 90)).contains("17 tools"));
    assert_eq!(
        footer_anchor.as_ref(),
        app.pane().transcript.reading_anchor()
    );
    assert!(!history_row(&screen(&mut app, 128, 14)).contains("17 tools"));
    assert_eq!(
        footer_anchor.as_ref(),
        app.pane().transcript.reading_anchor()
    );
    key(&mut app, KeyCode::Up, KeyModifiers::NONE);
    let dock_again = screen(&mut app, 128, 14);
    assert!(
        history_row(&dock_again).contains("17 tools"),
        "{dock_again}"
    );
    assert_eq!(1, dock_again.matches("17 tools").count());

    key(&mut app, KeyCode::End, KeyModifiers::CONTROL);
    let latest = screen(&mut app, 128, 90);
    assert!(!app.pane().transcript.is_reading());
    assert!(!latest.contains("Reading history"));
    assert_eq!(1, latest.matches("17 tools").count());
    assert_eq!(1, latest.matches("29 tools").count());
}

#[test]
fn clicking_the_top_and_bottom_turns_moves_to_their_own_boundaries() {
    use super::buffer_rows;
    let mut app = app();
    load_snapshot(&mut app, "idle");
    app.pane_mut().draft.set_text("pending draft".into());
    for turn in 1..=3 {
        let text = (1..=22)
            .map(|row| format!("Reply {turn} row {row:02}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        for value in [
            json!({"id":turn*3-2,"agent":"main","type":"user","source":{"kind":"user"},"turn":turn*10,"turn_number":turn,"text":format!("Task {turn}")}),
            json!({"id":turn*3-1,"agent":"main","type":"assistant","turn":turn*10,"turn_number":turn,"text":text}),
            json!({"id":turn*3,"agent":"main","type":"turn_summary","turn":turn*10,"turn_number":turn,"turn_summary":{"tool_calls":turn}}),
        ] {
            app.pane_mut()
                .transcript
                .apply(serde_json::from_value(value).unwrap(), None);
        }
    }
    for width in [36, 106] {
        let mut terminal = Terminal::new(TestBackend::new(width, 25)).unwrap();
        screen(&mut app, width, 25);
        app.scroll(-500);
        for edge in [0, 1] {
            for _ in 0..100 {
                terminal.draw(|frame| render(frame, &mut app)).unwrap();
                let [top, bottom] = app.text_selection.turn_hits;
                if top.is_some_and(|(_, e)| e.turn == 10)
                    && bottom.is_some_and(|(_, e)| e.turn == 20)
                {
                    break;
                }
                app.scroll(1);
            }
            let buffer = terminal.backend().buffer();
            let [Some((top, first)), Some((bottom, last))] = app.text_selection.turn_hits else {
                panic!("{buffer:?}")
            };
            assert_eq!((first.turn, last.turn), (10, 20));
            let text = buffer_rows(buffer).collect::<Vec<_>>();
            assert!(text[top.y as usize].contains("↑ Turn 1"), "{text:?}");
            assert!(text[bottom.y as usize].contains("↓ Turn 2"), "{text:?}");
            assert!(text[usize::from(top.y) - 1].contains("kuku"), "{text:?}");
            assert!(
                text[top.y as usize].contains("Click to go to start"),
                "{text:?}"
            );
            assert!(
                text[bottom.y as usize].contains(if width >= 100 {
                    "Click to go to end"
                } else {
                    "  End "
                }),
                "{text:?}"
            );
            assert_eq!(bottom.right(), app.reading_area.x);
            assert_eq!(top.x, bottom.x);
            assert!(top.right() >= app.reading_area.right());
            let hit = [top, bottom][edge];
            // Padding belongs to the target too, right up to the adjacent control.
            click(&mut app, buffer, (hit.right() - 1, hit.y));
            let painted = screen(&mut app, width, 25);
            assert!(
                painted.contains(["Task 1", "Reply 2 row 22"][edge]),
                "{painted}"
            );
            assert_eq!(app.pane().draft.text(), "pending draft");
        }
        // No wheel input between clicks. The lower row goes to the next
        // end, then the upper row walks backward through all three starts.
        let mut positions = [None; 2];
        for (edge, expected) in [
            (1, "Reply 3 row 22"),
            (0, "Task 3"),
            (0, "Task 2"),
            (0, "Task 1"),
        ] {
            terminal.draw(|frame| render(frame, &mut app)).unwrap();
            let (area, _) = app.text_selection.turn_hits[edge].unwrap();
            let point = *positions[edge].get_or_insert((area.x, area.y));
            assert_eq!(point, (area.x, area.y));
            click(&mut app, terminal.backend().buffer(), point);
            let painted = screen(&mut app, width, 25);
            assert!(painted.contains(expected), "{painted}");
            assert_eq!(app.pane().draft.text(), "pending draft");
            if edge == 1 {
                assert!(app.text_selection.turn_hits[1].is_none());
            }
        }
        assert!(app.text_selection.turn_hits[0].is_none());
        app.jump_latest();
        screen(&mut app, width, 25);
        assert_eq!(app.text_selection.turn_hits, [None; 2]);
    }
}

fn page(first: u64, end: u64) -> HistoryPage {
    HistoryPage {
        entries: (first..end)
            .map(|id| {
                let turn = if id < 11 {
                    1
                } else if id < 230 {
                    2
                } else {
                    3
                };
                serde_json::from_value(json!({"id":id, "agent":"main", "type":"assistant",
                "turn":turn, "turn_number":turn, "text":format!("Step #{id}.")}))
                .unwrap()
            })
            .collect(),
        rewind_groups: vec![],
        next_before: (first > 1).then_some(first),
    }
}

fn click_turn(app: &mut App, edge: usize, turn: u64) {
    let mut terminal = Terminal::new(TestBackend::new(90, 26)).unwrap();
    let buffer = terminal.draw(|frame| render(frame, app)).unwrap().buffer;
    let (area, target) = app.text_selection.turn_hits[edge].expect("clickable turn");
    assert_eq!(target.turn, turn);
    click(app, buffer, (area.x, area.y));
}

fn finish_page(app: &mut App, expected: HistoryRequest, loaded: LoadedHistory) {
    let Some(Job::History(selection, request)) = app.effects.pop() else {
        panic!("missing page request {expected:?}");
    };
    assert_eq!(request, expected);
    app.update(Update::History(selection, request, Ok(loaded)));
}

#[test]
fn a_turn_jump_follows_pages_in_both_directions_until_the_next_turn() {
    let mut app = app();
    load_snapshot(&mut app, "idle");
    app.pane_mut().transcript.replace_recent(page(193, 241));
    screen(&mut app, 90, 26);
    app.scroll(-34);
    for (edge, turn, expected, paged) in [
        (0, 2, "Step #11.", true),
        (0, 2, "Step #1.", false),
        (1, 1, "Step #10.", false),
        (1, 1, "Step #229.", true),
        (1, 2, "Step #240.", false),
    ] {
        click_turn(&mut app, edge, turn);
        let mut pages = 0;
        while let Some(Job::History(selection, request)) = app.effects.pop() {
            pages += 1;
            assert!(pages <= 5, "the jump did not stop");
            let loaded = match request {
                HistoryRequest::Older(before) => LoadedHistory::Before(page(before - 48, before)),
                HistoryRequest::Newer(after) => {
                    let end = (after + 49).min(241);
                    LoadedHistory::After(ForwardHistoryPage {
                        page: page(after + 1, end),
                        next_after: (end < 241).then_some(end - 1),
                    })
                }
                _ => panic!("unexpected request {request:?}"),
            };
            app.update(Update::History(selection, request, Ok(loaded)));
        }
        let text = screen(&mut app, 90, 26);
        assert!(
            (!paged || pages >= 2) && text.contains(expected),
            "pages={pages}: {text}"
        );
        if paged {
            assert!(
                !text.contains("Step #10.") && !text.contains("Step #230."),
                "{text}"
            );
        }
    }
}

#[test]
fn consecutive_turn_clicks_visit_a_late_answer_in_display_order() {
    let reply = |turn| {
        (0..30)
            .map(|row| format!("Reply {turn} row {row}"))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    let entries = [
        json!({"id":1,"agent":"main","turn":3,"turn_number":1,"type":"question",
            "request":{"id":"q1","tool_call_id":"ask"},"text":"Future language?"}),
        json!({"id":2,"agent":"main","turn":3,"turn_number":1,"type":"assistant","text":reply(1)}),
        json!({"id":3,"agent":"main","turn":8,"turn_number":2,"type":"assistant","text":reply(2)}),
        json!({"id":4,"agent":"main","turn":3,"turn_number":1,"type":"question_reply",
            "request_id":"q1","text":"English","question_text":"Future language?"}),
        json!({"id":5,"agent":"main","turn":12,"turn_number":3,"type":"assistant","text":reply(3)}),
    ]
    .map(|entry| serde_json::from_value(entry).unwrap());
    for paged in [false, true] {
        let mut app = app();
        load_snapshot(&mut app, "idle");
        let mut history = HistoryPage {
            entries: entries.to_vec(),
            rewind_groups: vec![],
            next_before: None,
        };
        let older = paged.then(|| HistoryPage {
            entries: history.entries.drain(..3).collect(),
            rewind_groups: vec![],
            next_before: None,
        });
        history.next_before = paged.then_some(4);
        app.pane_mut().transcript.replace_recent(history);
        screen(&mut app, 90, 26);
        app.scroll(-2);
        click_turn(&mut app, 0, 12);
        assert!(screen(&mut app, 90, 26).contains("Reply 3 row 0"));
        click_turn(&mut app, 0, 12);
        if let Some(older) = older {
            finish_page(
                &mut app,
                HistoryRequest::Older(4),
                LoadedHistory::Before(older),
            );
        }
        for (edge, turn, expected) in [
            (0, 3, "English"),
            (0, 8, "Reply 2 row 0"),
            (1, 3, "Reply 1 row 0"),
            (1, 3, "Reply 1 row 29"),
            (1, 8, "Reply 2 row 29"),
            (1, 3, "English"),
        ] {
            let text = screen(&mut app, 90, 26);
            assert!(text.contains(expected), "{text}");
            click_turn(&mut app, edge, turn);
        }
        assert!(screen(&mut app, 90, 26).contains("Reply 3 row 29"));
        assert!(app.text_selection.turn_hits[1].is_none());
    }
}

#[test]
fn editing_during_a_turn_jump_keeps_the_draft_focus_and_viewport() {
    for edge in [0, 1] {
        let mut app = app();
        load_snapshot(&mut app, "idle");
        app.pane_mut().transcript.replace_recent(page(80, 101));
        screen(&mut app, 90, 26);
        app.scroll(-4);
        let incoming = page(101, 102);
        app.pane_mut()
            .transcript
            .apply(incoming.entries[0].clone(), None);
        click_turn(&mut app, edge, 2);
        let mut terminal = Terminal::new(TestBackend::new(90, 26)).unwrap();
        let buffer = terminal
            .draw(|frame| render(frame, &mut app))
            .unwrap()
            .buffer;
        let area = app.composer_area;
        click(&mut app, buffer, (area.x, area.y));
        assert!(app.composer_focused());
        key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
        let anchor = app.pane().transcript.reading_anchor().cloned().unwrap();
        if edge == 0 {
            finish_page(
                &mut app,
                HistoryRequest::Older(80),
                LoadedHistory::Before(page(32, 80)),
            );
        } else {
            finish_page(
                &mut app,
                HistoryRequest::Newer(100),
                LoadedHistory::After(ForwardHistoryPage {
                    page: incoming,
                    next_after: None,
                }),
            );
        }
        screen(&mut app, 90, 26);
        assert_eq!(app.pane().transcript.reading_anchor(), Some(&anchor));
        assert!(app.composer_focused());
        assert_eq!(app.pane().draft.text(), "x");
        assert!(
            !app.effects
                .iter()
                .any(|job| matches!(job, Job::History(..)))
        );
    }
}

#[test]
fn turn_jumps_cross_rewind_cards_and_stop_at_the_last_committed_page() {
    let group = |target_event_id| RewindGroup {
        rewind_event_id: target_event_id + 1,
        target_event_id,
        agent: "main".into(),
        turn_number: None,
    };
    let mut app = app();
    load_snapshot(&mut app, "idle");
    let mut history = page(212, 230);
    history.rewind_groups.push(group(210));
    history.next_before = Some(210);
    app.pane_mut().transcript.replace_recent(history);
    screen(&mut app, 90, 26);
    app.scroll(-4);
    click_turn(&mut app, 0, 2);
    finish_page(
        &mut app,
        HistoryRequest::Older(210),
        LoadedHistory::Before(page(1, 11)),
    );
    assert!(screen(&mut app, 90, 26).contains("Step #212."));
    click_turn(&mut app, 0, 2);
    assert!(screen(&mut app, 90, 26).contains("Step #1."));

    click_turn(&mut app, 1, 1);
    click_turn(&mut app, 1, 1);
    assert!(screen(&mut app, 90, 26).contains("Step #229."));
    assert!(app.text_selection.turn_hits[1].is_none());
    app.pane_mut().transcript.live(
        231,
        Some(3),
        Some(3),
        &json!({"type":"text","content":"streaming"}),
    );
    screen(&mut app, 90, 26);
    assert!(app.text_selection.turn_hits[1].is_none());
    let last = page(232, 233);
    app.pane_mut()
        .transcript
        .apply(last.entries[0].clone(), Some(231));
    click_turn(&mut app, 1, 2);
    let group_only = HistoryPage {
        entries: vec![],
        rewind_groups: vec![group(230)],
        next_before: None,
    };
    for (after, page, next_after) in [(229, group_only, Some(230)), (230, last, None)] {
        finish_page(
            &mut app,
            HistoryRequest::Newer(after),
            LoadedHistory::After(ForwardHistoryPage { page, next_after }),
        );
    }
    assert!(screen(&mut app, 90, 26).contains("Step #232."));
    assert!(app.text_selection.turn_hits[1].is_none());
    assert!(app.pane().transcript.is_reading());
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::History(..)))
    );
}
