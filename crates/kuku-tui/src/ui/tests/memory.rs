use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyModifiers};
use kuku_client::{
    Action, HistoryPage, MemoryAction, MemoryChange, MemoryDocument, MemoryEdit, MemoryEntry,
    MemoryMode, MemoryOrigin, MemoryReference, MemoryScope, MemorySnapshot, MemoryStatus,
    MemoryUpdate,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

use super::{app, click, event, key, render, saved_input, screen, snapshot, text_position};
use crate::app::{App, Modal};
use crate::jobs::{Job, Update};

fn press(app: &mut App, code: KeyCode) {
    key(app, code, KeyModifiers::NONE);
}

fn origin() -> MemoryOrigin {
    MemoryOrigin {
        id: "evidence-6".into(),
        session: "source-session".into(),
        agent: "reviewer".into(),
        turn: 4,
        event: 6,
        excerpt: "Tool · Verified on Windows: run bench-fast first".into(),
        model: "organizer-v1".into(),
    }
}

fn document() -> MemoryDocument {
    let content = "- Include p50\n- Source changed or unavailable: tools/bench.ini".into();
    MemoryDocument {
        scope: MemoryScope::Project,
        content,
        version: "version-a".into(),
        entries: vec![
            MemoryEntry {
                text: "Include p50".into(),
                heading: None,
                origin: None,
                reference: None,
                stale: false,
            },
            MemoryEntry {
                text: "Use bench-fast".into(),
                heading: Some("Windows only".into()),
                origin: Some(origin()),
                reference: Some(MemoryReference {
                    path: "tools/bench.ini".into(),
                    hash: "hash-a".into(),
                }),
                stale: true,
            },
        ],
    }
}

fn activity(status: MemoryStatus) -> MemoryUpdate {
    MemoryUpdate {
        workspace: Default::default(),
        version: None,
        id: "change-a".into(),
        status,
        change: (status != MemoryStatus::Failed).then(|| MemoryChange {
            edit: MemoryEdit {
                scope: MemoryScope::Project,
                heading: Some("Benchmarks".into()),
                before: None,
                after: Some("Include p50".into()),
                reference: None,
            },
            origin: origin(),
        }),
        detail: (status == MemoryStatus::Failed).then(|| "File changed on disk".into()),
        turn: 4,
        model: "organizer-v1".into(),
    }
}

fn load(app: &mut App, memory: MemorySnapshot) {
    let mut state = snapshot(app, "running", json!(null), json!(null));
    state.agent.memory = Arc::new(memory);
    app.update(Update::Loaded(
        app.selection(),
        state,
        HistoryPage {
            entries: vec![],
            rewind_groups: vec![],
            next_before: None,
        },
    ));
}

fn action(app: &App) -> MemoryAction {
    let command = saved_input(app);
    assert_eq!(command.target, app.selection().target);
    let Action::Memory { action } = command.action else {
        panic!("expected a memory command");
    };
    action
}

#[test]
fn memory_banner_and_evidence_distinguish_supplied_path_from_previous_text() {
    let mut app = app();
    app.active.agent = "reviewer".into();
    app.panes.insert(app.active.clone(), Default::default());
    // The read view must be immediately available even if learning has not finished.
    load(
        &mut app,
        MemorySnapshot {
            learning: true,
            supplied: vec![document()],
            ..Default::default()
        },
    );
    app.pane_mut().draft.insert("unfinished task");
    let mut terminal = Terminal::new(TestBackend::new(95, 29)).unwrap();
    terminal.draw(|frame| render(frame, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    let target = text_position(buffer, "F4 Memory · Learning… · 2 supplied to reviewer");
    click(&mut app, buffer, target);
    terminal.draw(|frame| render(frame, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    click(&mut app, buffer, text_position(buffer, "2  Project"));
    let details = screen(&mut app, 95, 29);
    for label in [
        "Supplied to reviewer (2)",
        "Windows only",
        "only the path",
        "tools/bench.ini",
        "hash-a",
        "Evidence · reviewer",
        "Verified on Windows",
        "Organized by organizer-v1",
        "source-session",
    ] {
        assert!(details.contains(label), "{label}: {details}");
    }
    press(&mut app, KeyCode::Char('v'));
    let raw = screen(&mut app, 95, 29);
    assert!(
        raw.contains("tools/bench.ini") && !raw.contains("Use bench-fast"),
        "{raw}"
    );
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.pane().draft.text(), "unfinished task");
    assert!(app.pending.is_empty());
}

#[test]
fn memory_correction_pins_selected_text_and_version_while_new_evidence_arrives() {
    let mut app = app();
    load(
        &mut app,
        MemorySnapshot {
            supplied: vec![document()],
            ..Default::default()
        },
    );
    press(&mut app, KeyCode::F(4));
    press(&mut app, KeyCode::Down);
    let mut next = snapshot(&app, "running", json!(null), json!(null));
    next.cursor += 1;
    let mut changed = document();
    changed.entries.reverse();
    changed.version = "version-b".into();
    next.agent.memory = Arc::new(MemorySnapshot {
        supplied: vec![changed],
        ..Default::default()
    });
    app.update(Update::Refreshed(app.selection(), Ok(next)));
    assert!(screen(&mut app, 90, 22).contains("F4 Show latest changes"));
    press(&mut app, KeyCode::Char('e'));
    key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    event(&mut app, Event::Paste("Use bench-next".into()));
    press(&mut app, KeyCode::Enter);
    let review = screen(&mut app, 90, 22);
    assert!(
        review.contains("− Use bench-fast") && review.contains("+ Use bench-next"),
        "{review}"
    );
    assert!(app.pending.is_empty());
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        action(&app),
        MemoryAction::Edit {
            scope: MemoryScope::Project,
            before: Some("Use bench-fast".into()),
            after: Some("Use bench-next".into()),
            version: "version-a".into(),
        }
    );
}

#[test]
fn memory_changes_need_explicit_review_and_keep_the_original_draft() {
    for (status, label, shortcut, expected) in [
        (
            MemoryStatus::Saved,
            "Saved · Project · Include p50",
            'u',
            MemoryAction::Undo {
                id: "change-a".into(),
            },
        ),
        (
            MemoryStatus::Suggested,
            "Suggested · Project",
            'a',
            MemoryAction::Accept {
                id: "change-a".into(),
            },
        ),
        (
            MemoryStatus::Suggested,
            "Suggested · Project",
            'd',
            MemoryAction::Reject {
                id: "change-a".into(),
            },
        ),
        (
            MemoryStatus::Failed,
            "Not saved · File changed on disk",
            'r',
            MemoryAction::Retry {
                id: "change-a".into(),
            },
        ),
    ] {
        let mut app = app();
        app.pane_mut().draft.insert("keep typing");
        load(
            &mut app,
            MemorySnapshot {
                updates: vec![activity(status)],
                ..Default::default()
            },
        );
        assert!(app.modal.is_none() && app.composer_focused());
        let rendered = screen(&mut app, 90, 26);
        assert!(rendered.contains(label), "{rendered}");
        press(&mut app, KeyCode::F(4));
        press(&mut app, KeyCode::Char(shortcut));
        let review = screen(&mut app, 90, 26);
        assert!(review.contains("Enter Confirm"));
        if status == MemoryStatus::Saved {
            assert!(review.contains("− Include p50"), "{review}");
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.pending.is_empty());
        press(&mut app, KeyCode::Char(shortcut));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.pane().draft.text(), "keep typing");
        assert_eq!(action(&app), expected);
        assert!(app.modal.is_none());
    }
}

#[test]
fn memory_learning_is_quiet_after_no_change_and_mode_is_explicit() {
    let mut app = app();
    load(
        &mut app,
        MemorySnapshot {
            learning: true,
            ..Default::default()
        },
    );
    assert!(screen(&mut app, 80, 24).contains("Learning…"));
    app.update(Update::Observation(
        app.selection(),
        serde_json::from_value(json!({
            "type": "committed", "id": 57, "agent": "main", "kind": "runtime.operation",
            "operation": "memory_updated", "state_changed": true
        }))
        .unwrap(),
    ));
    assert!(app.effects.iter().any(|job| matches!(job, Job::Refresh(_))));
    let mut next = snapshot(&app, "idle", json!(null), json!(null));
    next.cursor = 57;
    app.update(Update::Refreshed(app.selection(), Ok(next)));
    assert!(!screen(&mut app, 80, 24).contains("F4 Memory"));
    app.pane_mut().draft.insert("/memory");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Some(Modal::Memory(_))));
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Down);
    assert!(screen(&mut app, 80, 24).contains("Suggest only"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        action(&app),
        MemoryAction::SetMode {
            mode: MemoryMode::Suggest
        }
    );
}

