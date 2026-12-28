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
    let session = sessions_dir.join("s_delete_me");
    fs::create_dir(session.join("outputs")).unwrap();
    fs::create_dir(session.join("pre-revert-4")).unwrap();
    fs::write(session.join("events.jsonl.pack.tmp"), b"unfinished").unwrap();

    let before = list_sessions(home, Some(&workspace)).unwrap();
    assert_eq!(before.len(), 1);

    delete_session(home, Some(&workspace), "s_delete_me").unwrap();

    let after = list_sessions(home, Some(&workspace)).unwrap();
    assert!(after.is_empty());
    assert!(!session.exists());
}

#[test]
fn deleting_a_parent_session_preserves_a_nested_project_with_the_same_name() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("project");
    let nested = workspace.join("sessions/demo");
    fs::create_dir_all(&nested).unwrap();
    let project = kuku::session::project_home(&home, &nested).unwrap();
    write_session(&project.join("sessions"), "child");
    let memory = kuku::session::project_memory_path(&home, &nested).unwrap();
    fs::write(&memory, "child notes").unwrap();
    assert!(delete_session(&home, Some(&workspace), "demo").is_err());

    let parent = kuku::session::project_home(&home, &workspace).unwrap();
    write_session(&parent.join("sessions"), "demo");
    assert_eq!(list_sessions(&home, None).unwrap().len(), 2);
    delete_session(&home, Some(&workspace), "demo").unwrap();
    assert_eq!(fs::read_to_string(&memory).unwrap(), "child notes");
    let all = list_sessions(&home, None).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].session_id, "child");
    assert_eq!(
        all[0].workspace.canonicalize().unwrap(),
        nested.canonicalize().unwrap()
    );
}

#[test]
fn deletion_requires_a_journal_and_exclusive_directory_ownership() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path();
    let events = kuku::session::session_events_path(&home, workspace, "demo").unwrap();
    let directory = events.parent().unwrap();
    fs::create_dir_all(directory).unwrap();
    assert!(delete_session(&home, Some(workspace), "demo").is_err());
    assert_eq!(fs::read_dir(directory).unwrap().count(), 0);

    write_session(directory.parent().unwrap(), "demo");
    let journal = fs::read(&events).unwrap();
    let memory = directory.join("memory.md");
    fs::write(&memory, "unrelated project").unwrap();
    assert!(delete_session(&home, Some(workspace), "demo").is_err());
    assert_eq!(fs::read_to_string(&memory).unwrap(), "unrelated project");
    fs::remove_file(memory).unwrap();
    write_session(&directory.join("sessions"), "child");
    assert!(delete_session(&home, Some(workspace), "demo").is_err());
    assert!(directory.join("sessions/child/events.jsonl").is_file());
    assert_eq!(fs::read(events).unwrap(), journal);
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
