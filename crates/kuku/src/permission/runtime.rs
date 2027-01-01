use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::Result;
use crate::context::ToolSchema;
use crate::session::InputSource;

/// Default authorization for the Agents in an open Session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    /// Permit tools subject to the embedding host's policy.
    #[default]
    Full,
    /// Defer writes and execution for approval.
    Ask,
    /// Permit reads and reject writes and execution.
    ReadOnly,
}

/// Resolution of a pending tool approval. Pass a bool for an actual decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionReply {
    pub(crate) allow: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) approval_issue: Option<ApprovalIssue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ApprovalIssue {
    Cancelled,
    Unavailable,
}

impl From<bool> for PermissionReply {
    fn from(allow: bool) -> Self {
        Self {
            allow,
            approval_issue: None,
        }
    }
}

impl PermissionReply {
    /// The approval prompt was dismissed without a decision.
    pub const CANCELLED: Self = Self {
        allow: false,
        approval_issue: Some(ApprovalIssue::Cancelled),
    };
    /// The host could not obtain a valid approval decision.
    pub const UNAVAILABLE: Self = Self {
        allow: false,
        approval_issue: Some(ApprovalIssue::Unavailable),
    };

    pub(crate) fn denial_reason(self) -> Option<&'static str> {
        match self.approval_issue {
            Some(ApprovalIssue::Cancelled) => Some("the approval request was cancelled"),
            Some(ApprovalIssue::Unavailable) => Some("no valid approval response was available"),
            None if !self.allow => Some("approval was denied"),
            None => None,
        }
    }
}

/// Final action and trusted provenance presented to an embedding host.
#[derive(Debug, Clone)]
pub struct ToolAuthorization {
    /// Owning session identity.
    pub session_id: String,
    /// Acting agent address.
    pub agent: String,
    /// Trusted sources in delivery order for the latest input batch.
    /// Check the entire batch when applying an origin-based policy.
    pub sources: std::sync::Arc<[InputSource]>,
    /// Stable identity of this exact tool invocation.
    pub tool_call_id: String,
    /// Actual tool definition bound to the prepared step.
    pub tool: ToolSchema,
    /// Exact remote destination for an MCP action, including the account scope.
    pub binding: Option<crate::McpBinding>,
    /// Final arguments after any approved preprocessing.
    pub args: serde_json::Value,
    /// Actual directory used to perform the action.
    pub workspace: PathBuf,
}

/// Host decision about one exact tool action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthorizationDecision {
    /// Permit this action once.
    Allow,
    /// Reject this action.
    Deny,
    /// Persist a pending request and release execution capacity.
    Defer,
}

/// Host authority consulted before a tool's side effects are dispatched.
pub trait ToolAuthorizer: std::fmt::Debug + Send + Sync {
    /// Decide on the supplied exact action or return an error that prevents dispatch.
    fn authorize(&self, action: &ToolAuthorization) -> Result<AuthorizationDecision>;
}

/// Default authority for a trusted local, single-user host.
#[derive(Debug)]
pub struct TrustedLocal;

impl ToolAuthorizer for TrustedLocal {
    fn authorize(&self, _action: &ToolAuthorization) -> Result<AuthorizationDecision> {
        Ok(AuthorizationDecision::Allow)
    }
}

/// Access actually authorized for one dispatch. An automatic allow cannot
/// substitute for a host approval if the permission mode changes mid-call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DispatchAccess {
    Read,
    Write,
    ApprovedWrite,
}

impl DispatchAccess {
    pub(crate) const REVOKED: &str = "the active permission mode no longer permits this action";

    pub(crate) fn allowed(self, mode: PermissionMode) -> bool {
        match mode {
            PermissionMode::Full => true,
            PermissionMode::Ask => self != Self::Write,
            PermissionMode::ReadOnly => self == Self::Read,
        }
    }
}

pub(crate) enum ActionAuthorization {
    Allow,
    Deny {
        source: &'static str,
        reason: &'static str,
    },
    Defer {
        source: &'static str,
    },
}

impl ActionAuthorization {
    pub(crate) fn rejection_after_approval(self, approved_source: &str) -> Option<&'static str> {
        match self {
            Self::Allow => None,
            Self::Defer { source } if source == approved_source => None,
            Self::Defer { .. } => Some("the active policy requires a different approval"),
            Self::Deny { reason, .. } => Some(reason),
        }
    }
}

pub(crate) fn authorize_action(
    mode: PermissionMode,
    read_only: bool,
    authority: &dyn ToolAuthorizer,
    action: &ToolAuthorization,
) -> Result<ActionAuthorization> {
    if action.tool.name == "run_command" {
        if let Some(reason) =
            crate::tool::builtin::run_command::prepared_command_guard(&action.args)
        {
            return Ok(ActionAuthorization::Deny {
                source: "hard_guard",
                reason,
            });
        }
    }
    if mode == PermissionMode::ReadOnly && !read_only {
        return Ok(ActionAuthorization::Deny {
            source: "permission_mode",
            reason: "the workspace is read-only. You can inspect files, but writes and commands are blocked",
        });
    }
    Ok(match authority.authorize(action)? {
        AuthorizationDecision::Allow if mode == PermissionMode::Ask && !read_only => {
            ActionAuthorization::Defer {
                source: "permission_mode",
            }
        }
        AuthorizationDecision::Allow => ActionAuthorization::Allow,
        AuthorizationDecision::Defer => ActionAuthorization::Defer { source: "host" },
        AuthorizationDecision::Deny => ActionAuthorization::Deny {
            source: "host",
            reason: "the host denied this action",
        },
    })
}
