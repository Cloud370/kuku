mod common;

use common::session_events;
use kuku::event::{EventPayload, EventStore};
use kuku::session::{Session, SessionOptions, SessionStatus, list_sessions, session_files};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tempfile::tempdir;

fn write_session(dir: &Path, id: &str, events: &str) {
    let session_dir = dir.join(id);
    std::fs::create_dir_all(&session_dir).unwrap();
    std::fs::write(session_dir.join("events.jsonl"), events).unwrap();
}

fn expected_sessions_dir(kuku_home: &Path, workspace: &Path) -> PathBuf {
    kuku::session::project_home(kuku_home, workspace)
        .unwrap()
        .join("sessions")
}

#[test]
fn empty_workspace_returns_empty_list() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::create_dir_all(expected_sessions_dir(home, &workspace)).unwrap();

    let sessions = list_sessions(home, Some(&workspace)).unwrap();
    assert!(sessions.is_empty());
}

#[tokio::test]
async fn listing_uses_the_live_session_identity_for_a_relative_home() {
    let root = tempfile::tempdir_in(".").unwrap();
    let home = Path::new(root.path().file_name().unwrap());
    let workspace = tempdir().unwrap();
    let session = Session::open(SessionOptions::new(
        workspace.path(),
        home,
        common::test_config(),
    ))
    .await
    .unwrap();
    for filter in [Some(workspace.path()), None] {
        let files = session_files(home, filter).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].events_path(), session.events_path());
        assert_eq!(files[0].read_summary().status, SessionStatus::Active);
        let listing = files[0].listing(Some(&session)).unwrap();
        assert_eq!(listing.summary.status, SessionStatus::Active);
    }
    session.close().await.unwrap();
}

#[test]
fn finds_sessions_in_workspace() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = expected_sessions_dir(home, &workspace);
    std::fs::create_dir_all(&sessions_dir).unwrap();

    write_session(
        &sessions_dir,
        "s_test1",
        &session_events("s_test1", "2026-05-01T00:00:00Z", "hello world", "done"),
    );

    let _writer = EventStore::open(sessions_dir.join("s_test1").join("events.jsonl")).unwrap();
    let sessions = list_sessions(home, Some(&workspace)).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "s_test1");
    assert_eq!(sessions[0].title, "hello world");
    assert_eq!(sessions[0].created_at, "2026-05-01T00:00:00Z");
    assert_eq!(sessions[0].turn_count, 1);
    assert_eq!(sessions[0].status, SessionStatus::Done);
    assert_eq!(sessions[0].workspace, workspace);
}

#[test]
fn global_lists_all_workspaces() {
    let dir = tempdir().unwrap();
    let home = dir.path();

    let ws1 = home
        .join("p")
        .join("code")
        .join("project-a")
        .join("sessions");
    let ws2 = home
        .join("p")
        .join("code")
        .join("project-b")
        .join("sessions");
    std::fs::create_dir_all(&ws1).unwrap();
    std::fs::create_dir_all(&ws2).unwrap();

    write_session(
        &ws1,
        "s_aaa",
        &session_events("s_aaa", "2026-05-01T00:00:00Z", "proj a", "done"),
    );
    std::thread::sleep(std::time::Duration::from_millis(50));
    write_session(
        &ws2,
        "s_bbb",
        &session_events("s_bbb", "2026-05-02T00:00:00Z", "proj b", "done"),
    );

    let sessions = list_sessions(home, None).unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].session_id, "s_bbb");
    assert_eq!(sessions[1].session_id, "s_aaa");
}

#[test]
fn global_listing_reverses_only_reserved_workspace_components() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("project");
    std::fs::create_dir(&workspace).unwrap();
    let project = kuku::session::project_home(&home, &workspace).unwrap();
    let cases = [
        ("sessions", "~sessions"),
        ("sessions/demo", "~sessions/demo"),
        ("~sessions", "~~sessions"),
        ("a/~~SeSsIoNs/b", "a/~~~SeSsIoNs/b"),
        ("memory.md", "~memory.md"),
        ("memory.json", "~memory.json"),
        ("memory.lock", "~memory.lock"),
        ("memory.mode", "~memory.mode"),
        ("memory.mode.lock", "~memory.mode.lock"),
        ("permission-mode.json", "~permission-mode.json"),
        ("~memory.mode", "~~memory.mode"),
        ("a/~~MeMoRy.MoDe/b", "a/~~~MeMoRy.MoDe/b"),
        ("~memory.mode.bak", "~memory.mode.bak"),
        ("sessions-old", "sessions-old"),
        ("~sessions.txt", "~sessions.txt"),
        ("other-sessions", "other-sessions"),
    ];
    for (index, (name, stored)) in cases.iter().enumerate() {
        let nested = workspace.join(name);
        std::fs::create_dir_all(&nested).unwrap();
        let dir = expected_sessions_dir(&home, &nested);
        assert_eq!(dir, project.join(stored).join("sessions"));
        let id = format!("s_{index}");
        write_session(
            &dir,
            &id,
            &session_events(&id, "2026-05-01T00:00:00Z", name, "done"),
        );
        assert_eq!(list_sessions(&home, Some(&nested)).unwrap().len(), 1);
    }
    let all = list_sessions(&home, None).unwrap();
    assert_eq!(all.len(), cases.len());
    for (index, (name, _)) in cases.iter().enumerate() {
        let id = format!("s_{index}");
        let listed = all.iter().find(|session| session.session_id == id).unwrap();
        assert_eq!(
            listed.workspace.canonicalize().unwrap(),
            workspace.join(name).canonicalize().unwrap()
        );
    }
}

