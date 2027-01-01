use std::collections::BTreeMap;
use std::sync::Arc;

use crate::adapter::{AgentSelection, RegisteredTool};
use crate::provider::config::{ResolveConfigInput, resolve_config};
use crate::provider::types::ResolvedProvider;
use crate::tool::ToolDefinition;
use crate::{Error, PromptCatalog, Result};

use super::{AgentConfig, Record, Session, SessionOptions};

fn selected(config: &AgentConfig, tool: &RegisteredTool) -> bool {
    config
        .tools
        .as_ref()
        .is_none_or(|names| names.contains(&tool.spec.name))
}

fn session_tools(skills_enabled: bool) -> impl Iterator<Item = ToolDefinition> {
    crate::tool::registry::session_registry(skills_enabled)
        .into_iter()
        .chain(crate::query::runtime_tool_definitions())
}

pub(super) fn register_tools(options: &SessionOptions) -> Result<BTreeMap<String, RegisteredTool>> {
    if options.tools.is_empty() {
        return Ok(BTreeMap::new());
    }
    if options.tools.len() > 128 {
        return Err(Error::InvalidArgument(
            "at most 128 host tools are supported".into(),
        ));
    }
    let reserved = session_tools(true)
        .map(|tool| tool.name)
        .collect::<Vec<_>>();
    let mut tools = BTreeMap::new();
    for adapter in &options.tools {
        let spec = adapter.definition();
        if !spec.valid() {
            return Err(Error::InvalidArgument(format!(
                "invalid host tool definition '{}'",
                spec.name
            )));
        }
        if reserved.contains(&spec.name) || tools.contains_key(&spec.name) {
            return Err(Error::InvalidArgument(format!(
                "duplicate or reserved host tool '{}'",
                spec.name
            )));
        }
        tools.insert(
            spec.name.clone(),
            RegisteredTool {
                fingerprint: crate::util::json::fingerprint(&spec)?,
                spec: Arc::new(spec),
                adapter: adapter.clone(),
                mcp: None,
            },
        );
    }
    Ok(tools)
}

pub(crate) fn resolve_agent_model(
    host_config: &crate::config::Config,
    config: &AgentConfig,
    max_output_tokens_per_request: Option<u32>,
) -> Result<ResolvedProvider> {
    let resolved = resolve_config(
        host_config,
        ResolveConfigInput {
            connection: config.connection.clone(),
            model: config.model.clone(),
            reasoning_effort: config.reasoning_effort.clone(),
            output: config.output,
            service_tier: config.service_tier.clone(),
            max_output_tokens: config.max_output_tokens,
            max_output_tokens_per_request,
        },
    )?;
    // Hosts can inspect a route before creating the journal. Apply the same
    // Agent field bounds to an inherited default and an explicit selection.
    crate::agent::definition::validate_selection(
        None,
        &[
            Some(&resolved.connection_name),
            Some(&resolved.model),
            config.reasoning_effort.as_deref(),
            config.service_tier.as_deref(),
        ],
        &[],
    )
    .map_err(|message| Error::InvalidArgument(message.into()))?;
    Ok(resolved)
}

pub(super) fn validate_initial_model(
    options: &SessionOptions,
    config: &AgentConfig,
    has_images: bool,
) -> Result<()> {
    let config = resolve_defaults(options, config.clone(), || Ok(None))?;
    let resolved = resolve_agent_model(
        &options.model_config(),
        &config,
        options.limits.max_output_tokens_per_request,
    )?;
    if has_images {
        super::media::require_image_input(&resolved, options.model_adapter.is_none())?;
    }
    Ok(())
}

impl SessionOptions {
    /// Command approvals bind to this same Host fact even though it is
    /// intentionally excluded from the model's frozen tool definitions.
    pub(crate) fn config_cli_invocation(&self) -> Option<String> {
        let program = self.managed_cli.as_deref()?;
        if !program.is_absolute() || !self.data_dir.is_absolute() {
            return None;
        }
        Some(serde_json::json!({
            "program": program.to_str()?,
            "args": ["--require-build", crate::BUILD_VERSION, "--data-dir", self.data_dir.to_str()?]
        }).to_string())
    }

    pub(crate) fn config_cli_guidance(
        &self,
        registry: &[ToolDefinition],
        catalog: &PromptCatalog,
    ) -> Result<Option<String>> {
        if !registry.iter().any(|tool| tool.name == "run_command") {
            return Ok(None);
        }
        let invocation = self.config_cli_invocation();
        let guidance = catalog.render("tools/config-cli.md", minijinja::context! { invocation })?;
        Ok(Some(guidance.trim().to_owned()))
    }
}

impl Session {
    pub(super) fn with_current_tools(&self) -> Self {
        let mut session = self.clone();
        if let Some(catalog) = &self.inner.mcp_catalog {
            session.tool_adapters = catalog.current();
        }
        session
    }

