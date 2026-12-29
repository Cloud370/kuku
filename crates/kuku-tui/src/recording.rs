//! One JSON line per visible Session update. Only snapshots establish the
//! observation target, so streaming deltas need no copies of paths or IDs.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::time::{Duration, Instant, SystemTime};

use kuku_client::{HistoryPage, JobPage, MemorySnapshot, Observation, Snapshot};
use serde::{Deserialize, Serialize};

use crate::app::{Address, App};
use crate::i18n::Locale;
use crate::interaction::memory::MemoryBanner;
use crate::jobs::{LoadedHistory, Selection, Update, background::Response};
use crate::transcript::HistoryRequest;

// Leave room for a client observation (up to 16 MiB) or a snapshot plus history.
const MAX_FRAME_BYTES: usize = 32 * 1024 * 1024;
const BATCH_BYTES: usize = 64 * 1024;
const BATCH_DELAY: Duration = Duration::from_millis(250);

// Borrow history and streaming events during capture. Replay owns just one frame.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Event<H, O> {
    Snapshot {
        wall_time: SystemTime,
        locale: Locale,
        snapshot: Box<Snapshot>,
        memory: MemoryBanner,
        title: String,
        history: Option<H>,
    },
    Observation(O),
    RecentHistory(H),
    Jobs {
        current_only: bool,
        page: JobPage,
    },
}

pub(crate) struct Recorder {
    batches: Option<SyncSender<Vec<u8>>>,
    result: Receiver<io::Result<()>>,
    batch: Vec<u8>,
    last_sent: Instant,
    start: Option<Instant>,
    selected: Option<Selection>,
}

impl Recorder {
    pub(crate) fn create(path: &Path) -> io::Result<Self> {
        // NamedTempFile starts with mode 0600 on Unix. Protect it before
        // publishing the name on Windows too, even in a shared directory.
        let file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
        #[cfg(windows)]
        kuku::util::set_config_temp_security(None, file.path(), file.as_file())?;
        let mut file = file.persist_noclobber(path).map_err(|error| error.error)?;
        // A batch may include one large snapshot. Keep at most two queued.
        let (batches, pending) = mpsc::sync_channel::<Vec<u8>>(2);
        let (completed, result) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("kuku-recording".into())
            .spawn(move || {
                let written = pending
                    .iter()
                    .try_for_each(|bytes| file.write_all(&bytes))
                    .and_then(|()| file.sync_data());
                drop(file);
                let _ = completed.send(written);
            })?;
        Ok(Self::new(batches, result))
    }

    fn new(batches: SyncSender<Vec<u8>>, result: Receiver<io::Result<()>>) -> Self {
        Self {
            batches: Some(batches),
            result,
            batch: Vec::new(),
            last_sent: Instant::now(),
            start: None,
            selected: None,
        }
    }

