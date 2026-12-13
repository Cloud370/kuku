//! Editable notes for later work and the evidence behind individual changes.

pub(crate) mod learner;
pub(crate) mod store;

use serde::{Deserialize, Serialize};

/// Where an entry applies. Private notes are only supplied to the main Agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryScope {
    Global,
    Project,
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
    Failed,
}

/// A decision about one entry or a failure of an extraction request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryUpdate {
    /// The exact workspace which supplied this evidence.
    pub workspace: std::path::PathBuf,
    /// Document version observed before proposing the change.
    pub version: Option<String>,
    pub id: String,
    pub status: MemoryStatus,
    pub change: Option<MemoryChange>,
    pub detail: Option<String>,
    pub turn: u64,
    pub model: String,
}

/// Memory admitted to this Agent's context, separate from subsequent changes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub supplied: Vec<MemoryDocument>,
    /// Notes skipped because a file or its provenance could not be verified.
    pub unavailable: Vec<MemoryScope>,
    pub updates: Vec<MemoryUpdate>,
    pub mode: MemoryMode,
    pub learning: bool,
}

/// User commands address stable IDs or a specific version of an entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MemoryAction {
    SetMode {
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
    Retry {
        id: String,
    },
    Edit {
        scope: MemoryScope,
        before: Option<String>,
        after: Option<String>,
        version: String,
    },
}
