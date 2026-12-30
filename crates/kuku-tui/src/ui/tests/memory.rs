use std::sync::Arc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use kuku_client::{
    Action, HistoryPage, MemoryAction, MemoryChange, MemoryDocument, MemoryDocuments, MemoryEdit,
    MemoryEntry, MemoryMode, MemoryOrigin, MemoryReference, MemoryScope, MemorySnapshot,
    MemoryStatus, MemoryUpdate,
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

fn key_event(app: &mut App, code: KeyCode, kind: KeyEventKind) {
    event(
        app,
        Event::Key(KeyEvent::new_with_kind(code, KeyModifiers::NONE, kind)),
    );
}

fn open_memory(app: &mut App) {
    if !app.pane().draft.text().is_empty() {
        key(app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    }
    press(app, KeyCode::Char('/'));
    event(app, Event::Paste("memory".into()));
    press(app, KeyCode::Enter);
    assert!(matches!(app.modal, Some(Modal::Memory(_))));
}

fn origin() -> MemoryOrigin {
    MemoryOrigin {
        id: "evidence-6".into(),
        session: "source-session".into(),
        agent: "reviewer".into(),
        turn: 4,
        event: 6,
        excerpt: "Tool · Verified on Windows: run bench-fast first".into(),
        model: "model-v1".into(),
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
        version: "version-a".into(),
        id: "change-a".into(),
        status,
        change: MemoryChange {
            edit: MemoryEdit {
                scope: MemoryScope::Project,
                heading: Some("Benchmarks".into()),
                before: None,
                after: Some("Include p50".into()),
                reference: None,
            },
            origin: origin(),
        },
        detail: None,
        turn: 4,
        model: "model-v1".into(),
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

#[cfg(feature = "ui-lab")]
#[test]
fn recording_keeps_the_memory_banner_without_notes_edits_or_evidence() {
    use crate::recording::{Recorder, Replay};

    let mut online = app();
    let mut private = document();
    private.scope = MemoryScope::Global;
    private.content = "hidden personal note".into();
    private.entries.clear();
    load(
        &mut online,
        MemorySnapshot {
            supplied: vec![private, document()],
            updates: vec![activity(MemoryStatus::Saved)],
            ..Default::default()
        },
    );
    let state = online.pane().snapshot.clone().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session");
    let mut recorder = Recorder::create(&path).unwrap();
    let page = HistoryPage {
        entries: vec![],
        rewind_groups: vec![],
        next_before: None,
    };
    recorder
        .record(
            &online,
            &Update::Loaded(online.selection(), state.clone(), page),
        )
        .unwrap();
    recorder
        .record(&online, &Update::Refreshed(online.selection(), Ok(state)))
        .unwrap();
    recorder.finish().unwrap();
    let data = std::fs::read_to_string(&path).unwrap();
    for hidden in [
        "hidden personal note",
        "Include p50",
        "bench-fast",
        "tools/bench.ini",
        "source-session",
    ] {
        assert!(!data.contains(hidden), "recorded {hidden}");
    }
    assert!(screen(&mut online, 100, 30).contains("Saved · Project · Include p50"));
    let mut replay = Replay::open(&path).unwrap();
    let mut offline = App::with_session(Default::default(), None, String::new());
    for _ in 0..2 {
        replay.next_frame().unwrap().unwrap().apply(&mut offline);
        let banner = screen(&mut offline, 100, 30);
        assert!(
            banner.contains("3 supplied to main") && banner.contains("Saved · Project"),
            "{banner}"
        );
    }
}

fn documents_ticket(app: &App) -> u64 {
    let Some(Job::MemoryDocuments(selection, ticket)) = app.effects.last() else {
        panic!("opening memory should request editable notes");
    };
    assert_eq!(selection, &app.selection());
    *ticket
}

fn on_disk(app: &mut App, document: MemoryDocument) {
    press(app, KeyCode::Tab);
    documents_loaded(app, document);
}

fn documents_loaded(app: &mut App, document: MemoryDocument) {
    app.update(Update::MemoryDocuments(
        app.selection(),
        documents_ticket(app),
        Ok(MemoryDocuments {
            workspace: app.workspace.clone(),
            documents: vec![document],
        }),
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

fn assert_no_write(app: &App) {
    assert!(app.pending.is_empty());
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::Save(_) | Job::Send(_)))
    );
}

#[test]
fn memory_banner_and_evidence_distinguish_supplied_path_from_previous_text() {
    let mut app = app();
    app.active.agent = "reviewer".into();
    app.panes.insert(app.active.clone(), Default::default());
    load(
        &mut app,
        MemorySnapshot {
            supplied: vec![document()],
            ..Default::default()
        },
    );
    app.pane_mut().draft.insert("unfinished task");
    let mut terminal = Terminal::new(TestBackend::new(95, 29)).unwrap();
    terminal.draw(|frame| render(frame, &mut app)).unwrap();
    let buffer = terminal.backend().buffer();
    let target = text_position(buffer, "Memory · /memory · 2 supplied to reviewer");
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
        "Proposed by main · model-v1",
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
    open_memory(&mut app);
    let mut disk = document();
    disk.version = "current-version".into();
    disk.entries[1].text = "Use bench-current".into();
    on_disk(&mut app, disk);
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
    assert!(screen(&mut app, 90, 22).contains("R Show latest changes"));
    press(&mut app, KeyCode::Char('e'));
    key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    event(&mut app, Event::Paste("Use bench-next".into()));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    let review = screen(&mut app, 90, 22);
    assert!(
        review.contains("− Use bench-current") && review.contains("+ Use bench-next"),
        "{review}"
    );
    assert!(review.contains("Release Enter or press Tab"), "{review}");
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    key_event(&mut app, KeyCode::Enter, KeyEventKind::Release);
    assert!(screen(&mut app, 90, 22).contains("Enter Confirm"));
    key_event(&mut app, KeyCode::Enter, KeyEventKind::Repeat);
    assert_no_write(&app);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        action(&app),
        MemoryAction::Edit {
            workspace: app.workspace.clone(),
            scope: MemoryScope::Project,
            before: Some("Use bench-current".into()),
            after: Some("Use bench-next".into()),
            version: "current-version".into(),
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
        open_memory(&mut app);
        documents_loaded(&mut app, document());
        press(&mut app, KeyCode::Char(shortcut));
        press(&mut app, KeyCode::Enter);
        assert_no_write(&app);
        let review = screen(&mut app, 90, 26);
        assert!(review.contains("Enter Confirm"));
        if status == MemoryStatus::Saved {
            assert!(review.contains("− Include p50"), "{review}");
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.pending.is_empty());
        press(&mut app, KeyCode::Char(shortcut));
        press(&mut app, KeyCode::Enter);
        assert_no_write(&app);
        assert!(screen(&mut app, 90, 26).contains("Enter Confirm"));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.pane().draft.text(), "keep typing");
        assert_eq!(action(&app), expected);
        assert_eq!(
            app.effects
                .iter()
                .filter(|job| matches!(job, Job::Save(_)))
                .count(),
            1
        );
        assert!(app.modal.is_none());
    }
}

#[test]
fn memory_is_quiet_after_no_change_and_mode_is_explicit() {
    let mut app = app();
    load(&mut app, MemorySnapshot::default());
    assert!(!screen(&mut app, 80, 24).contains("Memory · /memory"));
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
    assert!(!screen(&mut app, 80, 24).contains("Memory · /memory"));
    app.pane_mut().draft.insert("/memory");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Some(Modal::Memory(_))));
    documents_loaded(&mut app, document());
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    let settings = screen(&mut app, 80, 24);
    assert!(settings.contains("Suggest only") && settings.contains("Agent writes off"));
    // These may arrive together after the list of choices was displayed.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        action(&app),
        MemoryAction::SetMode {
            workspace: app.workspace.clone(),
            mode: MemoryMode::Suggest
        }
    );
}

