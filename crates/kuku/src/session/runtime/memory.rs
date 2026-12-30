//! Human edits and authorized Agent writes share a single publication boundary.

mod evidence;

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::memory::{
    MemoryAction, MemoryChange, MemoryDocument, MemoryEdit, MemoryMode, MemoryOrigin, MemoryScope,
    MemorySnapshot, MemoryStatus, MemoryUpdate,
    store::{MemoryStore, WriteOutcome, WritePolicy},
};
use crate::tool::builtin::common::content_hash;
use crate::{Error, Result};

use super::record::{Command, Record, State, fingerprint};
use super::{
    AgentConfig, AgentSnapshot, Receipt, Session, SessionOptions, ensure_open, validate_address,
    validate_key,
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

// Display policy only. A write always verifies the current file under its lock.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Modes {
    session: PathBuf,
    projects: HashMap<PathBuf, MemoryMode>,
}

impl Modes {
    pub(super) fn for_agent(&self, config: &AgentConfig) -> MemoryMode {
        let path = config.workspace.as_deref().unwrap_or(&self.session);
        self.projects.get(path).copied().unwrap_or_default()
    }
}

fn read_mode(options: &SessionOptions, workspace: &Path) -> MemoryMode {
    MemoryMode::for_workspace(&options.data_dir, workspace).unwrap_or(MemoryMode::Off)
}

impl State {
    pub(super) fn read_memory_modes(&mut self, options: &SessionOptions) {
        let modes = &mut self.memory_modes;
        modes.session.clone_from(&options.workspace);
        modes.projects.clear();
        for agent in self.agents.values_mut() {
            let snapshot = &mut agent.snapshot;
            let path = snapshot.config.workspace.as_ref().unwrap_or(&modes.session);
            let mode = modes
                .projects
                .entry(path.clone())
                .or_insert_with(|| read_mode(options, path));
            Arc::make_mut(&mut snapshot.memory).mode = *mode;
        }
    }

    pub(super) fn set_memory_mode(
        &mut self,
        workspace: PathBuf,
        session_default: bool,
        mode: MemoryMode,
    ) {
        let modes = &mut self.memory_modes;
        if session_default {
            modes.session.clone_from(&workspace);
        }
        for agent in self.agents.values_mut() {
            let snapshot = &mut agent.snapshot;
            if snapshot.config.workspace.as_ref().unwrap_or(&modes.session) == &workspace {
                Arc::make_mut(&mut snapshot.memory).mode = mode;
            }
        }
        modes.projects.insert(workspace, mode);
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
    /// Read a previously unbound project's mode before taking the writer.
    /// Ordinary deliveries and known workspaces need only the usual state lock.
    pub(super) fn state_for_config(&self, config: Option<&AgentConfig>) -> MutexGuard<'_, State> {
        let state = self.inner.state.lock().unwrap();
        let Some(config) = config else {
            return state;
        };
        let path = self.workspace_for(config);
        let bound = |state: &State, path: &Path| {
            state
                .agents
                .values()
                .any(|agent| self.workspace_for(&agent.snapshot.config) == path)
        };
        if state.closing || state.closed || bound(&state, path) {
            return state;
        }
        drop(state);
        // Let command replay and normal config validation handle missing paths.
        let Ok(canonical) = path.canonicalize() else {
            return self.inner.state.lock().unwrap();
        };
        if canonical != path {
            let state = self.inner.state.lock().unwrap();
            if bound(&state, &canonical) {
                return state;
            }
        }
        let mode = read_mode(&self.inner.options, &canonical);
        let mut state = self.inner.state.lock().unwrap();
        // Only the incoming project and current bindings belong in the live
        // cache. A concurrent binding or mode change wins over the disk read.
        let State {
            agents,
            memory_modes,
            ..
        } = &mut *state;
        memory_modes.projects.clear();
        memory_modes.projects.insert(canonical, mode);
        for agent in agents.values() {
            let path = self.workspace_for(&agent.snapshot.config);
            memory_modes
                .projects
                .insert(path.to_owned(), agent.snapshot.memory.mode);
        }
        state
    }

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
        let workspace =
            configured_workspace.unwrap_or_else(|| self.inner.options.workspace.clone());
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
                        session_default: workspace == self.inner.options.workspace,
                        workspace,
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
    global: Observation,
    project: Observation,
    pending: VecDeque<Correction>,
    pending_bytes: usize,
    #[serde(skip)]
    last_admission: Option<(u64, u64, u64)>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Observation {
    version: Option<String>,
    // Locally supplied or confirmed entries still in the bounded document.
    changes: BTreeSet<String>,
}

/// Bind a committed document transition to the entries it removes and adds.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Correction {
    event: u64,
    scope: MemoryScope,
    before: String,
    after: String,
    // A local write waiting for an earlier correction needs no second notice.
    local: bool,
    removed: Option<String>,
    entry: Option<String>,
    #[serde(skip)]
    admission: Option<Admission>,
}

