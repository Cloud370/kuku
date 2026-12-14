//! Bind a foreground edit to a trusted delivery or a native file observation.
//! Only a write request pays for this bounded, Turn-scoped lookup.

use std::collections::HashMap;
use std::path::Path;

use crate::Result;
use crate::event::{EventPayload, EventStore};
use crate::memory::{
    MemoryChange, MemoryEdit, MemoryMode, MemoryOrigin, MemoryReference, MemoryRequest,
    MemoryScope, MemoryStatus, MemoryUpdate, sensitive,
};
use crate::permission::PermissionMode;

use super::super::record::{AgentState, State, fingerprint};
use super::super::{DelegationStatus, InputSource, Session};
use super::{Decision, invalid};

const MAX_NOTE_BYTES: usize = 768;
const MAX_EVIDENCE_EVENTS: usize = 1024;
const MAX_EVIDENCE_BYTES: usize = 8 * 1024 * 1024;

impl MemoryRequest {
    fn validate(&self) -> Result<()> {
        if self.quote.is_some() == self.source.is_some() {
            return Err(invalid(
                "provide one user quote or one verified project source",
            ));
        }
        if self.text.is_none() && (self.before.is_none() || self.quote.is_none()) {
            return Err(invalid(
                "removal needs the exact old entry and a user quote",
            ));
        }
        if self.scope == MemoryScope::Global && self.quote.is_none() {
            return Err(invalid(
                "global memory needs a direct cross-project user request",
            ));
        }
        for (field, limit) in [
            (&self.text, MAX_NOTE_BYTES),
            (&self.before, MAX_NOTE_BYTES),
            (&self.heading, 128),
            (&self.quote, MAX_NOTE_BYTES),
            (&self.source, MAX_NOTE_BYTES),
        ] {
            if let Some(text) = field
                && (text.is_empty()
                    || text.len() > limit
                    || text.trim() != text
                    || text.chars().any(char::is_control)
                    || sensitive(text))
            {
                return Err(invalid(
                    "use short, trimmed, single-line memory fields without credentials",
                ));
            }
        }
        if [&self.text, &self.heading]
            .into_iter()
            .flatten()
            .any(|text| {
                ["- ", "* ", "+ ", "# ", "<!--", "```"]
                    .iter()
                    .any(|marker| text.starts_with(marker))
            })
        {
            return Err(invalid("omit Markdown list markers and heading prefixes"));
        }
        Ok(())
    }
}

struct Evidence {
    event: u64,
    turn: u64,
    agent: String,
    excerpt: String,
    reference: Option<MemoryReference>,
}

enum Source {
    Quote {
        command: String,
        excerpt: String,
        queued_at: u64,
    },
    File {
        completions: HashMap<u64, String>,
    },
}

impl Source {
    fn accepted(agent: &AgentState, turn: u64, request: &MemoryRequest) -> Result<Self> {
        let accepted = agent
            .accepted
            .iter()
            .rev()
            .filter(|entry| entry.accepted_turn == Some(turn));
        if let Some(quote) = &request.quote {
            for delivery in accepted {
                let input = &delivery.input;
                if matches!(
                    input.source,
                    InputSource::User | InputSource::QuestionReply { .. }
                ) && let Some(offset) = input.text.find(quote)
                {
                    let room = MAX_NOTE_BYTES - quote.len();
                    let start = offset
                        .saturating_sub(room / 2)
                        .min(input.text.len().saturating_sub(MAX_NOTE_BYTES));
                    let text = &input.text[input.text.ceil_char_boundary(start)..];
                    let text = &text[..text.floor_char_boundary(text.len().min(MAX_NOTE_BYTES))];
                    if sensitive(text) {
                        return Err(invalid("do not save credentials in memory"));
                    }
                    return Ok(Self::Quote {
                        command: input.command_id.clone(),
                        excerpt: format!("User · {text}"),
                        queued_at: delivery.queued_at,
                    });
                }
            }
            return Err(invalid("quote must match the current user's exact words"));
        }
        let completions = accepted
            .filter_map(|entry| match &entry.input.source {
                InputSource::Result {
                    agent,
                    status: DelegationStatus::Completed,
                    ..
                } => Some((entry.queued_at, agent.clone())),
                _ => None,
            })
            .collect();
        Ok(Self::File { completions })
    }

