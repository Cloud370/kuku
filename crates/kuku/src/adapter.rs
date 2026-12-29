//! Host-provided model transports and tools using the Session execution boundary.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures_core::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::{ProviderFormat, RequestedOutput};

use crate::permission::ToolAuthorization;
pub use crate::provider::{
    DiscoveredModel, EstimateBasis, ModelListTarget, ModelTrial, Probe, ProbeBatch, ProbeProgress,
    ProbeResult, ProbeRow, ReasoningCheck, ReasoningCheckResult, RequestCost, RouteQuote,
    SetupApiEvidence, SetupTextCheck, TRIAL_OUTPUT_TOKENS, TrialResult, TrialSelection,
    discover_models, model_list_targets, openrouter_quote_url, openrouter_quotes,
    plan_model_trials, route_quote_for_display, setup_api_candidates, setup_endpoint_format,
    setup_model_list_targets, setup_requires_responses_for_tools, trial_model,
    trial_model_with_route_request,
};
use crate::{ProviderCapabilities, ProviderSettings, Result};

pub use crate::provider::chunk::ProviderChunk as ModelEvent;
pub use crate::provider::subscription::{
    SubscriptionAccountInfo, SubscriptionLogin, SubscriptionLoginProgress, SubscriptionLoginResult,
    SubscriptionStatus, sign_out_subscription, subscription_account_info,
    subscription_display_label,
};

/// An asynchronous host operation which retains its borrowed adapter until completion.
pub type AdapterFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

/// Normalized model events. Finish all content and calls before the stop reason.
/// Emit `ModelEvent::StreamEnd` last and then close the stream. A premature
/// close leaves an incomplete response and does not dispatch proposed calls.
pub type ModelStream = Pin<Box<dyn Stream<Item = Result<ModelEvent>> + Send>>;

/// Frozen wire request without authentication headers. Treat the exact URL and
/// request body as private, including any credentials in a custom endpoint.
#[derive(Clone)]
pub struct ModelRequest {
    /// Owning session identity.
    pub session_id: String,
    /// Acting agent's stable address.
    pub agent: String,
    /// Owning turn identity.
    pub turn: u64,
    /// Request identity scoped to the owning Agent and Turn.
    pub request_id: String,
    /// Independently configured connection name.
    pub connection: String,
    /// Selected wire protocol.
    pub protocol: ProviderFormat,
    /// Selected model identifier.
    pub model: String,
    /// Prepared request URL, without authentication headers.
    pub endpoint: String,
    /// Exact prepared request body, already checked against the request byte limit.
    pub body: Value,
    /// Requested and effective reasoning/service settings.
    pub settings: ProviderSettings,
    /// Stable provider correlation identifier, when supplied.
    pub correlation_id: Option<String>,
}

impl fmt::Debug for ModelRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelRequest")
            .field("request_id", &self.request_id)
            .field("connection", &self.connection)
            .field("protocol", &self.protocol)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// Replace the default HTTP transport while preserving preparation, limits and persistence.
pub trait ModelAdapter: std::fmt::Debug + Send + Sync {
    /// Start a normalized stream. Dropping this future or stream must release its resources.
    fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream>;
}

/// Declared side effects used for policy and workspace ordering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAccess {
    /// Reads without joining the Agent's ordered workspace group; may overlap other tools.
    Read,
    /// Mutates state and joins the Agent's ordered workspace action group.
    Write,
    /// Starts external actions and joins the Agent's ordered workspace action group.
    Execute,
}

/// The exact destination of an MCP action. These identifiers appear in receipts.
/// Use a non-secret account or deployment identifier that changes with the authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpBinding {
    /// Stable local server key.
    pub server: String,
    /// Original, case-sensitive name sent to the server.
    pub tool: String,
    /// Account and service scope, without credentials.
    pub scope: String,
}

pub(crate) fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

impl McpBinding {
    /// Whether the server key can form an unambiguous MCP tool name.
    pub fn valid_server(key: &str) -> bool {
        valid_tool_name(key)
            && key.len() <= 64
            && !key.contains('.')
            && !key.contains("__")
            && !key.ends_with('_')
    }

    pub(crate) fn valid_scope(scope: &str) -> bool {
        !scope.trim().is_empty() && scope.len() <= 256 && !scope.chars().any(char::is_control)
    }

    pub(crate) fn name(&self) -> String {
        format!("mcp__{}__{}", self.server, self.tool)
    }
}

