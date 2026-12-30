use crossterm::event::{KeyCode, KeyModifiers};
use kuku_client::Error;
use kuku_client::{Action, HistoryPage, Input, QueuedInput, Receipt, RewindGroup, Timing};
use serde_json::json;

use super::{app, click, key, render, screen};
use crate::app::{KeyboardFocus, Modal};
use crate::config::StatusLineSettings;
use crate::contextual::{ContextControl, PendingCommandIdentity, PendingCommandKind};
use crate::jobs::{Job, Update};
use crate::menu::PickerKind;
use crate::statusline::StatusLine;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use unicode_width::UnicodeWidthStr;

fn load_snapshot(app: &mut crate::app::App, status: &str, with_input: bool) {
    let mut snapshot = super::snapshot(app, status, json!(null), json!(null));
    if with_input {
        snapshot.agent.pending_inputs = 1;
        snapshot.pending.push(QueuedInput {
            input: Input::new("queued-command", app.active.agent.clone(), "waiting"),
            receipt: Receipt {
                command_id: "queued-command".into(),
                event_id: 53,
                agent: app.active.agent.clone(),
            },
        });
    }
    app.update(Update::Loaded(
        app.selection(),
        snapshot,
        HistoryPage {
            entries: Vec::new(),
            rewind_groups: Vec::new(),
            next_before: None,
        },
    ));
    app.effects.clear();
}

#[test]
fn inline_answer_separates_scrolling_question_focused_editor_and_actions() {
    let mut app = app();
    let text = "Which target?\nReview the proposed approach.\nConfirm each necessary check.\nKeep any existing local changes.\nDo not modify unrelated files.\nPlease choose the final verification.\nFinal check?";
    let request =
        json!({"id":"question-inline","agent":"main","turn":1,"tool_call_id":"ask","text":text});
    let waiting = super::snapshot(&app, "waiting", request.clone(), json!(null));
    let history = serde_json::from_value(json!({
        "id":42,"agent":"main","turn":1,"type":"question","request":request,"text":text
    }))
    .unwrap();
    app.update(Update::Loaded(
        app.selection(),
        waiting,
        HistoryPage {
            entries: vec![history],
            rewind_groups: vec![],
            next_before: None,
        },
    ));
    app.pane_mut().draft.insert("independent main draft");
    let pending = screen(&mut app, 82, 28);
    assert_eq!(1, pending.matches("Final check?").count(), "{pending}");
    assert!(
        pending.contains("main · Decision required · Tab Reply"),
        "{pending}"
    );

    let mut terminal = Terminal::new(TestBackend::new(82, 28)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let point = (app.request_area.x, app.request_area.y);
    click(&mut app, buffer, point);
    assert!(
        matches!(&app.modal, Some(Modal::Prompt(prompt)) if matches!(&prompt.kind, crate::menu::PromptKind::Question { request, .. } if request.id == "question-inline"))
    );
    let wide = screen(&mut app, 82, 28);
    assert_eq!(wide.matches("Which target?").count(), 1, "{wide}");
    for marker in [
        "Question · main",
        "Which target?",
        "Final check?",
        "Type your reply",
        "Enter reply",
        "Esc back",
    ] {
        assert!(wide.contains(marker), "{marker} missing in\n{wide}");
    }

    let mut terminal = Terminal::new(TestBackend::new(26, 15)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let label = super::text_position(buffer, "Type your reply");
    assert_eq!(buffer[label].bg, crate::theme::focused_row().bg.unwrap());
    let cursor = terminal.get_cursor_position().unwrap();
    assert_eq!((cursor.x, cursor.y), label);
    let narrow = screen(&mut app, 26, 15);
    for marker in [
        "Which target?",
        "Type your reply",
        "Enter reply",
        "Esc back",
        "PgUp/PgDn",
    ] {
        assert!(narrow.contains(marker), "{marker} missing in\n{narrow}");
    }
    for _ in 0..8 {
        key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
        let view = screen(&mut app, 26, 15);
        if view.contains("Final check?") {
            break;
        }
    }
    let end = screen(&mut app, 26, 15);
    assert!(
        end.contains("Final check?") && end.contains("Type your reply"),
        "{end}"
    );
    assert!(
        end.contains("Enter reply") && end.contains("Esc back"),
        "{end}"
    );

    key(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!("independent main draft", app.pane().draft.text());
    assert!(app.composer_focused());
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let point = (app.request_area.x, app.request_area.y);
    click(&mut app, buffer, point);
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt)) if prompt.editor.text() == "a"));
    let restored = screen(&mut app, 26, 15);
    assert!(
        restored.contains("Which target?") && restored.contains("+  a"),
        "{restored}"
    );
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|effect| matches!(effect,
        Job::Save(command) if matches!(&command.action, Action::ReplyQuestion { request_id, text }
            if request_id == "question-inline" && text == "a")
    )));
    assert_eq!("independent main draft", app.pane().draft.text());
}

