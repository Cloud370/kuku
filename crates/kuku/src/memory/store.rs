//! Locked, version-checked edits to ordinary Markdown. Only the Markdown supplies content.

mod index;
mod markdown;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::io;
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::session::{global_memory_path, paths::bound_project_home, project_home};
use crate::tool::builtin::common::{
    FILE_SCAN_BYTES, LimitedReader, WorkspaceFiles, content_hash, format_content_hash,
};
use crate::util::json::write_bounded_json;
use crate::util::path::is_blocked_relative_path;
use crate::{Error, Result};

use super::{
    MemoryChange, MemoryDocument, MemoryEdit, MemoryEntry, MemoryMode, MemoryReference, MemoryScope,
};
use index::{Action, Receipt, Revision, Snapshot};
use markdown::Markdown;

const MAX_SOURCE_BYTES: u64 = 1024 * 1024;
const MAX_SOURCE_FILES: usize = 32;
const MAX_ENTRIES_BYTES: usize = 128 * 1024;
const MAX_DOCUMENT_BYTES: usize = 160 * 1024;
const MODE_LIMIT: usize = 64;

fn stale_notice(reference: &MemoryReference) -> String {
    format!("Source changed or unavailable ({})", reference.path)
}

impl MemoryDocument {
    pub(crate) fn check_context_size(&self) -> Result<()> {
        self.check_size(MAX_DOCUMENT_BYTES)
    }

    // A source can change independently of every other source. Budget for
    // the larger JSON representation at each position without reading files.
    fn check_write_size(&self) -> Result<()> {
        let mut budget = MAX_DOCUMENT_BYTES;
        for entry in &self.entries {
            if let Some(reference) = &entry.reference {
                let notice = serde_json::to_string(&stale_notice(reference))?.len();
                let text = serde_json::to_string(&entry.text)?.len();
                budget = budget.saturating_sub(notice.saturating_sub(text));
            }
        }
        self.check_size(budget)
    }

    fn check_size(&self, budget: usize) -> Result<()> {
        write_bounded_json(self, budget, io::sink())
            .map(|_| ())
            .map_err(|_| invalid("memory document exceeds the context budget"))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WriteOutcome {
    Saved,
    PreviouslySaved {
        before: String,
        after: String,
    },
    Unchanged,
    Suggest {
        version: String,
        reason: &'static str,
    },
}

pub(crate) enum WritePolicy {
    Human,
    Agent { suggest: bool },
}

pub(crate) struct MemoryStore {
    home: PathBuf,
    workspace: PathBuf,
    max_bytes: usize,
}

impl MemoryMode {
    /// Read the current project preference, including the data directory default.
    pub fn for_workspace(data_dir: &Path, workspace: &Path) -> Result<Self> {
        // StableFile requires a canonical parent, including the Windows volume prefix.
        let home = match data_dir.canonicalize() {
            Ok(home) => home,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::Auto),
            Err(error) => return Err(error.into()),
        };
        let path = project_home(&home, workspace)?.join("memory.mode");
        Self::read_mode(&home, &path)
    }

    fn read_mode(home: &Path, project: &Path) -> Result<Self> {
        for file in [project, &home.join("memory.mode")] {
            if let Some(text) = index::read_optional(file, MODE_LIMIT)? {
                return match text.trim() {
                    "auto" => Ok(MemoryMode::Auto),
                    "suggest" => Ok(MemoryMode::Suggest),
                    "off" => Ok(MemoryMode::Off),
                    _ => Err(invalid(
                        "invalid memory.mode, expected auto, suggest or off",
                    )),
                };
            }
        }
        Ok(MemoryMode::Auto)
    }
}

impl MemoryStore {
    pub(crate) fn new(home: &Path, workspace: &Path, max_bytes: usize) -> Self {
        // KUKU_HOME may be relative or a symlink. Resolve the selected root before
        // the no-follow file operations below, leaving descendants untrusted.
        let home = home
            .canonicalize()
            .or_else(|_| std::path::absolute(home))
            .unwrap_or_else(|_| home.to_owned());
        let workspace = std::path::absolute(workspace).unwrap_or_else(|_| workspace.to_owned());
        Self {
            home,
            workspace,
            max_bytes,
        }
    }

