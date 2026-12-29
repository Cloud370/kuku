use crossterm::event::{Event, KeyCode, KeyModifiers};
use ratatui::style::{Color, Modifier};
use ratatui::{Terminal, backend::TestBackend};
use serde_json::json;

use crate::menu::{Choice, PickerKind};

use super::{app, cell, click, key, render, text_position};

#[test]
fn message_list_aligns_previews_and_keeps_only_the_selected_row_highlighted() {
    let mut app = app();
    for entry in [
        json!({"id": 1, "agent":"main", "type":"user", "source":{"kind":"user"}, "turn": 1, "text":"Question"}),
        json!({"id": 2, "agent":"main", "type":"user", "source":{"kind":"result","identity":{"agent":"review","request":"delegate:123","status":"completed"}}, "turn": 1, "text":"## Checks finished"}),
        json!({"id": 3, "agent":"main", "type":"assistant", "turn":1, "text":"**Conclusion**"}),
    ] {
        app.pane_mut()
            .transcript
            .apply(serde_json::from_value(entry).unwrap(), None);
    }
    app.open_messages_picker();
    let mut terminal = Terminal::new(TestBackend::new(112, 12)).unwrap();
    let frame = terminal.draw(|frame| render(frame, &mut app)).unwrap();
    let buffer = frame.buffer;
    let (x, selected) = text_position(buffer, "Conclusion");
    let (label, row) = text_position(buffer, "@review");
    assert_eq!((x, selected + 1), text_position(buffer, "Checks finished"));
    assert_eq!((x, selected + 2), text_position(buffer, "Question"));
    assert_eq!(row, selected + 1);
    assert_eq!(buffer[(label, row)].fg, crate::theme::MODEL);
    assert_eq!(buffer[(label, row + 1)].fg, crate::theme::USER);
    for col in label..x + 20 {
        assert_eq!(
            buffer[(col, selected)].bg,
            crate::theme::focused_row().bg.unwrap()
        );
        assert_eq!(buffer[(col, row)].bg, crate::theme::INPUT);
    }
}

