//! Session-scoped stdio connections supplied by an explicitly trusted ACP client.

use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::time::Duration;

use kuku::mcp::StdioServer;
use kuku::{McpBinding, SessionOptions};
use serde_json::Value;
use tokio::time::timeout;

const MAX_SERVERS: usize = 8;
const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_ARGS: usize = 256;
const MAX_ENV: usize = 128;
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(30);

fn literal(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.contains('\0'))
}

fn prepare<'a>(
    entry: &'a Value,
    workspace: &Path,
    names: &mut BTreeSet<&'a str>,
) -> Result<StdioServer, &'static str> {
    if entry.get("type").is_some_and(|kind| kind != "stdio")
        || entry.get("url").is_some()
        || entry.get("headers").is_some()
    {
        return Err("only MCP stdio is supported (HTTP and SSE are unavailable)");
    }
    let name = entry["name"]
        .as_str()
        .filter(|s| McpBinding::valid_server(s))
        .ok_or("invalid MCP server name")?;
    if !names.insert(name) {
        return Err("duplicate MCP server name");
    }
    let command = literal(&entry["command"])
        .filter(|s| Path::new(s).is_absolute())
        .ok_or("MCP command must be an absolute executable path")?;
    let args = entry["args"]
        .as_array()
        .filter(|args| args.len() <= MAX_ARGS)
        .ok_or("missing, invalid or excessive MCP arguments")?
        .iter()
        .map(literal)
        .collect::<Option<Vec<_>>>()
        .ok_or("invalid MCP argument")?;
    let env = entry["env"]
        .as_array()
        .filter(|env| env.len() <= MAX_ENV)
        .ok_or("missing, invalid or excessive MCP environment")?;

    // The SDK clears the parent environment except for basic OS settings and
    // binds the final environment, argv, cwd and peer identity into the scope.
    let mut stdio = StdioServer::new(name, "acp", command, args, workspace);
    let mut keys = BTreeSet::new();
    for variable in env {
        let name = literal(&variable["name"])
            .filter(|s| !s.is_empty() && !s.contains('='))
            .ok_or("invalid MCP environment variable name")?;
        let value = literal(&variable["value"]).ok_or("invalid MCP environment variable value")?;
        #[cfg(windows)]
        let key = name.to_uppercase();
        #[cfg(not(windows))]
        let key = name;
        if !keys.insert(key) {
            return Err("duplicate MCP environment variable");
        }
        stdio = stdio.env(name, value);
    }
    Ok(stdio)
}

/// Validate the entire list before starting processes. Publish only a complete
/// catalog, dropping earlier connections on failure or cancellation.
pub(crate) async fn install(options: &mut SessionOptions, servers: &[Value]) -> Result<(), String> {
    if servers.is_empty() {
        return Ok(());
    }
    if servers.len() > MAX_SERVERS {
        return Err(format!("mcpServers exceeds {MAX_SERVERS} servers"));
    }
    kuku::util::write_bounded_json(&servers, MAX_CONFIG_BYTES, io::sink())
        .map_err(|_| format!("mcpServers exceeds {MAX_CONFIG_BYTES} bytes"))?;
    let mut names = BTreeSet::new();
    let mut prepared = Vec::with_capacity(servers.len());
    for (index, entry) in servers.iter().enumerate() {
        prepared.push(
            prepare(entry, &options.workspace, &mut names)
                .map_err(|reason| format!("mcpServers[{index}]: {reason}"))?,
        );
    }

    // Discover serially under one deadline, independent of the server count.
    timeout(DISCOVERY_TIMEOUT, async {
        let mut connected = Vec::new();
        for (index, server) in prepared.into_iter().enumerate() {
            let connection = server
                .connect()
                .await
                .map_err(|_| format!("mcpServers[{index}]: MCP stdio discovery failed"))?;
            connected.push(connection);
        }
        options.mcp_servers.extend(connected);
        Ok(())
    })
    .await
    .map_err(|_| "MCP stdio discovery timed out".to_owned())?
}

#[cfg(test)]
mod tests;
