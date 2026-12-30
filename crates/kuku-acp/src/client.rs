//! Host-selected ACP v1 stdio agents. One connection serializes requests across
//! its sessions. Separate connections can run in parallel. There is no retry,
//! reconnect, implicit MCP forwarding or access to local Session credentials.
//!
//! ```no_run
//! # async fn register(options: &mut kuku::SessionOptions) -> Result<(), kuku_acp::client::Error> {
//! use kuku_acp::client::StdioAgent;
//! let client = StdioAgent::new("my-agent", ["--acp"], &options.workspace)
//!     .spawn().await?;
//! let remote = client.new_session().await?;
//! options.tools.push(remote.tool("ask_reviewer", "review-account")?);
//! # Ok(())
//! # }
//! ```

mod tool;
mod transport;

use std::ffi::OsStr;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use kuku::util::{ProcessTree, fingerprint};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::watch;

use transport::{Connection, Prompt, SessionCall};

/// Diagnostic messages omit command arguments, environment and peer error text.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The supplied launch or call parameters were invalid.
    #[error("invalid ACP {0}")]
    Invalid(&'static str),
    /// The workspace or process could not be opened.
    #[error("ACP launch failed: {0}")]
    Launch(#[source] std::io::Error),
    /// The agent did not advertise a requested capability.
    #[error("ACP agent does not support {0}")]
    Unsupported(&'static str),
    /// The peer returned a JSON-RPC error.
    #[error("ACP JSON-RPC error {0}")]
    Remote(i64),
    /// The session or connection was retired before dispatch.
    #[error("ACP session or connection closed before dispatch")]
    Closed,
    /// The caller stopped waiting before dispatch.
    #[error("ACP call cancelled before dispatch")]
    Cancelled,
    /// The call could not start before its deadline.
    #[error("ACP call timed out before dispatch")]
    QueueTimeout,
    /// No timely response. Check with the peer before retrying.
    #[error("ACP request timed out, remote outcome unknown")]
    Timeout,
    /// Includes malformed or oversized frames and unpaired responses.
    #[error("invalid ACP {0}")]
    Protocol(&'static str),
    /// The peer disconnected with a request in flight.
    #[error("ACP connection lost, remote outcome unknown")]
    Disconnected,
    /// The host could not confirm termination of the agent process tree.
    #[error("ACP process cleanup unconfirmed")]
    Cleanup,
}

type Result<T> = std::result::Result<T, Error>;
type Decision = Pin<Box<dyn Future<Output = Option<String>> + Send>>;
type UpdateHandler = Box<dyn Fn(&Value) + Send + Sync>;
type PermissionHandler = Box<dyn Fn(Value) -> Decision + Send + Sync>;

#[derive(Default)]
struct Callbacks {
    update: Option<UpdateHandler>,
    permission: Option<PermissionHandler>,
}

/// A trusted executable chosen by the embedding host. The child has normal
/// operating system access to its working directory. This is not a sandbox.
pub struct StdioAgent {
    command: Command,
    workspace: PathBuf,
    timeout: Duration,
    callbacks: Callbacks,
}

impl StdioAgent {
    /// Provide literal arguments and an absolute workspace. Only basic path,
    /// locale, home and temporary directory settings are inherited.
    pub fn new(
        program: impl AsRef<OsStr>,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        workspace: impl Into<PathBuf>,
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
            command,
            workspace: workspace.into(),
            timeout: Duration::from_secs(300),
            callbacks: Callbacks::default(),
        }
    }

    /// Explicitly supply a child environment variable.
    #[must_use]
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.command.env(key, value);
        self
    }

    /// Per-request deadline including queueing. Defaults to five minutes.
    /// Must be positive and at most one day. Cleanup has its own bounded grace.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Observe complete `session/update` params, including sessionId and update,
    /// in wire order, also during load and between calls. Return promptly.
    #[must_use]
    pub fn on_update(mut self, callback: impl Fn(&Value) + Send + Sync + 'static) -> Self {
        self.callbacks.update = Some(Box::new(callback));
        self
    }

    /// Decide one `session/request_permission` from its full params. Return one
    /// offered optionId. Missing, invalid, concurrent and cancelled decisions
    /// return the ACP cancelled outcome. Cancellation drops the pending future.
    #[must_use]
    pub fn on_permission<F, Fut>(mut self, callback: F) -> Self
    where
        F: Fn(Value) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Option<String>> + Send + 'static,
    {
        self.callbacks.permission = Some(Box::new(move |params| Box::pin(callback(params))));
        self
    }

    /// Spawn and initialize an ACP v1 agent. No local file or terminal methods
    /// are advertised. Invalid settings and failed negotiation return an error.
    pub async fn spawn(mut self) -> Result<Client> {
        if self.timeout.is_zero() || self.timeout > Duration::from_secs(86_400) {
            return Err(Error::Invalid("timeout"));
        }
        if !self.workspace.is_absolute() || self.workspace.to_str().is_none() {
            return Err(Error::Invalid(
                "workspace (expected an absolute UTF-8 path)",
            ));
        }
        let workspace = self.workspace.canonicalize().map_err(Error::Launch)?;
        if workspace.to_str().is_none() || !workspace.is_dir() {
            return Err(Error::Invalid("workspace directory"));
        }
        let command = self.command.as_std();
        if command.get_program().is_empty() {
            return Err(Error::Invalid("program"));
        }
        let target = fingerprint(&(
            command.get_program(),
            command.get_args().collect::<Vec<_>>(),
            command.get_envs().collect::<Vec<_>>(),
            workspace.as_os_str(),
        ))
        .map_err(|_| Error::Invalid("launch target"))?;
        self.command
            .current_dir(&workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (child, tree) = ProcessTree::spawn(&mut self.command, None).map_err(Error::Launch)?;
        let connection = Connection::start(child, tree, self.callbacks, self.timeout);
        let init = connection.request("initialize", json!({
            "protocolVersion": 1, "clientCapabilities": {"session":{"configOptions":{"boolean":{}}}},
            "clientInfo": {"name": "kuku", "version": kuku::BUILD_VERSION},
        }), None).await;
        let initialization = match init {
            Ok((value, _)) if value["protocolVersion"] == 1 => value,
            other => {
                connection.close().await?;
                return Err(other
                    .err()
                    .unwrap_or(Error::Unsupported("protocol version 1")));
            }
        };
        Ok(Client(Arc::new(Agent {
            connection,
            workspace,
            target,
            initialization,
        })))
    }
}

struct Agent {
    connection: Connection,
    workspace: PathBuf,
    target: String,
    initialization: Value,
}

/// Shared connection to one initialized process. Dropping all client, session
/// and tool handles initiates shutdown. Use [Self::close] to await cleanup.
#[derive(Clone)]
pub struct Client(Arc<Agent>);

impl Client {
    /// Full initialize result including agent capabilities.
    pub fn initialization(&self) -> &Value {
        &self.0.initialization
    }

    fn supports(&self, capability: &str) -> bool {
        self.initialization()["agentCapabilities"]["sessionCapabilities"][capability].is_object()
    }

    fn workspace_params(&self, id: Option<&str>) -> Result<Value> {
        let mut params = json!({"cwd": self.0.workspace});
        if let Some(id) = id {
            if id.trim().is_empty() {
                return Err(Error::Invalid("session ID"));
            }
            params["sessionId"] = json!(id);
        }
        Ok(params)
    }

    /// Preview modes and configOptions for a new or existing session without opening it.
    pub async fn session_options(&self, id: Option<&str>) -> Result<Value> {
        let params = self.workspace_params(id)?;
        if !self.supports("options")
            || (id.is_some()
                && self.initialization()["agentCapabilities"]["loadSession"] != true
                && !self.supports("resume"))
        {
            return Err(Error::Unsupported("session/options"));
        }
        self.request("session/options", params).await
    }

    /// Return one page for the launch workspace. Pass nextCursor unchanged to continue.
    pub async fn list_sessions(&self, cursor: Option<&str>) -> Result<Value> {
        if !self.supports("list") {
            return Err(Error::Unsupported("session/list"));
        }
        let mut params = self.workspace_params(None)?;
        if let Some(cursor) = cursor {
            params["cursor"] = json!(cursor);
        }
        let page = self.request("session/list", params).await?;
        let sessions = page["sessions"]
            .as_array()
            .ok_or(Error::Protocol("session list"))?;
        if sessions.iter().any(|item| {
            item["cwd"].as_str().map(Path::new) != Some(self.0.workspace.as_path())
                || item["sessionId"]
                    .as_str()
                    .is_none_or(|id| id.trim().is_empty())
        }) || !(page["nextCursor"].is_null() || page["nextCursor"].is_string())
        {
            return Err(Error::Protocol("session list"));
        }
        Ok(page)
    }

    /// Open a fresh remote session with no forwarded MCP servers.
    pub async fn new_session(&self) -> Result<Session> {
        self.open("session/new", None).await
    }

    /// Load a peer-owned session, delivering replay through the update callback.
    /// Unsupported peers fail locally. There is no fallback to a fresh session.
    pub async fn load_session(&self, id: &str) -> Result<Session> {
        self.open("session/load", Some(id)).await
    }

    /// Reopen a peer-owned session without requesting history replay.
    pub async fn resume_session(&self, id: &str) -> Result<Session> {
        self.open("session/resume", Some(id)).await
    }

    async fn open(&self, method: &'static str, id: Option<&str>) -> Result<Session> {
        let mut params = self.workspace_params(id)?;
        if (method == "session/load"
            && self.initialization()["agentCapabilities"]["loadSession"] != true)
            || (method == "session/resume" && !self.supports("resume"))
        {
            return Err(Error::Unsupported(method));
        }
        params["mcpServers"] = json!([]);
        let setup = self.request(method, params).await?;
        let id = match id {
            Some(id)
                if setup
                    .get("sessionId")
                    .is_some_and(|returned| returned != id) =>
            {
                return Err(Error::Protocol("reopened session ID"));
            }
            Some(id) => id,
            None => setup["sessionId"]
                .as_str()
                .filter(|id| !id.trim().is_empty())
                .ok_or(Error::Protocol("new session ID"))?,
        };
        Ok(Session(Arc::new(Remote {
            client: self.clone(),
            id: id.to_owned(),
            setup,
            closed: watch::Sender::new(false),
        })))
    }

    async fn request(&self, method: &'static str, params: Value) -> Result<Value> {
        Ok(self.0.connection.request(method, params, None).await?.0)
    }

    /// Retire this connection for all handles and await process tree cleanup.
    pub async fn close(&self) -> Result<()> {
        self.0.connection.close().await
    }
}

struct Remote {
    client: Client,
    id: String,
    setup: Value,
    // Every change cancels the active prompt. True gates calls during and after close.
    closed: watch::Sender<bool>,
}

/// One remote ACP session. Clone to share the same cancellation handle.
#[derive(Clone)]
pub struct Session(Arc<Remote>);

impl Session {
    /// Opaque identifier for a future [Client::load_session].
    pub fn id(&self) -> &str {
        &self.0.id
    }

    /// Original new, load or resume result including any initial configOptions.
    pub fn setup(&self) -> &Value {
        &self.0.setup
    }

    /// Change a select or boolean option. Returns the complete result with refreshed configOptions.
    pub async fn set_config_option(&self, id: &str, value: impl Into<Value>) -> Result<Value> {
        let value = value.into();
        if id.trim().is_empty() || !(value.is_string() || value.is_boolean()) {
            return Err(Error::Invalid("config option"));
        }
        let mut params = json!({"sessionId": self.id(), "configId":id, "value":value});
        if value.is_boolean() {
            params["type"] = json!("boolean");
        }
        let result = self
            .0
            .client
            .0
            .connection
            .request(
                "session/set_config_option",
                params,
                Some(SessionCall::Use(&self.0.closed, None)),
            )
            .await?
            .0;
        if !result["configOptions"].is_array() {
            return Err(Error::Protocol("configuration response"));
        }
        Ok(result)
    }

    /// Send text and return the complete prompt result including stopReason.
    /// Updates stream separately. Dropping this future requests cancellation.
    pub async fn prompt(&self, text: &str) -> Result<Value> {
        Ok(self.run(text, None, None).await?.0)
    }

    async fn run(
        &self,
        text: &str,
        cancellation: Option<kuku::ToolCancellation>,
        limit: Option<usize>,
    ) -> Result<(Value, tool::Output)> {
        let params = json!({"sessionId":self.id(), "prompt":[{"type":"text","text":text}]});
        self.0
            .client
            .0
            .connection
            .request(
                "session/prompt",
                params,
                Some(SessionCall::Use(
                    &self.0.closed,
                    Some(Prompt {
                        session_id: self.id().to_owned(),
                        cancellation,
                        limit,
                    }),
                )),
            )
            .await
    }

    /// Request cancellation of the active prompt on this handle. The original
    /// prompt result confirms how it stopped. An idle cancellation has no effect.
    pub async fn cancel(&self) -> Result<()> {
        self.0.closed.send_modify(|_| {});
        Ok(())
    }

    /// Retire this handle and its clones, cancel its active prompt and ask the
    /// peer to release the session. Other sessions keep using the connection.
    pub async fn close(&self) -> Result<()> {
        if !self.0.client.supports("close") {
            return Err(Error::Unsupported("session/close"));
        }
        self.0
            .client
            .0
            .connection
            .request(
                "session/close",
                json!({"sessionId": self.id()}),
                Some(SessionCall::Close(&self.0.closed)),
            )
            .await?;
        Ok(())
    }
}