#[test]
fn question_clicks_select_wrapped_options_without_sending_or_replacing_a_draft() {
    let mut app = app();
    let request = json!({
        "id":"choose-report", "agent":"main", "turn":1, "tool_call_id":"ask",
        "text":"Which report?", "options":["Summary","0123456789012345678901234567890123456789 final"]
    });
    let waiting = super::snapshot(&app, "waiting", request, json!(null));
    app.update(Update::Loaded(
        app.selection(),
        waiting,
        HistoryPage {
            entries: vec![],
            rewind_groups: vec![],
            next_before: None,
        },
    ));
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    app.effects.clear();
    let mut terminal = Terminal::new(TestBackend::new(40, 30)).unwrap();
    let mut click_label = |app: &mut crate::app::App, label| {
        let buffer = terminal.draw(|frame| render(frame, app)).unwrap().buffer;
        click(app, buffer, super::text_position(buffer, label));
    };
    let choice = |app: &crate::app::App| {
        let crate::menu::PromptKind::Question { choice, .. } = app.question_prompt().unwrap().kind
        else {
            panic!("expected a question")
        };
        choice
    };
    assert_eq!(choice(&app), None);
    click_label(&mut app, "final");
    assert_eq!(choice(&app), Some(1));
    click_label(&mut app, "Or type");
    assert_eq!(choice(&app), None);
    click_label(&mut app, "Summary");
    assert_eq!(choice(&app), Some(0));
    key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    click_label(&mut app, "final");
    assert_eq!(choice(&app), None);
    assert_eq!(app.question_prompt().unwrap().editor.text(), "x");
    assert!(!app.effects.iter().any(|job| matches!(job, Job::Save(_))));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|job| matches!(job,
        Job::Save(command) if matches!(&command.action, Action::ReplyQuestion { text, .. } if text == "x")
    )));
}

#[test]
fn history_confirmation_previews_only_verified_file_effects() {
    let mut app = app();
    let prompt = "Inspect the import and keep the original evidence for the next report.";
    app.review_history_jump(
        serde_json::from_value(json!({
            "event_id": 80, "can_continue": true, "turn": 41, "number": 42,
            "preview": prompt, "current_branch": true, "prompt_event_id": 50,
        }))
        .unwrap(),
    );
    let selection = app.selection();

    for (width, height) in [(100, 32), (60, 15)] {
        let rendered = screen(&mut app, width, height);
        assert!(rendered.contains("Switch to Turn 42"));
        assert!(rendered.contains("Checking file versions"));
        assert!(rendered.contains("write_file and edit_file"));
        assert!(rendered.contains("Script and shell changes"));
        assert_eq!(1, rendered.matches("Inspect the import").count());
    }
    let ticket = app
        .effects
        .iter()
        .find_map(|job| match job {
            Job::FileRewindPreview(_, ticket, 80) => Some(*ticket),
            _ => None,
        })
        .unwrap();
    app.update(Update::FileRewindPreview(
        selection,
        ticket,
        Ok(kuku_client::FileRewindPreview {
            fingerprint: "approved".into(),
            changes: vec![kuku_client::FileRewindChange {
                path: "report.txt".into(),
                remove: false,
                lines: Some((1, 2)),
            }],
            skipped: vec!["external.txt".into()],
        }),
    ));
    let rendered = screen(&mut app, 100, 32);
    assert!(rendered.contains("[x] Restore files changed after this turn"));
    assert!(rendered.contains("report.txt"));
    assert!(rendered.contains("Restore   +1 −2"));
    assert!(rendered.contains("external.txt"));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|job| matches!(job, Job::Save(command) if matches!(
        &command.action, Action::HistoryJump { target_event_id: 80, file_restore: Some(value) } if value == "approved"
    ))));
}

