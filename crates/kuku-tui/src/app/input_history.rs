use crate::i18n::ui;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use kuku_client::{Action, Command, ConnectionOptions, Error, MessageDraft, PendingStore};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{App, Modal};
use crate::jobs::{Job, Selection};
use crate::menu::{Choice, PickerKind};

const MAX_ENTRIES: usize = 128;
const MAX_FILE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct InputRecord {
    command_id: String,
    submitted_at: u64,
    pub(crate) draft: Arc<MessageDraft>,
}

impl InputRecord {
    fn new(command_id: String, draft: MessageDraft, submitted_at: u64) -> Self {
        Self {
            command_id,
            submitted_at,
            draft: Arc::new(draft),
        }
    }
}

pub(crate) fn receipt_time() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

fn trim(records: &mut Vec<InputRecord>) {
    records.sort_by(|left, right| {
        right
            .submitted_at
            .cmp(&left.submitted_at)
            .then_with(|| right.command_id.cmp(&left.command_id))
    });
    let mut kept = Vec::<InputRecord>::new();
    let mut available = MAX_FILE_BYTES - 2;
    for record in records.drain(..) {
        if kept.len() == MAX_ENTRIES {
            break;
        }
        // Bound text, marker and directory escaping. Base64 payloads are already ASCII.
        let cost = 512
            + record.command_id.len() * 6
            + record.draft.text.len() * 6
            + record
                .draft
                .images
                .iter()
                .map(|image| {
                    let directory = image.source_dir.as_ref().map_or(0, String::len);
                    128 + (image.marker.label.len() + directory) * 6 + image.data.len()
                })
                .sum::<usize>();
        if cost > available
            || kept
                .iter()
                .any(|entry| entry.command_id == record.command_id || entry.draft == record.draft)
        {
            continue;
        }
        available -= cost;
        kept.push(record);
    }
    *records = kept;
}

pub(crate) fn read(path: &Path) -> io::Result<Vec<InputRecord>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "input history limit exceeded",
        ));
    }
    let mut records = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    trim(&mut records);
    Ok(records)
}

pub(crate) fn save(path: &Path, entry: InputRecord) -> io::Result<()> {
    if let Some(directory) = path.parent() {
        fs::create_dir_all(directory)?;
    }
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut records = match read(path) {
        Ok(records) => records,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Vec::new(),
        Err(error) => return Err(error),
    };
    if !records
        .iter()
        .any(|record| record.command_id == entry.command_id)
    {
        records.push(entry);
        trim(&mut records);
        crate::config::replace_file(path, &serde_json::to_string(&records)?)?;
    }
    #[cfg(unix)]
    if let Some(directory) = path.parent() {
        File::open(directory)?.sync_all()?;
    }
    Ok(())
}

pub(crate) fn archive_acknowledged(
    path: &Path,
    pending: &PendingStore,
    command: &Command,
    received_at: u64,
) -> Result<(), Error> {
    if let Action::Send { text, images, .. } = &command.action
        && !(text.is_empty() && images.is_empty())
    {
        save(
            path,
            InputRecord::new(
                command.command_id.clone(),
                MessageDraft {
                    text: text.clone(),
                    images: images.clone(),
                },
                received_at,
            ),
        )?;
    }
    pending.remove(command)
}

#[derive(Debug, Default)]
pub(crate) struct InputHistory {
    root: Option<PathBuf>,
    account: Option<[u8; 32]>,
    path: Option<PathBuf>,
    records: Vec<InputRecord>,
    loading: bool,
    initial: bool,
    problem: Option<String>,
    deferred_recall: Option<(Selection, u64)>,
}

impl InputHistory {
    pub(crate) fn new(options: &ConnectionOptions) -> Self {
        Self {
            root: options
                .data_dir()
                .ok()
                .map(|directory| directory.join("input-history")),
            account: options
                .token
                .as_deref()
                .map(|token| Sha256::digest(token).into()),
            ..Self::default()
        }
    }

