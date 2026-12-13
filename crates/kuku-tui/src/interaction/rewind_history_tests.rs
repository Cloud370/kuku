use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use kuku_client::{Action, HistoryDestinations, HistoryEntry, HistoryKind, HistoryPage};

use crate::app::{App, Modal};
use crate::jobs::{Job, LoadedHistory, Update};
use crate::menu::{ChoiceKind, Picker, PromptKind};
use crate::transcript::HistoryRequest;

use super::tests::{connected_app, press};

fn entry(id: u64) -> HistoryEntry {
    HistoryEntry {
        id,
        agent: "main".into(),
        turn: Some(id * 10),
        kind: HistoryKind::User,
        text: Some(format!("message {id}")),
        source: Some(kuku_client::InputSource::User),
        turn_summary: None,
        details: [("turn_number".into(), serde_json::json!(id))]
            .into_iter()
            .collect(),
    }
}

fn page(ids: &[u64], next_before: Option<u64>) -> HistoryPage {
    HistoryPage {
        entries: ids.iter().map(|id| entry(*id)).collect(),
        rewind_groups: Vec::new(),
        next_before,
    }
}

fn app() -> App {
    let mut app = connected_app();
    app.pane_mut()
        .transcript
        .replace_recent(page(&[100, 101, 102], Some(100)));
    app
}