#[test]
fn zero_byte_session_returns_with_defaults() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = expected_sessions_dir(home, &workspace);
    std::fs::create_dir_all(&sessions_dir).unwrap();

    write_session(&sessions_dir, "s_empty", "");

    let sessions = list_sessions(home, Some(&workspace)).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].status, SessionStatus::Interrupted);
    assert!(sessions[0].title.is_empty());
    assert_eq!(sessions[0].turn_count, 0);
}

#[test]
fn corrupted_json_lines_are_skipped() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = expected_sessions_dir(home, &workspace);
    std::fs::create_dir_all(&sessions_dir).unwrap();

    write_session(
        &sessions_dir,
        "s_corrupt",
        &(session_events("s_corrupt", "2026-05-01T00:00:00Z", "hello", "done").replacen(
            '\n',
            "\nNOT JSON HERE\n",
            1,
        )),
    );

    let sessions = list_sessions(home, Some(&workspace)).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].title, "hello");
    assert_eq!(sessions[0].turn_count, 1);
    assert_eq!(sessions[0].status, SessionStatus::Done);
}

#[test]
fn session_with_only_meta_has_zero_turns() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = expected_sessions_dir(home, &workspace);
    std::fs::create_dir_all(&sessions_dir).unwrap();

    write_session(
        &sessions_dir,
        "s_meta_only",
        "{\"id\":1,\"ts\":\"2026-05-01T00:00:00Z\",\"kind\":\"session.created\",\"session_id\":\"s_meta_only\",\"created_at\":\"2026-05-01T00:00:00Z\"}\n",
    );

    let sessions = list_sessions(home, Some(&workspace)).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].turn_count, 0);
    assert!(sessions[0].title.is_empty());
    assert_eq!(sessions[0].status, SessionStatus::Interrupted);
    assert_eq!(sessions[0].created_at, "2026-05-01T00:00:00Z");
}

#[test]
fn pruning_logs_does_not_break_session_listing() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = expected_sessions_dir(home, &workspace);
    std::fs::create_dir_all(&sessions_dir).unwrap();
    write_session(
        &sessions_dir,
        "s_keep",
        &session_events("s_keep", "2026-05-01T00:00:00Z", "keep session", "done"),
    );
    let events_path = sessions_dir.join("s_keep/events.jsonl");
    let before = EventStore::replay(&events_path).unwrap();

    let logs = home.join("logs/runtime");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(logs.join("old.jsonl"), vec![b'x'; 2 * 1024 * 1024]).unwrap();
    std::fs::write(logs.join("events.jsonl"), vec![b'e'; 2 * 1024 * 1024]).unwrap();

    let limits = kuku::config::LogsConfig {
        max_age_days: 14,
        max_total_size_mb: 1,
    };
    kuku::log::prune_logs(
        home,
        &limits,
        SystemTime::now(),
        kuku::log::PruneOptions::default(),
    )
    .unwrap();

    let sessions = list_sessions(home, Some(&workspace)).unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "s_keep");
    assert_eq!(sessions[0].title, "keep session");
    assert_eq!(sessions[0].status, SessionStatus::Done);
    assert!(events_path.exists());
    let replayed = EventStore::replay(&events_path).unwrap();
    assert_eq!(before, replayed);
    assert!(matches!(
        &replayed[0].payload,
        EventPayload::SessionCreated { session_id, .. } if session_id == "s_keep"
    ));
}

#[test]
fn only_a_committed_large_settlement_marks_session_done() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = expected_sessions_dir(home, &workspace);
    std::fs::create_dir_all(&sessions_dir).unwrap();

    let large_text = "x".repeat(5000);
    let journal = session_events("s_large_tail", "2026-05-01T00:00:00Z", "hello", &large_text);
    write_session(&sessions_dir, "s_large_tail", journal.trim_end());
    let sessions = list_sessions(home, Some(&workspace)).unwrap();
    assert_eq!(sessions[0].status, SessionStatus::Interrupted);

    write_session(&sessions_dir, "s_large_tail", &journal);
    let sessions = list_sessions(home, Some(&workspace)).unwrap();

    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].status, SessionStatus::Done);
}