/// An immutable tool definition for one catalog revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Unique tool name; built-in tool names cannot be replaced.
    pub name: String,
    /// Model-visible description.
    pub description: String,
    /// JSON object describing accepted arguments.
    pub input_schema: Value,
    /// Declared side effects and ordering.
    pub access: ToolAccess,
    /// Maximum bytes in the first model-visible result, including its output reference.
    pub max_result_bytes: usize,
    /// Offer the tool by name through discovery instead of declaring its entire schema.
    pub deferred: bool,
    /// Allow the Agent to compose this action in QuickJS when run_js is selected.
    pub scriptable: bool,
    /// Exact remote destination for MCP tools.
    pub binding: Option<McpBinding>,
}

impl ToolSpec {
    /// Define a tool with a 16 KiB first result view.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        input_schema: Value,
        access: ToolAccess,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            input_schema,
            access,
            max_result_bytes: 16 * 1024,
            deferred: false,
            scriptable: false,
            binding: None,
        }
    }

    /// Bind this adapter to a remote action and derive its public name.
    /// MCP tools support scripts and are offered through discovery by default.
    #[must_use]
    pub fn mcp(
        mut self,
        server: impl Into<String>,
        tool: impl Into<String>,
        scope: impl Into<String>,
    ) -> Self {
        let binding = McpBinding {
            server: server.into(),
            tool: tool.into(),
            scope: scope.into(),
        };
        self.name = binding.name();
        self.binding = Some(binding);
        self.deferred(true).scriptable(true)
    }

    /// Request deferred exposure. Names unsupported by the wire format always use discovery.
    #[must_use]
    pub fn deferred(mut self, deferred: bool) -> Self {
        self.deferred = deferred;
        self
    }

    /// Opt into the same authorized operations from QuickJS.
    #[must_use]
    pub fn scriptable(mut self, scriptable: bool) -> Self {
        self.scriptable = scriptable;
        self
    }

    /// The Session checks the same limits for discovered and host-supplied tools.
    pub(crate) fn valid(&self) -> bool {
        let name_valid = match &self.binding {
            Some(binding) => {
                McpBinding::valid_server(&binding.server)
                    && McpBinding::valid_scope(&binding.scope)
                    && valid_tool_name(&binding.tool)
                    && self.name == binding.name()
            }
            None => {
                valid_tool_name(&self.name)
                    && !self.name.starts_with("mcp__")
                    && !matches!(
                        self.name.as_str(),
                        "tool_search"
                            | "call_tool"
                            | "methods"
                            | "create_output"
                            | "append_output"
                            | "finish_output"
                            | "__proto__"
                            | "then"
                            | "constructor"
                            | "prototype"
                    )
            }
        };
        name_valid
            && self.description.len() <= 16_384
            && self.input_schema.is_object()
            && (1024..=65_536).contains(&self.max_result_bytes)
            && crate::util::json::write_bounded_json(&self.input_schema, 65_536, std::io::sink())
                .is_ok()
    }

    pub(crate) fn is_deferred(&self) -> bool {
        self.deferred || self.name.len() > 64 || self.name.contains('.')
    }

    pub(crate) fn definition(&self) -> crate::tool::ToolDefinition {
        crate::tool::ToolDefinition {
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
            read_only: self.access == ToolAccess::Read,
            risk: match self.access {
                ToolAccess::Read => "read",
                ToolAccess::Write => "edit",
                ToolAccess::Execute => "execute",
            }
            .into(),
        }
    }
}

/// Cooperative cancellation signal. A tool returns only after cleaning up its owned resources.
#[derive(Debug, Clone)]
pub struct ToolCancellation(pub(crate) tokio::sync::watch::Receiver<bool>);

impl ToolCancellation {
    /// Whether cancellation has already been requested.
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    /// Wait until cancellation is requested, including a request made before this call.
    pub async fn cancelled(&self) {
        let mut receiver = self.0.clone();
        let _ = receiver.wait_for(|cancelled| *cancelled).await;
    }
}

/// Terminal outcome of a host tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    /// Work completed successfully.
    Ok,
    /// Work failed.
    Error,
    /// Work was rejected without dispatching side effects.
    Blocked,
    /// Work was cancelled and cleanup finished.
    Cancelled,
}

impl ToolStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Error => "error",
            Self::Blocked => "blocked",
            Self::Cancelled => "cancelled",
        }
    }
}