    fn open(&self, scope: MemoryScope, write: bool) -> Result<Snapshot> {
        let path = match scope {
            MemoryScope::Global => global_memory_path(&self.home),
            MemoryScope::Project => {
                bound_project_home(&self.home, &self.workspace)?.join("memory.md")
            }
        };
        Snapshot::open(path, self.max_bytes, write)
    }

    fn mode_path(&self) -> Result<PathBuf> {
        Ok(bound_project_home(&self.home, &self.workspace)?.join("memory.mode"))
    }

    pub(crate) fn set_mode(
        &self,
        mode: MemoryMode,
        intent: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let path = self.mode_path()?;
        let _gate = index::exclusive_lock(&path.with_extension("mode.lock"))?;
        let expected = index::read_optional(&path, MODE_LIMIT)?.map(|s| content_hash(s.as_bytes()));
        let value = match mode {
            MemoryMode::Auto => "auto\n",
            MemoryMode::Suggest => "suggest\n",
            MemoryMode::Off => "off\n",
        };
        intent()?;
        index::publish(&path, expected.as_deref(), value.as_bytes(), MODE_LIMIT)
    }

    /// Recover the outcome of a file effect even if its Session event was interrupted.
    /// An unseen or duplicate proposal has no effect. Only an actual undo returns Some(None).
    pub(crate) fn receipt(
        &self,
        scope: MemoryScope,
        id: &str,
    ) -> Result<Option<Option<MemoryChange>>> {
        let snapshot = self.open(scope, false)?;
        Ok(match snapshot.receipt(id) {
            None | Some(Receipt::Skipped) => None,
            Some(Receipt::Undone(_)) => Some(None),
            Some(Receipt::Saved(record)) => Some(Some(record.change.clone())),
        })
    }

    pub(crate) fn read(&self, scope: MemoryScope) -> Result<MemoryDocument> {
        let snapshot = self.open(scope, false)?;
        let mut sources = HashMap::new();
        let mut remaining = 4 * MAX_SOURCE_BYTES;
        Self::document(scope, &snapshot.raw, &snapshot, None, |reference| {
            let path = &reference.path;
            if sources.len() < MAX_SOURCE_FILES && !sources.contains_key(path) {
                sources.insert(path.clone(), self.source_hash(path, &mut remaining).ok());
            }
            sources.get(path).and_then(Option::as_ref) != Some(&reference.hash)
        })
    }

    // Apply the same inspection budget to real reads and projected versions.
    // Checking a local change never needs to reopen every referenced source.
    fn document(
        scope: MemoryScope,
        raw: &str,
        snapshot: &Snapshot,
        replacement: Option<&MemoryChange>,
        mut is_stale: impl FnMut(&MemoryReference) -> bool,
    ) -> Result<MemoryDocument> {
        let parsed = Markdown::parse(raw);
        let mut entries = Vec::new();
        let mut entry_budget = MAX_ENTRIES_BYTES - 2; // JSON array delimiters
        let mut encoded = Vec::new();
        let mut content = String::new();
        let mut offset = 0;
        for bullet in parsed.bullets {
            let change = replacement
                .filter(|change| change.edit.after.as_deref() == Some(bullet.text))
                .or_else(|| snapshot.active(bullet.text).map(|r| &r.change));
            let reference = change.and_then(|change| change.edit.reference.as_ref());
            let mut stale = false;
            if let Some(reference) = reference
                && is_stale(reference)
            {
                stale = true;
                content.push_str(&raw[offset..bullet.body.start]);
                content.push_str(&stale_notice(reference));
                offset = bullet.body.end;
            }
            // The inspection surface retains exact editable text, including stale entries.
            // Only the filtered content is supplied to the model.
            // A large shared heading can otherwise turn a small handwritten list into
            // a quadratic allocation. Charge each encoded entry before retaining it.
            let entry = MemoryEntry {
                text: bullet.text.to_owned(),
                heading: bullet.heading.map(str::to_owned),
                origin: change.map(|change| change.origin.clone()),
                reference: reference.cloned(),
                stale,
            };
            encoded.clear();
            write_bounded_json(&entry, entry_budget, &mut encoded)
                .map_err(|_| invalid("memory entries exceed the inspection budget"))?;
            entry_budget = entry_budget.saturating_sub(encoded.len() + 1);
            entries.push(entry);
        }
        content.push_str(&raw[offset..]);
        Ok(MemoryDocument {
            scope,
            content,
            version: snapshot.version.clone(),
            entries,
        })
    }

