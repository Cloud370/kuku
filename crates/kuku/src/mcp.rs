//! Opt-in [MCP stdio](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)
//! tools for the `mcp_servers` field of [`SessionOptions`](crate::SessionOptions).
//!
//! The host chooses a trusted executable and account. Discovery starts that process
//! immediately. Each returned adapter uses the Session's normal authorization and
//! output path. No Session starts a server implicitly.

mod catalog;
mod stdio;

pub(crate) use catalog::{Catalog, Registration};

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, RwLock, Weak};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::time::{Instant, timeout_at};

use crate::permission::ToolAuthorization;
use crate::util::json::{fingerprint, write_bounded_json};
use crate::{
    AdapterFuture, Error, McpBinding, Result, ToolAccess, ToolAdapter, ToolCancellation,
    ToolOutput, ToolSpec, ToolStatus,
};

const PREFERRED_VERSION: &str = "2025-11-25";
const MAX_PAGES: usize = 64;
const MAX_TOOLS: usize = 128;

/// A host-selected MCP tools server supporting stdio protocol 2025-11-25 or 2025-06-18.
///
/// ```no_run
/// # async fn configure(options: &mut kuku::SessionOptions) -> kuku::Result<()> {
/// let server = kuku::mcp::StdioServer::new(
///     "projects", "work-account", "project-server", ["--stdio"], &options.workspace,
/// );
/// options.mcp_servers.push(server.connect().await?);
/// # Ok(())
/// # }
/// ```
pub struct StdioServer {
    server: String,
    scope: String,
    command: Command,
    cwd: PathBuf,
    timeout: Duration,
}

impl StdioServer {
    /// Select a stable server key, non-secret account scope, executable, literal
    /// arguments and working directory. The directory must match the Agent workspace.
    /// Change the scope whenever the authority behind a credential changes.
    /// The key allows up to 64 ASCII letters, digits, hyphens or underscores
    /// without a double or trailing underscore. The scope allows up to 256 bytes.
    ///
    /// The server inherits only basic path, home, locale and temporary-directory
    /// settings. Use [`Self::env`] for server-specific variables.
    pub fn new(
        server: impl Into<String>,
        scope: impl Into<String>,
        program: impl AsRef<OsStr>,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        cwd: impl Into<PathBuf>,
    ) -> Self {
        let mut command = Command::new(program);
        command.args(args).env_clear();
        for name in [
            "PATH",
            "HOME",
            "USERPROFILE",
            "SYSTEMROOT",
            "TEMP",
            "TMP",
            "TMPDIR",
            "LANG",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        Self {
            server: server.into(),
            scope: scope.into(),
            command,
            cwd: cwd.into(),
            timeout: Duration::from_secs(30),
        }
    }

    /// Supply one child environment variable without changing the host environment.
    #[must_use]
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.command.env(key, value);
        self
    }

    /// Set the total discovery deadline and each call's deadline, including queue
    /// time. Must be positive and at most one day. Defaults to 30 seconds.
    /// Cleanup has a separate bounded grace period.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Start the server and validate its complete tool list.
    ///
    /// Tools share one serial connection. A server advertising `listChanged`
    /// can update its catalog for future Turns. A disconnect, failed refresh
    /// or interrupted in-flight call retires the connection. Calls are never replayed.
    ///
    /// Returns an error for invalid settings, failed negotiation or an incomplete,
    /// duplicate or oversized catalog. Messages are limited to 1 MiB, discovery to
    /// 64 pages and 128 tools. Launch parameters enter the binding as a digest.
    pub async fn connect(mut self) -> Result<Server> {
        if !McpBinding::valid_server(&self.server) {
            return Err(Error::InvalidArgument("invalid MCP server key".into()));
        }
        if !McpBinding::valid_scope(&self.scope) {
            return Err(Error::InvalidArgument("invalid MCP account scope".into()));
        }
        if self.command.as_std().get_program().is_empty() || self.cwd.as_os_str().is_empty() {
            return Err(Error::InvalidArgument(
                "MCP requires a program and working directory".into(),
            ));
        }
        if self.timeout.is_zero() || self.timeout > Duration::from_secs(86_400) {
            return Err(Error::InvalidArgument(
                "MCP timeout must be positive and at most one day".into(),
            ));
        }
        let deadline = Instant::now() + self.timeout;
        let cwd = timeout_at(deadline, tokio::fs::canonicalize(self.cwd))
            .await
            .map_err(|_| discovery_timeout())??;
        self.command.current_dir(&cwd);
        let command = self.command.as_std();
        let target = fingerprint(&(
            &self.scope,
            command.get_program(),
            command.get_args().collect::<Vec<_>>(),
            command.get_envs().collect::<Vec<_>>(),
            cwd.as_os_str(),
        ))?;
        let mut connection = stdio::Connection::spawn(&mut self.command)?;
        let (ready, slots) = mpsc::channel(1);
        let discovery = timeout_at(deadline, async {
            let (scope, list_changed) = initialize(&mut connection, &self.scope, target).await?;
            let directory = Arc::new(Directory {
                server: self.server,
                scope,
                list_changed,
                timeout: self.timeout,
                tools: RwLock::default(),
            });
            directory.refresh(&mut connection).await?;
            Ok(Server(Arc::new(Client {
                directory,
                cwd,
                slots: Mutex::new(slots),
            })))
        })
        .await
        .unwrap_or_else(|_| Err(discovery_timeout()));
        match discovery {
            Ok(server) => {
                tokio::spawn(connection.serve(ready, Arc::clone(&server.0.directory)));
                Ok(server)
            }
            Err(error) => {
                if !connection.close().await {
                    return Err(io::Error::other(
                        "MCP discovery ended with unconfirmed process cleanup",
                    )
                    .into());
                }
                Err(error)
            }
        }
    }
}

