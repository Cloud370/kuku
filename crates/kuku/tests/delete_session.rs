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
fn only_the_selected_home_may_link_to_another_directory() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink as link;
    #[cfg(windows)]
    use std::os::windows::fs::symlink_dir as link;
    #[cfg(windows)]
    use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let alias = root.path().join("selected-home");
    let a = root.path().join("a");
    let b = root.path().join("b");
    for dir in [&home, &a, &b] {
        fs::create_dir(dir).unwrap();
    }
    let linked = link(&home, &alias);
    #[cfg(windows)]
    if linked
        .as_ref()
        .is_err_and(|err| err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32))
    {
        eprintln!("Windows requires Developer Mode or symlink privilege");
        return;
    }
    linked.unwrap();
    let project_a = kuku::session::project_home(&home, &a).unwrap();
    let project_b = kuku::session::project_home(&home, &b).unwrap();
    let sessions = project_b.join("sessions");
    write_session(&sessions, "demo");
    let events = sessions.join("demo/events.jsonl");
    let original = fs::read(&events).unwrap();
    fs::create_dir(&project_a).unwrap();
    link(&sessions, project_a.join("sessions")).unwrap();

    assert!(list_sessions(&alias, Some(&a)).unwrap().is_empty());
    assert_eq!(list_sessions(&alias, None).unwrap().len(), 1);
    assert!(delete_session(&alias, Some(&a), "demo").is_err());
    assert_eq!(fs::read(&events).unwrap(), original);
    assert!(!sessions.join("demo/events.jsonl.lock").exists());
    delete_session(&alias, Some(&b), "demo").unwrap();
    assert!(!events.exists());
}

#[test]
fn listing_and_deletion_do_not_create_missing_directories() {
    let root = tempdir().unwrap();
    let home = root.path().join("missing");
    for data in [home.as_path(), root.path()] {
        assert!(list_sessions(data, None).unwrap().is_empty());
        assert!(list_sessions(data, Some(root.path())).unwrap().is_empty());
        assert!(delete_session(data, Some(root.path()), "demo").is_err());
    }
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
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
    let lock = directory.join("events.jsonl.lock");
    assert!(!lock.exists());
    fs::hard_link(&memory, &lock).unwrap();
    assert!(delete_session(&home, Some(workspace), "demo").is_err());
    assert_eq!(fs::read_to_string(&memory).unwrap(), "unrelated project");
    fs::remove_file(lock).unwrap();
    fs::remove_file(memory).unwrap();
    write_session(&directory.join("sessions"), "child");
    assert!(delete_session(&home, Some(workspace), "demo").is_err());
    assert!(directory.join("sessions/child/events.jsonl").is_file());
    assert_eq!(fs::read(events).unwrap(), journal);
}

#[cfg(unix)]
#[test]
fn linked_lock_files_are_never_followed_by_delete_or_open() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path();
    let events = kuku::session::session_events_path(&home, workspace, "demo").unwrap();
    let directory = events.parent().unwrap();
    write_session(directory.parent().unwrap(), "demo");
    let note = workspace.join("note");
    fs::write(&note, "keep this").unwrap();
    let lock = directory.join("events.jsonl.lock");
    std::os::unix::fs::symlink(&note, &lock).unwrap();
    assert!(delete_session(&home, Some(workspace), "demo").is_err());
    assert_eq!(fs::read_to_string(&note).unwrap(), "keep this");
    assert!(kuku::event::EventStore::open(&events).is_err());
    assert_eq!(fs::read_to_string(note).unwrap(), "keep this");
    assert!(events.is_file() && lock.is_symlink());
}

#[test]
fn a_copied_journal_with_a_live_hard_link_cannot_be_deleted() {
    let root = tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path();
    let events = kuku::session::session_events_path(&home, workspace, "demo").unwrap();
    let directory = events.parent().unwrap();
    fs::create_dir_all(directory).unwrap();
    let original = workspace.join("original.jsonl");
    let writer = kuku::event::EventStore::open(&original).unwrap();
    fs::hard_link(original, &events).unwrap();
    assert!(matches!(
        delete_session(&home, Some(workspace), "demo"),
        Err(kuku::Error::SessionLocked { .. })
    ));
    assert!(events.is_file());
    assert!(!directory.join("events.jsonl.lock").exists());
    drop(writer);
    delete_session(&home, Some(workspace), "demo").unwrap();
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