#[test]
fn memory_add_and_forget_show_scope_and_never_use_composer_text() {
    for (shortcut, before, after, version) in [
        ('f', Some("Include p50"), None, "version-a"),
        ('n', None, Some("report on Mondays"), ""),
    ] {
        let mut app = app();
        load(
            &mut app,
            MemorySnapshot {
                mode: MemoryMode::Off,
                supplied: vec![document()],
                ..Default::default()
            },
        );
        app.pane_mut().draft.insert("temporary request");
        open_memory(&mut app);
        if before.is_some() {
            on_disk(&mut app, document());
        } else {
            documents_loaded(&mut app, document());
        }
        press(&mut app, KeyCode::Char(shortcut));
        if let Some(text) = after {
            // The initial r edits the note and must not reload the panel.
            for ch in text.chars() {
                press(&mut app, KeyCode::Char(ch));
            }
            press(&mut app, KeyCode::Enter);
        }
        press(&mut app, KeyCode::Enter);
        assert_no_write(&app);
        let review = screen(&mut app, 80, 24);
        assert!(review.contains("Project"), "{review}");
        assert!(review.contains(after.or(before).unwrap()), "{review}");
        if after.is_some() {
            assert!(review.contains("Release Enter or press Tab"), "{review}");
            press(&mut app, KeyCode::Enter);
            assert_no_write(&app);
            key_event(&mut app, KeyCode::Tab, KeyEventKind::Repeat);
            press(&mut app, KeyCode::Enter);
            assert_no_write(&app);
            assert!(screen(&mut app, 80, 24).contains("Release Enter or press Tab"));
            press(&mut app, KeyCode::Tab);
            assert_no_write(&app);
        } else {
            assert!(review.contains("Enter Confirm"), "{review}");
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            action(&app),
            MemoryAction::Edit {
                workspace: app.workspace.clone(),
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
fn memory_editor_release_before_paint_still_requires_review_and_each_edit_rearms() {
    let mut app = app();
    load(&mut app, MemorySnapshot::default());
    open_memory(&mut app);
    press(&mut app, KeyCode::Char('n'));
    event(&mut app, Event::Paste("Check the median".into()));
    press(&mut app, KeyCode::Enter);
    key_event(&mut app, KeyCode::Enter, KeyEventKind::Release);
    documents_loaded(&mut app, document());
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    assert!(screen(&mut app, 90, 24).contains("Enter Confirm"));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Enter);
    let review = screen(&mut app, 90, 24);
    assert!(
        review.contains("+ Check the median") && review.contains("Release Enter or press Tab"),
        "{review}"
    );
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    press(&mut app, KeyCode::Tab);
    assert!(screen(&mut app, 90, 24).contains("Enter Confirm"));
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(action(&app), MemoryAction::Edit { after: Some(text), .. } if text == "Check the median")
    );
}

#[test]
fn memory_read_failure_preserves_the_editor_and_retries_without_writing() {
    for reviewing in [false, true] {
        let mut app = app();
        load(&mut app, MemorySnapshot::default());
        app.pane_mut().draft.insert("original composer text");
        open_memory(&mut app);
        let first = documents_ticket(&app);
        press(&mut app, KeyCode::Char('n'));
        event(&mut app, Event::Paste("  Keep notes  ".into()));
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Left);
        if reviewing {
            press(&mut app, KeyCode::Enter);
            let loading = screen(&mut app, 90, 24);
            assert!(
                loading.contains("Loading notes") && !loading.contains("press Tab"),
                "{loading}"
            );
            press(&mut app, KeyCode::Enter);
            assert_no_write(&app);
        }
        app.update(Update::MemoryDocuments(
            app.selection(),
            first,
            Err(kuku_client::Error::Options("note store unavailable".into())),
        ));
        press(&mut app, KeyCode::Enter);
        let failed = screen(&mut app, 90, 24);
        for part in [
            "Add project memory",
            "Keep notes",
            "note store unavailable",
            "Ctrl+R Reload notes",
        ] {
            assert!(failed.contains(part), "{part}: {failed}");
        }
        assert_no_write(&app);
        press(&mut app, KeyCode::Char('r'));
        key(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert_ne!(documents_ticket(&app), first);
        app.update(Update::MemoryDocuments(
            app.selection(),
            first,
            Err(kuku_client::Error::Options("obsolete error".into())),
        ));
        documents_loaded(&mut app, document());
        let Some(Modal::Memory(panel)) = &app.modal else {
            panic!("missing memory editor");
        };
        assert_eq!(panel.editor.text(), "  Keep notesr  ");
        assert_eq!(panel.editor.cursor(), "  Keep notesr".len());
        let ready = screen(&mut app, 90, 24);
        assert!(
            ready.contains("Enter Review") && !ready.contains("unavailable"),
            "{ready}"
        );
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_no_write(&app);
        let review = screen(&mut app, 90, 24);
        assert!(
            review.contains("+ Keep notesr") && review.contains("Release Enter or press Tab"),
            "{review}"
        );
        press(&mut app, KeyCode::Enter);
        assert_no_write(&app);
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);
        assert!(
            matches!(action(&app), MemoryAction::Edit { after: Some(text), .. } if text == "Keep notesr")
        );
        assert_eq!(app.pane().draft.text(), "original composer text");
    }
}

#[test]
fn memory_long_preview_allows_confirmation_without_mandatory_scrolling() {
    let mut app = app();
    load(&mut app, MemorySnapshot::default());
    open_memory(&mut app);
    documents_loaded(&mut app, document());
    press(&mut app, KeyCode::Char('n'));
    let note = format!("Start {} end", "a".repeat(1400));
    event(&mut app, Event::Paste(note.clone()));
    press(&mut app, KeyCode::Enter);
    let first = screen(&mut app, 80, 24);
    assert!(
        first.contains("+ Start") && !first.contains(" end"),
        "{first}"
    );
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(action(&app), MemoryAction::Edit { after: Some(text), .. } if text == note));
}