#[test]
fn history_confirmation_with_no_restorable_files_still_switches() {
    let mut app = app();
    app.review_history_jump(
        serde_json::from_value(json!({
            "event_id": 80, "can_continue": true, "turn": 41, "number": 42,
            "preview": "Earlier message", "current_branch": true,
        }))
        .unwrap(),
    );
    let (selection, ticket) = app
        .effects
        .iter()
        .find_map(|job| match job {
            Job::FileRewindPreview(selection, ticket, 80) => Some((selection.clone(), *ticket)),
            _ => None,
        })
        .unwrap();
    app.update(Update::FileRewindPreview(
        selection,
        ticket,
        Ok(kuku_client::FileRewindPreview {
            fingerprint: "empty-plan".into(),
            changes: Vec::new(),
            skipped: vec!["external.txt".into()],
        }),
    ));
    let rendered = screen(&mut app, 100, 32);
    assert!(rendered.contains("[ ] Restore files changed after this turn"));
    assert!(rendered.contains("No files to restore"));
    assert!(rendered.contains("external.txt"));
    assert!(rendered.contains("Enter Switch"));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert!(
        app.effects
            .iter()
            .any(|job| matches!(job, Job::Save(command) if matches!(
                &command.action, Action::HistoryJump { target_event_id: 80, file_restore: None }
            )))
    );
}

#[test]
fn focused_rewind_hint_uses_the_narrow_footer() {
    let mut app = super::app();
    app.pane_mut().transcript.replace_recent(HistoryPage {
        entries: Vec::new(),
        rewind_groups: vec![RewindGroup {
            rewind_event_id: 50,
            target_event_id: 0,
            agent: "main".into(),
            turn_number: Some(1),
        }],
        next_before: None,
    });
    app.pane_mut()
        .transcript
        .toggle_rewind_group(50)
        .expect("group expansion request");
    app.pane_mut().transcript.set_focused_rewind_group(Some(50));

    let width = 36;
    let hint = crate::ui::contextual::focused_hint(&app, width).expect("rewind hint");
    let lines: Vec<_> = hint
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect();
    assert!(lines[0].contains("Rewound · read-only"));
    assert!(lines[1].contains("browse") && lines[1].contains("Esc"));
    assert!(
        lines
            .iter()
            .all(|line| UnicodeWidthStr::width(line.as_str()) <= width)
    );
    for columns in [32, 33] {
        let view = screen(&mut app, columns, 20);
        assert!(view.contains("Esc input"), "{columns} columns:\n{view}");
    }
}

#[test]
fn continue_confirmation_is_transient_and_does_not_replace_an_error() {
    let mut app = app();
    for preserve_error in [false, true] {
        if preserve_error {
            app.problem("Persistent request error");
        }
        app.issue(app.active.clone(), Action::Advance);
        let command = super::saved_input(&app);
        app.update(Update::Sent(
            command.command_id.clone(),
            Ok(super::queued_receipt(&command, 80)),
        ));
        let notice = app.notice.as_ref().expect("continue feedback");
        if preserve_error {
            assert_eq!("Persistent request error", notice.text);
            assert!(notice.error && !notice.transient());
        } else {
            assert_eq!("Continue request received", notice.text);
            assert!(notice.transient() && notice.deadline().is_some());
            key(&mut app, KeyCode::Left, KeyModifiers::NONE);
            assert!(app.notice.is_none());
        }
    }
}

#[test]
fn contextual_escape_hints_remain_complete_at_32_and_33_columns() {
    for status in ["running", "idle"] {
        let mut app = app();
        load_snapshot(&mut app, status, false);
        if status == "idle" {
            app.connection_problem = Some("offline".into());
        }
        let control = app.contextual_controls().into_iter().next().unwrap();
        app.focus_context_control(control);
        for columns in [32, 33] {
            let view = screen(&mut app, columns, 20);
            assert!(view.contains("Esc back"), "{columns} columns:\n{view}");
            assert!(app.pane().contextual_focus.active);
        }
    }
}

#[test]
fn continue_receipt_for_a_previous_agent_keeps_the_current_feedback() {
    let mut app = app();
    app.issue(app.active.clone(), Action::Advance);
    let command = super::saved_input(&app);
    app.select(
        crate::app::Address::new(app.active.session.clone(), "reviewer".into()),
        true,
        "Reviewer".into(),
    );
    app.confirmation("Current Agent feedback");
    app.update(Update::Sent(
        command.command_id.clone(),
        Ok(super::queued_receipt(&command, 80)),
    ));
    assert_eq!("Current Agent feedback", app.notice.as_ref().unwrap().text);
}

fn pending_send(app: &mut crate::app::App) -> kuku_client::Command {
    app.pane_mut().exists = true;
    app.pane_mut().draft.set_text("pending send".into());
    app.send(Timing::Steer);
    let Some(Job::Save(command)) = app.effects.pop() else {
        panic!("send command should be saved")
    };
    app.update(Update::Saved(command.clone(), Ok(())));
    app.update(Update::Sent(
        command.command_id.clone(),
        Err(Error::Io(std::io::Error::other("receipt lost"))),
    ));
    command
}

