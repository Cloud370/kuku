//! Human edits and authorized Agent writes share a single publication boundary.

mod evidence;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::memory::{
    MemoryAction, MemoryChange, MemoryDocument, MemoryEdit, MemoryMode, MemoryOrigin, MemoryScope,
    MemorySnapshot, MemoryStatus, MemoryUpdate,
    store::{MemoryStore, WriteOutcome, WritePolicy},
};
use crate::{Error, Result};

use super::record::{Command, Record, State, fingerprint};
use super::{
    AgentSnapshot, Receipt, Session, SessionOptions, ensure_open, validate_address, validate_key,
};

const RETAINED_CHANGES: usize = 32;

fn invalid(message: &str) -> Error {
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
    /// Read the latest editable Markdown documents for a human inspector.
    /// This synchronous lookup does not open a Session or replace the Agent's
    /// frozen context. It uses the default context-file budget and returns an
    /// error if a document or its provenance cannot be verified.
    pub fn read_memory_documents(
        data_dir: &Path,
        workspace: &Path,
        agent: &AgentSnapshot,
    ) -> Result<Vec<MemoryDocument>> {
        // Resolve the caller's initial path once. An Agent override is already
        // bound and must still be rejected if it now names a different directory.
        let resolved;
        let workspace = match agent.config.workspace.as_deref() {
            Some(bound) => bound,
            None => {
                resolved = workspace.canonicalize()?;
                &resolved
            }
        };
        let store = MemoryStore::new(
            data_dir,
            workspace,
            super::WorkspaceIoLimits::default().context_file_bytes,
        );
        let mut documents = vec![store.read(MemoryScope::Project)?];
        if agent.address == "main" {
            documents.push(store.read(MemoryScope::Global)?);
        } else {
            documents[0].redact_private_excerpts();
        }
        Ok(documents)
    }

    fn memory_store(&self, workspace: &Path) -> MemoryStore {
        MemoryStore::new(
            &self.inner.options.data_dir,
            workspace,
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
        let _guard = self.inner.memory.lock().unwrap();
        self.recover_memory_publication()?;
        let key = command.command_id.clone();
        let (configured_workspace, current) = {
            let mut state = self.inner.state.lock().unwrap();
            ensure_open(&state)?;
            if state.unconfirmed_memory_modes.contains(&key) {
                return Err(invalid(
                    "memory mode change unconfirmed. Check the current mode and use a new command ID",
                ));
            }
            if let Some(receipt) = state.retry(&key, &command.fingerprint)? {
                return Ok(receipt);
            }
            let snapshot = &state.agent(address)?.snapshot;
            let workspace = snapshot.config.workspace.clone();
            let memory = snapshot.memory.clone();
            state.memory_command = Some(key.clone());
            (workspace, memory)
        };
        let _reservation = Reservation(self);
        let workspace = configured_workspace
            .clone()
            .unwrap_or_else(|| self.inner.options.workspace.clone());
        if let MemoryAction::Edit {
            workspace: expected,
            ..
        }
        | MemoryAction::SetMode {
            workspace: expected,
            ..
        } = &action
            && *expected != workspace
        {
            return Err(invalid(
                "Agent workspace changed. Reopen memory before editing",
            ));
        }
        let store = self.memory_store(&workspace);
        let find = |id: &str, status| {
            let update = current.find(id, status)?;
            if update.workspace != workspace {
                return Err(invalid("memory belongs to another workspace"));
            }
            Ok(update)
        };
        let update = match action {
            MemoryAction::SetMode { mode, .. } => {
                // A later Session may change the policy before a failed command
                // is retried. The current file can never prove who published it.
                store.set_mode(mode, || {
                    let mut state = self.inner.state.lock().unwrap();
                    ensure_open(&state)?;
                    self.commit(
                        &mut state,
                        Record::MemoryModePublishing {
                            command_id: key.clone(),
                        },
                    )?;
                    Ok(())
                })?;
                let mut state = self.inner.state.lock().unwrap();
                self.commit(
                    &mut state,
                    Record::MemoryMode {
                        address: address.into(),
                        command,
                        mode,
                        workspace: configured_workspace,
                    },
                )?;
                return Ok(state.commands[&key].1.clone());
            }
            MemoryAction::Edit {
                scope,
                before,
                after,
                version,
                ..
            } => {
                if scope == MemoryScope::Global && address != "main" {
                    return Err(invalid("private notes are managed from the main Agent"));
                }
                if after.as_deref().is_some_and(crate::memory::sensitive) {
                    return Err(invalid("do not save credentials in memory"));
                }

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
                MemoryUpdate {
                    workspace,
                    version,
                    id,
                    status: MemoryStatus::Saved,
                    change,
                    detail: None,
                    turn,
                    model: "user".into(),
                }
            }
            MemoryAction::Undo { id } => {
                let mut update = find(&id, MemoryStatus::Saved)?;
                update.status = MemoryStatus::Undone;
                update
            }
            MemoryAction::Accept { id } => {
                let mut update = find(&id, MemoryStatus::Suggested)?;
                update.status = MemoryStatus::Saved;
                update.detail = None;
                update
            }
            MemoryAction::Reject { id } => {
                let mut update = find(&id, MemoryStatus::Suggested)?;
                update.status = MemoryStatus::Rejected;
                update
            }
        };
        self.publish_memory(&store, address, update, Decision::User(command))?;
        Ok(self.inner.state.lock().unwrap().commands[&key].1.clone())
    }

    // The caller owns the Session publication lock. The filesystem lock is
    // acquired outside State. No file I/O runs while holding the Session writer.
    fn publish_memory(
        &self,
        store: &MemoryStore,
        address: &str,
        mut update: MemoryUpdate,
        decision: Decision,
    ) -> Result<Option<MemoryUpdate>> {
        let (command, tool_call_id) = match &decision {
            Decision::User(command) => (Some(command.clone()), None),
            Decision::Agent { tool_call_id, .. } => (None, Some(tool_call_id.clone())),
        };
        let change = &update.change;
        let scope = change.edit.scope;
        let id = &update.id;
        let turn = update.turn;
        let mut prior = None;
        let mut begin = |before: &str, after: &str| {
            let publication = Box::new(Publication {
                address: address.to_owned(),
                command: command.clone(),
                tool_call_id: tool_call_id.clone(),
                workspace: update.workspace.clone(),
                scope,
                id: id.clone(),
                turn,
                undo: update.status == MemoryStatus::Undone,
                before: before.into(),
                after: after.into(),
            });
            let mut state = self.inner.state.lock().unwrap();
            ensure_open(&state)?;
            if let Decision::Agent { execution, .. } = decision {
                self.memory_writer(&state, address, execution, turn)?;
            }
            self.commit(&mut state, Record::MemoryPublishing { publication })?;
            prior = Some(before.to_owned());
            Ok(())
        };
        let outcome = match update.status {
            MemoryStatus::Rejected => Ok(WriteOutcome::Unchanged),
            MemoryStatus::Undone => store
                .revert(scope, id, &mut begin)
                .map(|_| WriteOutcome::Saved),
            MemoryStatus::Saved => {
                let policy = match decision {
                    Decision::Agent { suggest, .. } => WritePolicy::Agent { suggest },
                    Decision::User(_) => WritePolicy::Human,
                };
                store.publish(
                    change,
                    (!update.version.is_empty()).then_some(update.version.as_str()),
                    policy,
                    &mut begin,
                )
            }
            _ => return Err(invalid("invalid memory decision")),
        };
        match outcome {
            Ok(WriteOutcome::Saved) => {
                if update.status == MemoryStatus::Saved {
                    update.version = prior.expect("publication recorded the original version");
                }
            }
            Ok(WriteOutcome::Suggest { version, reason }) => {
                update.detail = Some(reason.into());
                update.status = MemoryStatus::Suggested;
                update.version = version;
            }
            Ok(WriteOutcome::PreviouslySaved { before, after }) => {
                // A manual retry can arrive after a file effect with no Session
                // records. Reconstruct its receipt without republishing the bytes.
                begin(&before, &after)?;
                update.version = before;
            }
            Ok(WriteOutcome::Unchanged) if update.status == MemoryStatus::Rejected => {}
            Ok(WriteOutcome::Unchanged) if command.is_none() => return Ok(None),
            Ok(WriteOutcome::Unchanged) => return Err(invalid("no change to memory")),
            Err(error) => {
                if prior.is_some()
                    && let Some(saved) = self.recover_memory_publication()?
                {
                    return Ok(Some(saved));
                }
                return Err(error);
            }
        }
        self.memory_receipt(address, command, turn, tool_call_id, Some(update.clone()))?;
        Ok(Some(update))
    }

    fn memory_receipt(
        &self,
        address: &str,
        command: Option<Command>,
        turn: u64,
        tool_call_id: Option<String>,
        update: Option<MemoryUpdate>,
    ) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        self.commit(
            &mut state,
            Record::MemoryUpdated {
                address: address.into(),
                command,
                turn,
                tool_call_id,
                updates: update.into_iter().collect(),
            },
        )?;
        Ok(())
    }

    // Resolve a crash between the two durable files. A matching file receipt
    // completes the operation. An absent receipt never authorizes another write.
    pub(super) fn recover_memory_publication(&self) -> Result<Option<MemoryUpdate>> {
        let Some(intent) = self.inner.state.lock().unwrap().memory_publication.clone() else {
            return Ok(None);
        };
        let store = self.memory_store(&intent.workspace);
        let receipt = match store.receipt(intent.scope, &intent.id) {
            // A copied journal can outlive the project. Never redirect the
            // pending write to the new workspace or claim that it succeeded.
            Err(Error::Io(error))
                if intent.scope == MemoryScope::Project
                    && error.kind() == std::io::ErrorKind::NotFound
                    && !intent.workspace.try_exists()? =>
            {
                None
            }
            result => result?,
        };
        let update = match (receipt, intent.undo) {
            (Some(Some(change)), false)
                if change.origin.id == intent.id && change.origin.session == self.id() =>
            {
                Some(MemoryUpdate {
                    id: intent.id,
                    status: MemoryStatus::Saved,
                    workspace: intent.workspace,
                    model: change.origin.model.clone(),
                    version: intent.before,
                    change,
                    detail: None,
                    turn: intent.turn,
                })
            }
            (Some(None), true) => {
                let mut update = self
                    .inner
                    .state
                    .lock()
                    .unwrap()
                    .agent(&intent.address)?
                    .snapshot
                    .memory
                    .find(&intent.id, MemoryStatus::Saved)?;
                update.status = MemoryStatus::Undone;
                Some(update)
            }
            _ => None,
        };
        let command = if update.is_some() {
            intent.command
        } else {
            None
        };
        self.memory_receipt(
            &intent.address,
            command,
            intent.turn,
            intent.tool_call_id,
            update.clone(),
        )?;
        Ok(update)
    }
}

