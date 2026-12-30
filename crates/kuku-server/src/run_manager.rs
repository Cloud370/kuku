//! Own open SDK Sessions independently of HTTP requests and observers.

mod commands;
mod permissions;
mod values;

pub(crate) use commands::{INTERNAL_CREATE_PREFIX, input_status};
pub(crate) use values::SaveValue;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use kuku::permission::PermissionMode;
use kuku::session::{
    HistoryPoint, Input, Session, SessionHistory, SessionOptions, TurnIndex, TurnSummary,
};
use tokio::sync::{
    Mutex as AsyncMutex, OwnedSemaphorePermit, RwLock, RwLockReadGuard, Semaphore, watch,
};

use crate::error_mapping::{ApiError, Result};
use crate::wire::{Command, CommandResult};

const RELEASE_INTERVAL: Duration = Duration::from_millis(100);
const CLOSED_HISTORY_LIMIT: usize = 4;

/// Own the Sessions and concurrent execution allowance of one HTTP service.
#[derive(Clone)]
pub struct RunManager {
    inner: Arc<Registry>,
}

struct Registry {
    admission: Admission,
    slots: Mutex<HashMap<PathBuf, Arc<Slot>>>,
    workspace_permissions: Mutex<HashMap<PathBuf, Option<PermissionMode>>>,
    closed_history: Mutex<VecDeque<Arc<CachedHistory>>>,
    catalog_reads: Arc<Semaphore>,
    changed: watch::Sender<()>,
    permits: Arc<Semaphore>,
}

/// Commands, snapshot recovery and background wakes share the shutdown barrier.
#[derive(Default)]
pub(crate) struct Admission {
    pub(crate) gate: RwLock<()>,
    pub(crate) draining: AtomicBool,
}

impl Admission {
    pub(crate) async fn enter(&self) -> Result<RwLockReadGuard<'_, ()>> {
        let guard = self.gate.read().await;
        if self.draining.load(Ordering::Acquire) {
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "service_draining",
                "the server is releasing Sessions before restart",
            ));
        }
        Ok(guard)
    }
}

struct CachedHistory {
    path: PathBuf,
    cursor: u64,
    index: Arc<TurnIndex>,
    history: Arc<SessionHistory>,
}

pub(crate) enum TurnLookup {
    Live(Session),
    Closed(Arc<TurnIndex>),
}

impl TurnLookup {
    pub(crate) fn history_points(
        &self,
        agent: &str,
        before: u64,
        limit: usize,
    ) -> Vec<HistoryPoint> {
        match self {
            Self::Live(session) => session.history_points(agent, before, limit),
            Self::Closed(index) => index.history_points(agent, before, limit),
        }
    }

    pub(crate) fn number(&self, agent: &str, turn: u64) -> Option<u64> {
        match self {
            Self::Live(session) => session.turn_number(agent, turn),
            Self::Closed(index) => index.number(agent, turn),
        }
    }

    pub(crate) fn started_at_ms(&self, agent: &str, turn: u64) -> Option<u64> {
        match self {
            Self::Live(session) => session.turn_started_at_ms(agent, turn),
            Self::Closed(index) => index.started_at_ms(agent, turn),
        }
    }

    pub(crate) fn summary_at(&self, event_id: u64) -> Option<(u64, TurnSummary)> {
        match self {
            Self::Live(session) => session.turn_summary_at(event_id),
            Self::Closed(index) => index.summary_at(event_id),
        }
    }

    pub(crate) fn explicitly_stopped(&self, agent: &str, turn: u64) -> bool {
        match self {
            Self::Live(session) => session.turn_explicitly_stopped(agent, turn),
            Self::Closed(index) => index.explicitly_stopped(agent, turn),
        }
    }
}

struct Slot {
    session_id: String,
    workspace: PathBuf,
    open: AsyncMutex<Option<OpenSession>>,
    session: Mutex<Option<Session>>,
    active_operation: AtomicBool,
}

