//! Editable notes for later work and the evidence behind individual changes.

pub(crate) mod store;

use serde::{Deserialize, Serialize};

/// Where an entry applies. Private notes are only supplied to the main Agent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Global,
    #[default]
    Project,
}

const UPDATE_PREFIX: &str = "<kuku_memory_update>\n";
const UPDATE_SUFFIX: &str = "\n</kuku_memory_update>";

pub(crate) fn correction_text(
    scope: MemoryScope,
    before: Option<&str>,
    after: Option<&str>,
) -> String {
    let update = serde_json::json!({"scope": scope, "before": before, "after": after});
    format!("{UPDATE_PREFIX}{update}{UPDATE_SUFFIX}")
}

/// The admission may omit stale or already superseded entries.
pub(crate) fn parse_correction(text: &str) -> Option<MemoryEdit> {
    serde_json::from_str(
        text.strip_prefix(UPDATE_PREFIX)?
            .strip_suffix(UPDATE_SUFFIX)?,
    )
    .ok()
}

/// Exact source of a proposed or saved change.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryOrigin {
    /// Stable across retries of the same evidence.
    pub id: String,
    pub session: String,
    pub agent: String,
    pub turn: u64,
    pub event: u64,
    pub excerpt: String,
    /// Model responsible for the proposal, or `user` for direct edits.
    pub model: String,
}

/// A verified workspace-relative file and the version observed by the Agent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryReference {
    pub path: String,
    pub hash: String,
}

/// A single local change. Text excludes the Markdown list marker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEdit {
    pub scope: MemoryScope,
    pub heading: Option<String>,
    pub before: Option<String>,
    pub after: Option<String>,
    pub reference: Option<MemoryReference>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryChange {
    pub edit: MemoryEdit,
    pub origin: MemoryOrigin,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub text: String,
    pub heading: Option<String>,
    pub origin: Option<MemoryOrigin>,
    pub reference: Option<MemoryReference>,
    pub stale: bool,
}

/// An immutable view of one Markdown document for a specific context segment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDocument {
    pub scope: MemoryScope,
    pub content: String,
    pub version: String,
    pub entries: Vec<MemoryEntry>,
}

impl MemoryDocument {
    /// Other clauses in a user's message may concern private preferences.
    pub(crate) fn redact_private_excerpts(&mut self) {
        for entry in &mut self.entries {
            if let Some(origin) = &mut entry.origin {
                origin.excerpt = String::new();
            }
        }
    }
}

/// Project policy shared across model changes. Manual edits remain available.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryMode {
    #[default]
    Auto,
    Suggest,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryStatus {
    Saved,
    Suggested,
    Rejected,
    Undone,
}

/// A decision about one entry and its file publication outcome.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryUpdate {
    /// The exact workspace which supplied this evidence.
    pub workspace: std::path::PathBuf,
    /// Document version observed before proposing the change.
    pub version: String,
    pub id: String,
    pub status: MemoryStatus,
    pub change: MemoryChange,
    pub detail: Option<String>,
    pub turn: u64,
    pub model: String,
}

impl MemoryUpdate {
    /// Undo reverses the edit. Ordinary additions stay frozen for other Agents.
    pub(crate) fn applied_text(
        &self,
        include_additions: bool,
    ) -> Option<(Option<&str>, Option<&str>)> {
        let edit = &self.change.edit;
        let (before, after) = (edit.before.as_deref(), edit.after.as_deref());
        match self.status {
            MemoryStatus::Saved if include_additions || before.is_some() => Some((before, after)),
            MemoryStatus::Undone => Some((after, before)),
            _ => None,
        }
    }
}

/// Memory admitted to this Agent's context, separate from subsequent changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub supplied: Vec<MemoryDocument>,
    /// Notes skipped because a file or its provenance could not be verified.
    pub unavailable: Vec<MemoryScope>,
    pub updates: Vec<MemoryUpdate>,
    pub mode: MemoryMode,
}

/// User commands address stable IDs or a specific version of an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryAction {
    SetMode {
        /// Effective Agent workspace observed when opening the memory controls.
        workspace: std::path::PathBuf,
        mode: MemoryMode,
    },
    Accept {
        id: String,
    },
    Reject {
        id: String,
    },
    Undo {
        id: String,
    },
    Edit {
        /// Effective Agent workspace used to read the editable document.
        workspace: std::path::PathBuf,
        scope: MemoryScope,
        before: Option<String>,
        after: Option<String>,
        version: String,
    },
}

/// Arguments for one foreground memory edit. Omitted text must never mean deletion.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemoryRequest {
    #[serde(deserialize_with = "Option::deserialize")]
    pub(crate) text: Option<String>,
    pub(crate) before: Option<String>,
    pub(crate) heading: Option<String>,
    #[serde(default)]
    pub(crate) scope: MemoryScope,
    pub(crate) quote: Option<String>,
    pub(crate) source: Option<String>,
    #[serde(default)]
    pub(crate) suggest: bool,
}

pub(crate) fn sensitive(text: &str) -> bool {
    static SECRET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)--(?:api[-_]key|access[-_]token|token|password|passwd|secret|authorization)\b|\b(?:sk-[\w-]{6,}|gh[pousr]_[\w-]+|github_pat_\w+|AKIA[0-9A-Z]{16}|bearer\s+\S+)|(?:api[ _-]?key|access[ _-]?token|token|password|passwd|secret|authorization|密码|密钥|令牌)[\x22']?\s*(?:[:=：]|is\b|是)|-----BEGIN [\w ]*PRIVATE KEY|://[^/\s]+:[^/\s]+@"
        ).expect("credential pattern")
    });
    SECRET.is_match(text)
}
