//! Durable append-only session event storage.
//! Open log paths must remain stable during a writer's lifetime.

use std::collections::HashMap;
use std::fs;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::error::{Error, Result};
use crate::util::fs_sync;

use super::types::{EventPayload, StoredEvent};

mod archive;
mod codec;
mod file_history;
mod index;
mod message_index;
mod packing;
mod reader;
mod recovery;
mod reverse;
mod snapshot;

use archive::Layout;
use codec::serialize_record;
use index::JournalIndex;
pub use index::MessageRewind;
pub(crate) use index::{
    ContextMarks, HistoryMarks, JournalSummary, RouteSelectors, TurnOwnerIndex,
};
pub(crate) use message_index::MessagePreviews;
pub use message_index::UserMessagePreview;
use reader::{EventReader, EventRecord};
pub(crate) use recovery::Replay;
use recovery::{Checkpoint, ReplayVisitor};
use snapshot::{
    JournalSnapshot, LockedJournal, ReadSource, read_after_source, read_before_source, read_source,
};

pub(crate) const MAX_RECORD_BYTES: usize = 1024 * 1024;
pub(crate) const SKILL_CATALOG_CHUNK: &str = "runtime.skill_catalog";
const MAX_PAGE_BYTES: usize = 1024 * 1024;
const MAX_PAGE_RECORDS: usize = 256;
const INDEX_STRIDE: usize = 128;
const SCAN_BUFFER_BYTES: usize = 128 * 1024;

type StoreRegistry = Mutex<HashMap<PathBuf, Weak<StoreSlot>>>;
type StoreSlot = Mutex<Option<StoreEntry>>;

#[derive(Clone, Copy, Serialize, Deserialize)]
struct EventOffset {
    id: u64,
    offset: u64,
}

struct StoreInner {
    path: PathBuf,
    writer: Mutex<Writer>,
    changed: Arc<Notify>,
    release: Arc<WriterRelease>,
    _slot: Arc<StoreSlot>,
}

impl Drop for StoreInner {
    fn drop(&mut self) {
        let writer = self
            .writer
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(writer.journal.take());
        drop(writer.file_lock.take());
        self.release.finish();
    }
}

struct StoreEntry {
    writer: Weak<StoreInner>,
    release: Arc<WriterRelease>,
}

#[derive(Default)]
struct WriterRelease {
    finished: Mutex<bool>,
    changed: Condvar,
}