#[test]
fn clicking_reconnect_only_focuses_it_and_enter_preserves_the_draft() {
    let mut app = app();
    app.connection_problem = Some("kuku service offline".into());
    app.pane_mut().exists = true;
    app.pane_mut().draft.set_text("unsent draft".into());
    let mut terminal = Terminal::new(TestBackend::new(82, 20)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let hit = app
        .contextual_hits
        .iter()
        .find(|hit| matches!(hit.control, ContextControl::Reconnect { .. }))
        .unwrap()
        .area;

    click(&mut app, buffer, (hit.x, hit.y));
    assert!(app.pane().contextual_focus.active);
    assert!(!app.restarting);
    assert_eq!("unsent draft", app.pane().draft.text());

    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.connecting);
    assert!(!app.restarting);
    assert_eq!("unsent draft", app.pane().draft.text());
}

#[test]
fn unavailable_previous_leaves_enter_to_continue_an_empty_session() {
    let mut app = app();
    load_snapshot(&mut app, "interrupted", false);
    app.pane_mut().draft.set_text("/previous".into());
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.previous_agent().is_none());
    assert!(screen(&mut app, 96, 30).contains("Enter continue"));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|effect| matches!(effect,
        Job::Save(command) if matches!(command.action, Action::Advance)
    )));
}

#[test]
fn resuming_an_empty_interrupted_session_drops_the_previous_modals_enter_guard() {
    use crate::menu::{Choice, ChoiceKind};

    let mut app = app();
    app.wait_for_enter_release = true;
    app.picker(
        PickerKind::Sessions,
        vec![Choice::new(
            "Paused",
            "",
            ChoiceKind::Session {
                id: "interrupted-session".into(),
                title: "Paused".into(),
                exists: true,
            },
        )],
    );
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(app.active.session, "interrupted-session");
    load_snapshot(&mut app, "interrupted", false);
    assert!(screen(&mut app, 96, 30).contains("Enter continue"));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|effect| matches!(effect,
        Job::Save(command) if matches!(command.action, Action::Advance)
    )));
}

#[test]
fn enter_from_queue_focus_advances_without_opening_the_editor() {
    let mut app = app();
    load_snapshot(&mut app, "stopped", true);
    app.pane_mut().draft.insert("independent draft");
    key(&mut app, KeyCode::Up, KeyModifiers::ALT);
    assert_eq!(KeyboardFocus::Queue, app.pane().keyboard_focus);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert_eq!("independent draft", app.pane().draft.text());
    assert!(app.effects.iter().any(|effect| matches!(effect,
        Job::Save(command) if matches!(command.action, Action::Advance)
    )));
}

#[test]
fn clicking_running_stop_focuses_it_until_enter_interrupts() {
    let mut app = app();
    load_snapshot(&mut app, "running", false);
    let mut terminal = Terminal::new(TestBackend::new(82, 20)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let hit = app
        .contextual_hits
        .iter()
        .find(|hit| matches!(hit.control, ContextControl::Interrupt { .. }))
        .unwrap()
        .area;

    click(&mut app, buffer, (hit.x, hit.y));
    assert!(matches!(
        app.pane().contextual_focus.cursor,
        Some(ContextControl::Interrupt {
            execution_id: 49,
            ..
        })
    ));
    assert!(app.pane().contextual_focus.active);
    assert!(!app.effects.iter().any(|effect| matches!(effect,
        Job::Save(command) if matches!(command.action, Action::Cancel { .. })
    )));

    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|effect| matches!(effect,
        Job::Save(command) if matches!(command.action, Action::Cancel { execution_id: 49, .. })
    )));
}

#[test]
fn tab_cycles_between_stop_and_reconnect_in_both_directions() {
    let mut app = app();
    load_snapshot(&mut app, "running", true);
    app.connection_problem = Some("offline".into());
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(matches!(
        app.pane().contextual_focus.cursor,
        Some(ContextControl::Interrupt { .. })
    ));
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(matches!(
        app.pane().contextual_focus.cursor,
        Some(ContextControl::Reconnect { .. })
    ));
    key(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert!(matches!(
        app.pane().contextual_focus.cursor,
        Some(ContextControl::Interrupt { .. })
    ));
}

#[test]
fn narrow_layout_keeps_contextual_service_action_keyboard_reachable() {
    let mut app = app();
    app.connection_problem = Some("kuku service offline".into());
    app.pane_mut().exists = true;
    let view = screen(&mut app, 24, 12);
    assert!(!view.is_empty());
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(app.pane().contextual_focus.active);
    let focused = screen(&mut app, 24, 12);
    assert!(focused.contains("Reconnect"));
    assert!(focused.contains("Enter act"));
    assert!(focused.contains("Esc back"));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.connecting);
    assert!(!app.restarting);
}

