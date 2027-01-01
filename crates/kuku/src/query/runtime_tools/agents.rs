use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::query::types::ToolCall;
use crate::session::runtime::{MAX_AGENT_TITLE_CHARS, task_preview, validate_agent_title};
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{
    Activation, AgentConfig, AgentSnapshot, Error, Input, InputSource, InputTiming,
    OutputReference, Result, Session,
};

use super::{definition, values};

pub(super) fn delegate_definition() -> ToolDefinition {
    definition(
        "delegate",
        "Assign a task in one call. Omit `to` for a new Agent. Use the returned address in `to` for follow-ups. Matching results arrive automatically. To wait, reply in plain text without calling tools.",
        json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "task": {"type": "string", "minLength": 1, "description": "Goal, necessary context and constraints for the recipient."},
                "to": {"type": "string", "minLength": 1, "description": "Existing Agent address. With to, supply only task and optional values."},
                "values": values::handoff_schema(),
                "title": {"type": "string", "minLength": 1, "maxLength": MAX_AGENT_TITLE_CHARS, "description": "Optional short, single-line conversation topic for a new Agent. Use the user's language and keep it useful across follow-ups."},
                "name": {"type": "string", "minLength": 1, "description": "Optional new Agent address. Omit for an automatic name. An occupied name fails."},
                "instructions": {"type": "string", "description": "Standing role or constraints for a new Agent."},
                "tools": {"type": "array", "items": {"type":"string"}, "description":"Omit for the preset's tools or all available tools by default. An explicit list grants exactly those tools. [] allows a plain reply without tools."},
                "preset": {"type": "string", "description": "Configured Agent preset name. Omit to use the Session defaults."},
                "connection": {"type": "string", "description": "Exact configured connection. Set together with model, or omit both for the preset or Session default."},
                "model": {"type": "string", "description": "Exact model ID on that connection. When uncertain, use list_models if available."},
                "reasoning_effort": {"type": "string", "description": "Supported thinking value for the selected route."},
                "service_tier": {"type": "string", "description": "Supported service tier. Omit to inherit. Set only at the user's explicit request."},
                "workspace": {"type": "string", "description": "Existing directory for a new Agent. Use an absolute path or one relative to your workspace. Omit for the Session workspace. Approval binds the resolved directory."}
            },
            "required": ["task"]
        }),
    )
}

pub(super) fn message_definition() -> ToolDefinition {
    definition(
        "send_message",
        "Send a one-way update or correction. No automatic reply. For any task or question needing an answer, use delegate({to, task}).",
        json!({
            "type":"object","additionalProperties":false,
            "properties":{
                "to":{"type":"string","description":"Exact Agent address returned by delegate or list_agents."},
                "message":{"type":"string"},
                "wake":{"type":"boolean","description":"Defaults true and wakes an idle recipient. False queues the message for a later turn without interrupting work."},
                "values":values::handoff_schema()
            },
            "required":["to","message"]
        }),
    )
}

