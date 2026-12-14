use crate::provider::types::ProviderFailureKind;

#[derive(Debug, thiserror::Error)]
/// All error types produced by the kuku SDK.
pub enum Error {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("time format error: {0}")]
    TimeFormat(#[from] time::error::Format),

    #[error("missing home directory; set KUKU_HOME")]
    MissingHomeDirectory,

    #[error("invalid KUKU_HOME: {0}")]
    InvalidKukuHome(String),

    #[error("invalid event stream: {0}")]
    InvalidEventStream(String),

    #[error("agent wait timed out")]
    AgentWaitTimeout,

    #[error("invalid session id: {0}")]
    InvalidSessionId(String),

    #[error("invalid workspace path: {0}")]
    InvalidWorkspacePath(String),

    #[error("provider error: {message}")]
    Provider {
        kind: ProviderFailureKind,
        message: String,
        provider: Option<String>,
        model: Option<String>,
    },

    #[error("missing provider configuration: {0}")]
    MissingProviderConfig(String),

    #[error("permission request not pending: {0}")]
    PermissionRequestNotPending(String),

    /// The specified question already settled or belongs to another agent.
    #[error("question request not pending: {0}")]
    QuestionRequestNotPending(String),

    /// A committed command identity was reused with different content.
    #[error("command '{0}' was already committed with different content")]
    CommandConflict(String),

    /// The selected input is unavailable for queued replacement.
    #[error("input '{0}' is no longer queued for replacement")]
    InputNotQueued(String),

    /// A session identity was already retained by another creation intent.
    #[error("session '{0}' was already created by a different intent")]
    SessionCreationConflict(String),

    /// The observed execution is no longer available to interrupt.
    #[error("execution {0} is no longer active")]
    ExecutionNotActive(u64),

    /// An output body has been reclaimed or is outside the caller's grants.
    #[error("output '{0}' is unavailable; it may have expired or require an explicit grant")]
    OutputUnavailable(String),

    /// Remaining capture space is too small for the requested output.
    #[error("session output quota reached: {available} bytes available")]
    OutputQuotaExceeded {
        /// Physical bytes available under both the capture and session limits.
        available: u64,
    },

    /// Missing Job or one outside the named Agent's scope.
    #[error("no job '{id}' for agent '{agent}'")]
    JobNotFound { agent: String, id: String },

    #[error("job '{0}' cleanup is unconfirmed and requires review")]
    JobCleanupReviewRequired(String),

    #[error("session closed with unconfirmed cleanup for jobs: {0}")]
    SessionJobCleanupIncomplete(String),

    #[error("interrupted open tool state: {0}")]
    InterruptedOpenTool(String),

    #[error("prompt render error: {0}")]
    PromptRender(String),

    #[error("config: {0}")]
    ConfigLoad(String),

    /// A configuration error with an addressable TOML field.
    #[error("config: {field}: {message}")]
    ConfigField { field: String, message: String },

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("session locked: {session} (holder pid {holder_pid})")]
    SessionLocked {
        session: std::path::PathBuf,
        holder_pid: i32,
    },

    #[error("delegated conversation requested permission: {tool} on {candidate}")]
    DelegatedPermissionRequested { tool: String, candidate: String },

    #[error("plugin manifest error in {0:?}: {1}")]
    PluginManifest(std::path::PathBuf, String),

    #[error("plugin validation: {0}")]
    PluginValidation(String),

    #[error("plugin hook timeout: {0} ({1:?})")]
    PluginHookTimeout(String, std::time::Duration),

    #[error("plugin hook spawn error in {0:?}: {1}")]
    PluginHookSpawn(std::path::PathBuf, std::io::Error),
}