#[test]
fn all_turns_opens_at_the_bottom_and_loads_older_turns_above_the_selection() {
    let mut app = app();
    app.pane_mut().exists = true;
    app.open_history_jump();
    let (selection, ticket, before) = app
        .effects
        .iter()
        .find_map(|job| match job {
            Job::HistoryJump(selection, ticket, before) => {
                Some((selection.clone(), *ticket, *before))
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(None, before);
    app.update(Update::HistoryJump(
        selection,
        ticket,
        before,
        Ok(turn_page(&[102, 101, 100], Some(100))),
    ));

    let visible = |app: &App| -> Vec<u64> {
        picker(app)
            .visible_choices()
            .into_iter()
            .filter_map(|choice| match &choice.kind {
                ChoiceKind::HistoryJumpReview(destination) => Some(destination.point.number),
                _ => None,
            })
            .collect()
    };
    assert_eq!([100, 101, 102], visible(&app).as_slice());
    assert_eq!(2, picker(&app).selected);

    app.effects.clear();
    app.modal_page = 3;
    press(&mut app, KeyCode::PageUp);
    let (selection, ticket, before) = app
        .effects
        .iter()
        .find_map(|job| match job {
            Job::HistoryJump(selection, ticket, before) => {
                Some((selection.clone(), *ticket, *before))
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(Some(100), before);
    app.update(Update::HistoryJump(
        selection,
        ticket,
        before,
        Ok(turn_page(&[99, 98, 97], None)),
    ));
    assert_eq!([97, 98, 99, 100, 101, 102], visible(&app).as_slice());
    assert_eq!(99, visible(&app)[picker(&app).selected]);
    press(&mut app, KeyCode::Down);
    assert_eq!(100, visible(&app)[picker(&app).selected]);
    press(&mut app, KeyCode::Char(' '));
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt))
        if matches!(&prompt.kind, PromptKind::HistoryJump(review)
            if review.destination.point.number == 100)));
    let selection = app.selection();
    press(&mut app, KeyCode::Esc);
    assert_eq!(100, visible(&app)[picker(&app).selected]);
    app.effects.clear();
    app.wait_for_enter_release = true;
    press(&mut app, KeyCode::Char(' '));
    assert!(!app.wait_for_enter_release);
    let ticket = app
        .effects
        .iter()
        .find_map(|job| match job {
            Job::FileRewindPreview(_, ticket, 100) => Some(*ticket),
            _ => None,
        })
        .unwrap();
    press(&mut app, KeyCode::Enter);
    assert!(!app.effects.iter().any(|job| matches!(job, Job::Save(_))));
    app.update(Update::FileRewindPreview(
        selection,
        ticket,
        Ok(kuku_client::FileRewindPreview {
            fingerprint: "approved".into(),
            changes: vec![kuku_client::FileRewindChange {
                path: "log.txt".into(),
                remove: false,
                lines: Some((1, 2)),
            }],
            skipped: vec![],
        }),
    ));
    press(&mut app, KeyCode::Char(' '));
    app.key(KeyEvent {
        kind: KeyEventKind::Repeat,
        ..KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
    });
    assert!(matches!(&app.modal, Some(Modal::Prompt(_))));
    assert!(!app.effects.iter().any(|job| matches!(job, Job::Save(_))));
    press(&mut app, KeyCode::Esc);
    app.effects.clear();
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    let command = app
        .effects
        .iter()
        .find_map(|job| match job {
            Job::Save(command) => Some(command),
            _ => None,
        })
        .unwrap();
    assert!(matches!(
        command.action,
        Action::HistoryJump {
            target_event_id: 100,
            file_restore: None
        }
    ));
}

fn turn_page(ids: &[u64], next_before: Option<u64>) -> HistoryDestinations {
    let points: Vec<_> = ids
        .iter()
        .map(|id| {
            serde_json::json!({
                "event_id": id,
            "can_continue": true,
                "turn": id,
                "number": id,
                "preview": format!("message {id}"),
            "current_branch": *id != 102,
            "prompt_event_id": (*id == 100).then_some(90),
            })
        })
        .collect();
    serde_json::from_value(serde_json::json!({ "points": points, "next_before": next_before }))
        .unwrap()
}

fn picker(app: &App) -> &Picker {
    match &app.modal {
        Some(Modal::Picker(picker)) => picker,
        _ => panic!("rewind picker expected"),
    }
}

#[test]
fn rewind_command_selects_in_place_without_dispatching_a_rewind() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    app.pane_mut().transcript.replace_recent(page(&[17], None));
    for character in "/rewind".chars() {
        press(&mut app, KeyCode::Char(character));
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert_eq!(Some(17), app.pane().transcript.selected_edit());
    assert!(app.pending.is_empty());
    assert!(app.pane().draft.text().is_empty());
}

#[test]
fn inline_edit_loads_earlier_messages_and_ignores_a_canceled_source() {
    let mut app = app();
    app.pane_mut().exists = true;
    app.paste("Independent draft");
    app.browse_message_edits(None);
    assert_eq!(Some(102), app.pane().transcript.selected_edit());
    press(&mut app, KeyCode::Up);
    assert_eq!(Some(101), app.pane().transcript.selected_edit());
    press(&mut app, KeyCode::Down);
    assert_eq!(Some(102), app.pane().transcript.selected_edit());
    for _ in 0..3 {
        press(&mut app, KeyCode::Up);
    }
    assert_eq!(Some(100), app.pane().transcript.selected_edit());
    let Some(Job::History(selection, request @ HistoryRequest::Older(100))) = app.effects.pop()
    else {
        panic!("up at the oldest message loads earlier history");
    };
    app.update(Update::History(
        selection,
        request,
        Ok(LoadedHistory::Before(page(&[98, 99], None))),
    ));
    assert_eq!(Some(99), app.pane().transcript.selected_edit());
    press(&mut app, KeyCode::Enter);
    let Some(Job::RewindSource(selection, ticket, event_id)) = app.effects.pop() else {
        panic!("enter loads the original message");
    };
    assert_eq!(99, event_id);
    let cancel = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    app.key(cancel);
    assert!(!app.pane().transcript.browsing_edits());
    assert!(!app.pane().transcript.is_reading());
    app.key(KeyEvent {
        kind: KeyEventKind::Repeat,
        ..cancel
    });
    app.update(Update::RewindSource(
        selection,
        ticket,
        event_id,
        Ok(kuku_client::MessageDraft {
            text: "Older draft must not replace the editor".into(),
            images: Vec::new(),
        }),
    ));
    assert_eq!("Independent draft", app.pane().draft.text());
    assert!(app.pane().original_message().is_none());
    assert!(app.pending.is_empty());
}
