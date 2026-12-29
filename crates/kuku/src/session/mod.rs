#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
/// Whether a session is still running, finished cleanly, or was interrupted.
pub enum SessionStatus {
    Active,
    Done,
    Interrupted,
}

impl std::fmt::Display for SessionStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionStatus::Active => write!(f, "active"),
            SessionStatus::Done => write!(f, "done"),
            SessionStatus::Interrupted => write!(f, "interrupted"),
        }
    }
}

pub mod id;
pub mod list;
pub mod paths;
pub mod runtime;

pub use runtime::{
    Activation, AgentAssignment, AgentConfig, AgentSnapshot, AgentStatus, AgentView, ContextUsage,
    DelegationStatus, FileRewindChange, FileRewindPreview, ForegroundWait, HistoryPoint, Input,
    InputOutcome, InputSource, InputStatus, InputTiming, JobPage, JobResult, JobSnapshot,
    JobStatus, MAX_INPUT_VALUES, MAX_VALUE_NAME_BYTES, MessageRewind, ModelUsageSample, NamedValue,
    NamedValueKind, NamedValueSource, Observation, OutputChunk, OutputRead, OutputSegment,
    OutputStream, PendingInput, QuestionRequest, QueuedEdit, Receipt, ReplyPreview, ReplyPreviews,
    RuntimeLimits, Session, SessionHistory, SessionObserver, SessionOptions, StopRequester,
    StopSource, TurnIndex, TurnSummary, UsageTotals, UserMessagePreview, Withdrawal,
};

pub use id::{new_session_id, validate_session_id};
pub use list::{SessionFile, SessionListing, SessionSummary, list_sessions, session_files};
pub use paths::{
    HostLogKind, current_workspace, global_memory_path, host_log_path, kuku_home, project_home,
    project_memory_path, runtime_log_path, session_events_path, session_log_path,
};

use std::ffi::OsStr;
use std::io;
use std::path::Path;

use crate::error::{Error, Result};
use crate::util::bound_directory::BoundDirectory;

fn entry_type(entry: &std::fs::DirEntry) -> io::Result<std::fs::FileType> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

        // Windows can report reparse points as ordinary directories.
        if entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unexpected reparse point",
            ));
        }
    }
    entry.file_type()
}

/// Remove an inactive Session while holding the same writer lock used by the journal.
/// Refuse to remove directories without a regular journal or with unrelated entries.
pub fn delete_session(kuku_home: &Path, workspace: Option<&Path>, session_id: &str) -> Result<()> {
    let workspace = match workspace {
        Some(ws) => ws.to_path_buf(),
        None => paths::current_workspace()?,
    };
    // The caller may select a linked home. Never follow links below that root.
    let events = paths::session_events_path(&kuku_home.canonicalize()?, &workspace, session_id)?;
    let directory = events
        .parent()
        .expect("session events have a parent directory");
    let sessions = BoundDirectory::open(directory.parent().expect("Session has a parent"))?;
    #[cfg(unix)]
    let bound = deletion::open(&sessions, OsStr::new(session_id))?;
    #[cfg(windows)]
    let bound = BoundDirectory::open(directory)?;
    let _writer = crate::event::store::lock_for_deletion(
        &events,
        #[cfg(unix)]
        &bound,
    )
    .map_err(|error| match error {
        Error::Io(err) if err.kind() == io::ErrorKind::WouldBlock => Error::SessionLocked {
            session: directory.to_owned(),
            holder_pid: 0,
        },
        other => other,
    })?;
    // A journal can coexist with unrelated project data. Check the entire
    // top level before deleting anything, without walking outputs or backups.
    #[cfg(unix)]
    deletion::remove(&sessions, &bound, directory)?;
    #[cfg(windows)]
    {
        for entry in directory.read_dir()? {
            let entry = entry?;
            let kind = entry_type(&entry)?;
            check_entry(directory, &entry.file_name(), kind.is_file(), kind.is_dir())?;
        }
        // Release the leaf's deny-delete handle, keeping its ancestors pinned.
        drop(bound);
        std::fs::remove_dir_all(directory)?;
        drop(sessions);
    }
    Ok(())
}

