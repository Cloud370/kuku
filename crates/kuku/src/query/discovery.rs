//! Advertise capabilities without growing or rewriting the provider's tool prefix.
//! The selected registry remains the only source of callable names.
mod arguments;
pub(crate) use arguments::validate;

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::context::{CanonicalMessage, ToolSchema};
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Session, ToolSpec};

fn external<'a>(
    session: &'a Session,
    registry: &'a [ToolDefinition],
) -> impl Iterator<Item = &'a ToolSpec> {
    registry.iter().filter_map(|tool| {
        session
            .inner
            .tool_adapters
            .get(&tool.name)
            .map(|adapter| &adapter.spec)
    })
}

pub(crate) fn install(session: &Session, registry: &mut Vec<ToolDefinition>) {
    let deferred = external(session, registry).any(ToolSpec::is_deferred);
    if !deferred && !external(session, registry).any(|spec| spec.scriptable) {
        return;
    }
    registry.push(ToolDefinition {
        name: "tool_search".into(),
        description: "Look up selected tools by keywords (query) or exact names (names). Pass source alone to browse a server or use it as a filter. Continue with offset=next_offset. Copy the returned name and follow input_schema.".into(),
        input_schema: json!({"type":"object","properties":{
            "query":{"type":"string","maxLength":256},
            "names":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":16},
            "source":{"type":"string","minLength":1,"maxLength":64,"description":"Server key, host or builtin."},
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

pub(super) fn declarations(session: &Session, registry: &[ToolDefinition]) -> Vec<ToolSchema> {
    registry
        .iter()
        .filter(|tool| !deferred(session, &tool.name))
        .map(super::runtime_tools::schema)
        .collect()
}

pub(super) fn deferred(session: &Session, name: &str) -> bool {
    session
        .inner
        .tool_adapters
        .get(name)
        .is_some_and(|tool| tool.spec.is_deferred())
}

// Include every scriptable adapter in the submitted script's binding. A recovered
// script must never silently pick up a replacement handle under the same name.
pub(super) fn fingerprint(
    session: &Session,
    registry: &[ToolDefinition],
    tool: &ToolDefinition,
) -> crate::Result<String> {
    use crate::util::json::fingerprint;
    if let Some(adapter) = session.inner.tool_adapters.get(&tool.name) {
        return Ok(adapter.fingerprint.clone());
    }
    if tool.name == "run_js" {
        let handles: Vec<_> = registry
            .iter()
            .filter_map(|tool| session.inner.tool_adapters.get(&tool.name))
            .filter(|tool| tool.spec.scriptable)
            .map(|tool| &tool.fingerprint)
            .collect();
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
) -> Option<CanonicalMessage> {
    let mut entries = BTreeMap::new();
    let mut counts = BTreeMap::new();
    for spec in external(session, registry).filter(|spec| spec.is_deferred()) {
        let source = spec
            .binding
            .as_ref()
            .map_or("host", |binding| binding.server.as_str());
        *counts.entry(source).or_insert(0usize) += 1;
        let line = spec
            .description
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        entries.insert(&spec.name, line.chars().take(96).collect::<String>());
    }
    if entries.is_empty() {
        return None;
    }
    let mut text = json!({"deferred_tools":entries}).to_string();
    if text.len() > 6144 {
        text = json!({"deferred_tools_by_source":counts}).to_string();
    }
    Some(CanonicalMessage::user_text(text))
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
        || request
            .source
            .as_ref()
            .is_some_and(|s| !crate::McpBinding::valid_server(s))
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
    for tool in registry {
        if matches!(tool.name.as_str(), "call_tool" | "tool_search") {
            continue;
        }
        let spec = session
            .inner
            .tool_adapters
            .get(&tool.name)
            .map(|adapter| &adapter.spec);
        let source = spec.map_or("builtin", |spec| {
            spec.binding
                .as_ref()
                .map_or("host", |binding| binding.server.as_str())
        });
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
        matches.push((rank, tool, source, spec));
    }
    matches.sort_unstable_by_key(|(rank, tool, ..)| (*rank, &tool.name));
    let mut tools = Vec::new();
    let mut bytes = 0;
    for (_, tool, source, spec) in matches.iter().skip(request.offset).take(limit) {
        let scriptable = spec.map_or_else(
            || {
                crate::tool::run_js::ScriptOperation::ALL
                    .iter()
                    .any(|op| op.name() == tool.name)
            },
            |s| s.scriptable,
        );
        let row = json!({"name":tool.name,"description":tool.description,"input_schema":tool.input_schema,
            "source":source,"read_only":tool.read_only,"deferred":spec.is_some_and(ToolSpec::is_deferred),
            "scriptable":scriptable});
        bytes += row.to_string().len();
        if !tools.is_empty() && bytes > 24 * 1024 {
            break;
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