    pub(crate) fn path_for(&self, workspace: &Path, endpoint: Option<&str>) -> Option<PathBuf> {
        self.root.as_ref().map(|root| {
            let mut hash = Sha256::new();
            hash.update(b"kuku tui input history\0");
            if let Some(endpoint) = endpoint {
                hash.update(b"remote\0");
                hash.update(endpoint.as_bytes());
                if let Some(account) = &self.account {
                    hash.update(account);
                }
            } else {
                hash.update(b"local");
            }
            hash.update(b"\0");
            hash.update(workspace.as_os_str().as_encoded_bytes());
            root.join(format!("{:x}.json", hash.finalize()))
        })
    }

    fn bind(&mut self, workspace: &Path, endpoint: Option<&str>) {
        let path = self.path_for(workspace, endpoint);
        if self.path != path {
            self.path = path;
            self.records.clear();
            self.loading = false;
            self.initial = self.path.is_some();
            self.problem = None;
            self.deferred_recall = None;
        }
    }

    pub(crate) fn drafts(&self) -> Vec<Arc<MessageDraft>> {
        self.records
            .iter()
            .map(|entry| entry.draft.clone())
            .collect()
    }
}

impl App {
    pub(super) fn bind_input_history(&mut self) {
        self.input_history.bind(
            &self.workspace,
            self.endpoint.as_deref().filter(|_| self.remote),
        );
        self.refresh_input_history();
    }

    pub(crate) fn refresh_input_history(&mut self) {
        if !self.input_history.loading
            && let Some(path) = &self.input_history.path
        {
            self.input_history.loading = true;
            self.effects.push(Job::ReadInputHistory(path.clone()));
        }
    }

    pub(super) fn record_input_history(&mut self, command_id: String, draft: MessageDraft) {
        if self.input_history.path.is_none()
            || (draft.text.is_empty() && draft.images.is_empty())
            || self
                .input_history
                .records
                .iter()
                .any(|entry| entry.command_id == command_id)
        {
            return;
        }
        self.input_history
            .records
            .push(InputRecord::new(command_id, draft, receipt_time()));
        trim(&mut self.input_history.records);
    }

    pub(crate) fn open_input_history(&mut self) {
        if self.pane().original_message().is_some() {
            self.problem(ui().app_edit_active());
            return;
        }
        self.picker(PickerKind::InputHistory, Vec::new());
        self.refresh_input_history();
        self.show_input_history();
    }

    fn show_input_history(&mut self) {
        if !matches!(&self.modal, Some(Modal::Picker(picker)) if picker.kind == PickerKind::InputHistory)
        {
            return;
        }
        let history = &self.input_history;
        let choices = history
            .records
            .iter()
            .map(|record| Choice::input(record.draft.clone()))
            .collect();
        if let Some(Modal::Picker(picker)) = &mut self.modal {
            picker.set_local(choices);
            picker.loading = history.loading;
            picker.problem = history.problem.clone();
            picker.header = ui().app_history_search().into();
        }
    }

    pub(crate) fn clear_deferred_input_recall(&mut self) {
        self.input_history.deferred_recall = None;
    }

    pub(crate) fn defer_input_recall(&mut self) -> bool {
        if !self.input_history.initial || !self.input_history.records.is_empty() {
            return false;
        }
        self.input_history.deferred_recall = Some((self.selection(), self.pane().draft_revision));
        true
    }

    pub(super) fn input_history_loaded(
        &mut self,
        path: PathBuf,
        result: Result<Vec<InputRecord>, String>,
    ) {
        let history = &mut self.input_history;
        if history.path.as_ref() != Some(&path) {
            return;
        }
        history.loading = false;
        history.initial = false;
        match result {
            Ok(records) => {
                history.problem = None;
                history.records.extend(records);
                trim(&mut history.records);
            }
            Err(error) => history.problem = Some(ui().app_inputs(error.to_string())),
        }
        let deferred = history.deferred_recall.take();
        self.show_input_history();
        if let Some((selection, revision)) = deferred
            && selection == self.selection()
            && revision == self.pane().draft_revision
            && self.modal.is_none()
            && self.composer_focused()
        {
            self.recall_composer_draft(-1);
        }
    }