#[test]
fn focus_aligns_roles_and_diffs_and_reveals_local_clocks_in_details() {
    let mut app = app();
    for mut entry in [
        json!({"id": 1, "type": "user","source":{"kind":"user"}, "turn": 1, "turn_number": 1, "text": "甲", "ts": "2026-11-23T09:00:00+08:00"}),
        json!({"id": 2, "type": "tool_call", "turn": 1, "tool_call_id": "edit", "tool": "edit_file", "args": {"path": "guide.md"}, "ts": "2026-11-23T01:00:01Z"}),
        json!({"id": 3, "type": "tool_result", "turn": 1, "tool_call_id": "edit", "tool": "edit_file", "status": "ok", "ts": "2026-11-23T01:00:01.024Z", "structured": {"kind": "file_edit", "path": "guide.md", "change": {
            "added_lines": 1, "removed_lines": 1, "preview": "-先\n+后", "preview_line_numbers": [7, 7],
        }}}),
        json!({"id": 4, "type": "compaction", "turn": 1, "request_id": "compact-1", "status": "completed", "elapsed_ms": 2340, "ts": "2026-11-23T01:00:04Z"}),
        json!({"id": 5, "type": "assistant", "turn": 1, "text": "乙\n\n```rust\nfn main() {}\n```", "ts": "2026-11-23T01:00:07Z"}),
        json!({"id": 6, "type": "turn_summary", "turn": 1, "turn_summary": {"tool_calls": 1}}),
        json!({"id": 7, "type": "user","source":{"kind":"user"}, "turn": 2, "turn_number": 2, "text": "丙"}),
        json!({"id": 8, "type": "assistant", "turn": 2, "text": "丁"}),
    ] {
        entry["agent"] = json!("main");
        if entry["turn"] == 1 {
            entry["turn_started_at_ms"] = json!(1_795_395_600_000u64);
        }
        app.pane_mut()
            .transcript
            .apply(serde_json::from_value(entry).unwrap(), None);
    }
    let mut terminal = Terminal::new(TestBackend::new(96, 44)).unwrap();
    let frame = terminal.draw(|frame| render(frame, &mut app)).unwrap();
    let buffer = frame.buffer;
    let session = crate::theme::session_area(buffer.area);
    let left = session.x;
    let x = left + 4;
    let (_, compaction) = text_position(buffer, "Context compacted");
    let (_, edit) = text_position(buffer, "guide.md");
    let (_, reply) = cell(buffer, "乙");
    let (_, first_summary) = text_position(buffer, "1 tool");
    let (_, second_turn) = text_position(buffer, "Turn 2");
    let (_, first_prompt) = cell(buffer, "甲");
    let (_, last_reply) = cell(buffer, "丁");
    let (_, paragraph) = cell(buffer, "乙");
    let (_, code_title) = text_position(buffer, "rust");
    let (code_x, code_y) = text_position(buffer, "fn main");
    let (right_edge, bottom) = cell(buffer, "╯");
    let left_edge = (left + 1..right_edge)
        .find(|&col| buffer[(col, bottom)].symbol() == "╰")
        .unwrap();
    assert!(paragraph + 1 < code_title);
    assert_eq!("✦", buffer[(left, paragraph)].symbol());
    for y in paragraph + 1..=bottom {
        assert_eq!(" ", buffer[(left, y)].symbol(), "continuation at row {y}");
    }
    assert_eq!(crate::theme::CODE_BACKGROUND, buffer[(code_x, code_y)].bg);
    for y in first_prompt..=last_reply {
        let background = if y > first_summary && y < second_turn {
            Color::Reset
        } else if y == second_turn {
            crate::theme::TURN_CARD
        } else {
            crate::theme::SURFACE
        };
        for x in session.left()..session.right() {
            let expected =
                if (code_title..=bottom).contains(&y) && (left_edge..=right_edge).contains(&x) {
                    crate::theme::CODE_BACKGROUND
                } else {
                    background
                };
            assert_eq!(expected, buffer[(x, y)].bg, "background at {x},{y}");
        }
    }
    for (text, mark) in [("甲", "▎"), ("乙", "✦"), ("丙", "▎"), ("丁", "✦")] {
        let (column, y) = cell(buffer, text);
        assert_eq!(column, left + 2);
        assert_eq!(mark, buffer[(left, y)].symbol());
        assert_eq!(crate::theme::ACCENT, buffer[(left, y)].fg);
        assert_eq!(" ", buffer[(left - 2, y)].symbol());
        assert_ne!("│", buffer[(x, y)].symbol());
    }
    let (removed, removed_row) = cell(buffer, "先");
    let (added, added_row) = cell(buffer, "后");
    for (column, row, marker, color) in [
        (removed, removed_row, "-", crate::theme::ERROR),
        (added, added_row, "+", crate::theme::SUCCESS),
    ] {
        assert_eq!(" ", buffer[(left, row)].symbol());
        assert_eq!("│", buffer[(x, row)].symbol());
        assert_eq!("7", buffer[(column - 4, row)].symbol());
        assert_eq!(marker, buffer[(column - 2, row)].symbol());
        assert_eq!(color, buffer[(column - 2, row)].fg);
        assert_eq!(" ", buffer[(column - 1, row)].symbol());
    }
    for (heading, mark) in [(edit, "▸"), (compaction, "▸"), (reply, "✦")] {
        assert_eq!(mark, buffer[(left, heading)].symbol());
        assert!(
            (session.left()..session.right()).all(|x| buffer[(x, heading - 1)].symbol() == " ")
        );
    }
    assert!(super::buffer_rows(buffer).all(|row| !row.contains("T+")));
    assert_eq!(" ", buffer[(x, second_turn - 1)].symbol());
    assert_eq!(Color::Reset, buffer[(x, second_turn - 1)].bg);

    key(&mut app, KeyCode::Char('o'), KeyModifiers::CONTROL);
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let (_, edit) = text_position(buffer, "guide.md");
    let (_, compaction) = text_position(buffer, "Context compacted");
    let (_, reply) = cell(buffer, "乙");
    let clock = |second| {
        let utc = time::OffsetDateTime::parse(
            &format!("2026-11-23T01:00:{second:02}Z"),
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap();
        let (stamp, suffix) = match time::UtcOffset::local_offset_at(utc) {
            Ok(offset) => (utc.to_offset(offset), ""),
            Err(_) => (utc, "Z"),
        };
        format!(
            "{:02}:{:02}:{:02}{suffix}",
            stamp.hour(),
            stamp.minute(),
            stamp.second()
        )
    };
    for (heading, second, metric) in [
        (edit, 0, "T+0s"),
        (compaction, 1, "T+1s · 24ms"),
        (reply, 4, "T+4s · 2.3s"),
    ] {
        let (column, row) = text_position(buffer, &format!("{} · {metric}", clock(second)));
        assert_eq!((left + 2, heading - 2), (column, row));
    }
    assert!(super::buffer_rows(buffer).all(|row| !row.contains(&clock(7))));
}

#[test]
fn spacious_composer_and_picker_use_responsive_insets() {
    let mut app = app();
    app.pane_mut().draft.insert("甲");
    let mut wide = Terminal::new(TestBackend::new(224, 32)).unwrap();
    let mut compact = Terminal::new(TestBackend::new(44, 12)).unwrap();
    let wide_frame = wide.draw(|frame| render(frame, &mut app)).unwrap();
    let (wide_x, wide_y) = cell(wide_frame.buffer, "甲");
    let session = crate::theme::session_area(wide_frame.buffer.area);
    assert_eq!(session.width, 114);
    assert_eq!(session.x, wide_frame.buffer.area.right() - session.right());
    assert_eq!(wide_x, session.x + 3);
    assert_eq!("│", wide_frame.buffer[(session.x, wide_y)].symbol());
    assert_eq!(
        crate::theme::INPUT,
        wide_frame.buffer[(session.right() - 1, wide_y)].bg
    );
    assert_eq!(
        Color::Reset,
        wide_frame.buffer[(session.right(), wide_y)].bg
    );
    assert_eq!(
        wide_frame.buffer[(wide_x, wide_y + 1)].bg,
        crate::theme::INPUT
    );
    assert_eq!(wide_frame.buffer[(wide_x, wide_y + 1)].symbol(), " ");
    assert_ne!(
        wide_frame.buffer[(wide_x, wide_y + 2)].bg,
        crate::theme::INPUT
    );
    let compact_frame = compact.draw(|frame| render(frame, &mut app)).unwrap();
    let (compact_x, compact_y) = cell(compact_frame.buffer, "甲");
    assert!(compact_x < wide_x);
    assert_eq!(compact_y, 9);

    app.picker(PickerKind::Commands, Choice::commands());
    let frame = wide.draw(|frame| render(frame, &mut app)).unwrap();
    let (x, y) = cell(frame.buffer, "›");
    assert_eq!(x, wide_x);
    assert_eq!(" ", frame.buffer[(x + 1, y)].symbol());
    assert_eq!(frame.buffer[(x, y)].bg, frame.buffer[(x - 1, y)].bg);
    assert_ne!(frame.buffer[(x, y)].bg, frame.buffer[(x - 2, y)].bg);
    assert!(!frame.buffer[(x, y)].modifier.contains(Modifier::DIM));
    assert!(!frame.buffer[(0, 0)].modifier.contains(Modifier::DIM));
}

#[test]
fn wide_session_centers_next_to_the_sidebar_and_keeps_messages_clickable() {
    let mut app = app();
    app.sidebar.show = Some(true);
    app.pane_mut().draft.insert("draft");
    app.pane_mut().transcript.apply(
        serde_json::from_value(json!({
            "id": 1, "agent": "main", "type": "user", "source": {"kind": "user"},
            "turn": 1, "text": "First prompt"
        }))
        .unwrap(),
        None,
    );
    let mut terminal = Terminal::new(TestBackend::new(223, 32)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let (x, y) = text_position(buffer, "draft");
    let sidebar = (0..buffer.area.width)
        .find(|&column| buffer[(column, y)].bg == crate::theme::SIDEBAR)
        .unwrap();
    let left = x - 3;
    assert_eq!(left, (sidebar - 114) / 2);
    assert_eq!(text_position(buffer, "First prompt").0, left + 2);
    assert_eq!(app.transcript_area.0, 114);
    click(&mut app, buffer, text_position(buffer, "Messages"));
    assert!(
        matches!(&app.modal, Some(crate::app::Modal::Picker(p)) if p.kind == PickerKind::Messages)
    );
    assert_eq!(app.pane().draft.text(), "draft");
}

#[test]
fn composer_click_places_the_caret_in_scrolled_and_wrapped_unicode_text() {
    let mut app = app();
    let mut terminal = Terminal::new(TestBackend::new(30, 20)).unwrap();
    let prefix = "earlier\n".repeat(6) + &"x".repeat(24);
    app.pane_mut()
        .draft
        .insert(&format!("{prefix}中文e\u{301}👨‍👩‍👧‍👦end"));
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let (x, y) = cell(buffer, "中");
    assert!(y > app.composer_area.y);
    app.event(
        Event::Resize(buffer.area.width, buffer.area.height + 8),
        buffer,
    );
    app.event(Event::Resize(buffer.area.width, buffer.area.height), buffer);
    click(&mut app, buffer, (x + 1, y));
    key(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    assert_eq!(
        app.pane().draft.text(),
        format!("{prefix}!中文e\u{301}👨‍👩‍👧‍👦end")
    );
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let point = cell(buffer, "👨‍👩‍👧‍👦");
    click(&mut app, buffer, point);
    key(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
    assert_eq!(
        app.pane().draft.text(),
        format!("{prefix}!中文e\u{301}?👨‍👩‍👧‍👦end")
    );
}
