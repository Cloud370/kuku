//! Rules are committed with the messages they informed. A replay uses the
//! original text, never the files that happen to exist when a Session opens.
use std::collections::HashMap;
use std::path::{Component, Path};
use std::sync::Arc;

use super::{
    AdmittedMessage, CanonicalMessage, MessageOrigin, PromptCatalog, TurnState, admission,
};
use crate::Result;
use crate::context::replay::{attribute, escape_user_tags};
use crate::context::runtime::{
    ContextCursor, InstructionNotice, InstructionState, RECENT_SCOPES, RecentDirectory,
};
use crate::context::{FileSource, InstructionSource};
use crate::execution::InstructionDirs;
use crate::query::helpers::{InstructionError, InstructionReader};

// Depth zero belongs to the root, which is never released.
const MAX_SCOPES: usize = u64::BITS as usize;
const NESTED_BYTES: usize = 32 * 1024;

fn recent_dirs(
    dirs: &InstructionDirs,
    prior: &Arc<Vec<RecentDirectory>>,
) -> Arc<Vec<RecentDirectory>> {
    if dirs.is_empty() {
        return Arc::clone(prior);
    }
    let mut recent = dirs
        .writes
        .iter()
        .rev()
        .chain(dirs.reads.iter().rev())
        .filter(|dir| dir.as_str() != ".")
        .take(RECENT_SCOPES)
        .map(|dir| RecentDirectory {
            path: dir.clone(),
            event: dirs.sources[dir],
            released: 0,
        })
        .collect::<Vec<_>>();
    RecentDirectory::fill(&mut recent, prior);
    if recent
        .iter()
        .map(|dir| (&dir.path, dir.released))
        .eq(prior.iter().map(|dir| (&dir.path, dir.released)))
    {
        Arc::clone(prior)
    } else {
        Arc::new(recent)
    }
}

struct Scope {
    name: String,
    source: Option<u64>,
    previous: Option<Arc<InstructionNotice>>,
}

struct Scopes {
    entries: Vec<Scope>,
    written: usize,
    omitted: bool,
}

impl Scopes {
    fn include(&mut self, directory: &str, source: Option<u64>, released: u64) {
        // Only a new access needs a warning. Refreshing recent directories
        // would otherwise repeat the same warning on every subsequent Turn.
        let new_access = source.is_some();
        let mut name = String::new();
        for (depth, part) in Path::new(directory).components().enumerate() {
            if depth + 1 >= MAX_SCOPES {
                self.omitted |= new_access;
                break;
            }
            let Component::Normal(part) = part else {
                continue;
            };
            if !name.is_empty() {
                name.push('/');
            }
            name.push_str(&part.to_string_lossy());
            if released & (1 << (depth + 1)) != 0 {
                continue;
            }
            if let Some(entry) = self.entries.iter_mut().find(|entry| entry.name == name) {
                entry.source = entry.source.into_iter().chain(source).min();
            } else if self.entries.len() == MAX_SCOPES {
                self.omitted |= new_access;
                break;
            } else {
                self.entries.push(Scope {
                    name: name.clone(),
                    source,
                    previous: None,
                });
            }
        }
    }

    fn select<'a>(
        dirs: InstructionDirs,
        recent: &[RecentDirectory],
        notices: impl Iterator<Item = &'a Arc<InstructionNotice>>,
    ) -> Self {
        let mut scopes = Self {
            entries: vec![Scope {
                name: ".".into(),
                source: dirs.sources.values().min().copied(),
                previous: None,
            }],
            written: 0,
            omitted: dirs.omitted,
        };
        for dir in &dirs.writes {
            scopes.include(dir, dirs.sources.get(dir).copied(), 0);
        }
        if !dirs.writes.is_empty() {
            scopes.written = scopes.entries.len();
        }
        for dir in &dirs.reads {
            scopes.include(dir, dirs.sources.get(dir).copied(), 0);
        }
        for dir in recent {
            scopes.include(&dir.path, None, dir.released);
        }

        // Keep at most one comparison per probe, regardless of Session age.
        let mut missing: HashMap<_, _> = scopes
            .entries
            .iter_mut()
            .map(|entry| (entry.name.as_str(), &mut entry.previous))
            .collect();
        for notice in notices {
            if let Some(previous) = missing.remove(notice.scope.as_str()) {
                *previous = Some(Arc::clone(notice));
                if missing.is_empty() {
                    break;
                }
            }
        }
        scopes
    }
}