/// A connected, host-authorized MCP server. Dropping the last handle closes it.
#[derive(Clone)]
pub struct Server(Arc<Client>);

impl fmt::Debug for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("McpServer")
            .field(&self.0.directory.server)
            .finish()
    }
}

impl Server {
    /// Inspect the most recently validated list without contacting the server.
    pub fn tools(&self) -> Vec<ToolSpec> {
        self.snapshot()
            .iter()
            .map(|tool| (*tool.spec).clone())
            .collect()
    }

    pub(crate) fn owns(&self, name: &str) -> bool {
        name.strip_prefix("mcp__")
            .and_then(|name| name.split_once("__"))
            .is_some_and(|(key, tool)| {
                key == self.0.directory.server && crate::adapter::valid_tool_name(tool)
            })
    }

    fn snapshot(&self) -> Arc<[Definition]> {
        Arc::clone(&self.0.directory.tools.read().unwrap())
    }
}

fn discovery_timeout() -> Error {
    io::Error::new(io::ErrorKind::TimedOut, "MCP discovery timed out").into()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteTool {
    name: String,
    #[serde(default)]
    description: String,
    input_schema: Value,
}

async fn initialize(
    connection: &mut stdio::Connection,
    scope: &str,
    target: String,
) -> Result<(String, bool)> {
    let init = connection
        .request(
            "initialize",
            &json!({
                "protocolVersion": PREFERRED_VERSION, "capabilities": {},
                "clientInfo": {"name": "kuku", "version": crate::BUILD_VERSION}
            }),
        )
        .await?
        .result()?;
    if !matches!(
        init["protocolVersion"].as_str(),
        Some(PREFERRED_VERSION | "2025-06-18")
    ) {
        return Err(io::Error::other("expected MCP protocol 2025-11-25 or 2025-06-18").into());
    }
    if !init["capabilities"]["tools"].is_object()
        || !init["serverInfo"]["name"].is_string()
        || !init["serverInfo"]["version"].is_string()
    {
        return Err(io::Error::other("MCP server must advertise tools and server info").into());
    }
    let digest = fingerprint(&(
        target,
        &init["serverInfo"]["name"],
        &init["serverInfo"]["version"],
    ))?;
    // Keep the human-readable account label within the shared 256-byte scope limit.
    // The digest includes the complete scope, including any omitted suffix.
    let scope = format!("{}#{digest}", &scope[..scope.floor_char_boundary(191)]);
    connection
        .send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
        .await?;

    Ok((scope, init["capabilities"]["tools"]["listChanged"] == true))
}

struct Definition {
    spec: Arc<ToolSpec>,
    fingerprint: String,
}

// The driver owns discovery data, never the receiver that keeps it alive.
struct Directory {
    server: String,
    scope: String,
    list_changed: bool,
    tools: RwLock<Arc<[Definition]>>,
    timeout: Duration,
}

impl Directory {
    async fn refresh(&self, connection: &mut stdio::Connection) -> Result<()> {
        let mut params = json!({});
        let mut seen = BTreeSet::new();
        let mut cursors = BTreeSet::new();
        let mut specs = Vec::new();
        for _ in 0..MAX_PAGES {
            let reply = connection.request("tools/list", &params).await?;
            // Drain the outstanding reply before restarting. A cursor from a
            // superseded list cannot be combined with the next revision.
            // Restarts consume the same page budget and discovery deadline.
            if connection.take_changed() {
                if !self.list_changed {
                    return Err(io::Error::other("unexpected MCP tool list change").into());
                }
                params = json!({});
                seen.clear();
                cursors.clear();
                specs.clear();
                continue;
            }
            let page = reply.result()?;
            let tools = page["tools"]
                .as_array()
                .ok_or_else(|| io::Error::other("invalid MCP tools/list"))?;
            if tools.len() + specs.len() > MAX_TOOLS {
                return Err(io::Error::other("too many MCP tools").into());
            }
            for item in tools {
                let RemoteTool {
                    name,
                    description,
                    input_schema,
                } = RemoteTool::deserialize(item)
                    .map_err(|_| io::Error::other("malformed MCP tool definition"))?;
                let spec = ToolSpec::new(&name, description, input_schema, ToolAccess::Execute)
                    .mcp(&self.server, &name, &self.scope);
                if !spec.valid() || spec.input_schema["type"] != "object" || !seen.insert(name) {
                    return Err(io::Error::other("invalid or duplicate MCP tool definition").into());
                }
                specs.push(Definition {
                    fingerprint: fingerprint(&spec)?,
                    spec: Arc::new(spec),
                });
            }
            let Some(cursor) = page.get("nextCursor") else {
                *self.tools.write().unwrap() = specs.into();
                return Ok(());
            };
            let cursor = cursor
                .as_str()
                .ok_or_else(|| io::Error::other("invalid MCP pagination cursor"))?;
            if cursor.len() > 4096 || !cursors.insert(cursor.to_owned()) {
                return Err(io::Error::other("excessive or repeated MCP pagination cursor").into());
            }
            params = json!({"cursor":cursor});
        }
        Err(io::Error::other("MCP tools/list page limit exceeded").into())
    }
}

// The driver offers a single slot only while idle. Waiting for it can be
// cancelled without dispatching a call or disturbing the active request.
struct Client {
    directory: Arc<Directory>,
    cwd: PathBuf,
    slots: Mutex<mpsc::Receiver<oneshot::Sender<Call>>>,
}

struct Call {
    registration: Registration,
    expected: Arc<ToolSpec>,
    arguments: Value,
    deadline: Instant,
    cancellation: ToolCancellation,
    accept: oneshot::Sender<oneshot::Receiver<ToolOutput>>,
}

struct Tool {
    client: Weak<Client>,
    registration: Registration,
    spec: Arc<ToolSpec>,
}

impl fmt::Debug for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("McpTool").field(&self.spec.name).finish()
    }
}