struct OpenSession {
    session: Session,
    reschedule: watch::Sender<()>,
    capacity: ExecutionCapacity,
}

#[derive(Default)]
struct ExecutionCapacity {
    permits: Vec<OwnedSemaphorePermit>,
    agents: HashSet<String>,
}

struct SessionOperation<'a>(&'a AtomicBool);

impl<'a> SessionOperation<'a> {
    fn begin(active: &'a AtomicBool) -> Self {
        active.store(true, Ordering::Relaxed);
        Self(active)
    }
}

impl Drop for SessionOperation<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl RunManager {
    /// Limit independently advancing host submissions while keeping waiting Sessions recoverable.
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            inner: Arc::new(Registry {
                admission: Admission::default(),
                slots: Mutex::new(HashMap::new()),
                workspace_permissions: Mutex::new(HashMap::new()),
                closed_history: Mutex::new(VecDeque::new()),
                catalog_reads: Arc::new(Semaphore::new(1)),
                changed: watch::channel(()).0,
                permits: Arc::new(Semaphore::new(max_concurrent)),
            }),
        }
    }

    pub(crate) fn admission(&self) -> &Admission {
        &self.inner.admission
    }

    /// Return identities of active Session commands, executions, Jobs and cleanup.
    pub fn active_run_ids(&self) -> Vec<String> {
        let slots = self.inner.slots.lock().unwrap();
        let mut ids = Vec::new();
        for slot in slots.values() {
            let seen = ids.len();
            if let Some(session) = slot.session.lock().unwrap().as_ref() {
                ids.extend(session.active_executions().into_iter().map(|(agent, id)| {
                    format!(
                        "{}/{agent}/{id} ({})",
                        slot.session_id,
                        slot.workspace.display()
                    )
                }));
                ids.extend(session.running_jobs().into_iter().map(|(agent, id)| {
                    format!(
                        "{}/{agent}/{id} ({})",
                        slot.session_id,
                        slot.workspace.display()
                    )
                }));
            }
            if slot.active_operation.load(Ordering::Relaxed) && ids.len() == seen {
                ids.push(format!("{} (Session operation)", slot.session_id));
            }
        }
        ids.sort();
        ids
    }

    /// Close all opened Sessions and wait for their writer and tool cleanup.
    pub async fn close_all(&self) -> kuku::Result<()> {
        let slots = self
            .inner
            .slots
            .lock()
            .unwrap()
            .iter()
            .map(|(path, slot)| (path.clone(), slot.clone()))
            .collect::<Vec<_>>();
        let mut failure = None;
        for (path, slot) in slots {
            let mut open = slot.open.lock().await;
            if let Some(entry) = open.as_ref() {
                if let Err(error) = entry.session.close().await {
                    failure.get_or_insert(error);
                }
            }
            *open = None;
            *slot.session.lock().unwrap() = None;
            self.release_slot(&path, &slot);
        }
        self.inner.changed.send_replace(());
        failure.map_or(Ok(()), Err)
    }

    pub(crate) fn changes(&self) -> watch::Receiver<()> {
        self.inner.changed.subscribe()
    }

    pub(crate) fn open_session(&self, path: &Path) -> Option<Session> {
        let slots = self.inner.slots.lock().unwrap();
        slots.get(path)?.session.lock().unwrap().clone()
    }

    pub(crate) async fn catalog_permit(&self) -> OwnedSemaphorePermit {
        self.inner
            .catalog_reads
            .clone()
            .acquire_owned()
            .await
            .unwrap()
    }

    pub(crate) fn history(
        &self,
        path: &Path,
        minimum_cursor: u64,
    ) -> Result<(Arc<SessionHistory>, TurnLookup)> {
        if let Some(session) = self.open_session(path) {
            return Ok((
                Arc::new(SessionHistory::read(path)?),
                TurnLookup::Live(session),
            ));
        }
        let saved = self.closed_history(path, minimum_cursor)?;
        Ok((
            saved.history.clone(),
            TurnLookup::Closed(saved.index.clone()),
        ))
    }

    fn closed_history(&self, path: &Path, minimum_cursor: u64) -> Result<Arc<CachedHistory>> {
        {
            let mut cache = self.inner.closed_history.lock().unwrap();
            if let Some(position) = cache
                .iter()
                .position(|item| item.path == path && item.cursor >= minimum_cursor)
            {
                let saved = cache.remove(position).unwrap();
                cache.push_front(saved.clone());
                return Ok(saved);
            }
        }

        let (history, index) = SessionHistory::read_with_turns(path)?;
        let cursor = history.cursor();
        let saved = Arc::new(CachedHistory {
            path: path.to_owned(),
            cursor,
            index: Arc::new(index),
            history: Arc::new(history),
        });
        Ok(self.cache_history(saved))
    }

    fn cache_history(&self, saved: Arc<CachedHistory>) -> Arc<CachedHistory> {
        let mut cache = self.inner.closed_history.lock().unwrap();
        if let Some(newer) = cache
            .iter()
            .find(|item| item.path == saved.path && item.cursor >= saved.cursor)
        {
            return newer.clone();
        }
        if saved.path.is_file() {
            cache.retain(|item| item.path != saved.path);
            cache.push_front(saved.clone());
            cache.truncate(CLOSED_HISTORY_LIMIT);
        }
        saved
    }

    pub(crate) async fn command(
        &self,
        mut options: SessionOptions,
        address: &str,
        command_id: &str,
        command: Command,
        replay_only: bool,
    ) -> Result<CommandResult> {
        let session_id = options.session_id.as_deref().expect("explicit Session ID");
        let creation = command.creation();
        if replay_only && !options.data_dir.is_dir() {
            return Err(ApiError::receipt_not_found());
        }
        if creation.is_some() && !replay_only {
            std::fs::create_dir_all(&options.data_dir)?;
        }
        if options.data_dir.is_dir() {
            options.data_dir = options.data_dir.canonicalize()?;
        }
        let path =
            kuku::session::session_events_path(&options.data_dir, &options.workspace, session_id)?;
        let (input_images, images) = command.decode_images()?.into_iter().unzip();
        let mut input = command.input(command_id, address)?;
        if let Some(input) = &mut input {
            input.images = input_images;
        }
        let slot = self.slot(&path, &options.workspace, session_id);
        let mut open = slot.open.lock().await;
        let _operation = SessionOperation::begin(&slot.active_operation);
        let result = self
            .execute(
                &mut open,
                options,
                CommandExecution {
                    address,
                    command_id,
                    command,
                    input,
                    images,
                    replay_only,
                },
                &path,
                &slot,
            )
            .await;
        if open.is_none() {
            self.release_slot(&path, &slot);
        }
        result
    }

    pub(crate) async fn delete_session(
        &self,
        home: &Path,
        workspace: &Path,
        session_id: &str,
    ) -> Result<()> {
        let path = kuku::session::session_events_path(home, workspace, session_id)?;
        let slot = self.slot(&path, workspace, session_id);
        let mut open = slot.open.lock().await;
        let _operation = SessionOperation::begin(&slot.active_operation);
        let result = if let Some(entry) = open.as_ref() {
            if !entry.session.active_executions().is_empty() || entry.session.has_active_jobs() {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "session_busy",
                    "Session has active execution, Jobs, or cleanup",
                ));
            }
            let closed = entry.session.close().await;
            *open = None;
            *slot.session.lock().unwrap() = None;
            closed.map_err(ApiError::from)
        } else {
            Ok(())
        };
        let result = result.and_then(|()| {
            let mut cache = self.inner.closed_history.lock().unwrap();
            if !path.is_file() {
                return Err(ApiError::session_not_found());
            }
            kuku::delete_session(home, Some(workspace), session_id)?;
            cache.retain(|item| item.path != path);
            Ok(())
        });
        self.release_slot(&path, &slot);
        self.inner.changed.send_replace(());
        result
    }

    async fn execute(
        &self,
        open: &mut Option<OpenSession>,
        options: SessionOptions,
        request: CommandExecution<'_>,
        path: &Path,
        slot: &Arc<Slot>,
    ) -> Result<CommandResult> {
        let initial_prompts = options.prompts_dir.clone();
        let creation = request.command.creation().zip(request.input.as_ref());
        let mut reserved = None;
        if let Some(entry) = open.as_mut() {
            entry.release_idle_permits();
        } else {
            let mut options = options;
            if let Some(mode) = self.workspace_permission(&options.data_dir, &options.workspace)? {
                options.permission_mode = mode;
            }
            let exists = path.is_file();
            if request.replay_only
                && (!exists || Session::read_receipt(path, request.command_id)?.is_none())
            {
                return Err(ApiError::receipt_not_found());
            }
            if !exists && creation.is_some() {
                reserved = Some(self.acquire_permit()?);
            }
            let session = match creation {
                Some((config, input)) => Session::open_for_creation(options, input, config).await?,
                None if exists => Session::open(options).await?,
                None => return Err(ApiError::session_not_found()),
            };
            *open = Some(self.track(path, slot, session));
        }
        let open = open.as_mut().expect("Session is open");
        if let Some((config, input)) = creation {
            open.session
                .verify_creation(input, config, initial_prompts.as_deref())?;
        }
        let result = self.execute_command(open, request, reserved).await;
        open.reschedule.send_replace(());
        result
    }

    /// Reopen a Session with queued wakes before its first snapshot.
    pub(crate) async fn restore_session(
        &self,
        path: &Path,
        mut options: SessionOptions,
    ) -> Result<Session> {
        // The read-only part of a snapshot can outlast a shutdown. Enter
        // before registering a writer so close_all cannot miss this slot.
        let _admission = self.admission().enter().await?;
        let id = options.session_id.as_deref().expect("explicit Session ID");
        let slot = self.slot(path, &options.workspace, id);
        let mut open = slot.open.lock().await;
        if let Some(entry) = open.as_ref() {
            return Ok(entry.session.clone());
        }
        if !path.is_file() {
            self.release_slot(path, &slot);
            return Err(ApiError::session_not_found());
        }
        let _operation = SessionOperation::begin(&slot.active_operation);
        if let Some(mode) = self
            .workspace_permission(&options.data_dir, &options.workspace)
            .inspect_err(|_| self.release_slot(path, &slot))?
        {
            options.permission_mode = mode;
        }
        let session = Session::open(options)
            .await
            .inspect_err(|_| self.release_slot(path, &slot))?;
        *open = Some(self.track(path, &slot, session.clone()));
        Ok(session)
    }

    fn track(&self, path: &Path, slot: &Arc<Slot>, session: Session) -> OpenSession {
        self.publish_session_permissions(slot, &session);
        let (reschedule, changed) = watch::channel(());
        self.monitor(path.to_owned(), slot.clone(), changed);
        self.inner.changed.send_replace(());
        OpenSession {
            session,
            reschedule,
            capacity: ExecutionCapacity::default(),
        }
    }

    fn monitor(&self, path: PathBuf, slot: Arc<Slot>, mut changed: watch::Receiver<()>) {
        let manager = self.clone();
        tokio::spawn(async move {
            let mut reserved = None;
            let mut wake_failed = false;
            'monitor: loop {
                // Take the same lock order as shutdown. Never hold admission
                // while waiting for capacity or releasing an idle Session.
                let Ok(admission) = manager.admission().enter().await else {
                    manager.release_slot(&path, &slot);
                    break;
                };
                let mut open = slot.open.lock().await;
                // The sender belongs to this opening, even if the slot is reused.
                let Ok(rescheduled) = changed.has_changed() else {
                    manager.release_slot(&path, &slot);
                    break;
                };
                if rescheduled {
                    changed.mark_unchanged();
                    wake_failed = false;
                }
                let entry = open.as_mut().expect("live Session monitor");
                let busy = entry.release_idle_permits() || entry.session.has_active_jobs();
                let mut needs_permit = false;
                if !wake_failed {
                    // A delivery can become ready without an HTTP command,
                    // including during another Agent's Turn or after recovery.
                    for receipt in entry.session.pending_wakes() {
                        if !entry.reserve_wake(&receipt.agent, &mut reserved) {
                            needs_permit = true;
                            continue;
                        }
                        let _operation = SessionOperation::begin(&slot.active_operation);
                        if let Err(error) = entry.session.wake_input(&receipt) {
                            tracing::warn!(%error, session = %slot.session_id, agent = %receipt.agent, "Cannot activate queued input");
                            wake_failed = true;
                        }
                        // Reconcile the new execution group before the next wake.
                        continue 'monitor;
                    }
                }
                drop(reserved.take());
                drop(admission);
                if busy || needs_permit {
                    // Only active SDK work can change readiness without a command.
                    // An idle Session waiting for capacity needs no periodic check.
                    drop(open);
                    tokio::select! {
                        _ = changed.changed() => wake_failed = false,
                        _ = tokio::time::sleep(RELEASE_INTERVAL), if busy => {}
                        permit = manager.inner.permits.clone().acquire_owned(), if needs_permit => {
                            reserved = permit.ok();
                        }
                    }
                    continue;
                }
                let history = entry.session.history_snapshot().ok();
                if let Err(error) = entry.session.close().await {
                    tracing::warn!(%error, session = %slot.session_id, "Session closed with a cleanup error");
                } else if let Some((history, index)) = history {
                    // SessionClosed advances the cursor without changing the history projection.
                    let closed = kuku::event::EventStore::read_page_before(&path, None, 1);
                    if let Ok(events) = closed {
                        if let [event] = events.as_slice() {
                            if event.id == history.cursor().saturating_add(1)
                                && matches!(&event.payload, kuku::event::EventPayload::Unknown(value) if value["record"]["operation"] == "session_closed")
                            {
                                manager.cache_history(Arc::new(CachedHistory {
                                    path: path.clone(),
                                    cursor: event.id,
                                    history: Arc::new(history),
                                    index: Arc::new(index),
                                }));
                            }
                        }
                    }
                }
                *open = None;
                *slot.session.lock().unwrap() = None;
                manager.release_slot(&path, &slot);
                manager.inner.changed.send_replace(());
                break;
            }
        });
    }

    fn slot(&self, path: &Path, workspace: &Path, session_id: &str) -> Arc<Slot> {
        self.inner
            .slots
            .lock()
            .unwrap()
            .entry(path.to_owned())
            .or_insert_with(|| {
                Arc::new(Slot {
                    session_id: session_id.into(),
                    workspace: workspace.to_owned(),
                    open: AsyncMutex::new(None),
                    session: Mutex::new(None),
                    active_operation: AtomicBool::new(false),
                })
            })
            .clone()
    }

    fn release_slot(&self, path: &Path, slot: &Arc<Slot>) {
        let mut slots = self.inner.slots.lock().unwrap();
        if Arc::strong_count(slot) == 2
            && slots
                .get(path)
                .is_some_and(|current| Arc::ptr_eq(current, slot))
        {
            slots.remove(path);
        }
    }

    fn acquire_permit(&self) -> Result<OwnedSemaphorePermit> {
        let semaphore = &self.inner.permits;
        if let Ok(permit) = semaphore.clone().try_acquire_owned() {
            return Ok(permit);
        }
        for slot in self.inner.slots.lock().unwrap().values() {
            if let Ok(mut open) = slot.open.try_lock() {
                if let Some(entry) = open.as_mut() {
                    entry.release_idle_permits();
                }
            }
        }
        semaphore.clone().try_acquire_owned().map_err(|_| {
            ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "execution_limit",
                "Server concurrent execution limit reached",
            )
        })
    }
}

