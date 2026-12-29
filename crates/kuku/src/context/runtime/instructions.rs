use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ContextCursor, evidence};
use crate::InputSource;
use crate::event::{EventPayload, StoredEvent};
use crate::execution::InstructionDirs;

pub(crate) const RECENT_SCOPES: usize = 4;

/// The originating access, not the Step that happened to deliver it, decides
/// whether a directory survives an input rewind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecentDirectory {
    pub(crate) path: String,
    pub(crate) event: u64,
    // One bit per ancestor within the 64-scope probe limit. Compaction
    // can retire a parent while retaining its more specific child.
    pub(crate) released: u64,
}

impl RecentDirectory {
    pub(crate) fn set_released(&mut self, scope: &str, released: bool) {
        let scope = Path::new(scope);
        if !Path::new(&self.path).starts_with(scope) {
            return;
        }
        if let Some(bit) = 1_u64.checked_shl(scope.components().count() as u32) {
            if released {
                self.released |= bit;
            } else {
                self.released &= !bit;
            }
        }
    }

    pub(crate) fn fill(recent: &mut Vec<Self>, prior: &[Self]) {
        for old in prior {
            if recent.len() == RECENT_SCOPES {
                break;
            }
            if !recent.iter().any(|entry| entry.path == old.path) {
                recent.push(old.clone());
            }
        }
    }
}

/// Keep access evidence on the source event until the same watermark consumes
/// both. Neither replay nor the minimum receipt may expose these private paths.
#[derive(Debug)]
pub(super) struct TailSource {
    pub(super) event: StoredEvent,
    access: Option<Box<Access>>,
}

#[derive(Debug)]
enum Access {
    File {
        tool: &'static str,
        path: String,
    },
    Script {
        tool: &'static str,
        dirs: InstructionDirs,
    },
}

impl TailSource {
    pub(super) fn new(mut event: StoredEvent) -> Self {
        let mut access = None;
        if let EventPayload::ToolResult {
            status, structured, ..
        } = &mut event.payload
            && let Some(mut facts) = structured.take()
        {
            access = Access::take(status, &mut facts).map(Box::new);
            *structured = evidence::project_result(facts);
        }
        Self { event, access }
    }

    pub(super) fn access_bytes(&self) -> usize {
        let Some(access) = self.access.as_deref() else {
            return 0;
        };
        size_of::<Access>()
            + match access {
                Access::File { path, .. } => path.len(),
                Access::Script { dirs, .. } => {
                    dirs.workspace_hash.len()
                        + dirs
                            .writes
                            .iter()
                            .chain(&dirs.reads)
                            .map(|path| size_of::<String>() + path.len())
                            .sum::<usize>()
                }
            }
    }
}

impl Access {
    fn script(tool: &'static str, facts: &mut Value) -> Option<Self> {
        let dirs = InstructionDirs::deserialize(facts.get_mut("instruction_dirs")?.take()).ok()?;
        (!dirs.is_empty()).then_some(Self::Script { tool, dirs })
    }

    fn take(status: &str, facts: &mut Value) -> Option<Self> {
        let kind = facts["kind"].as_str()?;
        // The host can confirm individual actions even if the script later
        // failed or was cancelled. Never inspect its return value or console.
        if kind == "workspace_script_result" && matches!(status, "ok" | "error" | "cancelled") {
            return Self::script("run_js", facts);
        }
        if status != "ok" || facts["outcome_unknown"] == true {
            return None;
        }
        let tool = match kind {
            // A terminal control result consumes its Job's automatic delivery.
            "job_wait_result" | "job_cancel_result" if facts["tool"] == "run_js" => {
                let control = if kind == "job_wait_result" {
                    "wait_job"
                } else {
                    "cancel_job"
                };
                return Self::script(control, facts.get_mut("result")?.get_mut("structured")?);
            }
            "file_content" | "file_tail" if facts["read_by"] == "model" => "read_file",
            "image_view" if crate::execution::ModelImage::from_tool_result(facts).is_some() => {
                "view_image"
            }
            "file_write" if facts["commit_state"] == "committed" => "write_file",
            "file_edit" if facts["commit_state"] == "committed" => "edit_file",
            "file_remove" if facts["commit_state"] == "committed" => "remove_file",
            _ => return None,
        };
        // An external file's display path can be relative to a different root.
        let Value::String(path) = facts.get_mut("canonical_path")?.take() else {
            return None;
        };
        Some(Self::File { tool, path })
    }

    fn record(&self, name: &str, workspace: &Path, dirs: &mut InstructionDirs, event: u64) {
        match self {
            Self::File { tool, path } if *tool == name => {
                if let Some(directory) =
                    InstructionDirs::file_directory(workspace, Some(path), None)
                {
                    dirs.add_at(
                        &directory,
                        !matches!(name, "read_file" | "view_image"),
                        event,
                    );
                }
            }
            Self::Script { tool, dirs: script } if *tool == name => {
                dirs.merge_script(script, workspace, event);
            }
            _ => {}
        }
    }
}

impl ContextCursor {
    /// A Job's completion alone does not establish delivery to this Agent.
    pub(crate) fn delivered_jobs(&self) -> impl Iterator<Item = (u64, &str)> {
        self.tail
            .iter()
            .filter_map(|source| match &source.event.payload {
                EventPayload::MessageUser {
                    source: InputSource::Job(id),
                    ..
                } => Some((source.event.id, id.as_str())),
                _ => None,
            })
    }

    /// Pair only the unconsumed results, in proposal order even when tools
    /// finish concurrently. Each request starts a new sequence of indices.
    pub(crate) fn instruction_dirs(&self, workspace: &Path) -> InstructionDirs {
        let mut dirs = InstructionDirs::default();
        let mut calls = HashMap::new();
        let mut observed = Vec::new();
        let mut request = None;
        let mut batch = 0;
        for source in &self.tail {
            match &source.event.payload {
                EventPayload::MessageUser {
                    source: InputSource::User,
                    images,
                    ..
                } => {
                    for image in images {
                        if let Some(directory) = image.source_dir_in(workspace) {
                            dirs.add_at(directory, false, source.event.id);
                        }
                    }
                }
                EventPayload::ToolCall {
                    turn,
                    request_id,
                    index,
                    tool_call_id,
                    tool,
                    args,
                    ..
                } => {
                    if request != Some((turn, request_id)) {
                        request = Some((turn, request_id));
                        batch = source.event.id;
                    }
                    let (name, _) = crate::tool::registry::action(tool, args);
                    calls.insert((turn, tool_call_id), ((batch, *index), name));
                }
                EventPayload::ToolResult {
                    turn, tool_call_id, ..
                } => {
                    if let Some((order, name)) = calls.remove(&(turn, tool_call_id))
                        && let Some(access) = source.access.as_deref()
                    {
                        observed.push((order, name, access, source.event.id));
                    }
                }
                _ => {}
            }
        }
        observed.sort_unstable_by_key(|&(order, ..)| order);
        for (_, name, access, event) in observed {
            access.record(name, workspace, &mut dirs, event);
        }
        dirs
    }
}