#[derive(Clone, Copy, Debug)]
struct Admission {
    position: (u64, u64, u64),
    withheld: bool,
}

impl Correction {
    fn digest_bytes(&self) -> usize {
        self.before.len()
            + self.after.len()
            + self.removed.as_ref().map_or(0, String::len)
            + self.entry.as_ref().map_or(0, String::len)
    }
}

impl Versions {
    pub(super) fn supply(&mut self, workspace: &str, documents: &[MemoryDocument]) {
        // An edit can commit after the new prelude was read, before the
        // request that confirms it. Keep changes beyond that request's head.
        if self.workspace != Path::new(workspace) {
            self.pending
                .retain(|change| change.scope == MemoryScope::Global);
            self.pending_bytes = self.pending.iter().map(Correction::digest_bytes).sum();
        }
        self.workspace = workspace.into();
        self.global = Observation::default();
        self.project = Observation::default();
        for document in documents {
            self.slot(document.scope).version = Some(document.version.clone());
        }
    }

    fn observed(&self, scope: MemoryScope, workspace: &Path) -> Option<&Observation> {
        match scope {
            MemoryScope::Global => Some(&self.global),
            MemoryScope::Project if self.workspace == workspace => Some(&self.project),
            MemoryScope::Project => None,
        }
    }

    fn slot(&mut self, scope: MemoryScope) -> &mut Observation {
        match scope {
            MemoryScope::Global => &mut self.global,
            MemoryScope::Project => &mut self.project,
        }
    }

    fn queue(&mut self, change: Correction) {
        // Outstanding proofs have a separate budget from the activity list.
        // Use the maximum replay budget, independent of which host reopens
        // the journal. Never evict a predecessor needed by a smaller batch.
        let bytes = change.digest_bytes();
        if self.pending_bytes + bytes > super::RuntimeLimits::default().context_replay_bytes() {
            return;
        }
        self.pending_bytes += bytes;
        self.pending.push_back(change);
    }

    pub(super) fn published(&mut self, event: u64, intent: &Publication, update: &MemoryUpdate) {
        if intent.scope == MemoryScope::Project && self.workspace != intent.workspace {
            return;
        }
        // The Agent supplied its own edit (including an accepted proposal).
        // Manual edits have no Turn, even if addressed to the active Agent.
        let local =
            intent.address == "main" && update.turn != 0 && update.status == MemoryStatus::Saved;
        let Some((before, after)) = update.applied_text(local) else {
            return;
        };
        let change = Correction {
            event,
            scope: intent.scope,
            before: intent.before.clone(),
            after: intent.after.clone(),
            local,
            removed: before.map(|text| content_hash(text.as_bytes())),
            entry: after.map(|text| content_hash(text.as_bytes())),
            admission: None,
        };
        // A local receipt can precede the request confirming its predecessor.
        // Keep that transition only when the pending chain can connect it.
        if local
            && (self.slot(intent.scope).advance(&change)
                || self
                    .pending
                    .iter()
                    .rev()
                    .find(|prior| prior.scope == intent.scope)
                    .is_none_or(|prior| prior.after != intent.before))
        {
            return;
        }
        self.queue(change);
    }