    /// Bind a Session intent to the exact bytes verified under the document lock.
    /// A new item can be appended to the latest file. Replacements and proposals
    /// instead require the version observed by the deciding Agent or human.
    pub(crate) fn publish(
        &self,
        change: &MemoryChange,
        version: Option<&str>,
        policy: WritePolicy,
        intent: impl FnOnce(&str, &str) -> Result<()>,
    ) -> Result<WriteOutcome> {
        let mut snapshot = self.open(change.edit.scope, true)?;
        let _gate;
        let review = match policy {
            WritePolicy::Human => None,
            WritePolicy::Agent { suggest } => {
                let path = self.mode_path()?;
                _gate = index::exclusive_lock(&path.with_extension("mode.lock"))?;
                match MemoryMode::read_mode(&self.home, &path)? {
                    MemoryMode::Off => return Err(invalid("Agent memory writes are off")),
                    MemoryMode::Suggest => Some("Project policy requires review"),
                    MemoryMode::Auto if suggest => Some("Agent requested review"),
                    MemoryMode::Auto => snapshot.review_reason(change),
                }
            }
        };
        let edit = &change.edit;
        let id = &change.origin.id;
        if id.is_empty() {
            return Err(invalid("memory change needs an evidence ID"));
        }
        if let Some(receipt) = snapshot.receipt(id) {
            if let (WritePolicy::Human, Receipt::Saved(record)) = (&policy, receipt)
                && record.change == *change
            {
                return Ok(WriteOutcome::PreviouslySaved {
                    before: record.before.clone(),
                    after: record.version.clone(),
                });
            }
            return Ok(WriteOutcome::Unchanged);
        }
        if version.is_some_and(|version| snapshot.version != version)
            || version.is_none() && edit.before.is_some()
        {
            return Err(invalid("memory changed since the proposal. Read it again"));
        }
        if let Some(reference) = &edit.reference
            && (edit.scope != MemoryScope::Project
                || edit.after.is_none()
                || self.reference(&reference.path)? != *reference)
        {
            return Err(invalid(
                "project memory source is stale or outside this edit's scope",
            ));
        }
        if matches!(policy, WritePolicy::Agent { .. })
            && let (Some(before), Some(reference)) = (&edit.before, &edit.reference)
            && !snapshot.active(before).is_some_and(|record| {
                record
                    .change
                    .edit
                    .reference
                    .as_ref()
                    .is_some_and(|old| old.path == reference.path)
            })
        {
            return Err(invalid("changing a user note requires a direct user quote"));
        }
        let parsed = Markdown::parse(&snapshot.raw);
        let Some(patch) = parsed.edit(edit)? else {
            if review.is_none() {
                snapshot.skip(id)?;
            }
            return Ok(WriteOutcome::Unchanged);
        };
        let updated = patch.apply(&snapshot.raw)?;
        if updated.len() > self.max_bytes {
            return Err(invalid("memory edit exceeds the file budget"));
        }
        let check = Self::document(edit.scope, &updated, &snapshot, Some(change), |_| false)?;
        check.check_write_size()?;
        if let Some(text) = &edit.after {
            let mut matches = check.entries.iter().filter(|b| b.text == *text);
            if !matches.next().is_some_and(|bullet| {
                edit.heading
                    .as_deref()
                    .is_none_or(|h| Some(h) == bullet.heading.as_deref())
            }) || matches.next().is_some()
            {
                return Err(invalid(
                    "edit does not produce one unambiguous Markdown list item",
                ));
            }
        }
        if let Some(reason) = review {
            return Ok(WriteOutcome::Suggest {
                version: snapshot.version,
                reason,
            });
        }
        let previous = edit
            .before
            .as_deref()
            .and_then(|text| snapshot.active(text))
            .map(|r| r.change.origin.id.clone());
        let record = Revision {
            before: snapshot.version.clone(),
            change: change.clone(),
            previous,
            inverse: patch.reverse(),
            version: content_hash(updated.as_bytes()),
        };
        intent(&snapshot.version, &record.version)?;
        snapshot.commit(Action::Save(Box::new(record)), &updated, self.max_bytes)?;
        Ok(WriteOutcome::Saved)
    }