struct Update {
    notice: InstructionNotice,
    files: Vec<InstructionSource>,
    written: bool,
    source: Option<u64>,
    was_omitted: bool,
}

impl Update {
    fn text(&self, catalog: &PromptCatalog) -> Result<String> {
        let files = self
            .files
            .iter()
            .map(|file| {
                let name = Path::new(&file.path).file_name().and_then(|n| n.to_str());
                minijinja::context! { name => name, content => escape_user_tags(&file.content) }
            })
            .collect::<Vec<_>>();
        catalog.render("runtime/project-instructions.md", minijinja::context! {
            scope => attribute(&self.notice.scope), state => minijinja::value::Serde(&self.notice.state),
            files => files, written => self.written,
        })
    }

    fn render(
        mut self,
        catalog: &PromptCatalog,
        turn: u64,
        fallback: u64,
    ) -> Result<Option<AdmittedMessage>> {
        let mut text = self.text(catalog)?;
        // JSON escaping can make a valid UTF-8 file too large for one journal
        // record. The common case fits even with the worst-case escape factor.
        let limit = super::commit::BLOCK_BUDGET;
        if text.len() > limit / 8
            && self.notice.state == InstructionState::Active
            && serde_json::to_vec(&text)?.len() + serde_json::to_vec(&self.notice)?.len() + 128
                > limit
        {
            if self.was_omitted {
                return Ok(None);
            }
            self.notice.state = InstructionState::Omitted;
            self.notice.sources.clear();
            self.files.clear();
            text = self.text(catalog)?;
        }
        Ok(Some(AdmittedMessage {
            turn,
            admitted_at: self.source.unwrap_or(fallback),
            origin: MessageOrigin::ProjectInstructions,
            message: CanonicalMessage::user_text(text),
            instructions: Some(Arc::new(self.notice)),
        }))
    }
}

fn changes(reader: &InstructionReader, limit: usize, scopes: Scopes) -> Vec<Update> {
    let mut remaining = NESTED_BYTES;
    let mut updates = Vec::new();
    for (index, scope) in scopes.entries.into_iter().enumerate() {
        let old = scope.previous.as_deref();
        let root = scope.name == ".";
        let read = reader.read(
            &scope.name,
            if root { limit } else { limit.min(NESTED_BYTES) },
        );
        let (state, mut files) = match read {
            Ok(files) if !files.is_empty() => (InstructionState::Active, files),
            Ok(_) if old.is_none() => continue,
            Ok(_) => (InstructionState::Removed, Vec::new()),
            Err(InstructionError::Unavailable) => (InstructionState::Unavailable, Vec::new()),
            Err(InstructionError::TooLarge) => (InstructionState::Omitted, Vec::new()),
        };
        let mut notice = InstructionNotice {
            scope: scope.name,
            state,
            sources: files
                .iter()
                .map(|file| FileSource {
                    path: file.path.clone(),
                    hash: file.hash.clone(),
                })
                .collect(),
        };
        if old == Some(&notice) {
            continue;
        }
        // Reading unchanged files must not spend the space for new rules.
        let bytes = files.iter().map(|file| file.content.len()).sum::<usize>();
        let available = if root {
            super::commit::BLOCK_BUDGET
        } else {
            remaining
        };
        if bytes > available {
            notice.state = InstructionState::Omitted;
            notice.sources.clear();
            files.clear();
            if old == Some(&notice) {
                continue;
            }
        } else if !root {
            remaining -= bytes;
        }
        updates.push(Update {
            notice,
            files,
            written: index < scopes.written,
            source: scope.source,
            was_omitted: old.is_some_and(|prior| prior.state == InstructionState::Omitted),
        });
    }
    if scopes.omitted {
        updates.push(Update {
            notice: InstructionNotice {
                scope: String::new(),
                state: InstructionState::Omitted,
                sources: Vec::new(),
            },
            files: Vec::new(),
            written: false,
            source: None,
            was_omitted: false,
        });
    }
    updates
}