fn check_entry(directory: &Path, name: &OsStr, file: bool, dir: bool) -> Result<()> {
    let owned = match name.to_str() {
        Some("events.jsonl" | "events.jsonl.lock" | "events.jsonl.pack.tmp") => file,
        Some("outputs") => dir,
        Some(name) => {
            dir && name
                .strip_prefix("pre-revert-")
                .is_some_and(|id| id.parse::<u64>().is_ok())
        }
        None => false,
    };
    if !owned {
        return Err(Error::InvalidArgument(format!(
            "cannot delete Session containing an unrelated entry at {}",
            directory.join(name).display()
        )));
    }
    Ok(())
}

// Unix directory handles do not prevent renames. Keep every operation relative
// to the directory checked and locked, including removal of nested outputs.
#[cfg(unix)]
mod deletion {
    use std::fs::File;
    use std::os::fd::AsFd;
    use std::os::unix::ffi::OsStrExt;

    use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, openat, statat, unlinkat};

    use super::{BoundDirectory, OsStr, Path, Result, check_entry, io};

    pub(super) fn open(parent: &impl AsFd, name: &OsStr) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(openat(parent, name, flags, Mode::empty())?.into())
    }

    pub(super) fn remove(parent: &BoundDirectory, session: &File, path: &Path) -> Result<()> {
        visit(session, |name, kind| {
            check_entry(path, name, kind.is_file(), kind.is_dir())
        })?;
        clear(session, Some(path))?;
        let name = path.file_name().expect("Session has a directory name");
        unlinkat(parent, name, AtFlags::REMOVEDIR).map_err(io::Error::from)?;
        Ok(())
    }

    fn clear(directory: &File, session: Option<&Path>) -> Result<()> {
        visit(directory, |name, kind| {
            // An unrelated entry may have appeared since the first pass.
            if let Some(path) = session {
                check_entry(path, name, kind.is_file(), kind.is_dir())?;
            }
            let flags = if kind.is_dir() {
                clear(&open(directory, name)?, None)?;
                AtFlags::REMOVEDIR
            } else {
                AtFlags::empty()
            };
            unlinkat(directory, name, flags).map_err(io::Error::from)?;
            Ok(())
        })
    }

    fn visit(
        directory: &File,
        mut entry: impl FnMut(&OsStr, FileType) -> Result<()>,
    ) -> Result<()> {
        for item in Dir::read_from(directory).map_err(io::Error::from)? {
            let item = item.map_err(io::Error::from)?;
            let name = OsStr::from_bytes(item.file_name().to_bytes());
            if name == "." || name == ".." {
                continue;
            }
            let mut kind = item.file_type();
            if kind == FileType::Unknown {
                let stat =
                    statat(directory, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)?;
                kind = FileType::from_raw_mode(stat.st_mode);
            }
            entry(name, kind)?;
        }
        Ok(())
    }

    #[test]
    fn replacing_a_bound_parent_cannot_redirect_session_removal() {
        use std::fs;
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        let a = home.join("a");
        let b = home.join("b");
        let moved = home.join("moved");
        for parent in [&a, &b] {
            fs::create_dir_all(parent.join("demo/outputs")).unwrap();
            fs::write(parent.join("demo/events.jsonl"), "keep").unwrap();
        }
        symlink(&b, a.join("demo/outputs/other")).unwrap();
        let parent = BoundDirectory::open(&a).unwrap();
        let session = open(&parent, OsStr::new("demo")).unwrap();
        fs::rename(&a, &moved).unwrap();
        symlink(&b, &a).unwrap();
        let events = a.join("demo/events.jsonl");
        let _writer = crate::event::store::lock_for_deletion(&events, &session).unwrap();
        remove(&parent, &session, &a.join("demo")).unwrap();
        assert!(!moved.join("demo").exists());
        assert_eq!(
            fs::read_to_string(b.join("demo/events.jsonl")).unwrap(),
            "keep"
        );
    }
}
