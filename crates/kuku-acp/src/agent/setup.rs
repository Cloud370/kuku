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
fn initial_options(params: &Value) -> Result<Vec<(&str, &str)>, Fault> {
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
) -> Result<AgentConfig, Fault> {
    if entry.get("type").is_some_and(|v| v != "select") {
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
                    json!({"configOptions":options::config_options(&config,&open.session.agent(MAIN)?.config)}),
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
    pub(super) fn config(&self, default: &ModelRef) -> Cow<'_, Config> {
        let mut config = Cow::Borrowed(&self.agent.config);
        if default != config.default_model() {
            config.to_mut().default_model = default.clone();
        }
        config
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
            return Ok((
                json!({"configOptions":options::config_options(&config,&current)}),
                None,
            ));
        }
        let overrides = initial_options(params)?;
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
        if !self.forms {
            options.authorizer = Arc::new(TextQuestions);
        }
        options.workspace_host = self.capacity.clone();
        options.session_id = existing.map(str::to_owned);
        options.permission_mode = self.agent.permission_mode;
        options.client_handles_approvals = true;
        options.background_activation = kuku::Activation::Enqueue;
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
        mcp::install(&mut options, servers)
            .await
            .map_err(|_| Fault(-32602, "Unable to start the requested MCP stdio servers"))?;
        let session = Session::open(options).await?;
        let sid = session.id().to_owned();
        let mut updates = Box::new(Updates::new(cwd.clone()));
        let result = async {
            let config = self.config(session.default_model());
            if let Some(selected) = new_agent {
                session.create_agent(&command_id(), MAIN, selected)?;
            } else {
                // The writer has restored both the next configuration and
                // any unfinished execution. The SDK stores canonical paths.
                let main = session.agent(MAIN)?;
                for settings in std::iter::once(&main.config).chain(&main.active_config) {
                    if settings.workspace.as_deref().is_some_and(|path| path != cwd) {
                        return Err(Fault(-32602, "cwd differs from the saved main Agent workspace"));
                    }
                }
                let selected = initial_config(&config, &main.config, &overrides);
                if selected != main.config {
                    session.configure_agent(&command_id(), MAIN, selected)?;
                }
            }
            if method=="session/load" {
                let (history,_)=session.history_snapshot()?;
                updates.cursor = history.cursor();
                let mut cursor=0;
                while cursor<history.cursor() {
                    let batch=history.page_after(cursor,64)?;
                    let Some(last)=batch.last() else{break};
                    cursor=last.id;
                    for event in batch.iter().filter(|e|history.includes(e)){
                        for update in updates.replay(event,&session).await{
                            self.peer.update(&sid,update).await?;
                        }
                    }
                }
            } else {
                updates.cursor = session.agent_with_cursor(MAIN)?.1;
                if existing.is_some() {
                    for approval in session.pending_approvals() {
                        updates.resume_approval(&approval);
                    }
                }
            }
            let mut response=json!({"configOptions":options::config_options(&config,&session.agent(MAIN)?.config)});
            if existing.is_none(){response["sessionId"]=json!(sid);}
            Ok(response)
        }.await;
        match result {
            Ok(value) => Ok((
                value,
                Some(Open {
                    session,
                    cwd,
                    updates: Some(super::Projection::Ready(updates)),
                    active: None,
                }),
            )),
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
