//! Advertise capabilities without growing or rewriting the provider's tool prefix.
//! The selected registry remains the only source of callable names.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::adapter::SelectedTool;
use crate::context::{CanonicalMessage, ToolSchema};
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Session, ToolSpec};

fn spec<'a>(session: &'a Session, name: &str) -> Option<&'a ToolSpec> {
    session
        .tool_adapters
        .get(name)
        .map(|tool| tool.spec.as_ref())
}

fn external<'a>(
    session: &'a Session,
    registry: &'a [ToolDefinition],
) -> impl Iterator<Item = &'a ToolSpec> {
    registry.iter().filter_map(|tool| spec(session, &tool.name))
}

pub(crate) fn install(session: &Session, registry: &mut Vec<ToolDefinition>, keep_discovery: bool) {
    // The first deferred tool must not change the default provider declarations.
    let deferred = keep_discovery || external(session, registry).any(ToolSpec::is_deferred);
    if !deferred && !external(session, registry).any(|spec| spec.scriptable) {
        return;
    }
    registry.push(ToolDefinition {
        name: "tool_search".into(),
        description: "Look up selected tools by keywords (query) or exact names (names). Pass source alone to browse a server or use it as a filter. Continue with offset=next_offset. Copy the returned name and follow input_schema.".into(),
        input_schema: json!({"type":"object","properties":{
            "query":{"type":"string","maxLength":256},
            "names":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":16},
            "source":{"type":"string","minLength":1,"maxLength":64,"description":"Server key, host or builtin. Use mcp:host or mcp:builtin for servers named host or builtin."},
            "limit":{"type":"integer","minimum":1,"maximum":16,"default":6},
            "offset":{"type":"integer","minimum":0,"default":0}
        },"additionalProperties":false}),
        read_only: true,
        risk: "read".into(),
    });
    if deferred {
        registry.push(ToolDefinition {
            name: "call_tool".into(),
            description: "Call one deferred tool. Copy its exact name from tool_search and pass an object matching its input_schema. The target determines permissions and effects.".into(),
            input_schema: json!({"type":"object","properties":{
                "name":{"type":"string","minLength":1,"maxLength":200},
                "arguments":{"type":"object"}
            },"required":["name","arguments"],"additionalProperties":false}),
            read_only: false,
            risk: "execute".into(),
        });
    }
}

// A colon cannot occur in a server key. Escape only keys that collide with
// the two local sources, without changing bindings or invocation names.
fn source(spec: Option<&ToolSpec>) -> &str {
    let Some(spec) = spec else {
        return "builtin";
    };
    match spec.binding.as_ref().map(|binding| binding.server.as_str()) {
        None => "host",
        Some("host") => "mcp:host",
        Some("builtin") => "mcp:builtin",
        Some(server) => server,
    }
}

fn scriptable(name: &str, spec: Option<&ToolSpec>, has_js: bool) -> bool {
    has_js
        && spec.map_or_else(
            || {
                crate::tool::run_js::ScriptOperation::ALL
                    .iter()
                    .any(|op| op.name() == name)
            },
            |spec| spec.scriptable,
        )
}

pub(crate) fn selection(session: &Session, registry: &[ToolDefinition]) -> Vec<SelectedTool> {
    let has_js = registry.iter().any(|tool| tool.name == "run_js");
    crate::tool::to_tool_schemas(registry)
        .into_iter()
        .map(|tool| {
            let spec = spec(session, &tool.name);
            SelectedTool {
                deferred: spec.is_some_and(ToolSpec::is_deferred),
                scriptable: scriptable(&tool.name, spec, has_js),
                name: tool.name,
                description: tool.description,
                input_schema: tool.input_schema,
            }
        })
        .collect()
}

pub(super) fn declarations(session: &Session, registry: &[ToolDefinition]) -> Vec<ToolSchema> {
    registry
        .iter()
        .filter(|tool| !deferred(session, &tool.name))
        .map(super::runtime_tools::schema)
        .collect()
}

pub(super) fn deferred(session: &Session, name: &str) -> bool {
    spec(session, name).is_some_and(ToolSpec::is_deferred)
}