#[test]
fn focused_control_hints_render_with_default_and_custom_statuslines() {
    let mut ordinary = app();
    ordinary.pane_mut().exists = true;
    let ordinary_view = screen(&mut ordinary, 82, 20);
    assert!(!ordinary_view.contains("Restart"));
    assert!(!ordinary_view.contains("Connected"));

    key(&mut ordinary, KeyCode::BackTab, KeyModifiers::NONE);
    assert_eq!(ordinary_view, screen(&mut ordinary, 82, 20));

    for custom in [false, true] {
        let mut running = app();
        load_snapshot(&mut running, "running", false);
        if custom {
            running.statusline_settings =
                StatusLineSettings::in_memory(StatusLine::parse("input").unwrap());
        }
        key(&mut running, KeyCode::Tab, KeyModifiers::NONE);
        let view = screen(&mut running, 82, 20);
        assert!(
            view.contains("Stop") && view.contains("Enter act") && view.contains("Esc back"),
            "{view}"
        );
    }
}

#[test]
fn enter_can_continue_only_an_eligible_agent() {
    for (status, queued, eligible) in [
        ("idle", true, true),
        ("idle", false, false),
        ("stopped", true, true),
        ("stopped", false, false),
        ("interrupted", false, true),
        ("running", true, false),
    ] {
        let mut app = app();
        load_snapshot(&mut app, status, queued);
        assert_eq!(eligible, app.can_continue(), "{status} with queue {queued}");
    }

    let mut cleaning = app();
    load_snapshot(&mut cleaning, "interrupted", true);
    cleaning.pane_mut().snapshot.as_mut().unwrap().cleaning_up = true;
    assert!(!cleaning.can_continue());
}

#[test]
fn empty_composer_enter_advances_interrupted_work_once() {
    let mut app = app();
    load_snapshot(&mut app, "interrupted", false);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
        1,
        app.effects
            .iter()
            .filter(|job| matches!(job,
                Job::Save(command) if matches!(command.action, Action::Advance)
            ))
            .count()
    );
}

#[test]
fn enter_with_new_text_sends_on_a_paused_session() {
    let mut app = app();
    load_snapshot(&mut app, "interrupted", true);
    app.pane_mut().draft.set_text("new work".into());
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|job| matches!(job,
        Job::Save(command) if matches!(&command.action, Action::Send { text, .. } if text == "new work")
    )));
    assert!(!app.effects.iter().any(|job| matches!(job,
        Job::Save(command) if matches!(command.action, Action::Advance)
    )));
}

#[test]
fn idle_back_tab_does_not_focus_messages_or_continue_a_paused_queue() {
    let mut app = app();
    load_snapshot(&mut app, "stopped", true);
    key(&mut app, KeyCode::BackTab, KeyModifiers::NONE);
    assert!(app.composer_focused() && app.pane().contextual_focus.cursor.is_none());
    assert!(app.effects.is_empty());
}

#[test]
fn guarded_tab_then_enter_sends_the_draft_after_execution_resumes() {
    let mut app = app();
    load_snapshot(&mut app, "running", false);
    app.pane_mut().draft.insert("follow up");
    app.wait_for_enter_release = true;
    assert!(matches!(
        app.run_control(),
        Some(ContextControl::Interrupt { .. })
    ));

    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(app.composer_focused() && app.modal.is_none());
    assert!(!app.wait_for_enter_release && app.effects.is_empty());
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(super::saved_input(&app).action,
        Action::Send { text, .. } if text == "follow up"
    ));
}

fn approvals_with_peer_first(main_listed: bool) -> crate::app::App {
    let mut app = app();
    app.permission_mode = Some(kuku_client::PermissionMode::Ask);
    let request = |agent: &str| {
        json!({
            "id":format!("p-{agent}"), "conversation":agent, "turn":1,
            "tool_call_id":"write", "tool":"write_file", "risk":"high",
            "summary":format!("Change {agent}"), "candidate":"diff", "source":"permission_mode"
        })
    };
    let mut state = super::snapshot(&app, "waiting", json!(null), request("main"));
    state.agents.push(
        serde_json::from_value(json!({
            "address":"alpha","creation_event_id":2,"status":"waiting",
            "pending_inputs":0,"permission":request("alpha")
        }))
        .unwrap(),
    );
    app.update(Update::Loaded(
        app.selection(),
        state,
        HistoryPage {
            entries: vec![],
            rewind_groups: vec![],
            next_before: None,
        },
    ));
    let mut approvals: Vec<kuku_client::PendingApproval> = serde_json::from_value(json!([
        {"kind":"tool","request":request("alpha"),"job_id":null,"blocks_turn":true},
        {"kind":"tool","request":request("main"),"job_id":null,"blocks_turn":true}
    ]))
    .unwrap();
    if !main_listed {
        approvals.truncate(1);
    }
    app.update(Update::PendingApprovals(app.selection(), Ok(approvals)));
    app.effects.clear();
    app
}

