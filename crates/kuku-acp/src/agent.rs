//! Connection-scoped ACP routing. Only the SDK advances or commits a Turn.
mod approval;
mod prompt;
mod setup;
mod v2;

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kuku::config::Config;
use kuku::permission::PermissionMode;
use kuku::{Input, InputStatus, Session};
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncWrite};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::timeout;

use self::prompt::content;
pub(crate) use self::prompt::content::replay_image;
use crate::{updates::Updates, wire};

const MAIN: &str = "main";
const MISSING: Fault = Fault(-32002, "Session not found");
const INVALID: Fault = Fault(-32602, "Invalid parameters");
const BUSY: Fault = Fault(-32600, "A prompt is already running for this session");
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const EOF_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
struct Fault(i32, &'static str);
type Response = Result<Value, Fault>;
impl From<kuku::Error> for Fault {
    fn from(_: kuku::Error) -> Self {
        Self(-32603, "Session operation failed")
    }
}

fn field<'a>(o: &'a Value, name: &str) -> Result<&'a str, Fault> {
    o[name].as_str().filter(|s| !s.is_empty()).ok_or(INVALID)
}

fn command_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let nanos = std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_nanos();
    format!("acp-{nanos}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Local policy and configuration for one trusted ACP client connection.
/// Sessions share the normal kuku data directory and exclusive journal locks.
pub struct Agent {
    /// The same home directory used by the local kuku service.
    pub data_dir: PathBuf,
    /// Model catalog and credentials resolved by the host.
    pub config: Config,
    /// Only accept this workspace if supplied.
    pub workspace: Option<PathBuf>,
    /// Writes and commands ask the peer by default.
    pub permission_mode: PermissionMode,
    /// Trust this client to launch local MCP subprocesses during setup.
    pub allow_mcp: bool,
}
impl Agent {
    /// Configure a local Agent without starting a server or opening a Session.
    pub fn new(data_dir: impl Into<PathBuf>, config: Config) -> Self {
        Self {
            data_dir: data_dir.into(),
            config,
            workspace: None,
            permission_mode: PermissionMode::Ask,
            allow_mcp: false,
        }
    }
}

#[derive(Clone)]
struct Peer(mpsc::Sender<Value>);

impl Peer {
    async fn send(&self, frame: Value) -> Result<(), Fault> {
        self.0
            .send(frame)
            .await
            .map_err(|_| Fault(-32603, "Connection closed"))
    }
    async fn respond(&self, id: &Value, result: Response) -> Result<(), Fault> {
        self.send(match result {
            Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
            Err(Fault(code, message)) => {
                json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
            }
        })
        .await
    }
    async fn update(&self, session: &str, update: Value) -> Result<(), Fault> {
        self.send(Self::notification(session, update)).await
    }
    fn notification(session: &str, update: Value) -> Value {
        let mut frame =
            json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":session}});
        frame["params"]["update"] = update;
        frame
    }
}

struct Open {
    session: Session,
    cwd: PathBuf,
    // The in-flight prompt owns the cursor and open tool calls until it returns.
    updates: Option<Projection>,
    scripts: approval::Scripts,
    active: Option<Active>,
    driver: Option<v2::Handle>,
}
// A background job can outlive the ACP request. Hand the same cursor back
// to the next prompt only after the idle observer has finished its last batch.
enum Projection {
    Ready(Box<Updates>),
    Watching {
        stop: oneshot::Sender<()>,
        task: JoinHandle<Box<Updates>>,
    },
}

impl Projection {
    fn idle(
        session: &Session,
        peer: &Peer,
        scripts: approval::Scripts,
        mut updates: Box<Updates>,
    ) -> Self {
        if !updates.has_jobs() {
            return Self::Ready(updates);
        }
        let (stop, mut stopped) = oneshot::channel();
        let session = session.clone();
        let peer = peer.clone();
        let task = tokio::spawn(async move {
            let mut observer = session.observe_agent(updates.cursor, MAIN);
            while updates.has_jobs() {
                let event = tokio::select! {
                    biased;
                    _ = &mut stopped => break,
                    event = observer.next() => event,
                };
                let Ok(Some(event)) = event else { break };
                updates.cursor = observer.cursor();
                for frame in scripts.frames(&session, &mut updates, &event) {
                    if peer.send(frame).await.is_err() {
                        return updates;
                    }
                }
            }
            updates
        });
        Self::Watching { stop, task }
    }

    async fn resume(self) -> io::Result<Box<Updates>> {
        match self {
            Self::Ready(updates) => Ok(updates),
            Self::Watching { stop, task } => {
                let _ = stop.send(());
                task.await.map_err(io::Error::other)
            }
        }
    }
}

// One decision can be pending for a prompt. Match the full callback ID,
// so stale decisions cannot fill a mailbox or complete a subsequent request.
type PendingReply = (String, oneshot::Sender<Value>);
#[derive(Clone, Default)]
struct Callback(Arc<Mutex<Option<PendingReply>>>);

impl Callback {
    fn register(&self, id: &str) -> oneshot::Receiver<Value> {
        let (send, receive) = oneshot::channel();
        *self.0.lock().unwrap() = Some((id.to_owned(), send));
        receive
    }

    fn pending(&self, id: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(key, _)| key == id)
    }

    fn take(&self, id: &Value) -> Option<oneshot::Sender<Value>> {
        self.0
            .lock()
            .unwrap()
            .take_if(|(key, _)| id == key.as_str())
            .map(|(_, tx)| tx)
    }
}