// Include every scriptable adapter in the submitted script's binding. A recovered
// script must never silently pick up a replacement handle under the same name.
pub(super) fn fingerprint(
    session: &Session,
    registry: &[ToolDefinition],
    tool: &ToolDefinition,
) -> crate::Result<String> {
    use crate::util::json::fingerprint;
    if let Some(adapter) = session.tool_adapters.get(&tool.name) {
        return Ok(adapter.fingerprint.clone());
    }
    // Host changes are appended as runtime notices. A pending approval must
    // still detect a different launcher, build or data directory.
    if tool.name == "run_command" {
        return fingerprint(&(tool, session.inner.options.config_cli_invocation()));
    }
    if tool.name == "run_js" {
        let handles: Vec<_> = registry
            .iter()
            .filter_map(|tool| session.tool_adapters.get(&tool.name))
            .filter(|tool| tool.spec.scriptable)
            .map(|tool| &tool.fingerprint)
            .collect();
        if registry.iter().any(|tool| tool.name == "run_command") {
            return fingerprint(&(tool, handles, session.inner.options.config_cli_invocation()));
        }
        if !handles.is_empty() {
            return fingerprint(&(tool, handles));
        }
    }
    fingerprint(tool)
}

/// Resolve once per Turn. Keep the changing directory out of provider declarations.
pub(crate) fn directory(
    session: &Session,
    registry: &[ToolDefinition],
) -> crate::Result<Option<CanonicalMessage>> {
    let mut fingerprints = Vec::new();
    let mut entries = BTreeMap::new();
    let mut counts = BTreeMap::new();
    for tool in registry
        .iter()
        .filter_map(|tool| session.tool_adapters.get(&tool.name))
        .filter(|tool| tool.spec.is_deferred())
    {
        let spec = &tool.spec;
        fingerprints.push(&tool.fingerprint);
        *counts.entry(source(Some(spec))).or_insert(0usize) += 1;
        let line = spec
            .description
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        entries.insert(&spec.name, line.chars().take(96).collect::<String>());
    }
    if entries.is_empty() {
        return Ok(None);
    }
    // A schema, permission or binding change can leave every short label unchanged.
    let revision = crate::util::json::fingerprint(&fingerprints)?;
    let mut text = json!({"deferred_tools":entries, "revision":revision}).to_string();
    if text.len() > 6144 {
        text = json!({"deferred_tools_by_source":counts,"revision":revision}).to_string();
    }
    Ok(Some(CanonicalMessage::user_text(text)))
}

/// A spelling hint never changes dispatch. Only compare names available to this Agent.
pub(super) fn name_hint(registry: &[ToolDefinition], name: &str) -> Option<String> {
    fn spelling(name: &str) -> impl Iterator<Item = u8> + '_ {
        name.bytes()
            .filter(u8::is_ascii_alphanumeric)
            .map(|byte| byte.to_ascii_lowercase())
    }
    if name.len() > 200 || spelling(name).next().is_none() {
        return None;
    }
    let matches = registry
        .iter()
        .map(|tool| tool.name.as_str())
        .filter(|candidate| {
            spelling(candidate).eq(spelling(name))
                || candidate
                    .strip_prefix("mcp__")
                    .and_then(|remote| remote.split_once("__"))
                    .is_some_and(|(_, tool)| spelling(tool).eq(spelling(name)))
        })
        .take(3)
        .collect::<Vec<_>>();
    (!matches.is_empty()).then(|| format!("Check the exact name: {}.", matches.join(", ")))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: Option<String>,
    names: Option<Vec<String>>,
    source: Option<String>,
    limit: Option<usize>,
    #[serde(default)]
    offset: usize,
}

pub(crate) fn search(
    session: &Session,
    registry: &[ToolDefinition],
    args: &Value,
) -> ToolResultEnvelope {
    let has_js = registry.iter().any(|tool| tool.name == "run_js");
    let tools = registry.iter().map(|tool| {
        let spec = spec(session, &tool.name);
        (tool, spec, scriptable(&tool.name, spec, has_js))
    });
    search_in(tools, args, usize::MAX)
}

pub(super) fn search_script(
    session: &Session,
    registry: &[ToolDefinition],
    methods: &[ToolDefinition],
    args: &Value,
) -> ToolResultEnvelope {
    // Built-ins use the same definitions as tools.methods. External handles
    // install names only, so fetch their schemas from the selected registry.
    let builtins = methods.iter().map(|method| (method, None, true));
    let handles = registry.iter().filter_map(|tool| {
        let spec = spec(session, &tool.name)?;
        spec.scriptable.then_some((tool, Some(spec), true))
    });
    // Reserve the successful host reply, page fields (two usize counters)
    // and up to 15 commas between definitions. Never split a schema.
    const PAGE_OVERHEAD: usize = 160;
    let host_bytes = session.inner.options.limits.workspace_script.host_bytes;
    search_in(
        builtins.chain(handles),
        args,
        host_bytes.saturating_sub(PAGE_OVERHEAD),
    )
}