    pub(super) fn with_turn_tools(
        &self,
        address: &str,
        execution: u64,
        turn: u64,
        config: &AgentConfig,
    ) -> Result<Self> {
        let mut session = self.clone();
        if let Some(catalog) = &self.inner.mcp_catalog {
            let mut state = self.inner.state.lock().unwrap();
            let agent = self.executing_turn(&state, address, execution, turn)?;
            if let Some(tools) = &agent.turn_tools {
                session.tool_adapters = Arc::clone(tools);
                return Ok(session);
            }
            let tools = catalog.current();
            let definitions: BTreeMap<_, _> = tools
                .values()
                .filter(|tool| tool.spec.binding.is_some() && selected(config, tool))
                .map(|tool| (tool.spec.name.clone(), tool.fingerprint.clone()))
                .collect();
            if !definitions.is_empty() {
                self.commit(
                    &mut state,
                    Record::McpToolsSelected {
                        address: address.into(),
                        turn,
                        definitions,
                    },
                )?;
            }
            state.agent_mut(address)?.turn_tools = Some(Arc::clone(&tools));
            session.tool_adapters = tools;
        }
        Ok(session)
    }

    /// Inspect context settings for the next request using the current host limits.
    pub fn context_status(&self, view: &super::AgentView) -> Result<crate::adapter::ContextStatus> {
        let resolved = self.resolve_model(&view.snapshot.config)?;
        Ok(crate::adapter::ContextStatus::resolve(
            resolved,
            view.session_context_limit,
            view.agent_context_limit,
        ))
    }

    pub(crate) fn workspace_for<'a>(&'a self, config: &'a AgentConfig) -> &'a std::path::Path {
        config
            .workspace
            .as_deref()
            .unwrap_or(&self.inner.options.workspace)
    }

    /// Inspect model settings available locally and final tools without dispatching work.
    pub fn agent_selection(&self, address: &str) -> Result<AgentSelection> {
        self.inspect_selection(address, None)
    }

    /// Inspect model settings available locally from an Agent snapshot without dispatching work.
    pub fn selection_for_config(
        &self,
        address: &str,
        config: AgentConfig,
    ) -> Result<AgentSelection> {
        self.inspect_selection(address, Some(config))
    }

    fn inspect_selection(
        &self,
        address: &str,
        requested: Option<AgentConfig>,
    ) -> Result<AgentSelection> {
        // Snapshot readers can ask about both the active and pending config.
        // Only the active one is bound to the current Turn's catalog.
        let (config, tools, already_configured) = {
            let state = self.inner.state.lock().unwrap();
            let agent = state.agents.get(address);
            let active = agent.and_then(|agent| agent.snapshot.active_config.as_ref());
            let config = match requested {
                Some(config) => config,
                None => active
                    .unwrap_or(&state.agent(address)?.snapshot.config)
                    .clone(),
            };
            let current = active == Some(&config);
            let tools = agent
                .filter(|_| current)
                .and_then(|agent| agent.turn_tools.clone());
            let configured = current || agent.is_some_and(|agent| agent.snapshot.config == config);
            (config, tools, configured)
        };
        let session = match tools {
            Some(tool_adapters) => Self {
                inner: Arc::clone(&self.inner),
                tool_adapters,
                defer_input_wakes: self.defer_input_wakes,
            },
            None => self.with_current_tools(),
        };
        let config = self.resolve_defaults(address, config)?;
        let resolved = self.resolve_model(&config)?;
        let tools = crate::query::discovery::selection(
            &session,
            &session.selected_tools(address, &config, &resolved, already_configured)?,
        );
        Ok(AgentSelection {
            request_url: crate::provider::prepare::request_url(&resolved)
                .map_err(|failure| Error::InvalidArgument(failure.message))?,
            connection: resolved.connection_name,
            protocol: crate::adapter::protocol(resolved.kind),
            model: resolved.model,
            context_window_tokens: resolved.route_context_window,
            max_output_tokens: resolved.max_output_tokens,
            settings: resolved.settings,
            image_input: resolved
                .capabilities
                .image_input_support(self.inner.options.model_adapter.is_none()),
            capabilities: resolved.capabilities,
            output: resolved.output,
            tools,
        })
    }

    pub(super) fn resolve_defaults(
        &self,
        address: &str,
        config: AgentConfig,
    ) -> Result<AgentConfig> {
        if config.instructions.is_some()
            && config.connection.is_some()
            && config.model.is_some()
            && config.tools.is_some()
        {
            return Ok(config);
        }
        self.resolve_agent_preset(address, config)
    }

    pub(super) fn resolve_agent_preset(
        &self,
        address: &str,
        config: AgentConfig,
    ) -> Result<AgentConfig> {
        resolve_defaults(&self.inner.options, config, || {
            crate::context::runtime::read_frozen_catalog(&self.inner.events_path, address)
        })
    }