struct Active {
    request: Value,
    command_id: String,
    cancel: Option<oneshot::Sender<()>>,
    closing: Option<Value>,
    reply: Callback,
}
impl Active {
    fn cancel(&mut self) {
        if let Some(tx) = self.cancel.take() {
            let _ = tx.send(());
        }
    }
}

#[derive(Clone)]
struct Host {
    capacity: kuku::WorkspaceExecutionHost,
    agent: Arc<Agent>,
    peer: Peer,
    forms: bool,
    v2: bool,
    channel: Option<String>,
}

struct Setup {
    request: Value,
    reserved: Option<String>,
    result: Result<(Value, Option<Open>), Fault>,
}

type PromptResult = io::Result<(String, Response, Box<Updates>)>;

struct Connection {
    host: Host,
    setup: JoinSet<Setup>,
    reserved: HashSet<String>,
    sessions: HashMap<String, Open>,
    prompts: JoinSet<PromptResult>,
}

/// Serve one newline-delimited JSON-RPC connection until EOF. Stdout is reserved
/// for protocol frames. Closing the connection cancels unfinished work.
pub async fn serve(
    agent: Agent,
    mut reader: impl AsyncBufRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let (tx, mut rx) = mpsc::channel(16);
    let host = Host {
        agent: Arc::new(agent),
        capacity: Default::default(),
        peer: Peer(tx),
        forms: false,
        v2: false,
        channel: None,
    };
    let mut conn = Connection {
        host,
        sessions: HashMap::new(),
        prompts: JoinSet::new(),
        setup: JoinSet::new(),
        reserved: HashSet::new(),
    };
    let drain = async {
        while let Some(frame) = rx.recv().await {
            // A full response queue can block the reader before it sees EOF.
            timeout(WRITE_TIMEOUT, wire::write_frame(&mut writer, &frame)).await??;
        }
        io::Result::Ok(())
    };
    tokio::pin!(drain);
    let result = tokio::select! {
        result = conn.run(&mut reader) => result,
        result = &mut drain => {
            conn.shutdown().await;
            return result;
        }
    };
    conn.shutdown().await;
    drop(conn);
    // Report a stalled writer to the host even when stdin closed normally.
    timeout(EOF_DRAIN_TIMEOUT, drain).await??;
    result
}

impl Connection {
    async fn shutdown(&mut self) {
        self.prompts.shutdown().await;
        self.setup.shutdown().await;
        for (_, entry) in self.sessions.drain() {
            if let Some(driver) = entry.driver {
                driver.abort().await;
            }
            // Aborting the task bypasses Prompt::stop. Only withdraw this
            // connection's unadmitted delivery. An earlier Turn may still
            // be waiting for a decision when the Session is reopened.
            if let Some(active) = entry.active
                && matches!(
                    entry.session.input_status(MAIN, &active.command_id),
                    Ok(InputStatus::Queued)
                )
            {
                let _ = entry
                    .session
                    .withdraw_input(&command_id(), MAIN, &active.command_id);
            }
            let _ = entry.session.close().await;
        }
    }