/// Convenience alias for `std::result::Result<T, kuku::Error>`.
pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    /// Returns the wire error code for this error variant.
    pub fn code(&self) -> &'static str {
        match self {
            Error::Io(_) | Error::Json(_) | Error::TimeFormat(_) => "internal",
            Error::MissingHomeDirectory
            | Error::InvalidKukuHome(_)
            | Error::InvalidEventStream(_)
            | Error::AgentWaitTimeout
            | Error::InvalidSessionId(_)
            | Error::InvalidWorkspacePath(_) => "internal",
            Error::Provider { kind, .. } => match kind {
                ProviderFailureKind::Authentication => "provider_auth",
                ProviderFailureKind::PermissionDenied => "provider_permission",
                ProviderFailureKind::QuotaExhausted => "provider_quota",
                ProviderFailureKind::RateLimited => "provider_rate_limit",
                ProviderFailureKind::Timeout => "provider_timeout",
                ProviderFailureKind::ContextTooLarge => "provider_overflow",
                ProviderFailureKind::InvalidRequest => "invalid_request",
                ProviderFailureKind::InvalidResponse => "provider_invalid_response",
                ProviderFailureKind::ProviderUnavailable => "provider_network",
                ProviderFailureKind::Transport => "provider_network",
                ProviderFailureKind::Internal => "internal",
                ProviderFailureKind::Unknown => "internal",
            },
            Error::MissingProviderConfig(_) => "internal",
            Error::PermissionRequestNotPending(_) => "internal",
            Error::QuestionRequestNotPending(_) => "question_not_pending",
            Error::CommandConflict(_) => "command_conflict",
            Error::InputNotQueued(_) => "input_not_queued",
            Error::SessionCreationConflict(_) => "session_creation_conflict",
            Error::ExecutionNotActive(_) => "execution_not_active",
            Error::OutputUnavailable(_) => "output_unavailable",
            Error::OutputQuotaExceeded { .. } => "output_quota_exceeded",
            Error::InterruptedOpenTool(_) => "interrupted_open_tool",
            Error::JobNotFound { .. } => "job_not_found",
            Error::JobCleanupReviewRequired(_) => "job_cleanup_review_required",
            Error::SessionJobCleanupIncomplete(_) => "session_job_cleanup_incomplete",
            Error::PromptRender(_) => "internal",
            Error::ConfigLoad(_) | Error::ConfigField { .. } => "internal",
            Error::InvalidArgument(_) => "invalid_request",
            Error::SessionLocked { .. } => "session_locked",
            Error::DelegatedPermissionRequested { .. } => "internal",
            Error::PluginManifest(_, _) => "internal",
            Error::PluginValidation(_) => "invalid_request",
            Error::PluginHookTimeout(_, _) => "internal",
            Error::PluginHookSpawn(_, _) => "internal",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Error;
    use crate::provider::types::ProviderFailureKind;

    #[test]
    fn provider_error_variant_formats_message() {
        assert_eq!(
            Error::Provider {
                kind: ProviderFailureKind::ProviderUnavailable,
                message: "gateway timeout".to_string(),
                provider: Some("anthropic".to_string()),
                model: Some("claude-sonnet-4-6".to_string()),
            }
            .to_string(),
            "provider error: gateway timeout"
        );
    }

    #[test]
    fn missing_provider_config_variant_formats_message() {
        assert_eq!(
            Error::MissingProviderConfig("choose a registered model".to_string()).to_string(),
            "missing provider configuration: choose a registered model"
        );
    }

    #[test]
    fn permission_request_not_pending_variant_formats_message() {
        assert_eq!(
            Error::PermissionRequestNotPending("req_1".to_string()).to_string(),
            "permission request not pending: req_1"
        );
    }

    #[test]
    fn interrupted_open_tool_variant_formats_message() {
        assert_eq!(
            Error::InterruptedOpenTool("session s_1 has unresolved tool call toolu_1".to_string())
                .to_string(),
            "interrupted open tool state: session s_1 has unresolved tool call toolu_1"
        );
    }

    #[test]
    fn prompt_render_variant_formats_message() {
        assert_eq!(
            Error::PromptRender("missing template variable: platform".to_string()).to_string(),
            "prompt render error: missing template variable: platform"
        );
    }
}
