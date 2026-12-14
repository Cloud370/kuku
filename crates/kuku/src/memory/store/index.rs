use std::collections::BTreeMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::memory::{MemoryChange, MemoryReference};
use crate::tool::builtin::common::{
    IoLimit, LimitedReader, Publication, StableFile, WorkspaceCommitError, content_hash,
    publish_file,
};
use crate::util::bound_directory::BoundDirectory;
use crate::util::json::write_bounded_json;

use super::invalid;
use super::markdown::Patch;

const INDEX_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub(super) struct Revision {
    pub change: MemoryChange,
    pub previous: Option<String>,
    pub before: String,
    pub inverse: Patch,
    pub version: String,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Action {
    Save(Box<Revision>),
    Undo(String),
}

#[derive(Serialize, Deserialize)]
struct Pending {
    before: String,
    after: String,
    action: Action,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Receipt {
    Saved(Box<Revision>),
    Undone(Source),
    Skipped,
}

#[derive(Serialize, Deserialize)]
pub(super) enum Source {
    File(MemoryReference),
    Input { session: String, event: u64 },
}

// No rendered document or Session history lives here. Keys bind provenance to exact
// Markdown bodies. Retain both undone and duplicate IDs so replay cannot restore them.
#[derive(Default, Serialize, Deserialize)]
struct Index {
    active: BTreeMap<String, String>,
    receipts: BTreeMap<String, Receipt>,
    pending: Option<Pending>,
}

impl Index {
    fn resolve(&mut self, version: &str) -> Result<()> {
        let Some(pending) = self.pending.take() else {
            return Ok(());
        };
        if version == pending.before {
            return Ok(());
        }
        if version != pending.after {
            return Err(invalid(
                "memory changed during an unconfirmed write. Review memory.md and memory.json",
            ));
        }
        match pending.action {
            Action::Save(record) => {
                let id = record.change.origin.id.clone();
                if let Some(text) = &record.change.edit.before {
                    self.active.remove(&content_hash(text.as_bytes()));
                }
                if let Some(text) = &record.change.edit.after {
                    self.active
                        .insert(content_hash(text.as_bytes()), id.clone());
                }
                self.receipts.insert(id, Receipt::Saved(record));
            }
            Action::Undo(id) => {
                let Some(Receipt::Saved(record)) = self.receipts.remove(&id) else {
                    return Err(invalid("missing memory revision for undo"));
                };
                let source = match record.change.edit.reference {
                    Some(reference) => Source::File(reference),
                    None => Source::Input {
                        session: record.change.origin.session,
                        event: record.change.origin.event,
                    },
                };
                self.receipts.insert(id, Receipt::Undone(source));
                if let Some(text) = &record.change.edit.after {
                    self.active.remove(&content_hash(text.as_bytes()));
                }
                if let (Some(text), Some(previous)) = (record.change.edit.before, record.previous) {
                    self.active.insert(content_hash(text.as_bytes()), previous);
                }
            }
        }
        Ok(())
    }
}

pub(super) struct Snapshot {
    _lock: Option<Lock>,
    path: PathBuf,
    exists: bool,
    pub raw: String,
    pub version: String,
    index: Index,
    index_version: Option<String>,
}

impl Snapshot {
    pub fn open(path: PathBuf, max_bytes: usize, write: bool) -> Result<Self> {
        // The OS lock spans both files and independent SDK processes. publish_file
        // separately serializes each file with workspace tools and checks its digest.
        let lock_path = path.with_extension("lock");
        let lock = if write {
            Some(exclusive_lock(&lock_path)?)
        } else {
            match lock_options().open(&lock_path) {
                Ok(file) => {
                    file.try_lock_shared().map_err(io::Error::from)?;
                    Some(Lock(file))
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            }
        };
        let content = read_optional(&path, max_bytes)?;
        let metadata = read_optional(&path.with_extension("json"), INDEX_LIMIT)?;
        if lock.is_none() && lock_path.try_exists()? {
            // The first writer arrived after our read-only probe.
            return Self::open(path, max_bytes, false);
        }
        let exists = content.is_some();
        let raw = content.unwrap_or_default();
        let version = content_hash(raw.as_bytes());
        let index_version = metadata.as_ref().map(|m| content_hash(m.as_bytes()));
        let mut index: Index = metadata
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default();
        let recovering = index.pending.is_some();
        if recovering && !write {
            drop(lock);
            return Self::open(path, max_bytes, true);
        }
        index.resolve(&version)?;
        let mut snapshot = Self {
            _lock: lock.filter(|_| write),
            path,
            exists,
            raw,
            version,
            index,
            index_version,
        };
        if recovering {
            snapshot.save_index()?;
        }
        Ok(snapshot)
    }

    pub fn active(&self, text: &str) -> Option<&Revision> {
        let id = self.index.active.get(&content_hash(text.as_bytes()))?;
        match self.receipt(id)? {
            Receipt::Saved(record) if record.change.edit.after.as_deref() == Some(text) => {
                Some(record)
            }
            _ => None,
        }
    }

    pub fn receipt(&self, id: &str) -> Option<&Receipt> {
        self.index.receipts.get(id)
    }

    // Rewording a note or shortening a quote changes the edit ID, never the
    // source. A single user input may still contain several distinct requests.
    pub fn review_reason(&self, change: &MemoryChange) -> Option<&'static str> {
        self.index
            .receipts
            .values()
            .find_map(|receipt| match (receipt, &change.edit.reference) {
                (Receipt::Undone(Source::Input { session, event }), None)
                    if *session == change.origin.session && *event == change.origin.event =>
                {
                    Some("An edit from this user message was undone")
                }
                (Receipt::Undone(Source::File(previous)), Some(file)) if previous == file => {
                    Some("An edit from this file version was undone")
                }
                (Receipt::Saved(record), Some(file))
                    if record.change.edit.reference.as_ref() == Some(file) =>
                {
                    Some("A previous edit used this file version")
                }
                _ => None,
            })
    }

    pub fn skip(&mut self, id: &str) -> Result<()> {
        self.index.receipts.insert(id.to_owned(), Receipt::Skipped);
        self.save_index()
    }

    pub fn commit(&mut self, action: Action, updated: &str, max_bytes: usize) -> Result<bool> {
        if updated.len() > max_bytes {
            return Err(invalid("memory edit exceeds the file budget"));
        }
        let (pending, completed) = self.prepare(action, updated)?;
        let result = publish_file(
            &self.path,
            self.exists.then_some(self.version.as_str()),
            updated.as_bytes(),
            max_bytes as u64,
            &|| false,
        );
        match result {
            Ok(Publication::Committed) => {
                self.publish_index(&completed)?;
                Ok(true)
            }
            // On an uncertain publication leave the intent for the next open. Never retry a write blindly.
            Ok(Publication::Unconfirmed(error)) => Err(error.into()),
            Err(error) => {
                self.index = serde_json::from_slice(&pending)?;
                self.index.pending = None;
                self.save_index()?;
                Err(commit_error(error))
            }
        }
    }

    pub(super) fn prepare(&mut self, action: Action, updated: &str) -> Result<(Vec<u8>, Vec<u8>)> {
        let after = content_hash(updated.as_bytes());
        self.index.pending = Some(Pending {
            before: self.version.clone(),
            after: after.clone(),
            action,
        });
        // Finalization adds lookup keys. Check both sizes before publishing either
        // file so a full index cannot strand a successful edit without its receipt.
        let pending = write_bounded_json(&self.index, INDEX_LIMIT, Vec::new())?;
        self.index.resolve(&after)?;
        let completed = write_bounded_json(&self.index, INDEX_LIMIT, Vec::new())?;
        self.publish_index(&pending)?;
        Ok((pending, completed))
    }

    fn save_index(&mut self) -> Result<()> {
        let bytes = write_bounded_json(&self.index, INDEX_LIMIT, Vec::new())?;
        self.publish_index(&bytes)
    }

    fn publish_index(&mut self, bytes: &[u8]) -> Result<()> {
        publish(
            &self.path.with_extension("json"),
            self.index_version.as_deref(),
            bytes,
            INDEX_LIMIT,
        )?;
        self.index_version = Some(content_hash(bytes));
        Ok(())
    }
}

fn lock_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options
}

pub(super) struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        // A concurrent fork can briefly retain the open file description after
        // close. Release the lock at the end of the transaction in either case.
        let _ = self.0.unlock();
    }
}