impl OpenSession {
    fn release_idle_permits(&mut self) -> bool {
        self.capacity
            .reconcile(self.session.active_execution_groups())
    }

    // A delegation can settle between the last snapshot and a command or
    // queued wake. Only reuse a slot if the Agent still belongs to its group.
    fn reserve_wake(&mut self, address: &str, reserved: &mut Option<OwnedSemaphorePermit>) -> bool {
        if self.capacity.covers(address) {
            self.release_idle_permits();
            if self.capacity.covers(address) {
                return true;
            }
        }
        let Some(permit) = reserved.take() else {
            return false;
        };
        self.capacity.reserve(address, permit);
        true
    }
}

impl ExecutionCapacity {
    fn reserve(&mut self, address: &str, permit: OwnedSemaphorePermit) {
        self.agents.insert(address.to_owned());
        self.permits.push(permit);
    }

    fn covers(&self, address: &str) -> bool {
        self.agents.contains(address)
    }

    // Slots count independent submissions. A sender can fail between host
    // snapshots, leaving only its worker running. Count live groups before
    // releasing capacity, even if none of the old addresses survived.
    fn reconcile(&mut self, groups: Vec<Vec<String>>) -> bool {
        let busy = !groups.is_empty();
        self.permits.truncate(groups.len());
        self.agents.clear();
        self.agents
            .extend(groups.into_iter().take(self.permits.len()).flatten());
        busy
    }
}

