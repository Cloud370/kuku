use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::event::{EventPayload, EventStore, StoredEvent};
use crate::tool::builtin::common::content_hash;
use crate::{Error, Result};

use super::message_rewind::file_snapshot;
use super::{
    PlannedFile, REVERTABLE_KINDS, RewindVisibility, message_rewind_comparison_path,
    message_rewind_path, reject_symlink_components,
};

struct FilePlan {
    workspace: PathBuf,
    modified: BTreeMap<PathBuf, FileHistory>,
    other_changes: BTreeSet<String>,
}

struct FileHistory {
    first_change: u64,
    created: bool,
    snapshot: Option<String>,
    before: Option<String>,
    after: Option<String>,
    bytes: Option<u64>,
    verified: bool,
}

/// The proposed effect on one workspace file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileRewindChange {
    /// Workspace-relative path.
    pub path: String,
    /// Whether the restore would remove the file.
    pub remove: bool,
    /// Lines added and removed when applying the restore, when available.
    pub lines: Option<(usize, usize)>,
}

/// A preview of the file changes that an explicit Turn rewind can apply.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileRewindPreview {
    /// Identity of the exact approved file plan.
    pub fingerprint: String,
    /// Verified file changes.
    pub changes: Vec<FileRewindChange>,
    /// Paths whose previous or current version could not be verified.
    pub skipped: Vec<String>,
}

pub(crate) struct VerifiedFileRewind {
    pub(crate) files: Vec<PlannedFile>,
    pub(crate) preview: FileRewindPreview,
}

pub(crate) fn plan_file_rewind(
    path: &Path,
    workspace: &Path,
    address: &str,
    target: u64,
) -> Result<VerifiedFileRewind> {
    let plan = EventStore::with_file_history(path, |mut history| {
        let visibility = RewindVisibility::new(&history.take_controls());
        if visibility.hidden_start(address, target).is_some() {
            return Err(Error::InvalidArgument(
                "Files can be restored only when going back within the current history".into(),
            ));
        }
        let mut plan = FilePlan {
            workspace: workspace.canonicalize()?,
            modified: BTreeMap::new(),
            other_changes: BTreeSet::new(),
        };
        history.visit(target, u64::MAX, |event| {
            plan.observe_change(&event, address, &visibility)
        })?;
        plan.check_conflicts()?;
        history.visit(0, plan.snapshot_end(), |event| {
            plan.observe_snapshot(&event, &visibility);
            Ok(())
        })?;
        Ok(plan)
    })?;

    let mut files = Vec::new();
    let mut changes = Vec::new();
    let mut skipped = Vec::new();
    let mut identities = Vec::new();
    for (path, version) in plan.modified {
        reject_symlink_components(&plan.workspace, &path)?;
        let name = path
            .strip_prefix(&plan.workspace)
            .unwrap_or(&path)
            .display()
            .to_string();
        let current = version
            .bytes
            .and_then(|bytes| read_observed_file(&path, bytes).ok());
        let current_hash = current.as_ref().map(|text| content_hash(text.as_bytes()));
        let previous_hash = version
            .snapshot
            .as_ref()
            .map(|text| content_hash(text.as_bytes()));
        if !version.verified
            || current_hash.is_none()
            || current_hash != version.after
            || previous_hash != version.before
            || (version.snapshot.is_none() && !version.created)
        {
            skipped.push(name);
            continue;
        }
        let current = current.unwrap();
        if version.snapshot.as_ref() == Some(&current) {
            continue;
        }
        let new_hash = current_hash.unwrap();
        let remove = version.snapshot.is_none();
        let lines = match &version.snapshot {
            Some(old) => crate::tool::builtin::line_change_counts(&current, old),
            None => Some((0, current.lines().count())),
        };
        identities.push((name.clone(), previous_hash, new_hash.clone()));
        changes.push(FileRewindChange {
            path: name,
            remove,
            lines,
        });
        files.push(PlannedFile {
            path,
            expected_hash: new_hash,
            restore: version.snapshot,
        });
    }
    let fingerprint = content_hash(&serde_json::to_vec(&(address, target, identities))?);
    Ok(VerifiedFileRewind {
        files,
        preview: FileRewindPreview {
            fingerprint,
            changes,
            skipped,
        },
    })
}

fn read_observed_file(path: &Path, bytes: u64) -> std::io::Result<String> {
    let metadata = std::fs::metadata(path)?;
    if !metadata.is_file() || metadata.len() != bytes {
        return Err(std::io::Error::other(
            "file length changed since the recorded edit",
        ));
    }
    let mut text = String::new();
    std::fs::File::open(path)?
        .take(bytes.saturating_add(1))
        .read_to_string(&mut text)?;
    Ok(text)
}

impl FilePlan {
    fn observe_change(
        &mut self,
        event: &StoredEvent,
        conversation: &str,
        visibility: &RewindVisibility,
    ) -> Result<()> {
        let EventPayload::ToolResult {
            structured: Some(facts),
            ..
        } = &event.payload
        else {
            return Ok(());
        };
        let Some(kind) = facts["kind"]
            .as_str()
            .filter(|kind| REVERTABLE_KINDS.contains(kind))
        else {
            return Ok(());
        };
        let Some(path) = facts["canonical_path"]
            .as_str()
            .or_else(|| facts["path"].as_str())
        else {
            return Ok(());
        };
        let owner = event.payload.agent_address();
        if owner != Some(conversation) {
            self.other_changes.insert(path.to_owned());
        } else if visibility.includes(event, owner) {
            let path = message_rewind_path(&self.workspace, path)?;
            let before = facts["content_hash_before"].as_str();
            let file = self.modified.entry(path).or_insert_with(|| FileHistory {
                first_change: event.id,
                created: kind == "file_write" && facts["created"] == true,
                snapshot: None,
                before: before.map(str::to_owned),
                after: None,
                bytes: None,
                verified: true,
            });
            if file.first_change != event.id {
                file.verified &= file.after.as_deref() == before;
            }
            file.after = facts["content_hash_after"].as_str().map(str::to_owned);
            file.verified &= facts["commit_state"] == "committed" && file.after.is_some();
            file.bytes = facts["bytes_written"].as_u64();
        }
        Ok(())
    }

    fn check_conflicts(&self) -> Result<()> {
        for path in &self.other_changes {
            if self
                .modified
                .contains_key(&message_rewind_comparison_path(path)?)
            {
                return Err(Error::InvalidArgument(format!(
                    "cannot restore {path} because another Agent recorded a later change"
                )));
            }
        }
        Ok(())
    }

    fn snapshot_end(&self) -> u64 {
        self.modified
            .values()
            .filter(|change| !change.created)
            .map(|change| change.first_change)
            .max()
            .unwrap_or_default()
    }

    fn observe_snapshot(&mut self, event: &StoredEvent, visibility: &RewindVisibility) {
        if let Some((path, content)) = file_snapshot(event, &self.workspace) {
            if let Some(change) = self.modified.get_mut(&path).filter(|change| {
                !change.created
                    && event.id < change.first_change
                    && visibility.includes(event, event.payload.agent_address())
            }) {
                change.snapshot = Some(content.to_owned());
            }
        }
    }
}