#[test]
fn memory_add_and_forget_show_scope_and_never_use_composer_text() {
    for (shortcut, before, after, version) in [
        ('f', Some("Include p50"), None, "version-a"),
        ('n', None, Some("Ship on Mondays"), ""),
    ] {
        let mut app = app();
        load(
            &mut app,
            MemorySnapshot {
                supplied: vec![document()],
                ..Default::default()
            },
        );
        app.pane_mut().draft.insert("temporary request");
        press(&mut app, KeyCode::F(4));
        press(&mut app, KeyCode::Char(shortcut));
        if let Some(text) = after {
            event(&mut app, Event::Paste(text.to_owned()));
            press(&mut app, KeyCode::Enter);
        }
        assert!(screen(&mut app, 80, 24).contains("Project"));
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            action(&app),
            MemoryAction::Edit {
                scope: MemoryScope::Project,
                before: before.map(str::to_owned),
                after: after.map(str::to_owned),
                version: version.into(),
            }
        );
        assert_eq!(app.pane().draft.text(), "temporary request");
    }
}

#[test]
fn memory_learning_is_enabled_on_session_creation_and_kept_on_model_switch() {
    let mut app = app();
    app.pane_mut().draft.insert("task");
    press(&mut app, KeyCode::Enter);
    let Action::Send {
        create: Some(config),
        ..
    } = saved_input(&app).action
    else {
        panic!("first send must include the initial configuration");
    };
    assert!(config.learn);
    let mut state = snapshot(&app, "idle", json!(null), json!(null));
    state.agent.config = *config;
    app.update(Update::Loaded(
        app.selection(),
        state,
        HistoryPage {
            entries: vec![],
            rewind_groups: vec![],
            next_before: None,
        },
    ));
    assert!(app.route_config().learn);
}