    pub(super) fn selected_tools(
        &self,
        address: &str,
        config: &AgentConfig,
        resolved: &ResolvedProvider,
        already_configured: bool,
    ) -> Result<Vec<ToolDefinition>> {
        let disabled_collaboration_tool = |name: &str| {
            config.no_agents && matches!(name, "delegate" | "send_message" | "list_agents")
        };
        let available = session_tools(!config.no_skills)
            .chain(
                self.tool_adapters
                    .values()
                    // Skip unselected external schemas before cloning their JSON trees.
                    .filter(|tool| selected(config, tool))
                    .map(|tool| tool.spec.definition()),
            )
            .filter(|tool| !disabled_collaboration_tool(tool.name.as_str()))
            .filter(|tool| {
                crate::query::runtime_tool_supported(
                    resolved,
                    self.inner.options.model_adapter.is_none(),
                    &tool.name,
                )
            })
            .collect::<Vec<_>>();
        let mut discovery = config.tools.is_none();
        let mut selected_tools = if let Some(selected) = &config.tools {
            for name in selected {
                if disabled_collaboration_tool(name) {
                    return Err(Error::InvalidArgument(format!(
                        "no_agents disables '{name}'. Set no_agents to false or remove '{name}' from tools."
                    )));
                }
                if !available.iter().any(|tool| tool.name == *name) {
                    // A validated allowlist can outlive the entire connection on
                    // reopen. Keep discovery without granting a missing tool.
                    if (already_configured && name.starts_with("mcp__"))
                        || self
                            .inner
                            .options
                            .mcp_servers
                            .iter()
                            .any(|server| server.owns(name))
                    {
                        discovery = true;
                        continue;
                    }
                    return Err(Error::InvalidArgument(format!(
                        "selected tool '{name}' is not available"
                    )));
                }
            }
            available
                .into_iter()
                .filter(|tool| selected.contains(&tool.name))
                .collect()
        } else {
            available
        };
        // Presets can be shared by multiple Agents and reopened with a different
        // host policy. They cannot grant access to a Session capability.
        if address != "main" || !self.inner.options.allow_memory_writes {
            selected_tools.retain(|tool| tool.name != "update_memory");
        }
        crate::query::discovery::install(self, &mut selected_tools, discovery);
        crate::tool::run_js::describe_selected_tools(&mut selected_tools);
        Ok(selected_tools)
    }

    pub(crate) fn current_model_config(&self) -> std::borrow::Cow<'_, crate::config::Config> {
        self.inner.options.model_config()
    }

    pub(super) fn resolve_model(&self, config: &AgentConfig) -> Result<ResolvedProvider> {
        resolve_agent_model(
            &self.current_model_config(),
            config,
            self.inner.options.limits.max_output_tokens_per_request,
        )
    }

    pub(super) fn validate_config(
        &self,
        address: &str,
        mut config: AgentConfig,
    ) -> Result<AgentConfig> {
        crate::agent::definition::validate_selection(
            config.instructions.as_deref(),
            &[config.preset.as_deref(), config.bootstrap_skill.as_deref()],
            config.tools.as_deref().unwrap_or_default(),
        )
        .map_err(|message| Error::InvalidArgument(message.into()))?;
        if config.max_output_tokens == Some(0) {
            return Err(Error::InvalidArgument(
                "max_output_tokens must be positive".into(),
            ));
        }
        if let Some(workspace) = &mut config.workspace {
            // Bind the same absolute directory for authorization, observation
            // and later publication, even if an input alias is retargeted.
            *workspace = workspace
                .canonicalize()
                .map_err(|_| Error::InvalidWorkspacePath(workspace.display().to_string()))?;
        }
        let resolved = self.resolve_model(&config)?;
        self.with_current_tools()
            .selected_tools(address, &config, &resolved, false)?;
        Ok(config)
    }
}