    pub(super) fn input_history_saved(&mut self, path: PathBuf, result: Result<(), String>) {
        if self.input_history.path.as_ref() == Some(&path)
            && let Err(error) = result
        {
            self.input_history.problem = Some(ui().app_input_save(error.to_string()));
            self.show_input_history();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: usize, text: &str) -> InputRecord {
        InputRecord {
            command_id: id.to_string(),
            submitted_at: id as u64,
            draft: Arc::new(MessageDraft {
                text: text.into(),
                images: Vec::new(),
            }),
        }
    }

    #[test]
    fn failed_archive_keeps_the_confirmed_intent_available_for_recovery() {
        let root = tempfile::tempdir().unwrap();
        let pending = PendingStore::open(&root.path().join("pending")).unwrap();
        let command: Command = serde_json::from_value(serde_json::json!({
            "command_id": "confirmation",
            "target": {"workspace": root.path(), "session_id": "session", "agent": "main"},
            "action": {"type": "send", "text": "Keep this exact input", "timing": "steer"}
        }))
        .unwrap();
        pending.save(&command).unwrap();
        let blocked = root.path().join("history");
        fs::write(&blocked, b"cannot create subdirectory").unwrap();
        let file = blocked.join("scope.json");
        assert!(archive_acknowledged(&file, &pending, &command, 1).is_err());
        assert_eq!(pending.list().unwrap(), vec![command.clone()]);

        fs::remove_file(blocked).unwrap();
        archive_acknowledged(&file, &pending, &command, 1).unwrap();
        archive_acknowledged(&file, &pending, &command, 2).unwrap();
        assert!(pending.list().unwrap().is_empty());
        let records = read(&file).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].submitted_at, 1);
        assert_eq!(records[0].draft.text, "Keep this exact input");
    }

    #[test]
    fn concurrent_records_survive_reopen_and_retry_does_not_duplicate_them() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("scope/history.json");
        std::thread::scope(|threads| {
            for count in 0..12 {
                let file = &file;
                threads.spawn(move || save(file, record(count, &format!("输入 {count}"))).unwrap());
            }
        });
        save(&file, record(6, "输入 6")).unwrap();
        let records = read(&file).unwrap();
        assert_eq!(12, records.len());
        assert_eq!("输入 11", records[0].draft.text);
        assert_eq!("输入 0", records[11].draft.text);
    }

    #[test]
    fn a_damaged_file_recovers_and_history_keeps_exact_text_with_distinct_images() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("history.json");
        fs::write(&file, b"truncated[").unwrap();
        assert!(read(&file).is_err());
        let text = format!("一个长提示词\n{}\n末尾", "a".repeat(40_000));
        let first = record(1, &text);
        save(&file, first.clone()).unwrap();
        let mut second = record(2, &text);
        Arc::make_mut(&mut second.draft)
            .images
            .push(kuku_client::ImageAttachment {
                marker: kuku_client::ImageMarker {
                    offset: text.len(),
                    label: "[Image #1]".into(),
                },
                data: "aW1hZ2U=".into(),
                transparent: false,
                source_dir: Some("设计/screens".into()),
            });
        save(&file, second.clone()).unwrap();
        save(&file, record(3, &text)).unwrap();
        let records = read(&file).unwrap();
        assert_eq!(2, records.len());
        assert_eq!(records[0].draft, first.draft);
        assert_eq!(records[1].draft, second.draft);
    }

    #[test]
    fn scope_uses_the_workspace_endpoint_and_remote_identity_and_retention_is_bounded() {
        let root = tempfile::tempdir().unwrap();
        let options = ConnectionOptions {
            data_dir: Some(root.path().into()),
            token: Some("first-token".into()),
            ..ConnectionOptions::default()
        };
        let mut history = InputHistory::new(&options);
        let workspace = root.path().join("workspace");
        history.bind(&workspace, Some("http://one.example"));
        let original = history.path.clone();
        history.bind(&workspace, Some("http://two.example"));
        assert_ne!(original, history.path);
        history.bind(root.path(), Some("http://one.example"));
        assert_ne!(original, history.path);
        let mut different = InputHistory::new(&ConnectionOptions {
            token: Some("second-token".into()),
            ..options
        });
        different.bind(&workspace, Some("http://one.example"));
        assert_ne!(original, different.path);
        let mut records: Vec<_> = (0..MAX_ENTRIES + 2)
            .map(|id| record(id, &id.to_string()))
            .collect();
        trim(&mut records);
        assert_eq!(MAX_ENTRIES, records.len());
        assert_eq!("2", records.last().unwrap().draft.text);
    }
}