struct CommandExecution<'a> {
    address: &'a str,
    command_id: &'a str,
    command: Command,
    input: Option<Input>,
    images: Vec<Vec<u8>>,
    replay_only: bool,
}

#[cfg(test)]
mod tests {
    use std::future::{Future, poll_fn};
    use std::path::Path;
    use std::pin::pin;
    use std::task::Poll;

    use super::{Arc, ExecutionCapacity, RunManager, Semaphore, SessionOperation};

    #[test]
    fn a_shared_permit_cannot_cover_two_independent_groups() {
        let limit = Arc::new(Semaphore::new(1));
        let mut capacity = ExecutionCapacity::default();
        capacity.reserve("main", limit.clone().try_acquire_owned().unwrap());
        assert!(capacity.reconcile(vec![vec!["main".into(), "worker".into()]]));
        assert!(capacity.covers("worker"));
        assert!(capacity.reconcile(vec![vec!["main".into()], vec!["worker".into()]]));
        assert!(!capacity.covers("worker"));
        assert!(capacity.covers("main"));
        assert_eq!(limit.available_permits(), 0);
    }

    #[test]
    fn foreground_work_survives_a_change_of_address_between_host_snapshots() {
        let limit = Arc::new(Semaphore::new(1));
        let mut capacity = ExecutionCapacity::default();
        capacity.reserve("sender", limit.clone().try_acquire_owned().unwrap());
        // Both the dispatch and the sender's failure preceded the next snapshot.
        assert!(capacity.reconcile(vec![vec!["worker".into()]]));
        assert_eq!(0, limit.available_permits());
        assert!(capacity.covers("worker"));
        assert!(!capacity.covers("sender"));
        assert!(!capacity.reconcile(Vec::new()));
        assert_eq!(1, limit.available_permits());
    }

    #[tokio::test]
    async fn an_idle_slot_release_blocks_close_but_is_not_active_work() {
        let manager = RunManager::new(1);
        let slot = manager.slot(Path::new("events.jsonl"), Path::new("workspace"), "idle");
        let held = slot.open.lock().await;

        assert!(manager.active_run_ids().is_empty());
        let operation = SessionOperation::begin(&slot.active_operation);
        assert_eq!(vec!["idle (Session operation)"], manager.active_run_ids());
        drop(operation);
        let mut close = pin!(manager.close_all());
        assert!(poll_fn(|context| Poll::Ready(close.as_mut().poll(context).is_pending())).await);

        drop(held);
        close.await.unwrap();
    }
}
