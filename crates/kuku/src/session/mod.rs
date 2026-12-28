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
    DelegationStatus, FileRewindChange, FileRewindPreview, ForegroundWait, HistoryPoint,
    IfUnanswered, Input, InputOutcome, InputSource, InputStatus, InputTiming, JobPage, JobResult,
    JobSnapshot, JobStatus, MAX_INPUT_VALUES, MAX_VALUE_NAME_BYTES, MessageRewind,
    ModelUsageSample, NamedValue, NamedValueKind, NamedValueSource, Observation, OutputChunk,
    OutputRead, OutputSegment, OutputStream, PendingInput, QuestionRequest, QueuedEdit, Receipt,
    ReplyPreview, ReplyPreviews, RuntimeLimits, Session, SessionHistory, SessionObserver,
    SessionOptions, StopRequester, StopSource, TurnIndex, TurnSummary, UsageTotals,
    UserMessagePreview, Withdrawal,
};

pub use id::{new_session_id, validate_session_id};
pub use list::{SessionFile, SessionListing, SessionSummary, list_sessions, session_files};
pub use paths::{
    HostLogKind, current_workspace, global_memory_path, host_log_path, kuku_home, project_home,
    project_memory_path, runtime_log_path, session_events_path, session_log_path,
};

use std::path::Path;

use crate::error::{Error, Result};

/// Remove an inactive Session while holding the same writer lock used by the journal.
pub fn delete_session(kuku_home: &Path, workspace: Option<&Path>, session_id: &str) -> Result<()> {
    let workspace = match workspace {
        Some(ws) => ws.to_path_buf(),
        None => paths::current_workspace()?,
    };
    validate_session_id(session_id)?;
    let events = paths::session_events_path(kuku_home, &workspace, session_id)?;
    let directory = events
        .parent()
        .expect("session events have a parent directory");
    let _writer = crate::event::store::acquire_file_lock(&events).map_err(|error| match error {
        Error::Io(err) if err.kind() == std::io::ErrorKind::WouldBlock => Error::SessionLocked {
            session: directory.to_owned(),
            holder_pid: 0,
        },
        other => other,
    })?;
    std::fs::remove_dir_all(directory)?;
    Ok(())
}