#[test]
fn memory_review_is_invalidated_on_resize_and_when_a_suggestion_expires_during_load() {
    let mut app = app();
    load(
        &mut app,
        MemorySnapshot {
            updates: vec![activity(MemoryStatus::Suggested)],
            ..Default::default()
        },
    );
    open_memory(&mut app);
    press(&mut app, KeyCode::Char('a'));
    assert!(screen(&mut app, 90, 24).contains("Loading notes"));
    let mut disk = document();
    disk.version = "newer".into();
    documents_loaded(&mut app, disk);
    let expired = screen(&mut app, 90, 24);
    assert!(
        expired.contains("Suggestion expired") && !expired.contains("Enter Confirm"),
        "{expired}"
    );
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('d'));
    assert!(screen(&mut app, 90, 24).contains("Enter Confirm"));
    event(&mut app, Event::Resize(18, 5));
    press(&mut app, KeyCode::Enter);
    screen(&mut app, 18, 5);
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    assert!(screen(&mut app, 90, 24).contains("Reject suggestion"));
    press(&mut app, KeyCode::Enter);
    assert!(matches!(action(&app), MemoryAction::Reject { .. }));
}

#[test]
fn memory_panel_pins_the_agent_workspace_and_rejects_a_different_document_target() {
    let mut app = app();
    let project = app.workspace.join("peer");
    let mut loaded = snapshot(&app, "idle", json!(null), json!(null));
    loaded.agent.config.workspace = Some(project.clone());
    app.update(Update::Loaded(
        app.selection(),
        loaded,
        HistoryPage {
            entries: vec![],
            rewind_groups: vec![],
            next_before: None,
        },
    ));
    open_memory(&mut app);
    on_disk(&mut app, document());
    for key in ['n', 'm', 'f'] {
        press(&mut app, KeyCode::Char(key));
        press(&mut app, KeyCode::Enter);
        assert!(screen(&mut app, 90, 24).contains("workspace changed"));
    }
    assert!(app.pending.is_empty());
    press(&mut app, KeyCode::Char('r'));
    app.update(Update::MemoryDocuments(
        app.selection(),
        documents_ticket(&app),
        Ok(MemoryDocuments {
            workspace: project.clone(),
            documents: vec![document()],
        }),
    ));
    press(&mut app, KeyCode::Char('f'));
    assert!(screen(&mut app, 90, 24).contains("peer"));
    press(&mut app, KeyCode::Enter);
    assert!(matches!(action(&app), MemoryAction::Edit { workspace, .. } if workspace == project));
}