/// A tool's result. Content is captured with the same bounded retained-output format as commands.
#[derive(Debug, Clone)]
pub struct ToolOutput {
    /// Terminal outcome.
    pub status: ToolStatus,
    /// Short user-visible summary.
    pub summary: String,
    /// Model-visible content; the SDK persists a bounded first view and retained-output reference.
    pub content: String,
    /// Optional structured result; oversized values are retained in the output instead of the journal.
    pub data: Option<Value>,
    /// The tool may have run, but no terminal outcome was confirmed. Check before retrying.
    pub outcome_unknown: bool,
    /// True only when known resources could not be cleaned up; makes cancel/close fail.
    pub cleanup_incomplete: bool,
}

impl ToolOutput {
    /// Return successful text without additional structured data.
    pub fn success(content: impl Into<String>) -> Self {
        Self {
            status: ToolStatus::Ok,
            summary: "completed".into(),
            content: content.into(),
            data: None,
            outcome_unknown: false,
            cleanup_incomplete: false,
        }
    }
}

/// A host tool executed through the same authorization, persistence, ordering and cleanup slots.
pub trait ToolAdapter: std::fmt::Debug + Send + Sync {
    /// Supply a stable definition when the runtime opens and for pre-dispatch checks.
    /// A change invalidates the existing binding. Keep this operation local and cheap.
    fn definition(&self) -> ToolSpec;

    /// Execute final authorized arguments. On cancellation, finish cleanup before returning.
    fn execute(
        &self,
        action: ToolAuthorization,
        cancellation: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput>;

    /// Execute using the Session's budgets. An embedding may apply these to its own executor.
    fn execute_with_limits(
        &self,
        action: ToolAuthorization,
        cancellation: ToolCancellation,
        _limits: crate::RuntimeLimits,
    ) -> AdapterFuture<'_, ToolOutput> {
        self.execute(action, cancellation)
    }
}

/// A selected capability, including tools reached through `call_tool`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectedTool {
    /// Exact tool name for invocation and discovery.
    pub name: String,
    /// Description for the model.
    pub description: String,
    /// Arguments for direct invocation or the `arguments` field of `call_tool`.
    /// Script methods can have different schemas. Inspect them inside the script.
    pub input_schema: Value,
    /// Whether the model must invoke this tool through `call_tool`.
    pub deferred: bool,
    /// Whether this Agent can call the tool inside `run_js`.
    pub scriptable: bool,
}

/// Effective model and tool selection, inspectable without starting a model or tool.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSelection {
    /// Exact request destination. May contain private paths or query parameters.
    #[serde(default)]
    pub request_url: String,
    /// Selected named connection.
    pub connection: String,
    /// Selected wire protocol.
    pub protocol: ProviderFormat,
    /// Selected model identifier.
    pub model: String,
    /// Total context window configured or declared for the route, if known.
    pub context_window_tokens: Option<u32>,
    /// Configured output limit sent with the request, if any.
    pub max_output_tokens: Option<u32>,
    /// Requested and effective reasoning/service settings.
    pub settings: ProviderSettings,
    /// Declared provider capabilities.
    pub capabilities: ProviderCapabilities,
    /// Whether this Agent's route can send images. The tool list reflects file inspection access.
    #[serde(default)]
    pub image_input: crate::config::ImageInputSupport,
    /// Media requested by the Agent or inherited from the route.
    #[serde(default)]
    pub output: RequestedOutput,
    /// All selected tools, including deferred targets omitted from provider declarations.
    pub tools: Vec<SelectedTool>,
}

impl fmt::Debug for AgentSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AgentSelection")
            .field("connection", &self.connection)
            .field("protocol", &self.protocol)
            .field("model", &self.model)
            .field("tool_count", &self.tools.len())
            .finish_non_exhaustive()
    }
}

impl ProviderCapabilities {
    /// Image input available through the selected runtime adapter.
    pub fn image_input_support(&self, builtin_adapter: bool) -> crate::config::ImageInputSupport {
        use crate::config::ImageInputSupport;

        let Some(modalities) = &self.input_modalities else {
            return ImageInputSupport::Unconfirmed;
        };
        if !modalities.value.iter().any(|modality| modality == "image") {
            return ImageInputSupport::UnsupportedByModel;
        }
        if builtin_adapter && self.media_adapter != crate::config::MediaAdapterSupport::TextOnly {
            ImageInputSupport::Supported
        } else {
            ImageInputSupport::UnsupportedOnRoute
        }
    }
}