pub(super) fn list_definition() -> ToolDefinition {
    definition(
        "list_agents",
        "List Agent addresses, conversation titles, active delegation excerpts and current states in address order. Continue with after=next_after.",
        json!({"type":"object","properties":{
            "after":{"type":"string","minLength":1},
            "limit":{"type":"integer","minimum":1,"maximum":32,"default":32}
        },"additionalProperties":false}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Delegation {
    task: String,
    to: Option<String>,
    #[serde(default)]
    values: Vec<OutputReference>,
    title: Option<String>,
    name: Option<String>,
    instructions: Option<String>,
    tools: Option<Vec<String>>,
    preset: Option<String>,
    connection: Option<String>,
    model: Option<String>,
    reasoning_effort: Option<String>,
    service_tier: Option<String>,
    workspace: Option<std::path::PathBuf>,
}

impl Delegation {
    fn parse(args: &Value) -> Result<Self> {
        let fields = args
            .as_object()
            .ok_or_else(|| Error::InvalidArgument("delegate arguments must be an object".into()))?;
        let input = Self::deserialize(args)?;
        if input.task.trim().is_empty() {
            return Err(Error::InvalidArgument(
                "delegate requires a nonblank task".into(),
            ));
        }
        if fields.contains_key("to") {
            if input.to.as_deref().is_none_or(|to| to.trim().is_empty()) {
                return Err(Error::InvalidArgument(
                    "to requires an existing Agent address".into(),
                ));
            }
            if fields
                .keys()
                .any(|key| !matches!(key.as_str(), "task" | "to" | "values"))
            {
                return Err(Error::InvalidArgument(
                    "to reuses an existing Agent. Omit title, name and all creation settings."
                        .into(),
                ));
            }
        } else {
            if let Some(title) = &input.title {
                validate_agent_title(title)?;
            }
            if input
                .name
                .as_deref()
                .is_none_or(|name| name.trim().is_empty())
            {
                return Err(Error::InvalidArgument(
                    "name requires a new Agent address".into(),
                ));
            }
            if input.connection.is_some() != input.model.is_some() {
                return Err(Error::InvalidArgument(
                    "tool arguments 'connection' and 'model' must be set together or omitted together".into(),
                ));
            }
        }
        Ok(input)
    }
}

pub(super) fn prepare_delegation(
    session: &Session,
    agent: &str,
    turn: u64,
    workspace: &Path,
    args: &mut Value,
) -> Result<()> {
    if let Some(fields) = args.as_object_mut()
        && !fields.contains_key("to")
    {
        for field in ["preset", "workspace", "reasoning_effort", "service_tier"] {
            if fields
                .get(field)
                .and_then(Value::as_str)
                .is_some_and(|v| v.trim().is_empty())
            {
                fields.remove(field);
            }
        }
        if let Some(path) = fields.get("workspace").and_then(Value::as_str) {
            // Resolve the sender's alias once, before persisting the approval target.
            let target = workspace.join(path).canonicalize().map_err(|error| {
                Error::InvalidArgument(format!(
                    "Cannot resolve delegate workspace {path:?} ({error}). Choose an existing directory."
                ))
            })?;
            if !target.is_dir() {
                return Err(Error::InvalidArgument(format!(
                    "Delegate workspace {path:?} must be an existing directory."
                )));
            }
            fields.insert("workspace".into(), serde_json::to_value(target)?);
        }
        if !fields.contains_key("name") {
            // Turn IDs are Session-wide. Bind the address before authorization so
            // a deferred action cannot silently change targets when it resumes.
            let mut name = format!("agent-{turn}");
            let mut suffix = 1;
            while session.agent(&name).is_ok() {
                suffix += 1;
                name = format!("agent-{turn}-{suffix}");
            }
            fields.insert("name".into(), name.into());
        }
    }
    values::prepare_handoff(session, agent, turn, args)?;
    let input = Delegation::parse(args)?;
    session.validate_input_size(&input.task, &input.values)
}

pub(super) fn changed_delegation_workspace(args: &Value) -> Option<ToolResultEnvelope> {
    let target = Path::new(args.get("workspace")?.as_str()?);
    (!target.canonicalize().is_ok_and(|path| path == target && path.is_dir())).then(|| {
        ToolResultEnvelope::blocked(
            "delegation workspace changed after preparation",
            "The delegation workspace changed or is unavailable. No Agent was created. Verify the directory and submit a new delegation.",
        )
    })
}

pub(super) fn delegate(
    session: &Session,
    agent: &str,
    turn: u64,
    call: &ToolCall,
) -> Result<ToolResultEnvelope> {
    let input = Delegation::parse(&call.args)?;
    let digest = Sha256::digest(format!("tool:{agent}:{turn}:{}", call.id));
    let hash = format!("{digest:x}");
    let key = format!("delegate:{turn}:{}", &hash[..16]);
    let (address, create) = if let Some(to) = input.to {
        (to, None)
    } else {
        let name = input
            .name
            .expect("prepared delegation has a new Agent name");
        let config = AgentConfig {
            instructions: input.instructions,
            tools: input.tools,
            preset: input.preset,
            connection: input.connection,
            model: input.model,
            reasoning_effort: input.reasoning_effort,
            service_tier: input.service_tier,
            workspace: input.workspace,
            ..Default::default()
        };
        (name, Some(config))
    };
    let created = create.is_some();
    let delivered_task = task_preview(&input.task);
    let delivery = Input {
        source: InputSource::Delegation {
            agent: agent.into(),
            request: key.clone(),
        },
        timing: InputTiming::NextTurn,
        activation: Activation::Wake,
        ..Input::new(key, address, input.task)
    };
    let receipt = session.delegate_from_tool(delivery, &input.values, turn, create, input.title)?;
    let recipient = session.agent(&receipt.agent)?;
    let mut summary = json!({
        "agent": receipt.agent, "request": receipt.command_id,
        "created": created, "result_delivery": "automatic", "task_preview": delivered_task,
    });
    add_state(&mut summary, &recipient, recipient.permission.is_some());
    let config = recipient.config;
    let workspace = session
        .workspace_for(&config)
        .to_string_lossy()
        .into_owned();
    let preset = config.preset.clone();
    let selection = session.selection_for_config(&receipt.agent, config).ok();
    let mut result = summary.clone();
    result["event_id"] = receipt.event_id.into();
    result["workspace"] = workspace.into();
    if let Some(selection) = selection {
        result["effective_tools"] = json!(
            selection
                .tools
                .iter()
                .map(|tool| &tool.name)
                .collect::<Vec<_>>()
        );
        let mut route = json!({
            "preset": preset, "connection": selection.connection, "model": selection.model,
            "reasoning_effort": selection.settings.reasoning_effort.or_else(|| selection.capabilities.reasoning_default.map(|level| level.value)),
            "service_tier": selection.settings.service_tier,
        });
        summary["model_selection"] = route.clone();
        summary["view_image"] = selection
            .tools
            .iter()
            .any(|tool| tool.name == "view_image")
            .into();
        route["input_modalities"] = json!(
            selection
                .capabilities
                .input_modalities
                .map(|entry| entry.value)
        );
        route["output_modalities"] = json!(
            selection
                .capabilities
                .output_modalities
                .map(|entry| entry.value)
        );
        route["effective_input_modalities"] = json!(selection.image_input.modalities());
        route["output"] = json!(selection.output);
        route["image_input"] = json!(selection.image_input);
        result["model_selection"] = route;
    }
    Ok(ToolResultEnvelope::ok(
        "task delivered",
        crate::query::helpers::model_json(&summary),
        result,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Message {
    to: String,
    message: String,
    wake: Option<bool>,
    #[serde(default)]
    values: Vec<OutputReference>,
}

pub(super) fn send_message(
    session: &Session,
    agent: &str,
    turn: u64,
    call: &ToolCall,
) -> Result<Value> {
    let args = Message::deserialize(&call.args)?;
    let (activation, timing) = if args.wake == Some(false) {
        (Activation::Enqueue, InputTiming::NextTurn)
    } else {
        (Activation::Wake, InputTiming::NextStep)
    };
    let input = Input {
        source: InputSource::Agent(agent.into()),
        activation,
        timing,
        correlation: Some(call.id.clone()),
        ..Input::new(
            format!("tool:{agent}:{turn}:{}", call.id),
            args.to,
            args.message,
        )
    };
    Ok(serde_json::to_value(
        session.send_with_values(input, &args.values)?,
    )?)
}

pub(super) fn list(session: &Session, args: &Value) -> Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Page {
        after: Option<String>,
        limit: Option<usize>,
    }
    let page = Page::deserialize(args)
        .map_err(|error| Error::InvalidArgument(format!("list_agents: {error}")))?;
    if let Some(after) = &page.after {
        crate::conversation::address::validate_address(after).map_err(Error::InvalidArgument)?;
    }
    let limit = page.limit.unwrap_or(32);
    if !(1..=32).contains(&limit) {
        return Err(Error::InvalidArgument(
            "list_agents limit must be 1-32".into(),
        ));
    }
    let (agents, next) = session.agent_page(page.after.as_deref().unwrap_or(""), limit, listing);
    Ok(json!({"agents":agents,"has_more":next.is_some(),"next_after":next}))
}

fn listing(agent: &AgentSnapshot, needs_approval: bool) -> Value {
    let mut item = json!({"address": agent.address});
    add_state(&mut item, agent, needs_approval);
    item
}

fn add_state(item: &mut Value, agent: &AgentSnapshot, needs_approval: bool) {
    item["status"] = json!(agent.status);
    if let Some(title) = &agent.title {
        item["title"] = json!(title);
    }
    if let Some(assignment) = &agent.assignment {
        item["assignment"] = json!(assignment);
        if let Some(task) = &agent.assignment_task {
            item["assignment_task"] = json!(task);
        }
    }
    if agent.pending_inputs > 0 {
        item["pending_inputs"] = agent.pending_inputs.into();
    }
    if needs_approval {
        item["needs_approval"] = true.into();
    }
    if agent.questions.iter().any(|q| q.required) {
        item["needs_reply"] = true.into();
    }
    if let Some(error) = &agent.last_error {
        let end = error.floor_char_boundary(256);
        item["last_error"] = error[..end].into();
        if end < error.len() {
            item["error_truncated"] = true.into();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn agents_continue_after_the_last_visible_address() {
        let dir = tempfile::tempdir().unwrap();
        let session = Session::open(crate::SessionOptions::new(
            dir.path(),
            dir.path().join("data"),
            crate::config::test_config(),
        ))
        .await
        .unwrap();
        for name in ["main", "amy", "will"] {
            session
                .create_agent(name, name, AgentConfig::default())
                .unwrap();
        }
        let page = list(&session, &json!({"limit":2})).unwrap();
        let mut amy = session.agent("amy").unwrap();
        amy.last_output = Some("Result of an earlier task".into());
        assert_eq!(
            listing(&amy, false),
            json!({"address":"amy","status":"idle"})
        );
        assert_eq!(page["agents"][0]["address"], "amy");
        assert_eq!(page["next_after"], "main");
        assert_eq!(page["has_more"], true);
        let last = list(&session, &json!({"after":page["next_after"]})).unwrap();
        assert_eq!(last["agents"][0]["address"], "will");
        assert_eq!(last["has_more"], false);
        assert!(list(&session, &json!({"limit":0})).is_err());
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn preparation_binds_a_free_address_and_preserves_tool_choices() {
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let mut options =
            crate::SessionOptions::new(workspace.path(), data.path(), crate::config::test_config());
        options.limits.max_input_bytes = 16;
        let session = Session::open(options).await.unwrap();
        session
            .create_agent("main", "main", AgentConfig::default())
            .unwrap();
        session
            .create_agent("reserved", "agent-9", AgentConfig::default())
            .unwrap();
        let mut args = json!({
            "task":"Review", "title":"模块复核", "instructions":"", "tools":[], "preset":" ", "workspace":""
        });
        prepare_delegation(&session, "main", 9, workspace.path(), &mut args).unwrap();
        let prepared = Delegation::parse(&args).unwrap();
        assert_eq!(prepared.name.as_deref(), Some("agent-9-2"));
        assert_eq!(prepared.title.as_deref(), Some("模块复核"));
        assert_eq!(prepared.instructions.as_deref(), Some(""));
        assert_eq!(prepared.tools, Some(Vec::new()));
        assert_eq!(prepared.preset, None);
        assert_eq!(prepared.workspace, None);

        // Another caller claims the address while authorization is pending.
        session
            .create_agent("claimed", "agent-9-2", AgentConfig::default())
            .unwrap();
        let call = ToolCall {
            id: "delayed".into(),
            name: "delegate".into(),
            args,
            index: 0,
        };
        assert!(delegate(&session, "main", 9, &call).is_err());
        assert_eq!(session.agent("agent-9-2").unwrap().pending_inputs, 0);
        assert_eq!(session.agents().len(), 3);
        let mut too_long = json!({"task": "a".repeat(17)});
        assert!(prepare_delegation(&session, "main", 9, workspace.path(), &mut too_long).is_err());
        session.close().await.unwrap();
    }

    #[tokio::test]
    async fn delegation_requires_an_existing_directory_relative_to_the_sender() {
        let root = tempfile::tempdir().unwrap();
        let sender = root.path().join("sender");
        let target = sender.join("review");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(sender.join("file"), "not a directory").unwrap();
        let session = Session::open(crate::SessionOptions::new(
            root.path(),
            root.path().join("data"),
            crate::config::test_config(),
        ))
        .await
        .unwrap();
        for path in ["file", "missing"] {
            let mut args = json!({"name":"worker","task":"Review","workspace":path});
            let error = prepare_delegation(&session, "main", 9, &sender, &mut args).unwrap_err();
            assert!(error.to_string().contains("workspace"), "{error}");
        }
        let mut args = json!({"name":"worker","task":"Review","workspace":"review"});
        prepare_delegation(&session, "main", 9, &sender, &mut args).unwrap();
        assert_eq!(args["workspace"], json!(target.canonicalize().unwrap()));
        session.close().await.unwrap();
    }

    #[test]
    fn existing_agents_only_accept_the_task_and_selected_values() {
        let input =
            Delegation::parse(&json!({"to":"reviewer","task":"Check the patch","values":[]}))
                .unwrap();
        assert_eq!(input.to.as_deref(), Some("reviewer"));
        for invalid in [
            json!({"to":"reviewer","task":"Review","title":"A new topic"}),
            json!({"to":"reviewer","task":"Review","title":null}),
            json!({"name":"reviewer","task":"Review","title":" "}),
            json!({"name":"reviewer","task":"Review","title":"one\ntwo"}),
            json!({"name":"reviewer","task":"Review","title":"查".repeat(MAX_AGENT_TITLE_CHARS + 1)}),
            json!({"name":"worker","to":"reviewer","task":"Review"}),
            json!({"to":"reviewer","task":"Review","tools":[]}),
            json!({"to":"reviewer","task":"Review","preset":""}),
            json!({"to":"reviewer","task":"Review","instructions":"override"}),
            json!({"to":"reviewer","task":"Review","connection":"route","model":"model"}),
            json!({"to":null,"task":"Review"}),
            json!({"to":" ","task":"Review"}),
            json!({"name":" ","task":"Review"}),
            json!({"name":"worker","task":" "}),
            json!({"name":"worker","task":"Review","connection":"route"}),
            json!({"name":"worker","task":"Review","model":"vendor/exact-model"}),
            json!({"name":"worker","task":"Review","no_agents":true}),
            json!({"name":"worker","task":"Review","wake":false}),
        ] {
            assert!(Delegation::parse(&invalid).is_err(), "{invalid}");
        }
    }
}