enum Decision {
    User(Command),
    Agent {
        execution: u64,
        tool_call_id: String,
        suggest: bool,
    },
}

/// Only one publication can be in flight. Its intent contains no copy of the note.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Publication {
    address: String,
    command: Option<Command>,
    tool_call_id: Option<String>,
    workspace: PathBuf,
    scope: MemoryScope,
    id: String,
    turn: u64,
    undo: bool,
    before: String,
    after: String,
}

/// Track observed versions separately from the frozen document supplied to the model.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Versions {
    workspace: PathBuf,
    global: Option<String>,
    project: Option<String>,
}

impl Versions {
    pub(super) fn from_context(workspace: &str, documents: &[MemoryDocument]) -> Self {
        let mut versions = Self {
            workspace: workspace.into(),
            ..Default::default()
        };
        for document in documents {
            *versions.slot(document.scope) = Some(document.version.clone());
        }
        versions
    }

    fn version(&self, scope: MemoryScope, workspace: &Path) -> Option<&str> {
        match scope {
            MemoryScope::Global => self.global.as_deref(),
            MemoryScope::Project if self.workspace == workspace => self.project.as_deref(),
            MemoryScope::Project => None,
        }
    }

    fn slot(&mut self, scope: MemoryScope) -> &mut Option<String> {
        match scope {
            MemoryScope::Global => &mut self.global,
            MemoryScope::Project => &mut self.project,
        }
    }