#[test]
fn memory_disk_reload_disregards_an_older_result_and_preserves_read_only_supplied_text() {
    let mut app = app();
    load(
        &mut app,
        MemorySnapshot {
            supplied: vec![document()],
            ..Default::default()
        },
    );
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::MemoryDocuments(..)))
    );
    open_memory(&mut app);
    let old = documents_ticket(&app);
    for code in ['e', 'f'] {
        press(&mut app, KeyCode::Char(code));
        assert!(screen(&mut app, 90, 24).contains("Tab On disk to edit"));
    }
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Char('r'));
    let current = documents_ticket(&app);
    app.update(Update::MemoryDocuments(
        app.selection(),
        old,
        Ok(MemoryDocuments {
            workspace: app.workspace.clone(),
            documents: vec![document()],
        }),
    ));
    assert!(screen(&mut app, 90, 24).contains("Loading notes"));
    app.update(Update::MemoryDocuments(
        app.selection(),
        current,
        Err(kuku_client::Error::Protocol("disk error".into())),
    ));
    let panel = screen(&mut app, 90, 24);
    assert!(
        panel.contains("invalid response") && !panel.contains("E Correct"),
        "{panel}"
    );
    press(&mut app, KeyCode::Left);
    let supplied = screen(&mut app, 90, 24);
    assert!(
        supplied.contains("Include p50") && !supplied.contains("invalid response"),
        "{supplied}"
    );
    assert!(app.pending.is_empty());
}