    pub(super) fn admit_correction(&mut self, value: &Value) {
        if self.pending.is_empty() {
            return;
        }
        let (Some(segment), Some(source), Some(ordinal)) = (
            value["segment"].as_u64(),
            value["source_head"].as_u64(),
            value["ordinal"].as_u64(),
        ) else {
            return;
        };
        // Only a retry can replace earlier ordinals. Ordinary admissions look
        // up their publication directly, even in a long series of corrections.
        let position = (segment, source, ordinal);
        let replaced = |(id, batch, at)| id != segment || batch != source || at >= ordinal;
        if self.last_admission.replace(position).is_some_and(replaced) {
            for change in &mut self.pending {
                if change.admission.is_some_and(|seen| replaced(seen.position)) {
                    change.admission = None;
                }
            }
        }
        // Match only what the trusted admission actually showed. The writer
        // cannot predict which entries will still be visible at request time.
        if value["origin"] == "memory"
            && let Some(event) = value["admitted_at"].as_u64()
            && event <= source
            && let Ok(index) = self
                .pending
                .binary_search_by_key(&event, |change| change.event)
            && let Some(text) = value["message"]["blocks"][0]["Text"].as_str()
            && let Some(notice) = crate::memory::parse_correction(text)
        {
            let change = &mut self.pending[index];
            if !change.local
                && notice.scope == change.scope
                && (notice.before.is_some() || notice.after.is_some())
                && notice
                    .before
                    .is_none_or(|text| Some(content_hash(text.as_bytes())) == change.removed)
                && notice
                    .after
                    .as_ref()
                    .is_none_or(|text| Some(content_hash(text.as_bytes())) == change.entry)
            {
                change.admission = Some(Admission {
                    position,
                    withheld: change.entry.is_some() && notice.after.is_none(),
                });
            }
        }
    }

    pub(super) fn confirm_corrections(&mut self, value: &Value) {
        let Some(source) = value["source_head"].as_u64() else {
            return;
        };
        let mut project = None;
        let mut global = None;
        while self
            .pending
            .front()
            .is_some_and(|change| change.event <= source)
        {
            let mut change = self.pending.pop_front().unwrap();
            self.pending_bytes -= change.digest_bytes();
            let draft = match change.scope {
                MemoryScope::Project => &mut project,
                MemoryScope::Global => &mut global,
            };
            let seen = change.admission.filter(|seen| {
                let (segment, batch, ordinal) = seen.position;
                value["segment"] == segment
                    && source == batch
                    && value["context_head"]
                        .as_u64()
                        .is_some_and(|head| ordinal < head)
            });
            if !change.local && seen.is_none() {
                *draft = None;
                continue;
            }
            let observed = self.slot(change.scope);
            let withheld = seen
                .filter(|seen| seen.withheld)
                .and_then(|_| change.entry.take());
            if withheld.is_none() && draft.is_none() {
                observed.advance(&change);
                continue;
            }
            // An undo followed by a correction can show B → null, A → C.
            // Publish the net change only if this request's continuous chain
            // removes every hidden entry, even with other edits in between.
            let (candidate, hidden) =
                draft.get_or_insert_with(|| (observed.clone(), BTreeSet::new()));
            if !candidate.advance(&change) {
                *draft = None;
                continue;
            }
            if let Some(removed) = change.removed {
                hidden.remove(&removed);
            }
            if let Some(entry) = withheld {
                hidden.insert(entry);
            }
            if hidden.is_empty() {
                *observed = std::mem::take(candidate);
                *draft = None;
            }
        }
        if self.pending.is_empty() {
            self.last_admission = None;
        }
    }
}

impl Observation {
    fn changed_entry(&self, text: &str) -> bool {
        !self.changes.is_empty() && self.changes.contains(&content_hash(text.as_bytes()))
    }