#[test]
fn tab_and_banner_prioritize_the_visible_approval_even_while_the_list_catches_up() {
    for main_listed in [false, true] {
        for mouse in [false, true] {
            let mut app = approvals_with_peer_first(main_listed);
            let mut terminal = Terminal::new(TestBackend::new(96, 28)).unwrap();
            let buffer = terminal
                .draw(|frame| render(frame, &mut app))
                .unwrap()
                .buffer;
            if mouse {
                click(
                    &mut app,
                    buffer,
                    super::text_position(buffer, "Tool approvals"),
                );
            } else {
                key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
            }
            if !main_listed {
                assert!(app.modal.is_none() && app.effects.is_empty());
                assert_eq!(app.pane().focused_permission_id(), Some("p-main"));
                assert_eq!(app.pane().permission_choice, None);
                continue;
            }
            assert!(matches!(app.modal, Some(Modal::Approvals(_))));
            screen(&mut app, 96, 28);
            key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
            assert!(screen(&mut app, 96, 28).contains("Change alpha"));
            key(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
            screen(&mut app, 96, 28);
            assert!(app.effects.is_empty());
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            let reply = super::saved_input(&app);
            assert_eq!(reply.target.agent, "main");
            assert!(matches!(reply.action,
                Action::ReplyPermission { request_id, allow: true } if request_id == "p-main"));

            // With no draft to protect, Tab still opens the remaining request.
            key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
            assert!(matches!(app.modal, Some(Modal::Approvals(_))));
            assert!(screen(&mut app, 96, 28).contains("Change alpha"));
        }
    }
}

#[test]
fn guarded_tab_then_enter_sends_the_draft_while_a_peer_still_needs_approval() {
    let mut app = approvals_with_peer_first(true);
    app.pane_mut().draft.insert("main follow up");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    screen(&mut app, 96, 28);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(super::saved_input(&app).action,
        Action::ReplyPermission { request_id, allow: true } if request_id == "p-main"));
    assert!(app.wait_for_enter_release);
    assert_eq!(app.first_approval(false).unwrap().1, "p-alpha");
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let view = screen(&mut app, 96, 28);
    assert!(view.contains("Tab then Enter to send"));
    assert!(!view.contains("Tab Review"), "{view}");
    assert!(app.wait_for_enter_release && app.effects.is_empty());

    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(app.composer_focused() && app.modal.is_none());
    assert!(!app.wait_for_enter_release && app.effects.is_empty());
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(app.effects.as_slice(), [Job::Save(command)]
        if command.target.agent == "main"
            && matches!(&command.action, Action::Send { text, .. } if text == "main follow up")));
}

#[test]
fn focused_escape_returns_to_composer_before_interrupting_a_running_task() {
    let mut app = app();
    load_snapshot(&mut app, "running", true);
    app.pane_mut().draft.insert("draft not submitted");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(app.pane().contextual_focus.active);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.pane().contextual_focus.active);
    assert!(app.effects.is_empty());
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|job| matches!(job,
        Job::Save(command) if matches!(command.action, Action::Interrupt { execution_id: 49, .. })
    )));
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
    assert_eq!("draft not submitted", app.pane().draft.text());
    assert_eq!(1, app.pane().deliveries.rows().len());
}

#[test]
fn escape_from_reconnect_returns_to_composer_without_side_effects() {
    let mut app = app();
    load_snapshot(&mut app, "idle", false);
    app.connection_problem = Some("offline".into());
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(app.pane().contextual_focus.active);
    app.effects.clear();
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(!app.pane().contextual_focus.active);
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
    assert!(app.effects.is_empty());
}