fn search_in<'a>(
    tools: impl Iterator<Item = (&'a ToolDefinition, Option<&'a ToolSpec>, bool)>,
    args: &Value,
    row_budget: usize,
) -> ToolResultEnvelope {
    let invalid = || {
        ToolResultEnvelope::error(
            "invalid tool search",
            "Use query (up to 256 bytes) or names (1–16 exact names), or browse by source. Use offset >= 0 and limit 1–16.",
        )
    };
    let Ok(request) = serde_json::from_value::<Search>(args.clone()) else {
        return invalid();
    };
    let limit = request.limit.unwrap_or(6);
    if !(1..=16).contains(&limit)
        || (request.query.is_some() && request.names.is_some())
        || (request.query.is_none() && request.names.is_none() && request.source.is_none())
        || request.source.as_deref().is_some_and(|s| {
            !matches!(s, "mcp:host" | "mcp:builtin") && !crate::McpBinding::valid_server(s)
        })
        || request.names.as_ref().is_some_and(|names| {
            names.is_empty()
                || names.len() > 16
                || names.iter().any(|name| name.is_empty() || name.len() > 200)
        })
        || request
            .query
            .as_ref()
            .is_some_and(|query| query.len() > 256)
    {
        return invalid();
    }
    let query = request.query.as_deref().unwrap_or("").to_lowercase();
    let mut matches = Vec::new();
    for (tool, spec, scriptable) in tools {
        if matches!(tool.name.as_str(), "call_tool" | "tool_search") {
            continue;
        }
        let source = source(spec);
        if request
            .source
            .as_ref()
            .is_some_and(|selected| selected != source)
        {
            continue;
        }
        let rank = if let Some(names) = &request.names {
            let Some(position) = names.iter().position(|name| name == &tool.name) else {
                continue;
            };
            position
        } else {
            let name = tool.name.to_lowercase();
            if name == query {
                0
            } else if name.contains(&query) {
                1
            } else {
                let description = tool.description.to_lowercase();
                if !query
                    .split_whitespace()
                    .all(|part| name.contains(part) || description.contains(part))
                {
                    continue;
                }
                2
            }
        };
        matches.push((rank, tool, source, spec, scriptable));
    }
    matches.sort_unstable_by_key(|(rank, tool, ..)| (*rank, &tool.name));
    let mut tools = Vec::new();
    let mut bytes = 0;
    for (_, tool, source, spec, scriptable) in matches.iter().skip(request.offset).take(limit) {
        let row = json!({"name":tool.name,"description":tool.description,"input_schema":tool.input_schema,
            "source":source,"read_only":tool.read_only,"deferred":spec.is_some_and(ToolSpec::is_deferred),
            "scriptable":scriptable});
        bytes += row.to_string().len();
        if !tools.is_empty() && bytes > row_budget.min(24 * 1024) {
            break;
        }
        if bytes > row_budget {
            let name = &tool.name;
            let lookup = if spec.is_some() {
                format!(
                    r#"Call top-level tool_search({{"names":["{name}"],"limit":1}}) outside run_js."#
                )
            } else {
                format!(r#"Use tools.methods.find(m => m.name === "{name}").input_schema."#)
            };
            return ToolResultEnvelope::error(
                "tool definition exceeds the script reply budget",
                format!(
                    "The complete definition for {name} exceeds the script reply budget. {lookup}"
                ),
            );
        }
        tools.push(row);
    }
    let next = request.offset.saturating_add(tools.len());
    let more = next < matches.len();
    let mut page = json!({"tools":tools,"total_count":matches.len(),"has_more":more});
    if more {
        page["next_offset"] = json!(next);
    }
    ToolResultEnvelope::ok(
        format!("{} tools found", matches.len()),
        page.to_string(),
        page,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn command_approval_tracks_the_launcher_only_when_the_command_is_available() {
        let root = tempfile::tempdir().unwrap();
        let mut options =
            crate::SessionOptions::new(root.path(), root.path(), crate::config::test_config());
        let command = crate::tool::registry::run_command_definition();
        let script = crate::tool::run_js::definition();
        let tools = [command.clone(), script.clone()];
        let bindings = |session: &Session| {
            [
                fingerprint(session, &tools, &command).unwrap(),
                fingerprint(session, &tools, &script).unwrap(),
                fingerprint(session, std::slice::from_ref(&script), &script).unwrap(),
            ]
        };
        let standalone = Session::open(options.clone()).await.unwrap();
        let before = bindings(&standalone);
        standalone.close().await.unwrap();
        options.managed_cli = Some(root.path().join("kuku"));
        let managed = Session::open(options).await.unwrap();
        let after = bindings(&managed);
        managed.close().await.unwrap();
        assert_ne!(before[0], after[0]);
        assert_ne!(before[1], after[1]);
        assert_eq!(before[2], after[2]);
    }
}