    fn advance(&mut self, change: &Correction) -> bool {
        // An append or correction never establishes that the Agent saw
        // intervening changes by an outside editor.
        if self.version.as_ref() == Some(&change.before)
            || self.version.is_none() && change.before == content_hash(b"")
        {
            self.version = Some(change.after.clone());
            if let Some(removed) = &change.removed {
                self.changes.remove(removed);
            }
            if let Some(entry) = &change.entry {
                self.changes.insert(entry.clone());
            }
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_confirmed_notice_can_advance_a_correction() {
        let scope = MemoryScope::Project;
        let workspace = Path::new("project");
        let text = crate::memory::correction_text(scope, Some("prior"), Some("restored"));
        let mut candidate = Versions {
            workspace: workspace.into(),
            ..Default::default()
        };
        candidate.project.version = Some("first".into());
        candidate.project.changes.insert(content_hash(b"prior"));
        candidate.queue(Correction {
            event: 7,
            scope,
            before: "first".into(),
            after: "second".into(),
            local: false,
            removed: Some(content_hash(b"prior")),
            entry: Some(content_hash(b"restored")),
            admission: None,
        });
        candidate.queue(Correction {
            event: 8,
            scope,
            before: "second".into(),
            after: "with-append".into(),
            local: true,
            removed: None,
            entry: Some(content_hash(b"appended")),
            admission: None,
        });
        let notice = serde_json::json!({
            "segment": 2, "source_head": 9, "ordinal": 4, "origin":"memory",
            "admitted_at":7, "message":{"blocks":[{"Text": text}]}
        });
        let confirmed = serde_json::json!({"segment":2, "source_head":9, "context_head":5});
        for scenario in [
            "accepted",
            "hidden_before",
            "replaced",
            "hidden",
            "wrong_scope",
            "wrong_entry",
            "wrong_event",
            "other_segment",
            "other_batch",
            "cut",
        ] {
            let mut versions = candidate.clone();
            let mut step = confirmed.clone();
            let mut admission = notice.clone();
            match scenario {
                "replaced" => {
                    versions.admit_correction(&notice);
                    admission["origin"] = "input".into();
                }
                "hidden" => {
                    admission["message"]["blocks"][0]["Text"] =
                        crate::memory::correction_text(scope, Some("prior"), None).into()
                }
                "hidden_before" => {
                    admission["message"]["blocks"][0]["Text"] =
                        crate::memory::correction_text(scope, None, Some("restored")).into()
                }
                "wrong_scope" => {
                    admission["message"]["blocks"][0]["Text"] = crate::memory::correction_text(
                        MemoryScope::Global,
                        Some("prior"),
                        Some("restored"),
                    )
                    .into()
                }
                "wrong_entry" => {
                    admission["message"]["blocks"][0]["Text"] =
                        crate::memory::correction_text(scope, Some("prior"), Some("other")).into()
                }
                "wrong_event" => admission["admitted_at"] = 6.into(),
                "other_segment" => step["segment"] = 3.into(),
                "other_batch" => step["source_head"] = 10.into(),
                "cut" => step["context_head"] = 4.into(),
                _ => {}
            }
            versions.admit_correction(&admission);
            assert_eq!(versions.project.version.as_deref(), Some("first"));
            versions.confirm_corrections(&step);
            let accepted = matches!(scenario, "accepted" | "hidden_before");
            assert_eq!(
                versions.project.changed_entry("restored"),
                accepted,
                "{scenario}"
            );
            assert_eq!(
                versions.project.changed_entry("appended"),
                accepted,
                "{scenario}"
            );
            assert_eq!(
                versions.project.changed_entry("prior"),
                !accepted,
                "{scenario}"
            );
            assert_eq!(versions.pending_bytes, 0);
            assert_eq!(
                versions.project.version.as_deref(),
                Some(if accepted { "with-append" } else { "first" }),
                "{scenario}"
            );
        }
        // A request built before the append can confirm the correction
        // without consuming the later write.
        let mut early = notice;
        early["source_head"] = 7.into();
        candidate.admit_correction(&early);
        candidate.confirm_corrections(
            &serde_json::json!({"segment":2, "source_head":7, "context_head":5}),
        );
        assert_eq!(candidate.project.version.as_deref(), Some("second"));
        assert_eq!(candidate.pending.len(), 1);
        candidate.confirm_corrections(&confirmed);
        assert_eq!(candidate.project.version.as_deref(), Some("with-append"));
        assert_eq!(candidate.pending_bytes, 0);
    }

    #[test]
    fn appending_never_ratifies_an_unobserved_hand_edit() {
        let mut versions = Versions {
            workspace: PathBuf::from("project"),
            ..Default::default()
        };
        versions.project.version = Some("seen".into());
        let mut append = Correction {
            event: 1,
            scope: MemoryScope::Project,
            before: "seen".into(),
            after: "own".into(),
            local: true,
            removed: None,
            entry: Some(content_hash(b"own")),
            admission: None,
        };
        assert!(versions.project.advance(&append));
        assert_eq!(versions.project.version.as_deref(), Some("own"));
        append.before = "external".into();
        append.after = "external-with-append".into();
        assert!(!versions.project.advance(&append));
        assert_eq!(versions.project.version.as_deref(), Some("own"));
        assert!(
            versions
                .observed(MemoryScope::Project, Path::new("other"))
                .is_none()
        );
    }
}