    pub(super) fn observe(&mut self, intent: &Publication, status: MemoryStatus) {
        if matches!(status, MemoryStatus::Saved | MemoryStatus::Undone)
            && (intent.scope == MemoryScope::Global || self.workspace == intent.workspace)
        {
            // Appending to a file changed by an outside editor is safe, but
            // the append does not establish that the Agent saw those edits.
            let observed = self.slot(intent.scope);
            if observed.as_deref() == Some(&intent.before)
                || observed.is_none()
                    && intent.before == crate::tool::builtin::common::content_hash(b"")
            {
                *observed = Some(intent.after.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appending_never_ratifies_an_unobserved_hand_edit() {
        let workspace = PathBuf::from("project");
        let mut versions = Versions {
            workspace: workspace.clone(),
            project: Some("seen".into()),
            ..Default::default()
        };
        let mut intent = Publication {
            address: "main".into(),
            workspace,
            command: None,
            tool_call_id: None,
            scope: MemoryScope::Project,
            id: "change".into(),
            turn: 1,
            undo: false,
            before: "seen".into(),
            after: "own".into(),
        };
        versions.observe(&intent, MemoryStatus::Saved);
        assert_eq!(versions.project.as_deref(), Some("own"));
        intent.before = "external".into();
        intent.after = "external-with-append".into();
        versions.observe(&intent, MemoryStatus::Saved);
        assert_eq!(versions.project.as_deref(), Some("own"));
        assert_eq!(
            versions.version(MemoryScope::Project, Path::new("other")),
            None
        );
    }
}