#[test]
fn blocked_queue_shows_read_only_review_instead_of_continue() {
    let mut app = app();
    load_snapshot(&mut app, "interrupted", true);
    {
        let snapshot = app.pane_mut().snapshot.as_mut().unwrap();
        snapshot.agent.resume_blocked = true;
        snapshot.agent.last_error =
            Some("Tool call call_held from turn 49 has no confirmed result".into());
    }
    let wide = screen(&mut app, 86, 24);
    assert!(
        wide.contains("1 saved · Tool result unknown · View blocked tool"),
        "{wide}"
    );
    assert!(!wide.contains("Enter send queue"), "{wide}");
    let compact = screen(&mut app, 34, 20);
    assert!(compact.contains("View tool"), "{compact}");
    assert!(compact.contains("1 saved"), "{compact}");

    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker))
        if picker.kind == PickerKind::ResumeBlocked && picker.header.contains("call_held")));
    assert!(app.effects.is_empty());
    assert_eq!(1, app.pane().deliveries.rows().len());
}

#[test]
fn interrupt_with_unknown_receipt_checks_once_without_resubmitting_the_command() {
    use kuku_client::{Acknowledgement, Receipt};

    let mut app = app();
    load_snapshot(&mut app, "running", true);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let Some(Job::Save(command)) = app.effects.pop() else {
        panic!("interrupt should be saved")
    };
    app.update(Update::Saved(command.clone(), Ok(())));
    app.update(Update::Sent(
        command.command_id.clone(),
        Err(Error::ObservationEnded),
    ));
    load_snapshot(&mut app, "interrupted", true);
    let pending = screen(&mut app, 86, 24);
    assert!(pending.contains("Check interrupt receipt"), "{pending}");
    assert!(!pending.contains("Enter send queue"), "{pending}");
    app.effects.clear();
    app.pane_mut().contextual_focus.cursor = None;
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(app.effects.as_slice(), [Job::Check(checked)] if checked == &command));

    app.update(Update::Checked(
        command.command_id.clone(),
        Ok(Some(Acknowledgement {
            receipt: Receipt {
                command_id: command.command_id.clone(),
                event_id: 53,
                agent: "main".into(),
            },
            replayed: true,
            status: None,
            warnings: vec![],
        })),
    ));
    let settled = screen(&mut app, 86, 24);
    assert!(settled.contains("Enter send queue"), "{settled}");
    assert!(!settled.contains("Check interrupt receipt"), "{settled}");
    assert_eq!(1, app.pane().deliveries.rows().len());
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::Save(_) | Job::Send(_)))
    );
}

#[test]
fn pending_recovery_requires_the_same_saved_command_identity() {
    let mut current = app();
    let command = pending_send(&mut current);
    let control = current
        .contextual_controls()
        .into_iter()
        .find(|control| matches!(control, ContextControl::PendingRecovery { .. }))
        .unwrap();
    assert!(matches!(&control,
        ContextControl::PendingRecovery { commands }
            if commands == &[PendingCommandIdentity {
                target: command.target.clone(),
                command_id: command.command_id.clone(),
                kind: PendingCommandKind::Send,
            }]
    ));
    assert!(current.focus_context_control(control));
    let focused = screen(&mut current, 82, 20);
    assert!(focused.contains("Unconfirmed send"));
    assert!(focused.contains("Enter act"));
    assert!(focused.contains("Esc back"));
    key(&mut current, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&current.modal,
        Some(Modal::Picker(picker)) if matches!(picker.kind, PickerKind::Pending)
    ));

    let mut stale = app();
    let command = pending_send(&mut stale);
    let control = stale
        .contextual_controls()
        .into_iter()
        .find(|control| matches!(control, ContextControl::PendingRecovery { .. }))
        .unwrap();
    assert!(stale.focus_context_control(control));
    stale.pending.remove(&command.command_id);
    key(&mut stale, KeyCode::Enter, KeyModifiers::NONE);
    assert!(stale.modal.is_none());
}

#[test]
fn failed_configure_and_other_saved_action_open_recovery_without_a_send() {
    let mut app = app();
    for action in [
        Action::Configure {
            config: Box::default(),
        },
        Action::CreateAgent {
            config: Box::default(),
            title: None,
        },
        Action::RenameAgent {
            title: "Conversation".into(),
        },
    ] {
        app.issue(app.active.clone(), action);
        let Some(Job::Save(command)) = app.effects.pop() else {
            panic!("saved action should be queued")
        };
        app.update(Update::Saved(command.clone(), Ok(())));
        app.update(Update::Sent(
            command.command_id.clone(),
            Err(Error::Service {
                parameters: Default::default(),
                status: 503,
                code: "provider_error".into(),
                error_message: "provider failed before confirming the action".into(),
            }),
        ));
        app.effects.clear();
    }
    let control = app
        .contextual_controls()
        .into_iter()
        .find(|control| matches!(control, ContextControl::PendingRecovery { .. }))
        .unwrap();
    assert!(matches!(&control,
        ContextControl::PendingRecovery { commands }
            if commands.len() == 3
                && commands.iter().all(|command| command.kind == PendingCommandKind::Action)
    ));
    assert!(
        !app.pending
            .values()
            .any(|item| matches!(item.command.action, Action::Send { .. }))
    );
    assert!(app.focus_context_control(control));
    let focused = screen(&mut app, 82, 20);
    assert!(focused.contains("Review saved commands"));
    assert!(focused.contains("Enter act"));
    assert!(focused.contains("Esc back"));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&app.modal,
        Some(Modal::Picker(picker)) if matches!(picker.kind, PickerKind::Pending)
    ));
}

