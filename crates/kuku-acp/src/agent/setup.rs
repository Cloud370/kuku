use kuku::permission::{AuthorizationDecision, ToolAuthorization, ToolAuthorizer};
use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kuku::adapter::inspect_model;
use kuku::config::Config;
use kuku::session::paths::session_events_path;
use kuku::{AgentConfig, ModelRef, Session, SessionOptions};
use serde_json::{Value, json};

use super::{
    BUSY, Connection, Fault, Host, INVALID, MAIN, MISSING, Open, Response, Setup, command_id, field,
};
use crate::{mcp, options, updates::Updates};

const MAX_SESSIONS: usize = 16;
const LIST_PAGE: usize = 50;

// ACP setup ignores unavailable choices but must reject malformed or duplicate entries.
fn initial_options(params: &Value, v2: bool) -> Result<Vec<(&str, &str)>, Fault> {
    let Some(entries) = params.get("configOptions") else {
        return Ok(Vec::new());
    };
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for entry in entries.as_array().ok_or(INVALID)? {
        let id = field(entry, "configId")?;
        if !seen.insert(id) {
            return Err(INVALID);
        }
        match entry.get("type").map(Value::as_str) {
            Some(Some("id")) if v2 => selected.push((id, entry["value"].as_str().ok_or(INVALID)?)),
            None | Some(Some("select")) => {
                selected.push((id, entry["value"].as_str().ok_or(INVALID)?))
            }
            Some(Some("boolean")) if entry["value"].is_boolean() => {}
            _ => return Err(INVALID),
        }
    }
    Ok(selected)
}

fn initial_config(
    config: &Config,
    current: &AgentConfig,
    overrides: &[(&str, &str)],
) -> AgentConfig {
    let mut selected = current.clone();
    for &(id, value) in overrides {
        if let Ok(next) = options::select(config, &selected, id, value) {
            selected = next;
        }
    }
    selected
}

pub(super) fn apply(
    config: &Config,
    current: &AgentConfig,
    entry: &Value,
    v2: bool,
) -> Result<AgentConfig, Fault> {
    if entry
        .get("type")
        .is_some_and(|v| v != "select" && !(v2 && v == "id"))
    {
        return Err(INVALID);
    }
    let id = field(entry, "configId")?;
    let value = entry["value"].as_str().ok_or(INVALID)?;
    options::select(config, current, id, value)
        .map_err(|_| Fault(-32602, "Unsupported configuration option or value"))
}

fn host_guidance(params: &Value, forms: bool) -> Result<Option<String>, Fault> {
    let prompt = &params["systemPrompt"];
    let mut parts = Vec::new();
    if !prompt.is_null() {
        if prompt["mode"] != "append" {
            return Err(Fault(-32602, "Only systemPrompt append mode is supported"));
        }
        for block in array(prompt, "content")? {
            if block["type"] != "text" {
                return Err(Fault(-32602, "Only text instructions are supported"));
            }
            parts.push(field(block, "text")?);
        }
        if parts.is_empty() {
            return Err(INVALID);
        }
    }
    if !forms {
        parts.push(include_str!("../../prompts/text-questions.md").trim());
    }
    let hint = parts.join("\n");
    if hint.len() > 4096 || !hint.is_empty() && hint.trim().is_empty() {
        return Err(Fault(
            -32602,
            "Host guidance must be nonblank and fit within 4096 bytes",
        ));
    }
    Ok((!hint.is_empty()).then_some(hint))
}

// A peer that cannot render forms must not acquire an unanswerable wait.
// Normal write approvals are still decided by the Session's permission mode.
#[derive(Debug)]
struct TextQuestions;
impl ToolAuthorizer for TextQuestions {
    fn authorize(&self, action: &ToolAuthorization) -> kuku::Result<AuthorizationDecision> {
        Ok(if action.tool.name == "ask_user" {
            AuthorizationDecision::Deny
        } else {
            AuthorizationDecision::Allow
        })
    }
}

fn dir(path: &Path) -> Result<PathBuf, Fault> {
    if !path.is_absolute() || !path.is_dir() {
        return Err(Fault(-32602, "cwd must be an absolute directory"));
    }
    path.canonicalize().map_err(|_| INVALID)
}

