//! Human decisions are serialized with publication, never with a model request.

use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::memory::{
    MemoryAction, MemoryChange, MemoryEdit, MemoryMode, MemoryOrigin, MemoryScope, MemorySnapshot,
    MemoryStatus, MemoryUpdate,
    store::{AutomaticWrite, MemoryStore},
};
use crate::{Error, Result};

use super::record::{Command, Record, State, fingerprint};
use super::{
    AgentConfig, Receipt, Session, SessionOptions, ensure_open, validate_address, validate_key,
};

const RETAINED_CHANGES: usize = 32;

#[derive(Default)]
pub(super) struct MemoryRuntime {
    /// Serializes edits and decisions from multiple clients in this Session.
    pub(super) publish: Mutex<()>,
    pub(super) serial: tokio::sync::Mutex<()>,
    pub(super) workers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

pub(super) fn invalid(message: &str) -> Error {
    Error::InvalidArgument(message.into())
}

impl MemorySnapshot {
    pub(super) fn update(&mut self, update: MemoryUpdate) {
        self.updates.retain(|old| old.id != update.id);
        self.updates.push(update);
        if self.updates.len() > RETAINED_CHANGES {
            self.updates.remove(0);
        }
    }

    fn find(&self, id: &str, status: MemoryStatus) -> Result<MemoryUpdate> {
        self.updates
            .iter()
            .find(|u| u.id == id && u.status == status)
            .cloned()
            .ok_or_else(|| invalid("memory action no longer available; check the latest changes"))
    }
}

impl State {
    pub(super) fn read_memory_modes(&mut self, options: &SessionOptions) {
        fn read(options: &SessionOptions, workspace: &Path) -> MemoryMode {
            MemoryMode::for_workspace(&options.data_dir, workspace).unwrap_or(MemoryMode::Off)
        }
        self.memory_mode = read(options, &options.workspace);
        for agent in self.agents.values_mut() {
            let mode = agent
                .snapshot
                .config
                .workspace
                .as_deref()
                .map_or(self.memory_mode, |path| read(options, path));
            Arc::make_mut(&mut agent.snapshot.memory).mode = mode;
        }
    }
    pub(super) fn set_memory_mode(&mut self, workspace: Option<&Path>, mode: MemoryMode) {
        if workspace.is_none() {
            self.memory_mode = mode;
        }
        for agent in self
            .agents
            .values_mut()
            .filter(|a| a.snapshot.config.workspace.as_deref() == workspace)
        {
            Arc::make_mut(&mut agent.snapshot.memory).mode = mode;
        }
    }
}

// The session-wide command namespace includes ordinary Agent commands. Reserve
// the key while the blocking file transaction runs without holding State.
struct Reservation<'a>(&'a Session);
impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.0.inner.state.lock().unwrap().memory_command = None;
    }
}

impl Session {
    /// An active review retains the Session writer but no foreground permit.
    pub fn is_learning(&self) -> bool {
        self.inner.journal_failure.get().is_none()
            && self
                .inner
                .state
                .lock()
                .unwrap()
                .agents
                .values()
                .any(|a| a.snapshot.memory.learning)
    }

    pub(super) fn memory_store(&self, config: &AgentConfig) -> MemoryStore {
        MemoryStore::new(
            &self.inner.options.data_dir,
            self.workspace_for(config),
            self.inner.options.limits.workspace_io.context_file_bytes,
        )
    }

    /// Apply one human decision, returning the same receipt on an identical retry.
    pub async fn manage_memory(
        &self,
        command_id: &str,
        address: &str,
        action: MemoryAction,
    ) -> Result<Receipt> {
        validate_key(command_id)?;
        validate_address(address)?;
        let command = Command {
            command_id: command_id.to_owned(),
            fingerprint: fingerprint(&("memory", address, &action))?,
        };
        let address = address.to_owned();
        let session = self.clone();
        tokio::task::spawn_blocking(move || session.memory_command(command, &address, action))
            .await
            .map_err(std::io::Error::other)?
    }