#[test]
fn memory_open_during_learning_shows_the_result_without_a_second_open() {
    let mut app = app();
    load(
        &mut app,
        MemorySnapshot {
            learning: true,
            ..Default::default()
        },
    );
    press(&mut app, KeyCode::F(4));
    assert!(screen(&mut app, 48, 20).contains("Learning in the background"));
    let mut next = snapshot(&app, "idle", json!(null), json!(null));
    next.cursor += 1;
    next.agent.memory = Arc::new(MemorySnapshot {
        updates: vec![activity(MemoryStatus::Saved)],
        ..Default::default()
    });
    app.update(Update::Refreshed(app.selection(), Ok(next)));
    let latest = screen(&mut app, 48, 20);
    assert!(
        latest.contains("U Undo") && latest.contains("Include p50"),
        "{latest}"
    );
    for (width, height) in [(12, 4), (22, 9), (40, 12), (80, 24)] {
        screen(&mut app, width, height);
    }
    assert!(app.pending.is_empty());
}

#[test]
fn memory_unreadable_scope_is_visible_but_never_counted_as_supplied() {
    let mut app = app();
    load(
        &mut app,
        MemorySnapshot {
            unavailable: vec![MemoryScope::Project],
            ..Default::default()
        },
    );
    let status = screen(&mut app, 80, 24);
    assert!(
        status.contains("F4 Memory · Could not read memory · Project"),
        "{status}"
    );
    assert!(!status.contains("supplied to main"));
    press(&mut app, KeyCode::F(4));
    let panel = screen(&mut app, 80, 24);
    assert!(
        panel.contains("Supplied to main (0)") && panel.contains("Could not read memory · Project"),
        "{panel}"
    );
}