/// Effective model settings available to a host before creating an Agent.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSelection {
    /// Exact request destination. May contain private paths or query parameters.
    #[serde(default)]
    pub request_url: String,
    /// Selected named connection.
    pub connection: String,
    /// Selected wire protocol.
    pub protocol: ProviderFormat,
    /// Selected model identifier.
    pub model: String,
    /// Total context window configured or declared for the route, if known.
    pub context_window_tokens: Option<u32>,
    /// Configured output limit sent with the request, if any.
    pub max_output_tokens: Option<u32>,
    /// Requested and effective reasoning and service settings.
    pub settings: ProviderSettings,
    /// Declared capabilities of the selected route.
    pub capabilities: ProviderCapabilities,
    /// Media requested by the Agent or inherited from the route.
    #[serde(default)]
    pub output: RequestedOutput,
}

impl fmt::Debug for ModelSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelSelection")
            .field("connection", &self.connection)
            .field("protocol", &self.protocol)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// Context capacity and policy for the Agent's next new request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextStatus {
    /// Exact route selection used to compute the limit.
    pub route: crate::config::ModelRef,
    /// Explicit Session default, if set.
    pub session_limit_tokens: Option<u32>,
    /// Explicit Agent override, if set.
    pub agent_limit_tokens: Option<u32>,
    /// Input limit requested before applying route constraints.
    pub requested_limit_tokens: u32,
    /// Known total window for this route, including any explicit route cap.
    pub route_context_window_tokens: Option<u32>,
    /// Independently declared maximum input length for this route.
    pub route_max_input_tokens: Option<u32>,
    /// Max input for a new request after reserving room for output and reasoning.
    pub effective_input_limit_tokens: u32,
}

impl ContextStatus {
    pub(crate) fn resolve(
        mut resolved: crate::provider::types::ResolvedProvider,
        session_limit: Option<std::num::NonZeroU32>,
        agent_limit: Option<std::num::NonZeroU32>,
    ) -> Self {
        let session_limit_tokens = session_limit.map(std::num::NonZeroU32::get);
        let agent_limit_tokens = agent_limit.map(std::num::NonZeroU32::get);
        if let Some(tokens) = agent_limit_tokens.or(session_limit_tokens) {
            resolved.max_context_tokens = tokens;
        }
        let headroom = resolved.context_headroom(resolved.max_output_tokens);
        Self {
            route: crate::config::ModelRef::new(resolved.connection_name, resolved.model),
            session_limit_tokens,
            agent_limit_tokens,
            requested_limit_tokens: resolved.max_context_tokens,
            route_context_window_tokens: resolved.route_context_window,
            route_max_input_tokens: resolved.route_max_input_tokens,
            effective_input_limit_tokens: headroom.input_budget(),
        }
    }
}

/// Inspect context capacity for an Agent snapshot without starting the Agent.
pub fn inspect_context(
    config: &crate::config::Config,
    view: &crate::session::AgentView,
) -> Result<ContextStatus> {
    let resolved =
        crate::session::runtime::resolve_agent_model(config, &view.snapshot.config, None)?;
    Ok(ContextStatus::resolve(
        resolved,
        view.session_context_limit,
        view.agent_context_limit,
    ))
}

/// Inspect a draft connection's model capabilities without resolving its credential or sending a request.
pub fn inspect_connection_model(
    connection: &crate::config::ProviderConfig,
    model: &str,
) -> Result<ProviderCapabilities> {
    let endpoint = crate::config::resolve_request_url(
        connection.format,
        &connection.base_url,
        connection.options.endpoint_url.as_deref(),
    )?;
    Ok(crate::provider::capabilities::resolve_capabilities(
        &endpoint,
        model,
        crate::provider::types::ProviderKind::from(connection.format),
        &connection.options,
    ))
}

/// Inspect model settings available locally without dispatching work or resolving credentials.
pub fn inspect_model(
    config: &crate::config::Config,
    selection: &crate::session::AgentConfig,
) -> Result<ModelSelection> {
    let resolved = crate::session::runtime::resolve_agent_model(config, selection, None)?;
    Ok(ModelSelection {
        request_url: crate::provider::prepare::request_url(&resolved)
            .map_err(|failure| crate::Error::InvalidArgument(failure.message))?,
        connection: resolved.connection_name,
        protocol: protocol(resolved.kind),
        model: resolved.model,
        context_window_tokens: resolved.route_context_window,
        max_output_tokens: resolved.max_output_tokens,
        settings: resolved.settings,
        capabilities: resolved.capabilities,
        output: resolved.output,
    })
}