    pub(crate) fn record(&mut self, app: &App, update: &Update) -> io::Result<()> {
        // Any error closes the queue. No later call can report a partial recording as complete.
        let batches = self.batches.take().ok_or_else(writer_stopped)?;
        if let Ok(result) = self.result.try_recv() {
            return result;
        }
        let now = Instant::now();
        if let Some(event) = self.capture(app, update) {
            let at = now.duration_since(*self.start.get_or_insert(now));
            let mut frame = FrameBuffer {
                limit: self.batch.len() + MAX_FRAME_BYTES,
                batch: &mut self.batch,
            };
            serde_json::to_writer(&mut frame, &(at.as_micros(), event))?;
            frame.write_all(b"\n")?;
        }
        if !self.batch.is_empty()
            && (self.batch.len() >= BATCH_BYTES
                || now.duration_since(self.last_sent) >= BATCH_DELAY)
        {
            self.last_sent = now;
            batches
                .try_send(std::mem::take(&mut self.batch))
                .map_err(|error| match error {
                    TrySendError::Full(_) => io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "Session recording stopped because the disk writer could not keep up",
                    ),
                    TrySendError::Disconnected(_) => writer_stopped(),
                })?;
        }
        self.batches = Some(batches);
        Ok(())
    }

    fn capture<'a>(
        &mut self,
        app: &App,
        update: &'a Update,
    ) -> Option<Event<&'a HistoryPage, &'a Observation>> {
        let current = |selection: &Selection| {
            selection.generation == app.generation
                && selection.target.session_id == app.active.session
                && selection.target.agent == app.active.agent
                && selection.target.workspace == app.workspace
        };
        match update {
            Update::Loaded(selection, snapshot, _) | Update::Refreshed(selection, Ok(snapshot)) => {
                let target = &selection.target;
                if !current(selection)
                    || snapshot.workspace != target.workspace
                    || snapshot.session_id != target.session_id
                    || snapshot.agent.address != target.agent
                {
                    return None;
                }
                self.selected = Some(selection.clone());
                let wall_time = SystemTime::now();
                let mut snapshot = snapshot.clone();
                // Keep the displayed model and settings. Resolved URLs can
                // contain credentials and tool schemas are large and unused.
                for model in snapshot
                    .selection
                    .iter_mut()
                    .chain(&mut snapshot.pending_selection)
                {
                    model.request_url.clear();
                    model.tools.clear();
                    model.capabilities = Default::default();
                }
                let agent = &mut snapshot.agent;
                // Keep the banner metadata. The memory inspector and its
                // source documents, edits and evidence are never replayed.
                let memory = MemoryBanner::from(agent.memory.as_ref());
                if !agent.memory.supplied.is_empty() || memory.latest.is_some() {
                    agent.memory = MemorySnapshot {
                        mode: agent.memory.mode,
                        unavailable: agent.memory.unavailable.clone(),
                        ..Default::default()
                    }
                    .into();
                }
                for config in std::iter::once(&mut agent.config).chain(&mut agent.active_config) {
                    config.instructions = None;
                    config.tools = None;
                    config.bootstrap_skill = None;
                }
                Some(Event::Snapshot {
                    wall_time,
                    locale: app.locale(),
                    snapshot,
                    memory,
                    title: app.pane().title.clone(),
                    history: match update {
                        Update::Loaded(_, _, page) => Some(page),
                        _ => None,
                    },
                })
            }
            Update::History(selection, HistoryRequest::Recent, Ok(LoadedHistory::Before(page)))
                if self.selected.as_ref() == Some(selection)
                    && current(selection)
                    && app.accepts_recent_history() =>
            {
                Some(Event::RecentHistory(page))
            }
            Update::Observation(
                selection,
                observation @ (Observation::Live { .. }
                | Observation::Committed { .. }
                | Observation::Lagged { .. }),
            ) if self.selected.as_ref() == Some(selection) && current(selection) => {
                Some(Event::Observation(observation))
            }
            Update::Browsed(ticket, selection, Ok(Response::List(page)))
                if self.selected.as_ref() == Some(selection)
                    && current(selection)
                    && app.background.list_ticket == Some(*ticket) =>
            {
                let mut page = page.clone();
                for job in &mut page.jobs {
                    job.command = None;
                    job.result = None;
                }
                Some(Event::Jobs {
                    current_only: app.background.current_only,
                    page,
                })
            }
            _ => None,
        }
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        let batches = self.batches.ok_or_else(writer_stopped)?;
        if !self.batch.is_empty() {
            // If the reader is gone its result below gives the actual error.
            let _ = batches.send(self.batch);
        }
        drop(batches);
        self.result.recv().map_err(|_| writer_stopped())?
    }
}

struct FrameBuffer<'a> {
    batch: &'a mut Vec<u8>,
    limit: usize,
}

impl Write for FrameBuffer<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.limit - self.batch.len() {
            return Err(invalid("Session recording frame too large"));
        }
        self.batch.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn writer_stopped() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "Session recording writer stopped",
    )
}

pub(crate) struct Replay {
    file: BufReader<File>,
    line: Vec<u8>,
    previous: Option<Duration>,
}

impl Replay {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            file: BufReader::new(File::open(path)?),
            line: Vec::new(),
            previous: None,
        })
    }

    pub(crate) fn next_frame(&mut self) -> io::Result<Option<RecordedFrame>> {
        self.line.clear();
        let count = self
            .file
            .by_ref()
            .take(MAX_FRAME_BYTES as u64)
            .read_until(b'\n', &mut self.line)?;
        if count == 0 {
            return Ok(None);
        }
        if !self.line.ends_with(b"\n") {
            return Err(invalid("Truncated or oversized Session recording frame"));
        }
        let (micros, event) = serde_json::from_slice(&self.line)
            .map_err(|_| invalid("Invalid Session recording frame"))?;
        let at = Duration::from_micros(micros);
        match self.previous {
            None if !at.is_zero() || !matches!(event, Event::Snapshot { .. }) => {
                return Err(invalid(
                    "Session recording must start with a snapshot at zero",
                ));
            }
            Some(previous) if previous > at => {
                return Err(invalid("Session recording time went backwards"));
            }
            _ => {}
        }
        self.previous = Some(at);
        Ok(Some(RecordedFrame { at, event }))
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) struct RecordedFrame {
    pub(crate) at: Duration,
    event: Event<HistoryPage, Observation>,
}