fn array<'a>(object: &'a Value, key: &str) -> Result<&'a [Value], Fault> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(&[]),
        Some(Value::Array(values)) => Ok(values),
        _ => Err(INVALID),
    }
}

impl Connection {
    // MCP discovery, journal replay and closing the writer may all take time.
    // Keep the connection reader available to other prompts and their decisions.
    pub(super) fn start_setup(
        &mut self,
        method: &str,
        params: &Value,
        id: &Value,
    ) -> Result<Option<Value>, Fault> {
        let opens = matches!(method, "session/new" | "session/load" | "session/resume");
        if self.setup.len() >= MAX_SESSIONS
            || opens && self.sessions.len() + self.setup.len() >= MAX_SESSIONS
        {
            return Err(Fault(-32603, "Too many open sessions or pending requests"));
        }
        let mut reserved = None;
        if method != "session/new" && method != "session/list" && !params["sessionId"].is_null() {
            let sid = field(params, "sessionId")?;
            if let Some(open) = self.sessions.get(sid) {
                if self.host.workspace(params)? != open.cwd {
                    return Err(MISSING);
                }
                if opens {
                    return Err(BUSY);
                }
                let config = self.host.config(open.session.default_model());
                return Ok(Some(
                    self.host
                        .options(&config, &open.session.agent(MAIN)?.config),
                ));
            }
            if opens {
                if !self.reserved.insert(sid.to_owned()) {
                    return Err(BUSY);
                }
                reserved = Some(sid.to_owned());
            }
        }
        let host = self.host.clone();
        let (method, params, request) = (method.to_owned(), params.clone(), id.clone());
        self.setup.spawn(async move {
            let result = if method == "session/list" {
                host.list(&params).await.map(|value| (value, None))
            } else {
                host.setup(&method, &params).await
            };
            Setup {
                request,
                reserved,
                result,
            }
        });
        Ok(None)
    }
}

impl Host {
    pub(super) fn options(&self, config: &Config, agent: &AgentConfig) -> Value {
        let mut options = options::config_options(config, agent);
        if self.v2 {
            for entry in &mut options {
                if let Some(id) = entry.as_object_mut().and_then(|o| o.remove("id")) {
                    entry["configId"] = id;
                }
            }
        }
        json!({"configOptions":options})
    }