    async fn run(&mut self, reader: &mut (impl AsyncBufRead + Unpin)) -> io::Result<()> {
        'frames: loop {
            // Preserve the partially read frame when a prompt finishes.
            let read = wire::read_frame(reader);
            tokio::pin!(read);
            let frame = loop {
                tokio::select! {
                    biased;
                    Some(joined) = self.prompts.join_next() => {
                        let (sid, result, updates) = joined.map_err(io::Error::other)??;
                        if let Some(open) = self.sessions.get_mut(&sid)
                            && let Some(active) = open.active.take() {
                            self.host.peer.respond(&active.request, result).await.map_err(disconnected)?;
                            if let Some(id) = active.closing {
                                self.close(&sid, &id);
                            } else {
                                open.updates = Some(Projection::idle(&open.session, &self.host.peer, open.scripts.clone(), updates));
                            }
                        }
                    }
                    Some(joined) = self.setup.join_next() => {
                        let Setup { request, reserved, result } = joined.map_err(io::Error::other)?;
                        if let Some(sid) = reserved {
                            self.reserved.remove(&sid);
                        }
                        let mut ready = None;
                        let result = result.map(|(value, opened)| {
                            if let Some(mut open) = opened {
                                ready = open.driver.as_mut().and_then(|driver| driver.ready.take());
                                self.sessions.insert(open.session.id().to_owned(), open);
                            }
                            value
                        });
                        self.host.peer.respond(&request, result).await.map_err(disconnected)?;
                        if let Some(ready) = ready {
                            let _ = ready.send(());
                        }
                    }
                    frame = &mut read => match frame {
                        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                            self.host.peer.respond(&Value::Null, Err(Fault(-32700, "Parse error")))
                                .await.map_err(disconnected)?;
                            continue 'frames;
                        }
                        frame => break frame?,
                    },
                }
            };
            let Some(frame) = frame else { return Ok(()) };
            let id = &frame["id"];
            if frame["jsonrpc"] != "2.0"
                || (!id.is_null() && !id.is_string() && !id.is_i64() && !id.is_u64())
            {
                self.host
                    .peer
                    .respond(&Value::Null, Err(Fault(-32600, "Invalid request")))
                    .await
                    .map_err(disconnected)?;
                continue;
            }
            let Some(method) = frame["method"].as_str() else {
                if frame.get("method").is_some()
                    || frame.get("result").is_some() == frame.get("error").is_some()
                {
                    self.host
                        .peer
                        .respond(&Value::Null, Err(Fault(-32600, "Invalid request")))
                        .await
                        .map_err(disconnected)?;
                    continue;
                }
                if let Some(reply) = self
                    .sessions
                    .values()
                    .filter_map(|s| s.active.as_ref())
                    .filter(|a| a.cancel.is_some())
                    .find_map(|a| a.reply.take(id))
                {
                    let _ = reply.send(frame);
                } else if let Some(id) = id.as_str() {
                    for open in self.sessions.values() {
                        if let Some(driver) = &open.driver {
                            if driver.reply.pending(id) || open.scripts.pending(id) {
                                driver.decision(frame).await.map_err(disconnected)?;
                                break;
                            }
                            continue;
                        }
                        if open.active.as_ref().is_some_and(|a| a.closing.is_some()) {
                            continue;
                        }
                        let cancelling = open.active.as_ref().is_some_and(|a| a.cancel.is_none());
                        if open
                            .scripts
                            .reply(&open.session, id, &frame, cancelling)
                            .map_err(io::Error::other)?
                        {
                            break;
                        }
                    }
                }
                continue;
            };
            let params = &frame["params"];
            if id.is_null() {
                self.notify(method, params).await;
                continue;
            }
            let result = match self.dispatch(method, params, id).await {
                Ok(None) => continue,
                Ok(Some(v)) => Ok(v),
                Err(err) => Err(err),
            };
            self.host
                .peer
                .respond(id, result)
                .await
                .map_err(disconnected)?;
        }
    }

    async fn notify(&mut self, method: &str, params: &Value) {
        if self.host.v2 {
            match method {
                "session/cancel" => {
                    if let Some(driver) = params["sessionId"]
                        .as_str()
                        .and_then(|sid| self.sessions.get(sid))
                        .and_then(|s| s.driver.as_ref())
                    {
                        driver.cancel(None).await;
                    }
                }
                "$/cancel_request" if !params["requestId"].is_null() => {
                    for driver in self.sessions.values().filter_map(|s| s.driver.as_ref()) {
                        driver.cancel(Some(params["requestId"].clone())).await;
                    }
                }
                _ => {}
            }
            return;
        }
        match method {
            "session/cancel" => {
                if let Some(active) = params["sessionId"]
                    .as_str()
                    .and_then(|id| self.sessions.get_mut(id))
                    .and_then(|o| o.active.as_mut())
                {
                    active.cancel();
                }
            }
            "$/cancel_request" => {
                for a in self.sessions.values_mut().filter_map(|s| s.active.as_mut()) {
                    if a.request == params["requestId"] {
                        a.cancel();
                    }
                }
            }
            _ => {}
        }
    }

    async fn dispatch(
        &mut self,
        method: &str,
        params: &Value,
        id: &Value,
    ) -> Result<Option<Value>, Fault> {
        if method == "initialize" {
            if self.host.channel.is_some()
                || params["protocolVersion"].as_u64().is_none_or(|n| n == 0)
            {
                return Err(INVALID);
            }
            self.host.v2 = params["protocolVersion"].as_u64() >= Some(2);
            let info = if self.host.v2 { "info" } else { "clientInfo" };
            self.host.channel = Some(
                params[info]["name"]
                    .as_str()
                    .filter(|name| Input::validate_channel(name).is_ok())
                    .unwrap_or("ACP")
                    .to_owned(),
            );
            if self.host.v2 {
                self.host.forms = params["capabilities"]["elicitation"]["form"].is_object();
                return Ok(Some(v2::initialize(&self.host.agent)));
            }
            self.host.forms = params["clientCapabilities"]["elicitation"]["form"].is_object();
            return Ok(Some(json!({
                "protocolVersion":1,"agentInfo":{"name":"kuku","title":"kuku","version":kuku::BUILD_VERSION},
                "agentCapabilities":{
                    "loadSession":true,
                    "promptCapabilities":content::capabilities(&self.host.agent.config),
                    "sessionCapabilities":{"options":{},"list":{},"resume":{},"close":{},"systemPrompt":{}}
                },
                "authMethods":[]
            })));
        }
        let channel = self
            .host
            .channel
            .clone()
            .ok_or(Fault(-32600, "Initialize before opening a session"))?;
        if self.host.v2 {
            match method {
                "session/load" => return Err(Fault(-32601, "Use session/resume with replayFrom")),
                "session/resume"
                    if !params["replayFrom"].is_null()
                        && params["replayFrom"]["type"] != "start" =>
                {
                    return Err(INVALID);
                }
                "session/resume" => {
                    if let Some(open) = self.sessions.get(field(params, "sessionId")?) {
                        self.host.synchronize(open, params, id).await?;
                        return Ok(None);
                    }
                }
                "session/prompt" | "terminal/cancel" | "tool_call/cancel" => {
                    let sid = field(params, "sessionId")?;
                    let driver = self
                        .sessions
                        .get(sid)
                        .and_then(|o| o.driver.as_ref())
                        .ok_or(MISSING)?;
                    driver.request(method, params, id).await?;
                    return Ok(None);
                }
                _ => {}
            }
        }
        let result = match method {
            "session/new" | "session/load" | "session/resume" | "session/options"
            | "session/list" => return self.start_setup(method, params, id),
            "session/close" => {
                let sid = field(params, "sessionId")?;
                if let Some(task) = self.sessions.get_mut(sid).ok_or(MISSING)?.active.as_mut() {
                    if task.closing.is_some() {
                        return Err(BUSY);
                    }
                    task.closing = Some(id.clone());
                    task.cancel();
                    return Ok(None);
                }
                self.close(sid, id);
                return Ok(None);
            }
            "session/set_config_option" => {
                let open = self
                    .sessions
                    .get(field(params, "sessionId")?)
                    .ok_or(MISSING)?;
                if open.active.is_some() {
                    return Err(BUSY);
                }
                let config = self.host.config(open.session.default_model());
                let current = open.session.agent(MAIN)?.config;
                let selected = setup::apply(&config, &current, params, self.host.v2)?;
                if selected != current {
                    open.session
                        .configure_agent(&command_id(), MAIN, selected.clone())?;
                }
                self.host.options(&config, &selected)
            }
            "session/prompt" => {
                let sid = field(params, "sessionId")?.to_owned();
                let open = self.sessions.get_mut(&sid).ok_or(MISSING)?;
                if open.active.is_some() {
                    return Err(BUSY);
                }
                let content = content::parse(params)?;
                let projection = open.updates.take().ok_or(BUSY)?;
                let (stop, cancel) = oneshot::channel();
                let reply = Callback::default();
                let key = command_id();
                let prompt = prompt::Prompt::new(
                    open.session.clone(),
                    self.host.peer.clone(),
                    key.clone(),
                    channel,
                    self.host.forms,
                    reply.clone(),
                    open.scripts.clone(),
                );
                open.active = Some(Active {
                    request: id.clone(),
                    command_id: key,
                    cancel: Some(stop),
                    closing: None,
                    reply,
                });
                self.prompts.spawn(async move {
                    let mut updates = projection.resume().await?;
                    let response = prompt.run(content, &mut updates, cancel).await;
                    Ok((sid, response, updates))
                });
                return Ok(None);
            }
            _ => return Err(Fault(-32601, "Method not found")),
        };
        Ok(Some(result))
    }
    fn close(&mut self, sid: &str, id: &Value) {
        let Some(open) = self.sessions.remove(sid) else {
            return;
        };
        self.reserved.insert(sid.to_owned());
        let request = id.clone();
        let peer = self.host.peer.clone();
        self.setup.spawn(async move {
            if let Some(driver) = open.driver {
                driver.close().await;
            }
            if let Some(projection) = open.updates {
                let _ = projection.resume().await;
            }
            open.scripts.close(&peer).await;
            let result = open
                .session
                .close()
                .await
                .map(|_| (json!({}), None))
                .map_err(Fault::from);
            Setup {
                request,
                reserved: Some(open.session.id().to_owned()),
                result,
            }
        });
    }
}

fn disconnected(_: Fault) -> io::Error {
    io::ErrorKind::BrokenPipe.into()
}