    fn resolve(
        self,
        events: &Path,
        turn: u64,
        workspace: &Path,
        request: &MemoryRequest,
    ) -> Result<Evidence> {
        match self {
            Self::Quote {
                command,
                excerpt,
                queued_at,
            } => {
                // Start at the input, even if the model worked through a very
                // large tool transcript before deciding to retain a preference.
                let mut source = None;
                let start = turn.max(queued_at);
                EventStore::visit_committed(events, start, |event| {
                    if let EventPayload::MessageUser {
                        turn: admitted,
                        conversation,
                        delivery: Some(delivery),
                        source: InputSource::User | InputSource::QuestionReply { .. },
                        ..
                    } = event.payload
                        && admitted == turn
                        && conversation == "main"
                        && delivery.command_id == command
                    {
                        source = Some(event.id);
                        return Ok(false);
                    }
                    Ok(event.id - start < MAX_EVIDENCE_EVENTS as u64)
                })?;
                let event = source.ok_or_else(|| {
                    invalid("the cited user message could not be verified in this Turn")
                })?;
                Ok(Evidence {
                    event,
                    turn,
                    agent: "main".into(),
                    excerpt,
                    reference: None,
                })
            }
            Self::File { completions } => file_evidence(
                events,
                turn,
                workspace,
                request.source.as_deref().expect("validated source"),
                &completions,
            ),
        }
    }
}

fn file_evidence(
    events: &Path,
    turn: u64,
    workspace: &Path,
    path: &str,
    completions: &HashMap<u64, String>,
) -> Result<Evidence> {
    let mut sources = HashMap::from([(turn, "main".to_owned())]);
    // A result can wake an idle main Agent in a later Turn. Only expand
    // the search to the exact completed Turn delivered to this request.
    let mut earliest = completions
        .keys()
        .copied()
        .min()
        .unwrap_or(turn)
        .min(turn)
        .saturating_sub(1);
    let mut candidate: Option<(String, Evidence)> = None;
    let mut found = None;
    let mut bytes = 0usize;
    let mut count = 0;
    EventStore::visit_committed_before_with_size(events, None, |event, size| {
        bytes = bytes.saturating_add(size);
        count += 1;
        if event.id <= earliest || count > MAX_EVIDENCE_EVENTS || bytes > MAX_EVIDENCE_BYTES {
            return Ok(false);
        }
        match event.payload {
            EventPayload::Unknown(value) => {
                if let Some(agent) = completions.get(&event.id)
                    && value["kind"] == "runtime.operation"
                    && value["record"]["operation"] == "turn_settled"
                    && value["record"]["address"] == *agent
                    && let Some(child_turn) = value["record"]["turn"].as_u64()
                {
                    earliest = earliest.min(child_turn);
                    sources.insert(child_turn, agent.clone());
                }
                // An adapter can return arbitrary structured fields. Bind
                // the result to its actual, SDK-reserved native dispatch.
                if let Some((id, evidence)) = &candidate
                    && value["kind"] == "runtime.tool_dispatched"
                    && value["tool_call_id"] == *id
                    && value["turn"] == evidence.turn
                    && value["agent"] == evidence.agent
                {
                    if value["tool"] == "read_file" {
                        found = candidate.take().map(|(_, evidence)| evidence);
                    } else {
                        candidate = None;
                    }
                }
            }
            EventPayload::ToolResult {
                turn: observed,
                conversation: Some(agent),
                tool_call_id,
                status,
                structured: Some(fact),
                ..
            } if candidate.is_none()
                && status == "ok"
                && sources.get(&observed) == Some(&agent)
                && fact["kind"] == "file_content" =>
            {
                if let (Some(relative), Some(canonical), Some(hash)) = (
                    fact["path"].as_str(),
                    fact["canonical_path"].as_str(),
                    fact["content_hash"].as_str(),
                ) && Path::new(relative) == Path::new(path)
                    && Path::new(canonical) == workspace.join(path)
                    && fact["raw_text"]
                        .as_str()
                        .is_some_and(|text| !text.trim().is_empty())
                {
                    candidate = Some((
                        tool_call_id,
                        Evidence {
                            event: event.id,
                            turn: observed,
                            agent,
                            excerpt: format!("read_file · {relative}"),
                            reference: Some(MemoryReference {
                                path: relative.into(),
                                hash: hash.into(),
                            }),
                        },
                    ));
                }
            }
            _ => {}
        }
        Ok(found.is_none())
    })?;
    found.ok_or_else(|| {
        invalid("source must match a recent read_file in this project. Read the file first")
    })
}

