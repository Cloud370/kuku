use std::io;
use std::path::Path;

use crate::error::{Error, Result};
use crate::prompt::is_project_instruction;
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

pub(super) fn agent_entries(
    dir: &Path,
    source: DefinitionSource,
) -> io::Result<impl Iterator<Item = Result<AgentDefinition>>> {
    let mut files = std::fs::read_dir(dir)?
        .map(|entry| entry.map(|item| item.path()))
        .filter(|entry| match entry {
            Err(_) => true,
            Ok(path) => {
                path.extension().is_some_and(|ext| ext == "md") && !is_project_instruction(path)
            }
        })
        .collect::<Vec<_>>();
    // Two different files can declare the same name in their frontmatter.
    files.sort_unstable_by(|a, b| a.as_ref().ok().cmp(&b.as_ref().ok()));
    Ok(files.into_iter().map(move |entry| {
        let path = entry?;
        if !path.metadata()?.is_file() {
            return Err(Error::InvalidArgument(format!(
                "expected a preset file at {}",
                path.display()
            )));
        }
        let content = std::fs::read_to_string(&path).map_err(|error| {
            Error::InvalidArgument(format!(
                "cannot read Agent preset '{}': {error}",
                path.display()
            ))
        })?;
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();
        parse_definition(name, &content, source, &path.display().to_string())
    }))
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
    if name.trim().is_empty() {
        return Err(invalid("missing preset name"));
    }
    let description = if describe_from_body {
        body.lines().next().unwrap_or_default().to_owned()
    } else {
        take_string(&mut fields, "description").unwrap_or_default()
    };
    let (connection, model) = match (fields.remove("connection"), fields.remove("model")) {
        (None, None) => (None, None),
        (Some(serde_yaml::Value::String(connection)), Some(serde_yaml::Value::String(model)))
            if !connection.trim().is_empty() && !model.trim().is_empty() =>
        {
            (Some(connection), Some(model))
        }
        _ => {
            return Err(invalid(
                "set both 'connection' and 'model' to nonempty strings or omit both",
            ));
        }
    };
    super::definition::validate_selection(
        Some(body),
        &[Some(&name), connection.as_deref(), model.as_deref()],
        &tools,
    )
    .map_err(invalid)?;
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
