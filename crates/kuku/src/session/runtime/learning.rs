//! One isolated review per completed work item, independent of foreground delivery.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::event::{EventPayload, EventStore};
use crate::memory::learner::{self, EvidenceKind, LearnRequest, LearningResult, MemoryEvidence};
use crate::memory::store::{AutomaticWrite, MemoryStore};
use crate::memory::{
    MemoryChange, MemoryMode, MemoryOrigin, MemoryReference, MemoryScope, MemoryStatus,
    MemoryUpdate,
};

use super::memory::invalid;
use super::record::{Command, Record, State, fingerprint};
use super::{AgentConfig, InputSource, Session, UsageTotals};

const MAX_EVIDENCE: usize = 24 * 1024;
const MAX_EVENTS: usize = 2048;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct LearningUsage {
    connection: String,
    model: String,
    pub(super) totals: UsageTotals,
}

struct Review {
    address: String,
    config: AgentConfig,
    turn: u64,
    through: u64,
    mode: MemoryMode,
}

fn failed(workspace: PathBuf, turn: u64, model: String, message: String) -> MemoryUpdate {
    MemoryUpdate {
        workspace,
        version: None,
        id: format!("review-{turn}"),
        model,
        turn,
        status: MemoryStatus::Failed,
        change: None,
        detail: Some(message),
    }
}

impl Session {
    pub(super) async fn review_policy(
        &self,
        address: &str,
    ) -> Result<Option<(AgentConfig, MemoryMode)>> {
        let config = {
            let state = self.inner.state.lock().unwrap();
            let agent = state.agent(address)?;
            if !state.learn
                || !agent.accepted.iter().any(|entry| {
                    matches!(
                        entry.input.source,
                        InputSource::User
                            | InputSource::QuestionReply { .. }
                            | InputSource::Delegation { .. }
                    )
                })
            {
                return Ok(None);
            }
            agent
                .snapshot
                .active_config
                .as_ref()
                .unwrap_or(&agent.snapshot.config)
                .clone()
        };
        let store = self.memory_store(&config);
        let mode = blocking(move || store.mode())
            .await
            .unwrap_or(MemoryMode::Off);
        Ok(Some((config, mode)))
    }

    pub(super) fn start_learning(
        &self,
        state: &mut State,
        address: &str,
        turn: u64,
        config: AgentConfig,
        command: Option<Command>,
    ) -> Result<()> {
        if state.agent(address)?.reviews.contains_key(&turn) {
            return Err(invalid("memory review already in progress"));
        }
        let workspace = self.workspace_for(&config).to_owned();
        let through = self.commit(
            state,
            Record::MemoryLearning {
                address: address.into(),
                turn,
                workspace: workspace.clone(),
                command,
            },
        )?;
        let review = Review {
            address: address.into(),
            turn,
            config,
            through,
            mode: state.agent(address)?.snapshot.memory.mode,
        };
        let session = self.clone();
        let mut workers = self.inner.memory.workers.lock().unwrap();
        workers.retain(|worker| !worker.is_finished());
        workers.push(tokio::spawn(async move {
            // Keep queueing and model I/O outside both the writer and the publication lock.
            let _queue = session.inner.memory.serial.lock().await;
            let mut accounting = None;
            let result = session.review(&review, &mut accounting).await;
            let updates = result.unwrap_or_else(|error| {
                vec![failed(
                    workspace,
                    turn,
                    review.config.model.unwrap_or_default(),
                    error.to_string(),
                )]
            });
            let mut state = session.inner.state.lock().unwrap();
            if let Err(error) = session.commit(
                &mut state,
                Record::MemoryUpdated {
                    address: review.address,
                    turn,
                    command: None,
                    updates,
                    accounting,
                },
            ) {
                session.remember_journal_failure(error);
            }
        }));
        Ok(())
    }