impl WriterRelease {
    fn finish(&self) {
        *self.finished.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn wait(&self) {
        let mut finished = self.finished.lock().unwrap();
        while !*finished {
            finished = self.changed.wait(finished).unwrap();
        }
    }
}

struct Writer {
    journal: Option<LockedJournal>,
    layout: Arc<Layout>,
    file_lock: Option<LockedJournal>,
    index: Vec<EventOffset>,
    event_count: usize,
    turn_count: u64,
    facts: JournalIndex,
    committed_len: u64,
    last_id: u64,
    poison: Option<String>,
    refresh_checkpoint: bool,
    #[cfg(test)]
    fail_next_write: bool,
}

impl Writer {
    fn open(path: &Path, visit: &mut Option<&mut ReplayVisitor<'_>>) -> Result<Self> {
        let file_lock = lock_regular_file(&lock_path(path), true)?;
        let file = fs_sync::write_options()
            .read(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        let journal = LockedJournal::writer(file, path)?;
        archive::clear_staging(path)?;
        let layout = Layout::read(&journal.file)?;
        let end = layout.logical_len(journal.file.metadata()?.len());
        let checkpoint = match recovery::load(&layout, &journal.file, path) {
            Some(saved) if recovery::offer(&saved, visit)? => Some(saved),
            _ => None,
        };
        let refresh_checkpoint = layout.has_checkpoint() && checkpoint.is_none();
        let (mut index, mut facts, mut event_count, mut turn_count, mut last_id, start) =
            match checkpoint {
                Some(checkpoint) => (
                    checkpoint.index,
                    checkpoint.facts,
                    checkpoint.event_count,
                    layout.prefix_turns,
                    layout.prefix_head,
                    layout.prefix_bytes,
                ),
                _ => (Vec::new(), JournalIndex::default(), 0, 0, 0, 0),
            };
        let mut reader = EventReader::new(
            BufReader::with_capacity(SCAN_BUFFER_BYTES, layout.reader(&journal.file, end, start)),
            path,
            start,
        );
        while let Some(record) = reader.next()? {
            if record.event.id <= last_id {
                return Err(Error::InvalidEventStream(format!(
                    "{}: event {} follows event {last_id}",
                    path.display(),
                    record.event.id
                )));
            }
            if event_count.is_multiple_of(INDEX_STRIDE) {
                index.push(EventOffset {
                    id: record.event.id,
                    offset: record.offset,
                });
            }
            event_count += 1;
            turn_count += u64::from(matches!(
                record.event.payload,
                EventPayload::TurnStarted { .. }
            ));
            last_id = record.event.id;
            facts.observe_location(&record);
            if let Some(visit) = visit.as_mut() {
                visit(Replay::Event(record.event))?;
            }
        }
        let committed_len = reader.committed_len();
        let incomplete_tail = reader.incomplete_tail();
        drop(reader);
        if incomplete_tail {
            journal.file.set_len(layout.tail_offset(committed_len)?)?;
            journal.file.sync_data()?;
        }
        journal.file.sync_all()?;
        fs_sync::sync_parent(path)?;
        Ok(Self {
            journal: Some(journal),
            layout: Arc::new(layout),
            file_lock: Some(file_lock),
            index,
            event_count,
            turn_count,
            facts,
            committed_len,
            last_id,
            poison: None,
            refresh_checkpoint,
            #[cfg(test)]
            fail_next_write: false,
        })
    }

    fn ensure_healthy(&self, path: &Path) -> Result<()> {
        if let Some(reason) = &self.poison {
            return Err(io::Error::other(format!(
                "event writer {} stopped after a durability failure: {reason}",
                path.display()
            ))
            .into());
        }
        Ok(())
    }

    fn write(&mut self, path: &Path, event_id: u64, records: &[u8]) -> Result<()> {
        #[cfg(test)]
        let injected_failure = if self.fail_next_write {
            self.fail_next_write = false;
            Some(io::Error::other("injected event journal write failure"))
        } else {
            None
        };
        #[cfg(not(test))]
        let injected_failure: Option<io::Error> = None;
        let file = &mut self.journal.as_mut().unwrap().file;
        let result = injected_failure.map_or_else(
            || {
                file.seek(SeekFrom::Start(
                    self.layout.tail_offset(self.committed_len)?,
                ))
                .and_then(|_| file.write_all(records))
                .and_then(|()| fs_sync::sync_file(file))
            },
            Err,
        );
        if let Err(error) = result {
            self.poison = Some(error.to_string());
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "cannot commit event {event_id} to {}: {error}",
                    path.display()
                ),
            )
            .into());
        }
        Ok(())
    }

    fn advance(&mut self, event: StoredEvent, bytes: usize) -> StoredEvent {
        if self.event_count.is_multiple_of(INDEX_STRIDE) {
            self.index.push(EventOffset {
                id: event.id,
                offset: self.committed_len,
            });
        }
        let record = EventRecord::new(event, self.committed_len, bytes);
        self.facts.observe_location(&record);
        let event = record.event;
        self.event_count += 1;
        self.turn_count += u64::from(matches!(event.payload, EventPayload::TurnStarted { .. }));
        self.committed_len += bytes as u64;
        self.last_id = event.id;
        event
    }

    #[cfg(feature = "test_support")]
    fn committed_bytes(&mut self, path: &Path) -> Result<Vec<u8>> {
        self.ensure_healthy(path)?;
        let mut file = &self.journal.as_ref().unwrap().file;
        let position = file.stream_position()?;
        let result = (|| {
            let mut reader = self.layout.reader(file, self.committed_len, 0);
            let mut bytes = Vec::new();
            reader.read_to_end(&mut bytes)?;
            if bytes.len() as u64 != self.committed_len {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "committed journal prefix was truncated",
                )
                .into());
            }
            Ok(bytes)
        })();
        file.seek(SeekFrom::Start(position))?;
        result
    }

    fn offset_at(&self, after: u64) -> u64 {
        let recent = &self.facts.recent_ends;
        if let Some(index) = recent
            .partition_point(|entry| entry.id <= after)
            .checked_sub(1)
        {
            return recent[index].offset;
        }
        let checkpoint = self
            .index
            .partition_point(|entry| entry.id <= after)
            .saturating_sub(1);
        self.index.get(checkpoint).map_or(0, |entry| entry.offset)
    }

    fn read_after(&mut self, path: &Path, after: u64, limit: usize) -> Result<Vec<StoredEvent>> {
        self.ensure_healthy(path)?;
        if limit == 0 || after >= self.last_id {
            return Ok(Vec::new());
        }
        let mut start = self.offset_at(after);
        if after >= self.layout.prefix_head {
            start = start.max(self.layout.prefix_bytes);
        }
        let file = &self.journal.as_ref().unwrap().file;
        read_page_from(
            self.layout.reader(file, self.committed_len, start),
            path,
            start,
            after,
            limit,
        )
    }

    fn offset_before(&self, before: Option<u64>) -> u64 {
        before
            .and_then(|id| {
                self.index
                    .get(self.index.partition_point(|entry| entry.id < id))
            })
            .map_or(self.committed_len, |entry| entry.offset)
    }

    fn visit_after(
        &mut self,
        path: &Path,
        after: u64,
        visit: impl FnMut(StoredEvent) -> Result<()>,
    ) -> Result<u64> {
        let mut visit = visit;
        self.scan_after(path, after, |event| visit(event).map(|()| true))
    }

    fn scan_after(
        &self,
        path: &Path,
        after: u64,
        visit: impl FnMut(StoredEvent) -> Result<bool>,
    ) -> Result<u64> {
        self.ensure_healthy(path)?;
        if after >= self.last_id {
            return Ok(after);
        }
        let mut start = self.offset_at(after);
        if after >= self.layout.prefix_head {
            start = start.max(self.layout.prefix_bytes);
        }
        let file = &self.journal.as_ref().unwrap().file;
        scan_events(
            self.layout.reader(file, self.committed_len, start),
            path,
            start,
            after,
            visit,
        )
    }
}