fn open_job_review() -> crate::app::App {
    let mut app = app();
    load_snapshot(&mut app, "idle", true);
    app.pane_mut()
        .snapshot
        .as_mut()
        .unwrap()
        .agent
        .job_cleanup_reviews
        .push("job-121".into());

    let view = screen(&mut app, 90, 24);
    assert!(
        view.contains("1 saved · Cleanup unconfirmed · Review job-121"),
        "{view}"
    );
    assert!(view.contains("Enter queue only"), "{view}");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    use crate::jobs::background::{Preview, Request, Response};
    let Some(Job::Browse(ticket, selection, Request::Preview { key: job_key, .. })) =
        app.effects.pop()
    else {
        panic!()
    };
    assert_eq!(job_key.id, "job-121");
    key(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
    assert!(app.background.confirm.is_none());
    app.update(Update::Browsed(
        ticket,
        selection.clone(),
        Err(Error::ObservationEnded),
    ));
    key(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
    assert!(app.background.confirm.is_none());
    key(&mut app, KeyCode::Char('r'), KeyModifiers::NONE);

    let job = serde_json::from_value(json!({
        "id": "job-121", "agent": "main", "turn": 49, "tool_call_id":"fixture",
        "tool": "run_command", "status": "interrupted", "summary": "process stopped",
        "started_at": 50, "finished_at": 52, "output_id": null,
        "result": {"status":"cancelled","summary":"process stopped", "structured":null,
            "truncated":false, "output_persistence_failed":false, "cleanup_incomplete":true}
    }))
    .unwrap();
    app.update(Update::Browsed(
        app.background.view_ticket.unwrap(),
        selection,
        Ok(Response::Preview(Box::new(Preview {
            job,
            output: Ok(None),
            unchanged: false,
            range: crate::jobs::background::Range::Tail,
        }))),
    ));
    let detail = screen(&mut app, 90, 24);
    assert!(detail.contains("Cleanup unconfirmed"), "{detail}");
    assert!(detail.contains("Review cleanup"), "{detail}");
    app
}

#[test]
fn job_review_opens_exact_job_and_requires_explicit_confirmation() {
    let mut app = open_job_review();

    key(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
    assert!(!app.effects.iter().any(|job| matches!(job, Job::Save(_))));
    let confirm = screen(&mut app, 90, 24);
    assert!(
        confirm.contains("Keep paused") && confirm.contains("Continue after review"),
        "{confirm}"
    );
    key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.iter().any(|job| matches!(job,
        Job::Save(command) if matches!(&command.action, Action::ReviewJobCleanup { job_id } if job_id == "job-121")
    )));
}

#[test]
fn job_review_requires_a_fresh_snapshot_and_new_confirmation_after_disconnect() {
    let mut app = open_job_review();
    let selection = app.selection();
    for update in [
        Update::WatchReconnecting(selection.clone(), Error::ObservationEnded),
        Update::WatchFailed(selection.clone(), Error::ObservationEnded),
    ] {
        key(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
        screen(&mut app, 90, 24);
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        assert!(app.background.confirm.as_ref().unwrap().selected);
        app.update(update);
        assert!(app.background.confirm.is_none());
        assert!(app.background.hits.is_empty());
        key(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
        assert!(app.background.confirm.is_none());
        assert!(!screen(&mut app, 90, 24).contains("Review cleanup"));
        app.update(Update::WatchConnected(selection.clone()));
        key(&mut app, KeyCode::Char('v'), KeyModifiers::NONE);
        assert!(app.background.confirm.is_none());
        app.update(Update::Loaded(
            selection.clone(),
            app.pane().snapshot.clone().unwrap(),
            HistoryPage {
                entries: Vec::new(),
                rewind_groups: Vec::new(),
                next_before: None,
            },
        ));
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(!app.effects.iter().any(|job| matches!(job, Job::Save(_))));
        assert!(app.can_review_job());
    }
}