impl Session {
    fn memory_agent<'a>(
        &self,
        state: &'a State,
        address: &str,
        execution: u64,
        turn: u64,
    ) -> Result<&'a AgentState> {
        let agent = self.executing_agent(state, address, execution)?;
        if address != "main"
            || !self.inner.options.allow_memory_writes
            || agent.snapshot.assignment.is_some()
            || agent.snapshot.turn != Some(turn)
        {
            return Err(invalid(
                "Agent memory writes are unavailable for this action",
            ));
        }
        Ok(agent)
    }

    pub(super) fn memory_writer<'a>(
        &self,
        state: &'a State,
        address: &str,
        execution: u64,
        turn: u64,
    ) -> Result<&'a AgentState> {
        if self.permission_mode() == PermissionMode::ReadOnly {
            return Err(invalid("memory writes are unavailable in read-only mode"));
        }
        self.memory_agent(state, address, execution, turn)
    }

    pub(crate) async fn check_memory_write(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        request: &MemoryRequest,
    ) -> Result<MemoryMode> {
        request.validate()?;
        let workspace = {
            let state = self.inner.state.lock().unwrap();
            let agent = self.memory_agent(&state, address, execution, turn)?;
            if request.quote.is_some() {
                Source::accepted(agent, turn, request)?;
            }
            let snapshot = &agent.snapshot;
            self.workspace_for(snapshot.active_config.as_ref().unwrap_or(&snapshot.config))
                .to_owned()
        };
        let data_dir = self.inner.options.data_dir.clone();
        let mode =
            tokio::task::spawn_blocking(move || MemoryMode::for_workspace(&data_dir, &workspace))
                .await
                .map_err(std::io::Error::other)??;
        if mode == MemoryMode::Off {
            return Err(invalid("Agent memory writes are off for this project"));
        }
        Ok(mode)
    }

    pub(crate) async fn update_memory(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        tool_call_id: &str,
        request: MemoryRequest,
    ) -> Result<Option<MemoryUpdate>> {
        let session = self.clone();
        let address = address.to_owned();
        let tool_call_id = tool_call_id.to_owned();
        tokio::task::spawn_blocking(move || {
            session.update_memory_blocking(&address, execution, turn, tool_call_id, request)
        })
        .await
        .map_err(std::io::Error::other)?
    }

    fn update_memory_blocking(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        tool_call_id: String,
        request: MemoryRequest,
    ) -> Result<Option<MemoryUpdate>> {
        request.validate()?;
        let _guard = self.inner.memory.lock().unwrap();
        self.recover_memory_publication()?;
        let (source, workspace, model, versions, memory) = {
            let state = self.inner.state.lock().unwrap();
            let agent = self.memory_writer(&state, address, execution, turn)?;
            let snapshot = &agent.snapshot;
            let config = snapshot.active_config.as_ref().unwrap_or(&snapshot.config);
            let model = snapshot
                .last_model_route
                .as_ref()
                .map(|route| route.model.clone())
                .or_else(|| config.model.clone())
                .unwrap_or_default();
            (
                Source::accepted(agent, turn, &request)?,
                self.workspace_for(config).to_owned(),
                model,
                agent.memory_versions.clone(),
                snapshot.memory.clone(),
            )
        };
        if workspace.canonicalize()? != workspace {
            return Err(invalid("workspace changed since tool preparation"));
        }
        let evidence = source.resolve(self.events_path(), turn, &workspace, &request)?;
        // Reading the same file version again is not new evidence. A direct
        // instruction in another message can, however, explicitly restore a note.
        let id = if let Some(reference) = &evidence.reference {
            fingerprint(&(
                "file",
                &workspace,
                reference,
                &request.text,
                &request.before,
            ))?
        } else {
            fingerprint(&(
                "user",
                self.id(),
                &workspace,
                evidence.event,
                request.scope,
                &request.quote,
                &request.before,
            ))?
        };
        if memory.updates.iter().any(|update| {
            update.id == id
                || update.workspace == workspace
                    && update.change.origin.event == evidence.event
                    && update.change.edit.scope == request.scope
                    && update.change.edit.before == request.before
                    && update.change.edit.after == request.text
        }) {
            return Ok(None);
        }
        let version = if let Some(before) = &request.before {
            let supplied = memory.supplied.iter().any(|doc| {
                doc.scope == request.scope
                    && doc
                        .entries
                        .iter()
                        .any(|entry| !entry.stale && entry.text == *before)
            });
            let updated = memory.updates.iter().any(|item| {
                item.workspace == workspace
                    && item.status == MemoryStatus::Saved
                    && item.change.edit.scope == request.scope
                    && item.change.edit.after.as_ref() == Some(before)
            });
            if !supplied && !updated {
                return Err(invalid("before must identify an observed memory entry"));
            }
            versions
                .version(request.scope, &workspace)
                .ok_or_else(|| invalid("the memory version is unavailable"))?
                .to_owned()
        } else {
            String::new()
        };
        let store = self.memory_store(&workspace);
        let change = MemoryChange {
            origin: MemoryOrigin {
                id: id.clone(),
                session: self.id().into(),
                agent: evidence.agent,
                turn: evidence.turn,
                event: evidence.event,
                excerpt: evidence.excerpt,
                model: model.clone(),
            },
            edit: MemoryEdit {
                scope: request.scope,
                heading: request.heading,
                before: request.before,
                after: request.text,
                reference: evidence.reference,
            },
        };
        let update = MemoryUpdate {
            id,
            workspace,
            turn,
            model,
            version,
            change,
            status: MemoryStatus::Saved,
            detail: None,
        };
        drop(memory);
        self.publish_memory(
            &store,
            address,
            update,
            Decision::Agent {
                execution,
                tool_call_id,
                suggest: request.suggest,
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credentials_are_not_accepted_in_notes_or_evidence() {
        for field in ["text", "quote", "heading", "before"] {
            let mut args = json!({"quote":"Use the preferred formatter.", "text":"Use the preferred formatter."});
            args[field] = json!("token=synthetic_dummy_credential");
            let request: MemoryRequest = serde_json::from_value(args).unwrap();
            let error = request.validate().unwrap_err().to_string();
            assert!(!error.contains("synthetic_dummy_credential"));
        }
    }

    #[test]
    fn a_file_result_needs_the_matching_native_dispatch_and_workspace() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().canonicalize().unwrap();
        let events = workspace.join("events.jsonl");
        let mut writer = EventStore::open(&events).unwrap();
        writer
            .append(EventPayload::Unknown(json!({"kind":"start"})))
            .unwrap();
        for tool in ["adapter", "run_js", "read_file"] {
            writer
                .append(EventPayload::Unknown(json!({
                    "kind":"runtime.tool_dispatched", "agent":"child", "turn":1,
                    "tool":tool, "tool_call_id":"call"
                })))
                .unwrap();
            let result = writer
                .append(EventPayload::ToolResult {
                    turn: 1,
                    ts: "test".into(),
                    conversation: Some("child".into()),
                    tool_call_id: "call".into(),
                    status: "ok".into(),
                    summary: "file".into(),
                    model_content: "OK".into(),
                    truncated: false,
                    files_read: vec![],
                    files_changed: vec![],
                    commands_run: vec![],
                    structured: Some(json!({
                        "kind":"file_content","canonical_path":workspace.join("BUILD.md"),
                        "content_hash":"123", "path":"BUILD.md", "raw_text":"test"
                    })),
                })
                .unwrap();
            let completed = writer.append(EventPayload::Unknown(json!({
                "kind":"runtime.operation","record":{"operation":"turn_settled","address":"child","turn":1}
            }))).unwrap();
            let delivered = HashMap::from([(completed.id, "child".into())]);
            let read = |root: &Path, completions: &HashMap<u64, String>| {
                file_evidence(&events, completed.id + 1, root, "BUILD.md", completions)
            };
            assert!(read(&workspace, &HashMap::new()).is_err());
            assert!(read(&workspace.join("other"), &delivered).is_err());
            let evidence = read(&workspace, &delivered);
            if tool == "read_file" {
                let evidence = evidence.unwrap();
                assert_eq!(evidence.event, result.id);
                assert_eq!(evidence.agent, "child");
            } else {
                assert!(evidence.is_err());
            }
        }
    }
}