/// Append-only event storage whose clones share one durable writer for a path.
#[derive(Clone)]
pub struct EventStore {
    inner: Arc<StoreInner>,
}

impl EventStore {
    /// Open a shared writer, repairing only an incomplete final record.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_inner(path.as_ref(), None)
    }

    /// Visit committed records under the writer locks, including on a shared open.
    pub(crate) fn open_replaying(
        path: &Path,
        mut visit: impl FnMut(Replay<'_>) -> Result<bool>,
    ) -> Result<Self> {
        Self::open_inner(path, Some(&mut visit))
    }

    fn open_inner(path: &Path, mut visit: Option<&mut ReplayVisitor<'_>>) -> Result<Self> {
        let absolute = std::env::current_dir()?.join(path);
        let path = if let Some(path) = existing_path(&absolute)? {
            path
        } else {
            fs_sync::create_dir_all(absolute.parent().unwrap())?;
            canonical_store_path(&absolute)?
        };
        let slot = store_slot(&path);
        let mut entry = slot.lock().unwrap();
        if let Some(inner) = find_active_store(entry.as_ref()) {
            drop(entry);
            if let Some(visit) = visit {
                inner.writer.lock().unwrap().visit_recovery(&path, visit)?;
            }
            return Ok(Self { inner });
        }
        let writer = Writer::open(&path, &mut visit)?;
        let release = Arc::new(WriterRelease::default());
        let inner = Arc::new(StoreInner {
            path: path.clone(),
            writer: Mutex::new(writer),
            changed: Arc::new(Notify::new()),
            release: Arc::clone(&release),
            _slot: slot.clone(),
        });
        *entry = Some(StoreEntry {
            writer: Arc::downgrade(&inner),
            release,
        });
        Ok(Self { inner })
    }

    /// Append an event and return its assigned ID after its durability barrier succeeds.
    pub fn append(&mut self, mut payload: EventPayload) -> Result<StoredEvent> {
        let mut writer = self.inner.writer.lock().unwrap();
        writer.ensure_healthy(&self.inner.path)?;
        let id = writer.last_id.checked_add(1).ok_or_else(ids_exhausted)?;
        patch_event_id(&mut payload, id)?;
        let event = StoredEvent { id, payload };
        let record = serialize_record(&event)?;
        if let Err(error) = writer.write(&self.inner.path, id, &record) {
            drop(writer);
            self.changed().notify_waiters();
            return Err(error);
        }
        let event = writer.advance(event, record.len());
        drop(writer);
        self.changed().notify_waiters();
        Ok(event)
    }

    pub(crate) fn append_batch(
        &mut self,
        build: impl FnOnce(u64) -> Result<Vec<EventPayload>>,
    ) -> Result<Vec<StoredEvent>> {
        let path = &self.inner.path;
        let mut writer = self.inner.writer.lock().unwrap();
        writer.ensure_healthy(path)?;
        let first = writer.last_id.checked_add(1).ok_or_else(ids_exhausted)?;
        let payloads = build(first)?;
        if payloads.is_empty() {
            return Ok(Vec::new());
        }
        let mut records = Vec::new();
        let mut events = Vec::with_capacity(payloads.len());
        for (index, mut payload) in payloads.into_iter().enumerate() {
            let id = first.checked_add(index as u64).ok_or_else(ids_exhausted)?;
            patch_event_id(&mut payload, id)?;
            let event = StoredEvent { id, payload };
            let record = serialize_record(&event)?;
            let length = record.len();
            records.extend(record);
            events.push((event, length));
        }
        if let Err(error) = writer.write(path, first, &records) {
            drop(writer);
            self.changed().notify_waiters();
            return Err(error);
        }
        let events = events
            .into_iter()
            .map(|(event, bytes)| writer.advance(event, bytes))
            .collect();
        drop(writer);
        self.changed().notify_waiters();
        Ok(events)
    }

    pub(crate) fn validate_batch_records(first: u64, payloads: &[EventPayload]) -> Result<()> {
        for (index, payload) in payloads.iter().enumerate() {
            let id = first.checked_add(index as u64).ok_or_else(ids_exhausted)?;
            let mut payload = payload.clone();
            patch_event_id(&mut payload, id)?;
            serialize_record(&StoredEvent { id, payload })?;
        }
        Ok(())
    }

    pub(crate) fn check_write_health(&self) -> Result<()> {
        self.inner
            .writer
            .lock()
            .unwrap()
            .ensure_healthy(&self.inner.path)
    }

    #[cfg(test)]
    pub(crate) fn fail_next_write_for_test(&self) {
        self.inner.writer.lock().unwrap().fail_next_write = true;
    }

    /// Read committed events after an ID, capped at 256 records and a 1 MiB page target.
    pub fn read_after(&self, after: u64, limit: usize) -> Result<Vec<StoredEvent>> {
        self.inner
            .writer
            .lock()
            .unwrap()
            .read_after(&self.inner.path, after, limit)
    }

    /// Read a bounded committed page without opening a writer or repairing the file.
    pub fn read_page(path: impl AsRef<Path>, after: u64, limit: usize) -> Result<Vec<StoredEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let path = match fs::canonicalize(path) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let (journal, start) = read_after_source(&path, after)?;
        read_page_from(
            journal.layout.reader(&journal.file, journal.end, start),
            &path,
            start,
            after,
            limit,
        )
    }

    /// Read a bounded chronological page before a cursor, or the latest page when omitted.
    pub fn read_page_before(
        path: impl AsRef<Path>,
        before: Option<u64>,
        limit: usize,
    ) -> Result<Vec<StoredEvent>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(path) = existing_path(path.as_ref())? else {
            return Ok(Vec::new());
        };
        let (journal, end) = read_before_source(&path, before)?;
        let mut reader = journal.layout.reader(&journal.file, end, 0);
        reverse::read_before(&mut reader, &path, end, before, limit)
    }

    /// Visit committed events newest first, stopping when the callback returns false.
    pub fn visit_committed_before(
        path: &Path,
        before: Option<u64>,
        mut visit: impl FnMut(StoredEvent) -> Result<bool>,
    ) -> Result<()> {
        Self::visit_committed_before_with_size(path, before, |event, _| visit(event))
    }

    pub(crate) fn visit_committed_before_with_size(
        path: &Path,
        before: Option<u64>,
        visit: impl FnMut(StoredEvent, usize) -> Result<bool>,
    ) -> Result<()> {
        let Some(path) = existing_path(path)? else {
            return Ok(());
        };
        let (journal, end) = read_before_source(&path, before)?;
        let mut reader = journal.layout.reader(&journal.file, journal.end, 0);
        reverse::visit_before(&mut reader, &path, end, before, visit)
    }

    /// Read the last committed event ID without opening or repairing the writer.
    pub fn read_head(path: impl AsRef<Path>) -> Result<u64> {
        Ok(Self::read_page_before(path, None, 1)?
            .first()
            .map_or(0, |event| event.id))
    }

    /// Return the last durably committed event ID, or zero for an empty store.
    pub fn last_id(&self) -> u64 {
        self.inner.writer.lock().unwrap().last_id
    }

    /// Read all committed events without opening another writer or repairing the file.
    pub fn replay(path: impl AsRef<Path>) -> Result<Vec<StoredEvent>> {
        let path = match fs::canonicalize(path) {
            Ok(path) => path,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let journal = read_source(&path)?.snapshot(&path)?;
        read_all(journal.layout.reader(&journal.file, journal.end, 0), &path)
    }

    #[cfg(feature = "test_support")]
    pub(crate) fn read_active_journal_for_test(path: &Path) -> Result<Vec<u8>> {
        let path = fs::canonicalize(path)?;
        let slot = store_slot(&path);
        let entry = slot.lock().unwrap();
        let inner = find_active_store(entry.as_ref()).ok_or_else(|| {
            Error::InvalidArgument(format!(
                "event store {} has no active writer",
                path.display()
            ))
        })?;
        drop(entry);
        let mut writer = inner.writer.lock().unwrap();
        writer.committed_bytes(&path)
    }

    /// Visit committed events after an exclusive cursor, stopping when the callback returns false.
    pub fn visit_committed(
        path: &Path,
        after: u64,
        visit: impl FnMut(StoredEvent) -> Result<bool>,
    ) -> Result<u64> {
        let Some(path) = existing_path(path)? else {
            return Ok(after);
        };
        let (journal, start) = read_after_source(&path, after)?;
        scan_events(
            journal.layout.reader(&journal.file, journal.end, start),
            &path,
            start,
            after,
            visit,
        )
    }

    pub(crate) fn visit_after_path(
        path: &Path,
        after: u64,
        mut visit: impl FnMut(StoredEvent) -> Result<()>,
    ) -> Result<u64> {
        Self::visit_committed(path, after, |event| visit(event).map(|()| true))
    }

    /// Another process owns the mutable tail. A packed prefix is immutable
    /// for this file handle, even if the writer publishes a new archive.
    pub(crate) fn sealed_prefix_summary(path: &Path) -> Option<JournalSummary> {
        let file = fs::File::open(path).ok()?;
        let layout = Layout::read(&file).ok()?;
        recovery::load_summary(&layout, &file, path, |summary, _| Some(summary))
    }

    pub(crate) fn journal_summary(path: &Path) -> Result<JournalSummary> {
        let Some(path) = existing_path(path)? else {
            return Ok(JournalSummary::default());
        };
        let journal = match read_source(&path)? {
            ReadSource::Active(inner) => {
                return Ok(inner.writer.lock().unwrap().facts.summary.clone());
            }
            ReadSource::Closed(journal) => journal,
        };
        let JournalSnapshot { file, layout, end } = journal;
        let (mut summary, start) = recovery::load(&layout, &file, &path)
            .map(|checkpoint| (checkpoint.facts.summary, layout.prefix_bytes))
            .unwrap_or_default();
        let mut reader = EventReader::new(
            BufReader::with_capacity(SCAN_BUFFER_BYTES, layout.reader(&file, end, start)),
            &path,
            start,
        );
        loop {
            match reader.next() {
                Ok(Some(record)) => summary.observe(&record.event),
                Ok(None) => return Ok(summary),
                Err(Error::InvalidEventStream(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }

    pub(crate) fn context_marks(path: &Path, address: &str) -> Result<ContextMarks> {
        Self::with_index(path, |facts, _| facts.context_marks(address))
    }

    pub(crate) fn has_skill_catalog(&self, digest: &str) -> bool {
        self.inner
            .writer
            .lock()
            .unwrap()
            .facts
            .skill_catalogs
            .contains_key(digest)
    }

    pub(crate) fn read_skill_catalog(path: &Path, digest: &str) -> Result<String> {
        let missing = || Error::InvalidEventStream("missing or incomplete Skill catalog".into());
        let path = existing_path(path)?.ok_or_else(missing)?;
        let (journal, range) = match read_source(&path)? {
            ReadSource::Active(store) => {
                let writer = store.writer.lock().unwrap();
                let range = writer
                    .facts
                    .skill_catalogs
                    .get(digest)
                    .ok_or_else(missing)?;
                (writer.snapshot(&path)?, range.clone())
            }
            ReadSource::Closed(journal) => {
                let (mut facts, _) = read_index(&path, &journal)?;
                (
                    journal,
                    facts.skill_catalogs.remove(digest).ok_or_else(missing)?,
                )
            }
        };
        let mut reader = EventReader::new(
            BufReader::new(journal.layout.reader(&journal.file, range.end, range.start)),
            &path,
            range.start,
        );
        let mut data = String::new();
        while let Some(record) = reader.next()? {
            data.push_str(&record.skill_chunk.ok_or_else(missing)?);
        }
        Ok(data)
    }

    pub(crate) fn agent_rewind_ranges(
        path: &Path,
        address: &str,
        through: u64,
    ) -> Result<Vec<std::ops::Range<u64>>> {
        Self::with_index(path, |facts, _| {
            Ok(facts.agent_rewind_ranges(address, through))
        })
    }

    pub(crate) fn latest_agent_turn(path: &Path, address: &str) -> Result<Option<u64>> {
        Self::with_index(path, |facts, _| Ok(facts.latest_agent_turn(address)))
    }

    pub(crate) fn latest_visible_batch(path: &Path, address: &str) -> Result<Option<Vec<u64>>> {
        Self::with_index(path, |facts, _| Ok(facts.latest_visible_batch(address)))
    }

    pub(crate) fn history_marks(path: &Path, include_owners: bool) -> Result<HistoryMarks> {
        Self::with_index(path, |facts, cursor| {
            Ok(facts.history_marks(include_owners, true, cursor))
        })
    }

    pub(crate) fn query_history_marks(path: &Path, include_owners: bool) -> Result<HistoryMarks> {
        Self::with_index(path, |facts, cursor| {
            Ok(facts.history_marks(include_owners, false, cursor))
        })
    }

    fn with_index<T>(
        path: &Path,
        select: impl FnOnce(&JournalIndex, u64) -> Result<T>,
    ) -> Result<T> {
        let Some(path) = existing_path(path)? else {
            return select(&JournalIndex::default(), 0);
        };
        let journal = match read_source(&path)? {
            ReadSource::Active(inner) => {
                let writer = inner.writer.lock().unwrap();
                writer.ensure_healthy(&path)?;
                return select(&writer.facts, writer.last_id);
            }
            ReadSource::Closed(journal) => journal,
        };
        let (facts, cursor) = read_index(&path, &journal)?;
        select(&facts, cursor)
    }

    pub(crate) fn turn_terminal(&self, address: &str, turn: u64) -> Result<(bool, Option<u64>)> {
        let writer = self.inner.writer.lock().unwrap();
        writer.ensure_healthy(&self.inner.path)?;
        Ok(writer.facts.turn_terminal(address, turn))
    }

    pub(crate) fn next_id(&self) -> u64 {
        self.last_id().saturating_add(1)
    }

    /// Wakes readers after a commit or a writer durability failure.
    pub(crate) fn changed(&self) -> Arc<Notify> {
        Arc::clone(&self.inner.changed)
    }
}

fn registry() -> &'static StoreRegistry {
    static STORES: OnceLock<StoreRegistry> = OnceLock::new();
    STORES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn store_slot(path: &Path) -> Arc<StoreSlot> {
    let mut stores = registry().lock().unwrap();
    if let Some(slot) = stores.get(path).and_then(Weak::upgrade) {
        return slot;
    }
    let slot = Arc::new(StoreSlot::default());
    stores.retain(|_, store| store.strong_count() != 0);
    stores.insert(path.to_owned(), Arc::downgrade(&slot));
    slot
}

fn find_active_store(entry: Option<&StoreEntry>) -> Option<Arc<StoreInner>> {
    let entry = entry?;
    if let Some(inner) = entry.writer.upgrade() {
        return Some(inner);
    }
    // NOTE: An expired Weak may still be releasing the operating-system lock.
    entry.release.wait();
    None
}

fn canonical_store_path(path: &Path) -> Result<PathBuf> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().unwrap();
            Ok(fs::canonicalize(parent)?.join(path.file_name().unwrap()))
        }
        Err(error) => Err(error.into()),
    }
}

fn existing_path(path: &Path) -> Result<Option<PathBuf>> {
    match fs::canonicalize(path) {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn lock_path(path: &Path) -> PathBuf {
    let mut lock_name = path.as_os_str().to_os_string();
    lock_name.push(".lock");
    PathBuf::from(lock_name)
}

// The path lock spans journal replacement. Neither acquisition nor release
// may modify an existing file, including one with other hard links.
fn lock_regular_file(path: &Path, create: bool) -> Result<LockedJournal> {
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    lock_open_file(options.open(path)?, path)
}

fn lock_open_file(file: fs::File, path: &Path) -> Result<LockedJournal> {
    let metadata = file.metadata()?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(Error::InvalidArgument(format!(
                "refusing to lock a reparse point at {}",
                path.display()
            )));
        }
    }
    if !metadata.is_file() {
        return Err(Error::InvalidArgument(format!(
            "expected a regular file at {}",
            path.display()
        )));
    }
    LockedJournal::writer(file, path)
}

pub(crate) struct DeletionLock {
    _journal: LockedJournal,
    _sidecar: Option<LockedJournal>,
}

// A copied journal may have no path lock. Always lock the journal itself to
// exclude a first writer and hard-link aliases without creating any files.
pub(crate) fn lock_for_deletion(
    path: &Path,
    #[cfg(unix)] directory: &fs::File,
) -> Result<DeletionLock> {
    #[cfg(unix)]
    let lock = |path: &Path| {
        use rustix::fs::{AtFlags, FileType, Mode, OFlags, openat, statat};

        let flags = OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOFOLLOW | OFlags::NONBLOCK;
        let name = path.file_name().expect("journal and lock have file names");
        let stat = statat(directory, name, AtFlags::SYMLINK_NOFOLLOW).map_err(io::Error::from)?;
        if !FileType::from_raw_mode(stat.st_mode).is_file() {
            return Err(Error::InvalidArgument(format!(
                "expected a regular file at {}",
                path.display()
            )));
        }
        let file = openat(directory, name, flags, Mode::empty()).map_err(io::Error::from)?;
        lock_open_file(file.into(), path)
    };
    #[cfg(windows)]
    let lock = |path: &Path| lock_regular_file(path, false);
    let sidecar = match lock(&lock_path(path)) {
        Ok(lock) => Some(lock),
        Err(Error::Io(error)) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    Ok(DeletionLock {
        _journal: lock(path)?,
        _sidecar: sidecar,
    })
}

fn ids_exhausted() -> Error {
    Error::InvalidEventStream("event IDs exhausted".into())
}

fn patch_event_id(payload: &mut EventPayload, event_id: u64) -> Result<()> {
    if let EventPayload::Unknown(value) = payload {
        let object = value.as_object_mut().ok_or_else(|| {
            Error::InvalidArgument("event payload must be a JSON object".to_string())
        })?;
        object.insert("id".to_string(), event_id.into());
        return Ok(());
    }
    let EventPayload::ToolResult {
        structured: Some(structured),
        ..
    } = payload
    else {
        return Ok(());
    };
    if structured["kind"] == "file_content" {
        structured["read_event_id"] = event_id.into();
    }
    Ok(())
}

fn read_index(path: &Path, journal: &JournalSnapshot) -> Result<(JournalIndex, u64)> {
    let JournalSnapshot { file, layout, end } = journal;
    let (mut facts, start, after) = recovery::load(layout, file, path)
        .map(|checkpoint| (checkpoint.facts, layout.prefix_bytes, layout.prefix_head))
        .unwrap_or_default();
    let mut cursor = after;
    let mut reader = EventReader::new(
        BufReader::new(layout.reader(file, *end, start)),
        path,
        start,
    );
    while let Some(record) = reader.next()? {
        if record.event.id > after {
            cursor = record.event.id;
            facts.observe_location(&record);
        }
    }
    Ok((facts, cursor))
}

fn read_all(file: impl Read, path: &Path) -> Result<Vec<StoredEvent>> {
    let mut reader = EventReader::new(BufReader::new(file), path, 0);
    let mut events = Vec::new();
    while let Some(record) = reader.next()? {
        events.push(record.event);
    }
    Ok(events)
}

fn visit_events(
    file: impl Read,
    path: &Path,
    offset: u64,
    after: u64,
    mut visit: impl FnMut(StoredEvent) -> Result<()>,
) -> Result<u64> {
    scan_events(file, path, offset, after, |event| {
        visit(event).map(|()| true)
    })
}

fn scan_events(
    file: impl Read,
    path: &Path,
    offset: u64,
    after: u64,
    mut visit: impl FnMut(StoredEvent) -> Result<bool>,
) -> Result<u64> {
    let mut reader = EventReader::new(
        BufReader::with_capacity(SCAN_BUFFER_BYTES, file),
        path,
        offset,
    );
    let mut head = after;
    while let Some(record) = reader.next()? {
        if record.event.id > after {
            head = record.event.id;
            if !visit(record.event)? {
                break;
            }
        }
    }
    Ok(head)
}

fn read_page_from(
    file: impl Read,
    path: &Path,
    offset: u64,
    after: u64,
    limit: usize,
) -> Result<Vec<StoredEvent>> {
    let mut reader = EventReader::new(BufReader::new(file), path, offset);
    let mut events = Vec::new();
    let mut page_bytes = 0;
    while let Some(record) = reader.next()? {
        if record.event.id <= after {
            continue;
        }
        page_bytes += record.bytes;
        events.push(record.event);
        if events.len() == limit.min(MAX_PAGE_RECORDS) || page_bytes >= MAX_PAGE_BYTES {
            break;
        }
    }
    Ok(events)
}

#[cfg(test)]
mod tests;