    pub(super) fn config(&self, default: &ModelRef) -> Cow<'_, Config> {
        let mut config = Cow::Borrowed(&self.agent.config);
        if default != config.default_model() {
            config.to_mut().default_model = default.clone();
        }
        config
    }

    pub(super) async fn synchronize(
        &self,
        open: &Open,
        params: &Value,
        id: &Value,
    ) -> Result<(), Fault> {
        if self.workspace(params)? != open.cwd {
            return Err(MISSING);
        }
        let driver = open.driver.as_ref().ok_or(MISSING)?;
        let servers = array(params, "mcpServers")?;
        let guidance = host_guidance(params, self.forms)?;
        if driver.binding != kuku::util::fingerprint(&(servers, guidance))? {
            return Err(Fault(
                -32602,
                "Close the session before changing MCP servers or system instructions",
            ));
        }
        let config = self.config(open.session.default_model());
        let current = open.session.agent(MAIN)?.config;
        let selected = initial_config(&config, &current, &initial_options(params, true)?);
        if current != selected {
            open.session
                .configure_agent(&command_id(), MAIN, selected.clone())?;
        }
        driver
            .synchronize(
                id,
                self.options(&config, &selected),
                params["replayFrom"]["type"] == "start",
            )
            .await
    }

    fn workspace(&self, params: &Value) -> Result<PathBuf, Fault> {
        let cwd = dir(Path::new(field(params, "cwd")?))?;
        if let Some(root) = &self.agent.workspace
            && dir(root)? != cwd
        {
            return Err(Fault(-32602, "cwd differs from the configured workspace"));
        }
        if !array(params, "additionalDirectories")?.is_empty() {
            return Err(Fault(-32602, "Additional directories are not supported"));
        }
        Ok(cwd)
    }

    async fn setup(&self, method: &str, params: &Value) -> Result<(Value, Option<Open>), Fault> {
        let cwd = self.workspace(params)?;
        let query = method == "session/options";
        let existing = match method {
            "session/options" if params["sessionId"].is_null() => None,
            "session/new" => None,
            _ => Some(field(params, "sessionId")?),
        };
        let path = if let Some(sid) = existing {
            let path = session_events_path(&self.agent.data_dir, &cwd, sid).map_err(|_| INVALID)?;
            if !path.is_file() {
                return Err(MISSING);
            }
            Some(path)
        } else {
            None
        };
        if query {
            let (current, default) = if let Some(path) = path {
                let view = tokio::task::spawn_blocking(move || Session::read_view(&path, MAIN))
                    .await
                    .map_err(|_| MISSING)?
                    .map_err(|_| MISSING)?;
                (view.snapshot.config, view.session_default_model)
            } else {
                (AgentConfig::default(), None)
            };
            let config = self.config(
                default
                    .as_ref()
                    .unwrap_or_else(|| self.agent.config.default_model()),
            );
            return Ok((self.options(&config, &current), None));
        }
        let overrides = initial_options(params, self.v2)?;
        let servers = array(params, "mcpServers")?;
        if !servers.is_empty() && !self.agent.allow_mcp {
            return Err(Fault(
                -32602,
                "Only a trusted client can start local MCP programs. Start kuku acp with --allow-mcp to enable this.",
            ));
        }
        let mut options =
            SessionOptions::new(&cwd, &self.agent.data_dir, self.agent.config.clone());
        options.host_guidance = host_guidance(params, self.forms)?;
        let binding = kuku::util::fingerprint(&(servers, &options.host_guidance))?;
        if !self.forms {
            options.authorizer = Arc::new(TextQuestions);
        }
        options.workspace_host = self.capacity.clone();
        options.session_id = existing.map(str::to_owned);
        options.permission_mode = self.agent.permission_mode;
        options.background_activation = if self.v2 {
            kuku::Activation::Wake
        } else {
            kuku::Activation::Enqueue
        };
        // Opening a new Session writes its first event. Validate the route
        // selected by the client before starting MCP or creating that journal.
        let new_agent = if existing.is_none() {
            let selected = initial_config(&options.config, &AgentConfig::default(), &overrides);
            inspect_model(&options.config, &selected)
                .map_err(|_| Fault(-32603, "Check the selected model configuration"))?;
            Some(selected)
        } else {
            None
        };
        let mut normalized;
        let servers = if self.v2 && !servers.is_empty() {
            normalized = servers.to_vec();
            for server in &mut normalized {
                if server["type"] != "stdio" {
                    return Err(INVALID);
                }
                for key in ["args", "env"] {
                    if server.get(key).is_none() {
                        server[key] = json!([]);
                    }
                }
            }
            normalized.as_slice()
        } else {
            servers
        };
        mcp::install(&mut options, servers)
            .await
            .map_err(|_| Fault(-32602, "Unable to start the requested MCP stdio servers"))?;
        let session = Session::open(options).await?;
        let sid = session.id().to_owned();
        let mut updates = Box::new(Updates::new(cwd.clone()));
        let mut timeline = self.v2.then(|| super::v2::Timeline::new(&cwd));
        updates.v2 = self.v2;
        let result = async {
            let config = self.config(session.default_model());
            if let Some(selected) = new_agent {
                session.create_agent(&command_id(), MAIN, selected)?;
            } else {
                // The writer has restored both the next configuration and
                // any unfinished execution. The SDK stores canonical paths.
                let main = session.agent(MAIN)?;
                for settings in std::iter::once(&main.config).chain(&main.active_config) {
                    if settings
                        .workspace
                        .as_deref()
                        .is_some_and(|path| path != cwd)
                    {
                        return Err(Fault(
                            -32602,
                            "cwd differs from the saved main Agent workspace",
                        ));
                    }
                }
                if self.v2
                    && !self.forms
                    && matches!(
                        session.foreground_wait(MAIN)?,
                        Some(kuku::ForegroundWait::Question { .. })
                    )
                {
                    return Err(Fault(
                        -32603,
                        "The session needs a client with form support",
                    ));
                }
                let selected = initial_config(&config, &main.config, &overrides);
                if selected != main.config {
                    session.configure_agent(&command_id(), MAIN, selected)?;
                }
            }
            let replay = method == "session/load"
                || self.v2 && existing.is_some() && params["replayFrom"]["type"] == "start";
            if replay {
                let (history, _) = session.history_snapshot()?;
                replay_history(
                    &history,
                    &session,
                    &self.peer,
                    &mut updates,
                    timeline.as_mut(),
                )
                .await?;
            } else {
                updates.cursor = session.agent_with_cursor(MAIN)?.1;
                if existing.is_some() {
                    for approval in session.pending_approvals() {
                        updates.resume_approval(&approval);
                    }
                }
            }
            if let Some(timeline) = &mut timeline
                && existing.is_some()
            {
                if replay {
                    self.peer
                        .update(&sid, json!({"sessionUpdate":"replay_complete"}))
                        .await?;
                }
                timeline.snapshot(&session, &self.peer).await?;
            }
            let mut response = self.options(&config, &session.agent(MAIN)?.config);
            if existing.is_none() {
                response["sessionId"] = json!(sid);
            }
            Ok(response)
        }
        .await;
        match result {
            Ok(value) => {
                let scripts = super::approval::Scripts::default();
                let (updates, driver) = match timeline {
                    Some(timeline) => (
                        None,
                        Some(super::v2::Handle::start(
                            self,
                            session.clone(),
                            scripts.clone(),
                            updates,
                            timeline,
                            binding,
                        )),
                    ),
                    None => (Some(super::Projection::Ready(updates)), None),
                };
                Ok((
                    value,
                    Some(Open {
                        session,
                        cwd,
                        updates,
                        scripts,
                        driver,
                        active: None,
                    }),
                ))
            }
            Err(err) => {
                let _ = session.close().await;
                Err(err)
            }
        }
    }

    async fn list(&self, params: &Value) -> Response {
        let workspace = if params["cwd"].is_null() {
            self.agent.workspace.as_deref().map(dir).transpose()?
        } else {
            Some(self.workspace(params)?)
        };
        let offset = if params["cursor"].is_null() {
            0
        } else {
            field(params, "cursor")?
                .parse::<usize>()
                .map_err(|_| INVALID)?
        };
        let data = self.agent.data_dir.clone();
        tokio::task::spawn_blocking(move||{
            let sessions=kuku::session::session_files(&data,workspace.as_deref())?;
            if offset>sessions.len(){return Err(INVALID);}
            let next=offset.saturating_add(LIST_PAGE);
            let mut result=json!({"sessions":sessions.iter().skip(offset).take(LIST_PAGE).map(|file|{
                let s=file.read_summary();
                let mut row=json!({"sessionId":s.session_id,"cwd":s.workspace});
                if !s.title.is_empty(){row["title"]=json!(s.title);}
                if !s.mtime.is_empty(){row["updatedAt"]=json!(s.mtime);}
                row
            }).collect::<Vec<_>>()});
            if next<sessions.len(){result["nextCursor"]=json!(next.to_string());}
            Ok(result)
        }).await.map_err(|_|Fault(-32603,"Could not list sessions"))?
    }
}

pub(super) async fn replay_history(
    history: &kuku::session::SessionHistory,
    session: &Session,
    peer: &super::Peer,
    updates: &mut Updates,
    mut timeline: Option<&mut super::v2::Timeline>,
) -> Result<(), Fault> {
    updates.cursor = history.cursor();
    let mut cursor = 0;
    while cursor < history.cursor() {
        let batch = history.page_after(cursor, 64)?;
        let Some(last) = batch.last() else {
            return Err(Fault(-32603, "Incomplete session history"));
        };
        cursor = last.id;
        for event in batch.iter().filter(|e| history.includes(e)) {
            let mut batch = updates.replay(event, session).await;
            if let Some(timeline) = &mut timeline {
                batch = timeline.project(session.id(), Some(event), batch, true);
            }
            for update in batch {
                peer.update(session.id(), update).await?;
            }
        }
    }
    Ok(())
}