impl ToolAdapter for Tool {
    fn definition(&self) -> ToolSpec {
        (*self.spec).clone()
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        cancellation: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async move {
            let Some(client) = self.client.upgrade() else {
                return Ok(disconnected());
            };
            if action.workspace != client.cwd
                || action.binding != self.spec.binding
                || action.tool.name != self.spec.name
                || action.tool.input_schema != self.spec.input_schema
                || action.tool.description != self.spec.description
                || !action.args.is_object()
            {
                return Ok(failure(
                    ToolStatus::Blocked,
                    "MCP authorization does not match the tool, arguments or workspace",
                ));
            }
            let deadline = Instant::now() + client.directory.timeout;
            let slot = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Ok(stopped_before_dispatch(true)),
                result = timeout_at(deadline, async { client.slots.lock().await.recv().await }) => result,
            };
            let slot = match slot {
                Ok(Some(slot)) => slot,
                Ok(None) => return Ok(disconnected()),
                Err(_) => return Ok(stopped_before_dispatch(false)),
            };
            let (accept, mut accepted) = oneshot::channel();
            if slot
                .send(Call {
                    registration: self.registration.clone(),
                    expected: Arc::clone(&self.spec),
                    arguments: action.args,
                    deadline,
                    cancellation: cancellation.clone(),
                    accept,
                })
                .is_err()
            {
                return Ok(disconnected());
            }
            // An idle slot may have been offered before a refresh. Until the
            // driver accepts this call we can retract it without disturbing
            // discovery. If acceptance raced the stop, await actual cleanup.
            let admission = tokio::select! {
                biased;
                result = &mut accepted => match result {
                    Ok(response) => Ok(response),
                    Err(_) => return Ok(disconnected()),
                },
                _ = cancellation.cancelled() => Err(stopped_before_dispatch(true)),
                _ = tokio::time::sleep_until(deadline) => Err(stopped_before_dispatch(false)),
            };
            let response = match admission {
                Ok(response) => response,
                Err(stop) => {
                    accepted.close();
                    let Ok(response) = accepted.try_recv() else {
                        return Ok(stop);
                    };
                    response
                }
            };
            // Even an unresponsive driver must not hold a Session permit forever.
            // Allow the driver's cancellation, stdin close and process-tree reap to finish.
            Ok(
                match timeout_at(deadline + Duration::from_secs(2), response).await {
                    Ok(Ok(output)) => output,
                    _ => ToolOutput {
                        outcome_unknown: true,
                        cleanup_incomplete: true,
                        ..failure(
                            ToolStatus::Error,
                            "MCP connection lost. External outcome and cleanup unknown.",
                        )
                    },
                },
            )
        })
    }
}