impl RecordedFrame {
    pub(crate) fn wall_time(&self) -> Option<SystemTime> {
        match &self.event {
            Event::Snapshot { wall_time, .. } => Some(*wall_time),
            Event::Observation(_) | Event::RecentHistory(_) | Event::Jobs { .. } => None,
        }
    }

    pub(crate) fn apply(self, app: &mut App) {
        match self.event {
            Event::Snapshot {
                snapshot,
                memory,
                locale,
                title,
                history,
                ..
            } => {
                if !app.connecting && app.workspace != snapshot.workspace {
                    *app = App::with_session(
                        snapshot.workspace.clone(),
                        None,
                        snapshot.session_id.clone(),
                    );
                }
                app.replay_locale(locale);
                if !app.pane().exists
                    || app.active.session != snapshot.session_id
                    || app.active.agent != snapshot.agent.address
                {
                    app.background = Default::default();
                    app.select(
                        Address::new(snapshot.session_id.clone(), snapshot.agent.address.clone()),
                        true,
                        title,
                    );
                }
                if app.connecting {
                    app.update(Update::Connected {
                        endpoint: String::new(),
                        workspace: snapshot.workspace.clone(),
                    });
                    app.endpoint = None;
                }
                let selection = app.selection();
                let cursor = snapshot.cursor;
                if let Some(page) = history {
                    app.update(Update::Loaded(selection.clone(), snapshot, page));
                } else {
                    app.update(Update::Refreshed(selection.clone(), Ok(snapshot)));
                }
                if app
                    .pane()
                    .snapshot
                    .as_ref()
                    .is_some_and(|s| s.cursor == cursor)
                {
                    app.pane_mut().replay_memory = Some(memory);
                }
                app.update(Update::WatchConnected(selection));
            }
            Event::Observation(event) => app.update(Update::Observation(app.selection(), event)),
            Event::RecentHistory(page) => {
                app.apply_loaded_history(HistoryRequest::Recent, LoadedHistory::Before(page));
            }
            Event::Jobs { current_only, page } => {
                app.background.current_only = current_only;
                app.jobs_listed(page);
            }
        }
        // No runner exists in replay, including for the initial Connect job.
        app.effects.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use serde_json::json;

    use super::*;

    fn snapshot(app: &App) -> Box<Snapshot> {
        serde_json::from_value(json!({
            "workspace": app.workspace, "session_id": app.active.session, "cursor": 5,
            "agent": {
                "address": app.active.agent, "creation_event_id": 1, "config": {"instructions": "private-instructions"},
                "status": "running", "turn": 5, "execution_id": 5, "pending_inputs": 0,
            },
            "session_costs": kuku_client::SessionCostSummary::default(), "agents": [], "pending": [],
            "selection": {
                "protocol": "openai-responses", "model": "example", "connection": "local",
                "request_url": "https://host.invalid/?token=private-url",
                "settings": {}, "capabilities": {}, "tools": []
            }
        })).unwrap()
    }

    fn loaded(app: &App) -> Update {
        Update::Loaded(app.selection(), snapshot(app), serde_json::from_value(json!({
            "entries": [{"id": 4, "agent": app.active.agent, "type": "user", "text": "sent prompt",
                "source": {"kind": "user"}, "turn": 5}],
            "rewind_groups": []
        })).unwrap())
    }

    fn text(app: &mut App) -> String {
        app.pane_mut()
            .transcript
            .project(80, 16)
            .lines
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn replays_history_stream_and_commit_through_the_offline_app() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        let mut recorder = Recorder::create(&path).unwrap();
        let mut online = App::with_session("/workspace".into(), None, "one".into());
        online.replay_locale(Locale::Zh);
        online.select(
            Address::new("one".into(), "reviewer".into()),
            true,
            "Review".into(),
        );
        let selection = online.selection();
        let initial = loaded(&online);
        let before = SystemTime::now();
        recorder.record(&online, &initial).unwrap();
        let after = SystemTime::now();
        online.update(initial);
        recorder.start = Some(Instant::now() - Duration::from_secs(1));
        for event in [
            json!({"type":"live","agent":"reviewer","execution_id":5,"cursor":5,"turn":5,
                "event":{"type":"text","content":"partial reply"}}),
            json!({"type":"committed","id":6,"agent":"reviewer","kind":"model.response",
                "state_changed":true, "entry":{"type":"assistant","agent":"reviewer",
                    "id":6,"turn":5,"text":"complete reply"}}),
        ] {
            let update =
                Update::Observation(selection.clone(), serde_json::from_value(event).unwrap());
            recorder.record(&online, &update).unwrap();
            online.update(update);
        }
        let mut refreshed = snapshot(&online);
        refreshed.cursor = 6;
        recorder
            .record(&online, &Update::Refreshed(selection, Ok(refreshed)))
            .unwrap();
        recorder.finish().unwrap();

        let mut replay = Replay::open(&path).unwrap();
        let mut app = App::with_session(Default::default(), None, String::new());
        let first = replay.next_frame().unwrap().unwrap();
        assert!(first.at.is_zero());
        assert!((before..=after).contains(&first.wall_time().unwrap()));
        first.apply(&mut app);
        assert_eq!(app.locale(), Locale::Zh);
        assert_eq!(app.active, online.active);
        assert_eq!(app.resolved_workspace(), Some(online.workspace.as_path()));
        assert_eq!(app.pane().title, "Review");
        assert!(text(&mut app).contains("sent prompt"));
        assert!(app.endpoint.is_none() && app.effects.is_empty());
        let live = replay.next_frame().unwrap().unwrap();
        assert!(live.at >= Duration::from_secs(1));
        assert_eq!(live.wall_time(), None);
        live.apply(&mut app);
        assert!(text(&mut app).contains("partial reply"));
        let committed = replay.next_frame().unwrap().unwrap();
        assert_eq!(committed.wall_time(), None);
        committed.apply(&mut app);
        assert!(app.effects.is_empty());
        assert!(text(&mut app).contains("complete reply"));
        assert!(!text(&mut app).contains("partial reply"));
        let refreshed = replay.next_frame().unwrap().unwrap();
        assert!(refreshed.wall_time().is_some());
        refreshed.apply(&mut app);
        assert_eq!(app.pane().snapshot.as_ref().unwrap().cursor, 6);
        assert!(text(&mut app).contains("complete reply"));
        assert!(replay.next_frame().unwrap().is_none());
    }

    #[test]
    fn consecutive_rewinds_replay_only_the_accepted_recent_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        let mut recorder = Recorder::create(&path).unwrap();
        let mut online = App::with_session("/workspace".into(), None, "one".into());
        online.update(Update::Connected {
            endpoint: "http://localhost".into(),
            workspace: online.workspace.clone(),
        });
        let selection = online.selection();
        let mut deliver = |app: &mut App, update: Update| {
            recorder.record(app, &update).unwrap();
            app.update(update);
        };
        let initial = loaded(&online);
        deliver(&mut online, initial);
        for (id, operation) in [(6, "message_rewind"), (7, "history_jump")] {
            let event = serde_json::from_value(json!({
                "type":"committed", "id":id, "agent":"main",
                "kind":"runtime.operation", "operation":operation
            }))
            .unwrap();
            deliver(&mut online, Update::Observation(selection.clone(), event));
        }
        let recent = |target, message: &str| {
            let page = serde_json::from_value(json!({
                "entries":[{"id":2,"agent":"main","type":"user","text":message,
                    "source":{"kind":"user"},"turn":1}],
                "rewind_groups":[{"rewind_event_id":6,"target_event_id":4,"agent":"main","turn_number":2}]
            })).unwrap();
            Update::History(
                target,
                HistoryRequest::Recent,
                Ok(LoadedHistory::Before(page)),
            )
        };
        deliver(&mut online, recent(selection.clone(), "superseded branch"));
        assert!(online.accepts_recent_history());
        let mut old = selection.clone();
        old.generation = old.generation.wrapping_add(1);
        deliver(&mut online, recent(old, "unrelated branch"));
        deliver(&mut online, recent(selection, "retained prompt"));
        recorder.finish().unwrap();
        let data = fs::read_to_string(&path).unwrap();
        assert!(!data.contains("superseded branch") && !data.contains("unrelated branch"));
        let mut replay = Replay::open(&path).unwrap();
        let mut offline = App::with_session(Default::default(), None, String::new());
        while let Some(frame) = replay.next_frame().unwrap() {
            frame.apply(&mut offline);
            assert!(offline.effects.is_empty());
        }
        let expected = text(&mut online);
        assert!(expected.contains("retained prompt") && !expected.contains("sent prompt"));
        assert_eq!(text(&mut offline), expected);
    }