pub(super) async fn append(
    pending: &mut TurnState,
    cursor: &ContextCursor,
    catalog: &PromptCatalog,
    messages: &mut Vec<AdmittedMessage>,
    frozen_head: usize,
    workspace_changed: bool,
    force_refresh: bool,
) -> Result<Arc<Vec<RecentDirectory>>> {
    let mut dirs = cursor.instruction_dirs(&pending.workspace);
    let jobs: Vec<_> = cursor
        .delivered_jobs()
        .map(|(at, id)| (at, id.to_owned()))
        .collect();
    if !jobs.is_empty() {
        let session = pending.session.clone();
        let owner = pending.conversation.as_str().to_owned();
        let workspace = pending.workspace.clone();
        dirs = tokio::task::spawn_blocking(move || -> Result<_> {
            session.include_delivered_scripts(&owner, &jobs, &workspace, &mut dirs)?;
            Ok(dirs)
        })
        .await
        .map_err(std::io::Error::other)??;
    }

    let refresh = force_refresh
        || cursor
            .admitted
            .last()
            .is_none_or(|entry| entry.turn != pending.turn);
    let prior = if workspace_changed {
        Arc::default()
    } else {
        Arc::clone(&cursor.recent_dirs)
    };
    if !refresh && dirs.is_empty() {
        return Ok(prior);
    }
    let recent = recent_dirs(&dirs, &prior);
    let check: &[_] = if refresh { &prior } else { &[] };
    let scopes = if frozen_head == 0 {
        // A route change can remove instructions with their original Turns.
        Scopes::select(
            dirs,
            check,
            messages
                .iter()
                .rev()
                .filter_map(|entry| entry.instructions.as_ref()),
        )
    } else {
        Scopes::select(dirs, check, cursor.instruction_history())
    };
    let reader = InstructionReader::new(pending);
    let limit = pending
        .session
        .inner
        .options
        .limits
        .workspace_io
        .context_file_bytes;
    let updates = tokio::task::spawn_blocking(move || changes(&reader, limit, scopes))
        .await
        .map_err(std::io::Error::other)?;
    if updates.is_empty() {
        return Ok(recent);
    }

    // Keep tool pairs intact and channel notices next to their input.
    let start = messages[frozen_head..]
        .iter()
        .rposition(|entry| {
            matches!(
                entry.origin,
                MessageOrigin::Response
                    | MessageOrigin::ToolResults
                    | MessageOrigin::ProjectInstructions
            )
        })
        .map_or(frozen_head, |index| frozen_head + index + 1);
    let index = messages
        .iter()
        .enumerate()
        .skip(start)
        .find(|(_, entry)| entry.turn == pending.turn && entry.origin.is_input())
        .map_or(messages.len(), |(index, _)| {
            admission::before_input(messages, index).max(start)
        });
    let fallback = messages
        .get(index)
        .or_else(|| messages.last())
        .map_or(cursor.after, |m| m.admitted_at);
    let notices = updates
        .into_iter()
        .filter_map(|update| update.render(catalog, pending.turn, fallback).transpose())
        .collect::<Result<Vec<_>>>()?;
    messages.splice(index..index, notices);
    Ok(recent)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refreshing_recent_paths_does_not_repeat_probe_limit_warnings() {
        for paths in [
            vec!["deep/".repeat(MAX_SCOPES)],
            vec!["a/".repeat(MAX_SCOPES / 2), "b/".repeat(MAX_SCOPES / 2)],
        ] {
            let mut dirs = InstructionDirs::default();
            for path in paths {
                dirs.add_at(&path, false, 1);
            }
            let recent = recent_dirs(&dirs, &Arc::default());
            let active = Scopes::select(dirs, &[], std::iter::empty());
            assert!(active.omitted);
            assert_eq!(active.entries.len(), MAX_SCOPES);

            let refresh = Scopes::select(InstructionDirs::default(), &recent, std::iter::empty());
            assert!(!refresh.omitted);
            assert_eq!(refresh.entries.len(), MAX_SCOPES);
        }
    }
}