#[test]
fn dismissed_changes_are_visible_without_save_or_undo_actions() {
    for (status, label) in [
        (MemoryStatus::Undone, "Undone · Project"),
        (MemoryStatus::Rejected, "Rejected · Project"),
    ] {
        let mut app = app();
        load(
            &mut app,
            MemorySnapshot {
                updates: vec![activity(status)],
                ..Default::default()
            },
        );
        let banner = screen(&mut app, 90, 24);
        assert!(
            banner.contains(&format!("{label} · Include p50")) && !banner.contains("/ Undo"),
            "{banner}"
        );
        open_memory(&mut app);
        let panel = screen(&mut app, 90, 24);
        assert!(
            panel.contains(label)
                && panel.matches("Include p50").count() == 1
                && !panel.contains("U Undo"),
            "{panel}"
        );
        for code in ['a', 'd', 'u'] {
            press(&mut app, KeyCode::Char(code));
            press(&mut app, KeyCode::Enter);
        }
        assert!(app.pending.is_empty());
    }
}

#[test]
fn memory_open_before_first_save_shows_the_result_without_a_second_open() {
    let mut app = app();
    load(&mut app, MemorySnapshot::default());
    open_memory(&mut app);
    assert!(screen(&mut app, 48, 20).contains("No memory supplied"));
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
        status.contains("Memory · /memory · Could not read memory · Project"),
        "{status}"
    );
    assert!(!status.contains("supplied to main"));
    open_memory(&mut app);
    let panel = screen(&mut app, 80, 24);
    assert!(
        panel.contains("Supplied to main (0)") && panel.contains("Could not read memory · Project"),
        "{panel}"
    );
}

#[test]
fn memory_result_and_banner_report_each_change_once_and_leave_no_op_quiet() {
    for (result, status, expected) in [
        ("saved", Some(MemoryStatus::Saved), Some("Saved · Project")),
        (
            "suggested",
            Some(MemoryStatus::Suggested),
            Some("Suggested · Project"),
        ),
        ("unchanged", None, None),
    ] {
        for paged in [false, true] {
            let mut app = app();
            let mut state = snapshot(&app, "idle", json!(null), json!(null));
            state.agent.memory = Arc::new(MemorySnapshot {
                updates: status.into_iter().map(activity).collect(),
                ..Default::default()
            });
            let call = json!({
                "id": 1, "agent": "main", "turn": 1, "type": "tool_call",
                "tool": "update_memory", "tool_call_id": "edit", "args": {"text": "Include p50"}
            });
            let outcome = json!({
                "id": 2, "agent": "main", "turn": 1, "type": "tool_result",
                "tool_call_id": "edit", "status": "ok", "summary": "Include p50",
                "structured": {"tool": "update_memory", "status": result}
            });
            let entries = [call, outcome]
                .into_iter()
                .skip(usize::from(paged))
                .map(|entry| serde_json::from_value(entry).unwrap())
                .collect();
            app.update(Update::Loaded(
                app.selection(),
                state,
                HistoryPage {
                    entries,
                    rewind_groups: vec![],
                    next_before: paged.then_some(2),
                },
            ));
            let view = screen(&mut app, 100, 24);
            assert_eq!(
                view.matches("Include p50").count(),
                usize::from(expected.is_some()),
                "{view}"
            );
            if let Some(label) = expected {
                assert!(view.contains(label), "{view}");
            } else {
                assert!(!view.contains("Memory · /memory"), "{view}");
            }
            assert!(
                !view.contains("Update memory") && !view.contains("update_memory"),
                "{view}"
            );
        }
    }
}