    pub(super) fn recover_learning(&self) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        let incomplete: Vec<_> = state
            .agents
            .iter()
            .flat_map(|(address, a)| {
                a.reviews.iter().map(|(turn, workspace)| {
                    (
                        address.clone(),
                        *turn,
                        workspace.clone(),
                        a.snapshot.config.model.clone().unwrap_or_default(),
                    )
                })
            })
            .collect();
        for (address, turn, workspace, model) in incomplete {
            let store = MemoryStore::new(
                &self.inner.options.data_dir,
                &workspace,
                self.inner.options.limits.workspace_io.context_file_bytes,
            );
            let mut updates = Vec::new();
            for scope in [MemoryScope::Project, MemoryScope::Global] {
                if scope == MemoryScope::Global && address != "main" {
                    continue;
                }
                for change in store
                    .published(scope, self.id(), &address, turn)
                    .unwrap_or_default()
                {
                    updates.push(MemoryUpdate {
                        id: change.origin.id.clone(),
                        turn,
                        workspace: workspace.clone(),
                        version: None,
                        model: change.origin.model.clone(),
                        status: MemoryStatus::Saved,
                        change: Some(change),
                        detail: None,
                    });
                }
            }
            if updates.is_empty() {
                updates.push(failed(
                    workspace,
                    turn,
                    model,
                    "Review interrupted. Check saved notes before retrying.".into(),
                ));
            }
            self.commit(
                &mut state,
                Record::MemoryUpdated {
                    address,
                    turn,
                    command: None,
                    accounting: None,
                    updates,
                },
            )?;
        }
        Ok(())
    }

    async fn review(
        &self,
        review: &Review,
        accounting: &mut Option<Box<LearningUsage>>,
    ) -> Result<Vec<MemoryUpdate>> {
        let query = self.query_for_config(&review.address, review.config.clone(), String::new())?;
        let session = self.clone();
        let address = review.address.clone();
        let turn = review.turn;
        let through = review.through;
        let store = self.memory_store(&review.config);
        let (evidence, documents) = blocking(move || {
            if store.mode()? == MemoryMode::Off {
                return Ok((Vec::new(), Vec::new()));
            }
            let evidence = session.evidence(&address, turn, through)?;
            let mut docs = vec![store.read(MemoryScope::Project)?];
            if address == "main" {
                docs.push(store.read(MemoryScope::Global)?);
            }
            Ok((evidence, docs))
        })
        .await?;
        if evidence.is_empty() {
            return Ok(Vec::new());
        }
        let request_id = format!("memory:{}:{through}", review.address);
        let result = learner::learn(LearnRequest {
            query: &query,
            session_id: self.id(),
            agent: &review.address,
            turn,
            request_id: &request_id,
            evidence: &evidence,
            documents: &documents,
        })
        .await?;
        if result.dispatched {
            *accounting = Some(Box::new(LearningUsage {
                model: result.model.clone(),
                connection: result.connection.clone(),
                totals: super::usage::learning_totals(result.usage.clone(), result.cost.clone())?,
            }));
        }
        let session = self.clone();
        let address = review.address.clone();
        let store = self.memory_store(&review.config);
        let initial_mode = review.mode;
        let workspace = self.workspace_for(&review.config).to_owned();
        blocking(move || {
            let _gate = session.inner.memory.publish.lock().unwrap();
            let active_mode = store.mode()?;
            if active_mode == MemoryMode::Off {
                return Ok(Vec::new());
            }
            let auto = initial_mode == MemoryMode::Auto && active_mode == MemoryMode::Auto;
            let LearningResult { edits, model, .. } = result;
            let mut updates = Vec::new();
            let mut docs = documents;
            for candidate in edits? {
                let event = candidate.event;
                let Some(source) = evidence.iter().find(|item| item.event == event) else {
                    return Err(invalid("unrecognized memory evidence"));
                };
                let origin_kind = match source.kind {
                    EvidenceKind::User if address == "main" => "User",
                    EvidenceKind::Tool if candidate.edit.scope == MemoryScope::Project => "Tool",
                    _ => continue,
                };
                // Generated headings, punctuation and surrounding quotes are not identity.
                let identity = candidate
                    .edit
                    .after
                    .as_deref()
                    .unwrap_or(&candidate.quote)
                    .trim_end_matches(['。', '.', '!', '！']);
                let id =
                    fingerprint(&("learn", session.id(), event, candidate.edit.scope, identity))?;
                let Some(doc) = docs
                    .iter_mut()
                    .find(|doc| doc.scope == candidate.edit.scope)
                else {
                    continue;
                };
                let version = Some(doc.version.clone());
                let change = MemoryChange {
                    edit: candidate.edit,
                    origin: MemoryOrigin {
                        id: id.clone(),
                        session: session.id().into(),
                        agent: address.clone(),
                        turn,
                        event,
                        excerpt: format!(
                            "{origin_kind} · {}",
                            excerpt(&source.text, &candidate.quote)
                        ),
                        model: model.clone(),
                    },
                };
                let mut detail = candidate.reason;
                let status = if !auto || candidate.suggest_only {
                    MemoryStatus::Suggested
                } else {
                    match store.apply_automatic(&change, &doc.version) {
                        Ok(AutomaticWrite::Saved) => {
                            if let Ok(next) = store.read(change.edit.scope) {
                                *doc = next;
                            }
                            MemoryStatus::Saved
                        }
                        Ok(AutomaticWrite::Suggest) => MemoryStatus::Suggested,
                        Ok(AutomaticWrite::Off | AutomaticWrite::Unchanged) => continue,
                        Err(err) => {
                            detail = Some(err.to_string());
                            MemoryStatus::Failed
                        }
                    }
                };
                updates.push(MemoryUpdate {
                    workspace: workspace.clone(),
                    version,
                    id,
                    turn,
                    status,
                    change: Some(change),
                    model: model.clone(),
                    detail,
                });
            }
            Ok(updates)
        })
        .await
    }

    fn evidence(&self, address: &str, turn: u64, through: u64) -> Result<Vec<MemoryEvidence>> {
        let mut items = Vec::new();
        let mut bytes = 0;
        let mut after = turn.saturating_sub(1);
        // A Turn starts at the original InputsAccepted record. Never scan older history.
        for _ in 0..MAX_EVENTS / 32 {
            let page = EventStore::read_page(self.events_path(), after, 32)?;
            if page.is_empty() {
                break;
            }
            for event in page {
                if event.id >= through {
                    return Ok(items);
                }
                after = event.id;
                let (kind, text, reference) = match event.payload {
                    EventPayload::MessageUser {
                        conversation,
                        turn: t,
                        text,
                        source,
                        ..
                    } if conversation == address && t == turn => {
                        let kind = match source {
                            InputSource::User => EvidenceKind::User,
                            InputSource::QuestionReply { .. } => EvidenceKind::User,
                            InputSource::Delegation { .. } | InputSource::Agent(_) => {
                                EvidenceKind::Assistant
                            }
                            _ => continue,
                        };
                        (kind, text, None)
                    }
                    EventPayload::MessageAssistant {
                        conversation,
                        turn: t,
                        text,
                        ..
                    } if conversation == address && t == turn => {
                        (EvidenceKind::Assistant, text, None)
                    }
                    EventPayload::ToolResult {
                        conversation,
                        turn: t,
                        status,
                        summary,
                        structured: Some(fact),
                        ..
                    } if t == turn
                        && conversation.as_deref().unwrap_or("main") == address
                        && status == "ok" =>
                    {
                        let kind = fact["kind"].as_str().unwrap_or_default();
                        if !matches!(
                            kind,
                            "file_content" | "file_edit" | "file_write" | "command_result"
                        ) {
                            continue;
                        }
                        let reference = fact["path"]
                            .as_str()
                            .zip(fact["content_hash"].as_str())
                            .map(|(path, hash)| MemoryReference {
                                path: path.into(),
                                hash: hash.into(),
                            });
                        let text = match kind {
                            "file_content" => format!(
                                "{}\n{}",
                                summary,
                                fact["raw_text"].as_str().unwrap_or_default()
                            ),
                            "command_result" => {
                                // Use host-observed invocations and outcomes. Omit stdin,
                                // environment, absolute cwd and arbitrary terminal output.
                                let Some(exit) = fact["exit_code"].as_i64() else {
                                    continue;
                                };
                                let invocation = &fact["invocation"];
                                if !invocation.is_object() {
                                    continue;
                                }
                                format!("{invocation} exited {exit}")
                            }
                            _ => summary,
                        };
                        (EvidenceKind::Tool, text, reference)
                    }
                    _ => continue,
                };
                if text.trim().is_empty() || learner::sensitive(&text) {
                    continue;
                }
                if kind == EvidenceKind::User && text.len() > 8192 {
                    continue;
                }
                let text = short(
                    &text,
                    if kind == EvidenceKind::User {
                        8192
                    } else {
                        2048
                    },
                )
                .to_owned();
                bytes += text.len();
                if bytes > MAX_EVIDENCE {
                    return Ok(items);
                }
                items.push(MemoryEvidence {
                    event: event.id,
                    kind,
                    text,
                    reference,
                });
            }
        }
        Ok(items)
    }
}

// Preserve surrounding intent (a request to review quoted material, for example).
// Keep the attribution compact even when the evidence is a long tool result.
fn excerpt<'a>(text: &'a str, quote: &str) -> &'a str {
    const LIMIT: usize = 768;
    let start = text.find(quote).unwrap_or_default();
    let room = LIMIT.saturating_sub(quote.len());
    let lower = start
        .saturating_sub(room / 2)
        .min(text.len().saturating_sub(LIMIT));
    short(&text[text.ceil_char_boundary(lower)..], LIMIT)
}

fn short(text: &str, limit: usize) -> &str {
    &text[..text.floor_char_boundary(limit.min(text.len()))]
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(std::io::Error::other)?
}
