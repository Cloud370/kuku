use serde::{Deserialize, Serialize};

/// Check the same static bounds before a preset can shadow another definition
/// and when a Session applies overrides. Only the host knows which tools exist.
pub(crate) fn validate_selection(
    instructions: Option<&str>,
    fields: &[Option<&str>],
    tools: &[String],
) -> Result<(), &'static str> {
    if instructions.is_some_and(|text| text.len() > 65_536)
        || fields.iter().flatten().any(|value| value.len() > 512)
    {
        return Err("agent instructions or model selection exceeds its byte limit");
    }
    if tools.len() > 128
        || tools
            .iter()
            .any(|name| name.trim().is_empty() || name.len() > 200)
    {
        return Err("tool selection exceeds its supported bounds");
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DefinitionSource {
    #[serde(rename = "builtin")]
    Builtin,
    #[serde(rename = "user")]
    User,
    #[serde(rename = "project")]
    Project,
}

impl DefinitionSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::User => "user",
            Self::Project => "project",
        }
    }
}

impl From<crate::discovery::Scope> for DefinitionSource {
    fn from(scope: crate::discovery::Scope) -> Self {
        match scope {
            crate::discovery::Scope::User => Self::User,
            crate::discovery::Scope::Project => Self::Project,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDefinition {
    pub name: String,
    pub description: String,
    pub instructions: String,
    /// Preset's named connection. Set with the exact model ID.
    pub connection: Option<String>,
    /// Preset's exact model ID. Set with the connection name.
    pub model: Option<String>,
    /// Exact preset tools after applying the default for omitted lists. Empty disables all tools.
    pub tools: Vec<String>,
    pub source: DefinitionSource,
    pub hash: String,
    #[serde(default)]
    pub source_path: Option<String>,
    /// Descriptive frontmatter outside the runtime configuration.
    #[serde(default)]
    pub metadata: serde_json::Value,
}

impl AgentDefinition {
    pub fn compute_hash(&self) -> String {
        use sha2::{Digest, Sha256};
        let canonical = format!(
            "{}|{}|{}|{:?}|{:?}|{:?}",
            self.name, self.description, self.instructions, self.connection, self.model, self.tools,
        );
        let digest = Sha256::digest(canonical.as_bytes());
        format!("sha256:{digest:x}")
    }
}
