mod common;

use kuku::session::{delete_session, list_sessions};
use std::fs;
use tempfile::tempdir;

fn write_session(dir: &std::path::Path, id: &str) {
    let session_dir = dir.join(id);
    fs::create_dir_all(&session_dir).unwrap();
    fs::write(
        session_dir.join("events.jsonl"),
        common::session_events(id, "2026-05-01T00:00:00Z", "hello", "done"),
    )
    .unwrap();
}

#[test]
fn delete_session_removes_directory() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = kuku::session::project_home(home, &workspace)
        .unwrap()
        .join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();

    write_session(&sessions_dir, "s_delete_me");

    let before = list_sessions(home, Some(&workspace)).unwrap();
    assert_eq!(before.len(), 1);

    delete_session(home, Some(&workspace), "s_delete_me").unwrap();

    let after = list_sessions(home, Some(&workspace)).unwrap();
    assert!(after.is_empty());
}

#[test]
fn delete_nonexistent_session_returns_error() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();

    let result = delete_session(home, Some(&workspace), "s_nonexistent");
    assert!(result.is_err());
}

#[test]
fn delete_active_session_returns_locked_error() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = kuku::session::project_home(home, &workspace)
        .unwrap()
        .join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();

    write_session(&sessions_dir, "s_active");
    let path = sessions_dir.join("s_active/events.jsonl");
    let _writer = kuku::event::EventStore::open(&path).unwrap();

    let result = delete_session(home, Some(&workspace), "s_active");
    assert!(result.is_err());
    assert!(sessions_dir.join("s_active").exists());
}

#[test]
fn delete_after_writer_release_succeeds() {
    let dir = tempdir().unwrap();
    let home = dir.path();
    let workspace = std::fs::canonicalize(dir.path()).unwrap();
    let sessions_dir = kuku::session::project_home(home, &workspace)
        .unwrap()
        .join("sessions");
    std::fs::create_dir_all(&sessions_dir).unwrap();

    write_session(&sessions_dir, "s_dead");
    drop(kuku::event::EventStore::open(sessions_dir.join("s_dead/events.jsonl")).unwrap());

    delete_session(home, Some(&workspace), "s_dead").unwrap();
    assert!(!sessions_dir.join("s_dead").exists());
}