    #[test]
    fn filters_unrelated_and_stale_updates_and_follows_new_targets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        let mut recorder = Recorder::create(&path).unwrap();
        let mut online = App::with_session(
            "/workspace".into(),
            Some("private-endpoint".into()),
            "one".into(),
        );
        online.pane_mut().draft.insert("private-draft");
        let original = online.selection();
        recorder.record(&online, &loaded(&online)).unwrap();
        let mut wrong = snapshot(&online);
        wrong.agent.address = "private-other-agent".into();
        for ignored in [
            Update::Observation(original.clone(), Observation::Heartbeat),
            Update::Observation(
                original.clone(),
                Observation::WorkspacePermission { mode: None },
            ),
            Update::Refreshed(original.clone(), Err(kuku_client::Error::ObservationEnded)),
            Update::Refreshed(original.clone(), Ok(wrong)),
            Update::Connected {
                endpoint: "private-endpoint".into(),
                workspace: online.workspace.clone(),
            },
        ] {
            recorder.record(&online, &ignored).unwrap();
        }
        online.select(online.active.clone(), true, String::new());
        recorder
            .record(
                &online,
                &Update::Observation(original.clone(), Observation::Lagged { skipped: 2 }),
            )
            .unwrap();
        recorder
            .record(&online, &Update::Refreshed(original, Ok(snapshot(&online))))
            .unwrap();
        for address in [
            Address::new("one".into(), "reviewer".into()),
            Address::main("two".into()),
        ] {
            online.select(address, true, String::new());
            recorder.record(&online, &loaded(&online)).unwrap();
        }
        recorder.finish().unwrap();
        assert_eq!(
            Recorder::create(&path).err().unwrap().kind(),
            io::ErrorKind::AlreadyExists
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o077, 0);
        }
        assert!(!fs::read_to_string(&path).unwrap().contains("private-"));
        let mut replay = Replay::open(&path).unwrap();
        let mut app = App::with_session(Default::default(), None, String::new());
        for (session, agent) in [("one", "main"), ("one", "reviewer"), ("two", "main")] {
            replay.next_frame().unwrap().unwrap().apply(&mut app);
            assert_eq!(app.active.session, session);
            assert_eq!(app.active.agent, agent);
            assert!(app.effects.is_empty());
        }
        assert!(replay.next_frame().unwrap().is_none());
    }

    #[test]
    fn a_slow_disk_stops_recording_without_waiting_or_reporting_success() {
        // Leave the receiver open but stalled. A full queue must fail synchronously.
        let (batches, pending) = mpsc::sync_channel(1);
        let (_completed, result) = mpsc::sync_channel(1);
        let mut recorder = Recorder::new(batches, result);
        let mut app = App::with_session("/workspace".into(), None, "one".into());
        app.pane_mut().title = "x".repeat(BATCH_BYTES);
        let update = loaded(&app);
        recorder.record(&app, &update).unwrap();
        let error = recorder.record(&app, &update).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(pending.try_recv().unwrap().ends_with(b"\n"));
        assert!(recorder.finish().is_err());
        app.update(update);
        assert!(text(&mut app).contains("sent prompt"));
    }

    #[test]
    fn surfaces_the_background_io_error_to_the_recorder() {
        let (batches, _pending) = mpsc::sync_channel(1);
        let (completed, result) = mpsc::sync_channel(1);
        let mut recorder = Recorder::new(batches, result);
        completed
            .send(Err(io::ErrorKind::StorageFull.into()))
            .unwrap();
        let app = App::with_session(Default::default(), None, String::new());
        let error = recorder.record(&app, &Update::SetupRequired).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        assert!(recorder.finish().is_err());
    }

    #[test]
    fn reads_incrementally_and_rejects_corrupt_or_backwards_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session");
        let app = App::with_session("/workspace".into(), None, "one".into());
        let mut recorder = Recorder::create(&path).unwrap();
        recorder.record(&app, &loaded(&app)).unwrap();
        recorder.finish().unwrap();
        let first = fs::read_to_string(&path).unwrap();
        for suffix in [
            "invalid\n",
            "[1,{\"observation\":{\"type\":\"lagged\",\"skipped\":0}}]",
            "[1,{\"send\":\"ignored\"}]\n",
            "[1,{\"observation\":{\"type\":\"lagged\",\"skipped\":0}}]\n[0,{\"observation\":{\"type\":\"lagged\",\"skipped\":0}}]\n",
        ] {
            fs::write(&path, format!("{first}{suffix}")).unwrap();
            let mut replay = Replay::open(&path).unwrap();
            assert!(replay.next_frame().unwrap().is_some());
            if suffix.lines().count() > 1 {
                assert!(replay.next_frame().unwrap().is_some());
            }
            assert_eq!(
                replay.next_frame().err().unwrap().kind(),
                io::ErrorKind::InvalidData
            );
        }
    }
}