    pub(crate) fn revert(
        &self,
        scope: MemoryScope,
        id: &str,
        intent: impl FnOnce(&str, &str) -> Result<()>,
    ) -> Result<bool> {
        let mut snapshot = self.open(scope, true)?;
        let record = match snapshot.receipt(id) {
            None => return Err(invalid("unknown memory change")),
            Some(Receipt::Undone(_) | Receipt::Skipped) => return Ok(false),
            Some(Receipt::Saved(record)) => record,
        };
        let edit = &record.change.edit;
        if let Some(text) = &edit.after
            && snapshot
                .active(text)
                .is_none_or(|r| r.change.origin.id != id)
        {
            return Err(invalid("memory change was superseded"));
        }
        let updated = if snapshot.version == record.version {
            record.inverse.apply(&snapshot.raw)?
        } else {
            // A later edit moved offsets. Only invert a still-unique, still-owned item.
            // A deleted item's original insertion point is no longer established.
            if edit.after.is_none() {
                return Err(invalid(
                    "memory changed after deletion. Cannot safely restore the item",
                ));
            }
            Markdown::parse(&snapshot.raw)
                .edit(&MemoryEdit {
                    scope,
                    heading: edit.heading.clone(),
                    before: edit.after.clone(),
                    after: edit.before.clone(),
                    reference: None,
                })?
                .ok_or_else(|| invalid("memory undo no longer matches"))?
                .apply(&snapshot.raw)?
        };
        let previous = record
            .previous
            .as_deref()
            .and_then(|id| match snapshot.receipt(id) {
                Some(Receipt::Saved(previous)) => Some(&previous.change),
                _ => None,
            });
        Self::document(scope, &updated, &snapshot, previous, |_| false)?.check_write_size()?;
        intent(&snapshot.version, &content_hash(updated.as_bytes()))?;
        snapshot.commit(Action::Undo(id.to_owned()), &updated, self.max_bytes)
    }

    pub(crate) fn reference(&self, path: &str) -> Result<MemoryReference> {
        let mut remaining = MAX_SOURCE_BYTES;
        Ok(MemoryReference {
            path: path.to_owned(),
            hash: self.source_hash(path, &mut remaining)?,
        })
    }

    fn source_hash(&self, path: &str, remaining: &mut u64) -> Result<String> {
        let relative = Path::new(path);
        if path.is_empty()
            || path.contains(['\r', '\n', '\0'])
            || relative
                .components()
                .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
            || is_blocked_relative_path(&path.to_ascii_lowercase())
        {
            return Err(invalid(
                "memory source must be a permitted workspace-relative file",
            ));
        }
        let workspace = WorkspaceFiles::new(&self.workspace)?;
        let mut file = workspace.open(relative, &|| false)?;
        let mut budget = MAX_SOURCE_BYTES.min(*remaining);
        file.check_size(budget, FILE_SCAN_BYTES)?;
        let mut hash = Sha256::new();
        let bytes = io::copy(
            &mut LimitedReader::new(&mut file, &mut budget, FILE_SCAN_BYTES),
            &mut hash,
        )?;
        *remaining -= bytes;
        workspace.verify(relative, &file)?;
        workspace.verify_root()?;
        Ok(format_content_hash(hash))
    }
}

fn invalid(message: &str) -> Error {
    Error::InvalidArgument(message.to_owned())
}
