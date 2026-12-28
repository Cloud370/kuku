use std::path::Path;

use crate::error::{Error, Result};
use crate::util::yaml::split_yaml_frontmatter;

use super::definition::{AgentDefinition, DefinitionSource};

// An omitted list on a preset must never inherit all Session or host tools.
const DEFAULT_TOOLS: &[&str] = &[
    "run_js",
    "list_jobs",
    "list_models",
    "wait_job",
    "cancel_job",
    "stat_file",
    "find_files",
    "read_file",
    "read_output",
    "list_values",
    "search_text",
    "fetch_url",
];

pub(super) fn load_from_dir(dir: &Path, source: DefinitionSource) -> Result<Vec<AgentDefinition>> {
    let mut defs = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(defs),
        Err(error) => return Err(error.into()),
    };
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let content = std::fs::read_to_string(&path)?;
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        defs.push(parse_definition(
            name,
            &content,
            source,
            &path.display().to_string(),
        )?);
    }
    Ok(defs)
}

pub(super) fn parse_definition(
    default_name: &str,
    content: &str,
    source: DefinitionSource,
    path: &str,
) -> Result<AgentDefinition> {
    let invalid =
        |reason: &str| Error::InvalidArgument(format!("invalid Agent preset '{path}': {reason}"));
    let (frontmatter, body) = split_yaml_frontmatter(content);
    if frontmatter.is_none() && content.trim_start().starts_with("---") {
        return Err(invalid("expected valid YAML frontmatter"));
    }
    let body = body.trim();
    let describe_from_body = frontmatter.is_none() && source == DefinitionSource::Builtin;
    let mut fields = frontmatter.unwrap_or_default();
    for key in ["tool_profile", "allowedTools"] {
        if fields.contains_key(key) {
            return Err(invalid(&format!(
                "'{key}' has been removed. Use 'tools' with exact names or 'tools: []' to disable tools."
            )));
        }
    }
    let tools = match fields.remove("tools") {
        Some(value) => value
            .as_sequence()
            .and_then(|tools| {
                tools
                    .iter()
                    .map(|name| name.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or_else(|| invalid("'tools' must be a list of tool names"))?,
        None => DEFAULT_TOOLS
            .iter()
            .map(|name| (*name).to_owned())
            .collect(),
    };
    let name = take_string(&mut fields, "name").unwrap_or_else(|| default_name.to_owned());
    if name.is_empty() {
        return Err(invalid("missing preset name"));
    }
    let description = if describe_from_body {
        body.lines().next().unwrap_or_default().to_owned()
    } else {
        take_string(&mut fields, "description").unwrap_or_default()
    };
    let connection = take_string(&mut fields, "connection");
    let model = take_string(&mut fields, "model");
    let metadata = if fields.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::to_value(fields)?
    };
    let mut def = AgentDefinition {
        name,
        description,
        instructions: body.to_owned(),
        connection,
        model,
        tools,
        source,
        hash: String::new(),
        source_path: (source != DefinitionSource::Builtin).then(|| path.to_owned()),
        metadata,
    };
    def.hash = def.compute_hash();
    Ok(def)
}

fn take_string(mapping: &mut serde_yaml::Mapping, key: &str) -> Option<String> {
    match mapping.remove(key)? {
        serde_yaml::Value::String(text) => Some(text),
        _ => None,
    }
}
