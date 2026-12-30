use std::fs;
use std::path::{Path, PathBuf};

use super::paths::SESSIONS_DIR;
use crate::error::{Error, Result};
use crate::event::EventStore;
use crate::event::store::JournalSummary;
use crate::session::{AgentStatus, Session, SessionStatus};
use crate::util::bound_directory::BoundDirectory;

#[derive(Debug, Clone)]
/// Summary metadata for a session in a workspace.
pub struct SessionSummary {
    pub session_id: String,
    pub workspace: PathBuf,
    pub title: String,
    pub created_at: String,
    pub turn_count: u64,
    pub status: SessionStatus,
    pub mtime: String,
    pub size: u64,
}

/// A discovered Session journal and the workspace containing it.
pub struct SessionFile {
    session_id: String,
    workspace: PathBuf,
    path: PathBuf,
    mtime: String,
    size: u64,
}

/// The Session picker projection, built from a single journal read or a live Session.
pub struct SessionListing {
    pub summary: SessionSummary,
    pub waiting_agents: Vec<String>,
}

impl SessionFile {
    /// Workspace from the project directory, without opening the journal.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    pub fn events_path(&self) -> &Path {
        &self.path
    }

    /// Read the lightweight picker summary only for this entry. For a writer
    /// in another process, only sealed metadata is available.
    pub fn read_summary(&self) -> SessionSummary {
        match EventStore::journal_summary(self.events_path()) {
            Err(error) if writer_busy(&error) => self.busy_summary(),
            facts => self.summary(facts.unwrap_or_default()),
        }
    }

    pub fn listing(&self, open: Option<&Session>) -> Result<SessionListing> {
        let (facts, agents, pending_title) = match Session::listing(&self.path, open) {
            Err(error) if writer_busy(&error) => {
                return Ok(SessionListing {
                    summary: self.busy_summary(),
                    waiting_agents: Vec::new(),
                });
            }
            result => result?,
        };
        let mut summary = self.summary(facts);
        if summary.title.is_empty() {
            summary.title = pending_title.unwrap_or_default();
        }
        if agents
            .iter()
            .any(|agent| agent.status == AgentStatus::Running)
        {
            summary.status = SessionStatus::Active;
        } else if agents.iter().any(|agent| {
            matches!(
                agent.status,
                AgentStatus::Interrupted | AgentStatus::Stopped
            )
        }) {
            summary.status = SessionStatus::Interrupted;
        } else if agents.iter().any(|agent| agent.turn.is_some()) {
            summary.status = SessionStatus::Done;
        }
        let waiting_agents = agents
            .into_iter()
            .filter(|agent| agent.status == AgentStatus::Waiting)
            .map(|agent| agent.address)
            .collect();
        Ok(SessionListing {
            summary,
            waiting_agents,
        })
    }

    fn busy_summary(&self) -> SessionSummary {
        let mut summary =
            self.summary(EventStore::sealed_prefix_summary(&self.path).unwrap_or_default());
        summary.status = SessionStatus::Active;
        summary
    }

    fn summary(&self, facts: JournalSummary) -> SessionSummary {
        SessionSummary {
            session_id: self.session_id.clone(),
            workspace: self.workspace.clone(),
            title: facts.title.unwrap_or_default(),
            created_at: facts.created_at,
            turn_count: facts.turns,
            status: session_status(&self.path, facts.main_completed),
            mtime: self.mtime.clone(),
            size: self.size,
        }
    }
}

/// List sessions, optionally filtered to a single workspace.
/// When workspace is None, walks all workspaces under `p/`.
/// Sorted by mtime descending (most recent first).
pub fn list_sessions(kuku_home: &Path, workspace: Option<&Path>) -> Result<Vec<SessionSummary>> {
    Ok(session_files(kuku_home, workspace)?
        .into_iter()
        .map(|file| file.read_summary())
        .collect())
}

/// Discover Sessions in newest-first order without reading their event records.
pub fn session_files(kuku_home: &Path, workspace: Option<&Path>) -> Result<Vec<SessionFile>> {
    let mut files = Vec::new();
    // Match the Session lease key even for a relative, linked or ordinary Windows home.
    let home = match kuku_home.canonicalize() {
        Ok(home) => home,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(files),
        Err(error) => return Err(error.into()),
    };
    if let Some(ws) = workspace {
        let sessions_dir = super::paths::project_home(&home, ws)?.join(SESSIONS_DIR);
        if let Ok(_bound) = BoundDirectory::open(&sessions_dir) {
            collect_sessions(&mut files, &sessions_dir, ws)?;
        }
    } else {
        let p_dir = home.join("p");
        if let Ok(_bound) = BoundDirectory::open(&p_dir) {
            find_sessions_dirs(&mut files, &p_dir, &p_dir)?;
        }
    };

    files.sort_by(|a, b| b.mtime.cmp(&a.mtime));
    Ok(files)
}

fn collect_sessions(
    files: &mut Vec<SessionFile>,
    sessions_dir: &Path,
    workspace: &Path,
) -> Result<()> {
    let entries = match fs::read_dir(sessions_dir) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };

    for entry in entries.flatten() {
        if !super::entry_type(&entry).is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let events_path = entry.path().join("events.jsonl");
        let Some((mtime, size)) = file_stat(&events_path) else {
            continue;
        };
        let session_id = entry.file_name().to_string_lossy().into_owned();

        files.push(SessionFile {
            session_id,
            workspace: workspace.to_path_buf(),
            path: events_path,
            mtime,
            size,
        });
    }
    Ok(())
}

fn writer_busy(error: &Error) -> bool {
    matches!(error, Error::Io(error) if error.kind() == std::io::ErrorKind::WouldBlock)
}

fn session_status(path: &Path, completed: bool) -> SessionStatus {
    if super::runtime::is_open(path) {
        return SessionStatus::Active;
    }
    if completed {
        SessionStatus::Done
    } else {
        SessionStatus::Interrupted
    }
}

fn file_stat(path: &Path) -> Option<(String, u64)> {
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| {
            let dt: time::OffsetDateTime = t.into();
            dt.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_default();
    Some((mtime, meta.len()))
}

fn find_sessions_dirs(files: &mut Vec<SessionFile>, p_dir: &Path, current: &Path) -> Result<()> {
    let entries = match fs::read_dir(current) {
        Ok(e) => e,
        Err(_) => return Ok(()),
    };
    for entry in entries.flatten() {
        if !super::entry_type(&entry).is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path();
        if path.file_name().is_some_and(|n| n == SESSIONS_DIR) {
            let project_home = path.parent().unwrap();
            let workspace = super::paths::workspace_from_project_home(p_dir, project_home);
            let _ = collect_sessions(files, &path, &workspace);
        } else {
            find_sessions_dirs(files, p_dir, &path)?;
        }
    }
    Ok(())
}