#[test]
fn memory_permission_review_shows_effect_and_replies_once_without_saving_a_second_command() {
    let mut app = app();
    let permission = json!({
        "id":"p-1", "conversation":"main", "turn":1, "tool_call_id":"edit",
        "tool":"update_memory", "risk":"high", "summary":r#"Update project memory · replace "Include p50" with "Include p95""#,
        "candidate":"{\"before\":\"Include p50\",\"text\":\"Include p95\"}", "source":"tool"
    });
    let state = snapshot(&app, "waiting", json!(null), permission);
    app.update(Update::Loaded(
        app.selection(),
        state,
        HistoryPage {
            entries: vec![],
            rewind_groups: vec![],
            next_before: None,
        },
    ));
    app.pane_mut().draft.insert("draft");
    let preview = screen(&mut app, 96, 28);
    assert!(
        preview.contains(r#"Update project memory · replace "Include p50" with "Include p95""#),
        "{preview}"
    );
    press(&mut app, KeyCode::Tab);
    assert!(screen(&mut app, 96, 28).contains("Allow once"));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(&saved_input(&app).action, Action::ReplyPermission { request_id, allow: true } if request_id == "p-1")
    );
    assert_eq!(
        app.effects
            .iter()
            .filter(|job| matches!(job, Job::Save(_)))
            .count(),
        1
    );
    assert_eq!(app.pane().draft.text(), "draft");
    assert!(app.modal.is_none());
}

#[test]
fn memory_does_not_submit_a_review_resolved_by_another_client() {
    let mut app = app();
    load(
        &mut app,
        MemorySnapshot {
            updates: vec![activity(MemoryStatus::Suggested)],
            ..Default::default()
        },
    );
    open_memory(&mut app);
    documents_loaded(&mut app, document());
    press(&mut app, KeyCode::Char('a'));
    assert!(screen(&mut app, 90, 24).contains("Enter Confirm"));
    let mut next = snapshot(&app, "idle", json!(null), json!(null));
    next.cursor += 1;
    next.agent.memory = Arc::new(MemorySnapshot {
        updates: vec![activity(MemoryStatus::Rejected)],
        ..Default::default()
    });
    app.update(Update::Refreshed(app.selection(), Ok(next)));
    press(&mut app, KeyCode::Enter);
    assert_no_write(&app);
    assert!(screen(&mut app, 90, 24).contains("R Show latest changes"));
    press(&mut app, KeyCode::Char('r'));
    assert!(screen(&mut app, 90, 24).contains("Rejected · Project"));
}

#[test]
fn memory_expired_suggestion_can_be_dismissed_without_applying_it() {
    let mut app = app();
    load(
        &mut app,
        MemorySnapshot {
            updates: vec![activity(MemoryStatus::Suggested)],
            ..Default::default()
        },
    );
    open_memory(&mut app);
    let mut disk = document();
    disk.version = "newer".to_owned();
    app.update(Update::MemoryDocuments(
        app.selection(),
        documents_ticket(&app),
        Ok(MemoryDocuments {
            workspace: app.workspace.clone(),
            documents: vec![disk],
        }),
    ));
    let view = screen(&mut app, 90, 24);
    assert!(
        view.contains("Suggestion expired") && !view.contains("A Accept"),
        "{view}"
    );
    press(&mut app, KeyCode::Char('a'));
    press(&mut app, KeyCode::Enter);
    assert!(app.pending.is_empty());
    press(&mut app, KeyCode::Char('d'));
    assert!(screen(&mut app, 90, 24).contains("Reject suggestion"));
    press(&mut app, KeyCode::Enter);
    assert!(matches!(action(&app), MemoryAction::Reject { .. }));
}