fn stopped_before_dispatch(cancelled: bool) -> ToolOutput {
    if cancelled {
        failure(ToolStatus::Cancelled, "MCP call cancelled before dispatch")
    } else {
        failure(ToolStatus::Error, "MCP call timed out before dispatch")
    }
}

fn disconnected() -> ToolOutput {
    failure(
        ToolStatus::Blocked,
        "MCP connection closed. Discover the tools again before use.",
    )
}

fn failure(status: ToolStatus, message: &str) -> ToolOutput {
    ToolOutput {
        status,
        summary: message.into(),
        ..ToolOutput::success(message)
    }
}

fn output(mut result: Value) -> io::Result<ToolOutput> {
    let invalid = || io::Error::other("invalid MCP tools/call result");
    let is_error = result
        .get("isError")
        .map_or(Some(false), Value::as_bool)
        .ok_or_else(invalid)?;
    let data = result.get_mut("structuredContent").map(Value::take);
    if data.as_ref().is_some_and(|value| !value.is_object()) {
        return Err(invalid());
    }
    let blocks = match result.get("content") {
        Some(Value::Array(blocks)) if blocks.len() <= 1024 => blocks.as_slice(),
        None if data.is_some() => &[],
        _ => return Err(invalid()),
    };
    let mut text = String::new();
    let mut omitted = false;
    for block in blocks {
        if block["type"].as_str().ok_or_else(invalid)? == "text" {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(block["text"].as_str().ok_or_else(invalid)?);
        } else {
            omitted = true;
        }
    }
    if omitted {
        text.push_str("\n[MCP non-text content omitted]");
    }
    let mut output = ToolOutput::success(text);
    output.data = data;
    if is_error {
        output.status = ToolStatus::Error;
        output.summary = "MCP tool reported an error".into();
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancellation_retracts_a_call_already_in_the_idle_slot() {
        // Hold the driver's end of the slot as a stalled discovery would.
        let (ready, slots) = mpsc::channel(1);
        let (slot, queued) = oneshot::channel();
        assert!(ready.try_send(slot).is_ok());
        let spec = ToolSpec::new("echo", "", json!({"type":"object"}), ToolAccess::Execute)
            .mcp("repo", "echo", "account");
        let definition = Definition {
            fingerprint: fingerprint(&spec).unwrap(),
            spec: Arc::new(spec.clone()),
        };
        let server = Server(Arc::new(Client {
            directory: Arc::new(Directory {
                server: "repo".into(),
                scope: "account".into(),
                list_changed: true,
                tools: RwLock::new(Arc::from([definition])),
                timeout: Duration::from_secs(120),
            }),
            cwd: PathBuf::new(),
            slots: Mutex::new(slots),
        }));
        let catalog = Catalog::open(&[server], &Default::default())
            .unwrap()
            .unwrap();
        let tools = catalog.current();
        let tool = &tools[&spec.name];
        let action = ToolAuthorization {
            session_id: "test".into(),
            agent: "main".into(),
            sources: Arc::from([crate::InputSource::User]),
            tool_call_id: "queued".into(),
            tool: crate::context::ToolSchema {
                name: spec.name,
                description: spec.description,
                input_schema: spec.input_schema,
            },
            binding: spec.binding,
            args: json!({}),
            workspace: PathBuf::new(),
        };
        let (cancel, signal) = tokio::sync::watch::channel(false);
        let mut result = tool.adapter.execute(action, ToolCancellation(signal));
        let call = tokio::select! {
            queued = queued => queued.unwrap(),
            _ = &mut result => panic!("the driver has not accepted the call"),
        };
        cancel.send(true).unwrap();
        let output = tokio::time::timeout(Duration::from_secs(2), result)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(output.status, ToolStatus::Cancelled);
        assert!(!output.outcome_unknown);
        assert!(call.accept.send(oneshot::channel().1).is_err());
    }
}