fn resolve_defaults(
    options: &SessionOptions,
    mut config: AgentConfig,
    frozen_catalog: impl FnOnce() -> Result<Option<PromptCatalog>>,
) -> Result<AgentConfig> {
    let Some(preset) = config.preset.clone() else {
        bind_session_model(&mut config, options.config.default_model());
        return Ok(config);
    };
    let catalog = match frozen_catalog()? {
        Some(catalog) => catalog,
        None => match &options.prompts_dir {
            Some(dir) => PromptCatalog::load_from_dir(dir)?,
            None => crate::builtin_prompt_catalog(),
        },
    };
    let registry = crate::agent::registry::AgentRegistry::builder()
        .builtins(&catalog)?
        .build_with_discovery(
            &options.data_dir,
            config.workspace.as_ref().unwrap_or(&options.workspace),
            &options.config.discovery,
        )?
        .build();
    let definition = registry.get(&preset).ok_or_else(|| {
        let guidance = if registry.is_empty() {
            "No Agent presets are available. Omit preset to use defaults.".into()
        } else {
            let examples = registry
                .names()
                .iter()
                .take(8)
                .map(String::as_str)
                .collect::<Vec<_>>();
            format!(
                "Available examples: {}. Omit preset to use defaults.",
                examples.join(", ")
            )
        };
        Error::InvalidArgument(format!("preset '{preset}' was not found. {guidance}"))
    })?;
    if config.connection.is_none() && config.model.is_none() {
        config.connection.clone_from(&definition.connection);
        config.model.clone_from(&definition.model);
    }
    bind_session_model(&mut config, options.config.default_model());
    config.tools.get_or_insert_with(|| definition.tools.clone());
    if config.instructions.is_none() {
        let instructions = if definition.source
            == crate::agent::definition::DefinitionSource::Builtin
        {
            let rendered = catalog.render(&format!("agents/{preset}.md"), minijinja::context! {
                agent => minijinja::context! {
                    preset => preset,
                    connection => config.connection.as_deref(),
                    model => config.model.as_deref(),
                },
                configured_tools => minijinja::value::Serde(config.tools.as_deref()),
                workspace_root => config.workspace.as_ref().unwrap_or(&options.workspace).to_string_lossy().as_ref(),
            })?;
            crate::util::yaml::split_yaml_frontmatter(&rendered)
                .1
                .trim()
                .to_owned()
        } else {
            definition.instructions.clone()
        };
        config.instructions = Some(instructions);
    }
    Ok(config)
}

fn bind_session_model(config: &mut AgentConfig, default: &crate::config::ModelRef) {
    if config.connection.is_none() && config.model.is_none() {
        config.connection = Some(default.connection.clone());
        config.model = Some(default.model.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn config_cli_guidance_tracks_the_current_host_and_selected_commands() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("service data");
        let cli = root.path().join("CLI {{ literal }} 空格").join("kuku");
        let mut options = SessionOptions::new(root.path(), &data, crate::config::test_config());
        let mut catalog = crate::builtin_prompt_catalog();
        let tools = [
            crate::tool::registry::run_command_definition(),
            crate::tool::run_js::definition(),
        ];
        options.managed_cli = Some(cli.clone());
        let text = options
            .config_cli_guidance(&tools, &catalog)
            .unwrap()
            .unwrap();
        let prefix = text.split_once("invocation prefix: ").unwrap().1;
        let invocation = serde_json::Deserializer::from_str(prefix)
            .into_iter::<Value>()
            .next()
            .unwrap()
            .unwrap();
        assert_eq!(
            invocation,
            json!({"program":cli,"args":["--require-build",crate::BUILD_VERSION,"--data-dir",data]})
        );
        for term in [
            "config validate",
            "config models --discover",
            "config test",
            "--config PATH",
        ] {
            assert!(text.contains(term), "{term}");
        }
        for unavailable in [None, Some("kuku".into())] {
            options.managed_cli = unavailable;
            let text = options
                .config_cli_guidance(&tools, &catalog)
                .unwrap()
                .unwrap();
            assert!(text.contains("No managed kuku CLI"));
            assert!(text.contains("do not guess a binary from PATH"));
        }
        options.managed_cli = Some(cli);
        options.data_dir = "relative".into();
        assert!(options.config_cli_invocation().is_none());
        catalog.tools.get_mut("config-cli").unwrap().text = "{{ unknown }}".into();
        assert!(
            options
                .config_cli_guidance(&tools[1..], &catalog)
                .unwrap()
                .is_none()
        );
        let error = options.config_cli_guidance(&tools, &catalog).unwrap_err();
        assert!(error.to_string().contains("tools/config-cli.md"));
    }

    #[test]
    fn only_a_selected_preset_supplies_a_default_tool_list() {
        let mut options = SessionOptions::new(".", ".", crate::config::test_config());
        options.config.discovery.auto_discover = false;
        let resolve = |preset: Option<&str>, tools| {
            let config = AgentConfig {
                preset: preset.map(str::to_owned),
                tools,
                ..Default::default()
            };
            resolve_defaults(&options, config, || Ok(None))
                .unwrap()
                .tools
        };
        // With no preset, main keeps the Session's dynamic capabilities and host tools.
        assert_eq!(resolve(None, None), None);
        assert_eq!(
            resolve(Some("review"), None).unwrap(),
            [
                "find_files",
                "read_file",
                "search_text",
                "fetch_url",
                "read_output"
            ]
        );
        assert!(resolve(Some("review"), Some(vec![])).unwrap().is_empty());
        assert_eq!(
            resolve(Some("review"), Some(vec!["ask_user".into()])).unwrap(),
            ["ask_user"]
        );
    }
}