pub(super) fn exclusive_lock(path: &Path) -> Result<Lock> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("invalid memory path"))?;
    let _directory = BoundDirectory::open_or_create(parent, &|| Ok(()))?;
    let file = lock_options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let start = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Lock(file)),
            Err(TryLockError::WouldBlock) if start.elapsed() < Duration::from_secs(1) => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(io::Error::from(error).into()),
        }
    }
}

pub(super) fn publish(
    path: &Path,
    expected: Option<&str>,
    bytes: &[u8],
    limit: usize,
) -> Result<()> {
    match publish_file(path, expected, bytes, limit as u64, &|| false).map_err(commit_error)? {
        Publication::Committed => Ok(()),
        Publication::Unconfirmed(error) => Err(error.into()),
    }
}

fn commit_error(error: WorkspaceCommitError) -> crate::Error {
    match error {
        WorkspaceCommitError::Conflict => {
            invalid("memory changed before publication. Read it again")
        }
        WorkspaceCommitError::WriteFailed(error) => error.into(),
    }
}

#[cfg(unix)]
#[test]
fn a_duplicate_descriptor_cannot_keep_a_finished_transaction_locked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("memory.lock");
    let lock = exclusive_lock(&path).unwrap();
    let _inherited = lock.0.try_clone().unwrap();
    let reader = File::open(&path).unwrap();
    assert!(matches!(
        reader.try_lock_shared(),
        Err(TryLockError::WouldBlock)
    ));
    drop(lock);
    reader.try_lock_shared().unwrap();
}

pub(super) fn read_optional(path: &Path, max_bytes: usize) -> io::Result<Option<String>> {
    let mut file = match StableFile::open(path, &|| false) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let limit = IoLimit("memory file exceeds its byte budget");
    let mut remaining = max_bytes as u64;
    file.check_size(remaining, limit)?;
    let mut raw = String::new();
    LimitedReader::new(&mut file, &mut remaining, limit).read_to_string(&mut raw)?;
    file.verify(path)?;
    Ok(Some(raw))
}