    fn memory_command(
        &self,
        command: Command,
        address: &str,
        action: MemoryAction,
    ) -> Result<Receipt> {
        let _guard = self.inner.memory.publish.lock().unwrap();
        let key = command.command_id.clone();
        let snapshot = {
            let mut state = self.inner.state.lock().unwrap();
            ensure_open(&state)?;
            if let Some(receipt) = state.retry(&key, &command.fingerprint)? {
                return Ok(receipt);
            }
            let snapshot = state.agent(address)?.snapshot.clone();
            state.memory_command = Some(key.clone());
            snapshot
        };
        let _reservation = Reservation(self);
        let workspace = self.workspace_for(&snapshot.config).to_path_buf();
        let store = self.memory_store(&snapshot.config);
        let current = &snapshot.memory;
        let find = |id: &str, status| {
            let update = current.find(id, status)?;
            if update.workspace != workspace {
                return Err(invalid("memory belongs to another workspace"));
            }
            Ok(update)
        };
        let update = match action {
            MemoryAction::SetMode { mode } => {
                store.set_mode(mode)?;
                let mut state = self.inner.state.lock().unwrap();
                self.commit(
                    &mut state,
                    Record::MemoryMode {
                        address: address.into(),
                        command: Some(command),
                        mode,
                        workspace: snapshot.config.workspace.clone(),
                    },
                )?;
                return Ok(state.commands[&key].1.clone());
            }
            MemoryAction::Edit {
                scope,
                before,
                after,
                version,
            } => {
                if scope == MemoryScope::Global && address != "main" {
                    return Err(invalid("private notes are managed from the main Agent"));
                }
                if after
                    .as_deref()
                    .is_some_and(crate::memory::learner::sensitive)
                {
                    return Err(invalid("do not save credentials in memory"));
                }
                let version = if version.is_empty() && before.is_none() {
                    store.read(scope)?.version
                } else {
                    version
                };
                let id = fingerprint(&("manual", self.id(), address, &key, &command.fingerprint))?;
                // Manual commands are independent of whichever Turn happens to
                // be active, including when a lost receipt is retried later.
                let turn = 0;
                let change = MemoryChange {
                    origin: MemoryOrigin {
                        id: id.clone(),
                        session: self.id().into(),
                        agent: address.into(),
                        turn,
                        event: 0,
                        excerpt: "Edited by user".to_owned(),
                        model: "user".into(),
                    },
                    edit: MemoryEdit {
                        scope,
                        heading: None,
                        before,
                        after,
                        reference: None,
                    },
                };
                if !store.apply(&change, &version)?
                    && store.receipt(scope, &id)?.flatten().as_ref() != Some(&change)
                {
                    return Err(invalid("no change to memory"));
                }
                MemoryUpdate {
                    workspace,
                    version: Some(version),
                    id,
                    status: MemoryStatus::Saved,
                    change: Some(change),
                    detail: None,
                    turn,
                    model: "user".into(),
                }
            }
            MemoryAction::Undo { id } => {
                let mut update = find(&id, MemoryStatus::Saved)?;
                let change = update
                    .change
                    .as_ref()
                    .ok_or_else(|| invalid("missing memory change"))?;
                // A committed inverse with no Session receipt is a retry after interruption.
                store.undo(change.edit.scope, &id)?;
                update.status = MemoryStatus::Undone;
                update
            }
            MemoryAction::Accept { id } => {
                let mut update = find(&id, MemoryStatus::Suggested)?;
                let change = update
                    .change
                    .as_ref()
                    .ok_or_else(|| invalid("missing proposal"))?;
                let version = update
                    .version
                    .as_deref()
                    .ok_or_else(|| invalid("missing proposal version"))?;
                if !store.apply(change, version)?
                    && store.receipt(change.edit.scope, &id)?.flatten().as_ref() != Some(change)
                {
                    return Err(invalid("proposal already handled or present"));
                }
                update.status = MemoryStatus::Saved;
                update.detail = None;
                update
            }
            MemoryAction::Reject { id } => {
                let mut update = find(&id, MemoryStatus::Suggested)?;
                update.status = MemoryStatus::Rejected;
                update
            }
            MemoryAction::Retry { id } => {
                let mut failed = find(&id, MemoryStatus::Failed)?;
                if store.mode()? == MemoryMode::Off {
                    return Err(invalid("enable memory review before retrying"));
                }
                // A file transaction can be retried verbatim. Re-extracting the
                // Turn would let a new paraphrase resurrect an undone sibling.
                if let Some(change) = &failed.change {
                    let scope = change.edit.scope;
                    let current_version = store.read(scope)?.version;
                    let outcome = if failed.version.as_ref() == Some(&current_version) {
                        store.apply_automatic(change, &current_version)?
                    } else if store.receipt(scope, &id)?.is_some() {
                        AutomaticWrite::Unchanged
                    } else {
                        AutomaticWrite::Suggest
                    };
                    failed.detail = None;
                    failed.status = match outcome {
                        AutomaticWrite::Saved => MemoryStatus::Saved,
                        AutomaticWrite::Off => return Err(invalid("memory review is off")),
                        AutomaticWrite::Suggest => {
                            failed.detail =
                                Some("Review this change against the current notes".into());
                            failed.version = Some(current_version);
                            MemoryStatus::Suggested
                        }
                        AutomaticWrite::Unchanged => match store.receipt(scope, &id)? {
                            Some(Some(_)) => MemoryStatus::Saved,
                            Some(None) => MemoryStatus::Undone,
                            None => return Err(invalid("no change to memory")),
                        },
                    };
                    failed
                } else {
                    let mut state = self.inner.state.lock().unwrap();
                    ensure_open(&state)?;
                    self.start_learning(
                        &mut state,
                        address,
                        failed.turn,
                        snapshot.config,
                        Some(command),
                    )?;
                    return Ok(state.commands[&key].1.clone());
                }
            }
        };
        let mut state = self.inner.state.lock().unwrap();
        self.commit(
            &mut state,
            Record::MemoryUpdated {
                address: address.into(),
                command: Some(command),
                turn: update.turn,
                updates: vec![update],
                accounting: None,
            },
        )?;
        Ok(state.commands[&key].1.clone())
    }
}