/// Validate a registered model's reusable settings. The configured default must be ready
/// without a request-specific output limit.
pub fn validate_model_config(
    config: &crate::config::Config,
    model: &crate::config::ModelRef,
) -> Result<()> {
    crate::provider::config::validate_model_config(config, model)
}

#[derive(Debug, Clone)]
pub(crate) struct RegisteredTool {
    pub(crate) fingerprint: String,
    pub(crate) spec: Arc<ToolSpec>,
    pub(crate) adapter: Arc<dyn ToolAdapter>,
    pub(crate) mcp: Option<crate::mcp::Registration>,
}

pub(crate) type ToolSnapshot = Arc<std::collections::BTreeMap<String, RegisteredTool>>;

pub(crate) fn protocol(kind: crate::provider::types::ProviderKind) -> ProviderFormat {
    kind.format()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn private_endpoints_survive_transport_but_not_debug_or_config_display() {
        const ENDPOINT: &str = "https://gateway.invalid/private-route?token=private-token";
        const CATALOG: &str = "https://catalog.invalid/private-list?token=private-catalog";
        let raw = crate::config::parse_config_text(&format!(
            r#"
default_model = {{ connection = "gateway", model = "fixture" }}
[provider.gateway]
format = "openai-chat"
api_key = "private-key"
endpoint_url = "{ENDPOINT}"
models_url = "{CATALOG}"
"#
        ))
        .unwrap();
        let config = raw.resolve().unwrap();
        let model = inspect_model(&config, &crate::AgentConfig::default()).unwrap();
        let display = config.redacted_display();
        let gateway = &config.providers["gateway"];
        let options = &gateway.options;
        assert!(!format!("{options:?}").contains("private-"));
        let targets = model_list_targets(gateway, false).unwrap();
        assert_eq!(targets[0].url, CATALOG);
        assert!(!format!("{targets:?}").contains("private-"));
        let mut inferred = gateway.clone();
        inferred.options.models_url = None;
        inferred.options.endpoint_url =
            Some("https://gateway.invalid/private-route/chat/completions".into());
        let targets = setup_model_list_targets(&inferred, false).unwrap();
        assert_eq!(
            targets[0].url,
            "https://gateway.invalid/private-route/models"
        );
        assert!(!format!("{targets:?}").contains("private-"));
        assert!(!format!("{raw:?} {config:?} {display} {model:?}").contains("private-"));
        assert!(display.contains("https://gateway.invalid/[redacted]"));
        assert!(display.contains("https://catalog.invalid/[redacted]"));
        assert_eq!(model.request_url, ENDPOINT);
        let root = tempfile::tempdir().unwrap();
        let mut options = crate::SessionOptions::new(root.path(), root.path().join("data"), config);
        options.config.discovery.auto_discover = false;
        options.model_adapter = Some(Arc::new(CheckEndpoint));
        let session = crate::Session::open(options).await.unwrap();
        session
            .create_agent("create", "main", crate::AgentConfig::default())
            .unwrap();
        let agent = session.agent_selection("main").unwrap();
        assert_eq!(agent.request_url, ENDPOINT);
        assert!(!format!("{agent:?}").contains("private-"));
        session
            .send(crate::Input::new("check", "main", "private-message"))
            .unwrap();
        let snapshot = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            session.wait_for_agent("main"),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            snapshot.status,
            crate::AgentStatus::Idle,
            "{:?}",
            snapshot.last_error
        );
        assert_eq!(snapshot.usage.model_requests, 1);
        session.close().await.unwrap();

        #[derive(Debug)]
        struct CheckEndpoint;

        impl ModelAdapter for CheckEndpoint {
            fn stream(&self, request: ModelRequest) -> AdapterFuture<'_, ModelStream> {
                assert_eq!(request.endpoint, ENDPOINT);
                assert!(request.body.to_string().contains("private-message"));
                assert!(!format!("{request:?}").contains("private-"));
                Box::pin(async move {
                    let events = [
                        ModelEvent::StreamStart {
                            request_id: request.request_id,
                        },
                        ModelEvent::TextDelta {
                            text: "done".into(),
                        },
                        ModelEvent::StopReason {
                            reason: crate::event::ModelStopReason::EndTurn,
                        },
                        ModelEvent::StreamEnd,
                    ];
                    Ok(Box::pin(tokio_stream::iter(events.into_iter().map(Ok))) as ModelStream)
                })
            }
        }
    }
}
