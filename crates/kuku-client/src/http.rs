use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use url::Url;
use wreq::header::HeaderValue;
use wreq::{Method, RequestBuilder, Response};

use crate::local::{LocalError, LocalService};
use crate::pending::{PendingStore, Submission};
use crate::subscription::SubscriptionScope;
use crate::{
    Acknowledgement, AgentConfig, AgentSummary, ApiError, Command, EventPage, HistoryDestinations,
    HistoryPage, JobPage, JobSnapshot, MemoryDocuments, MessageDraft, ModelDefaultPlan, NamedValue,
    NamedValueSource, OutputChunk, RewindGroupPage, ServiceStatus, SessionSummary, Snapshot,
    Subscription, Target,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// A connection, protocol, service, or client persistence error.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A local managed-service operation failed.
    #[error(transparent)]
    Local(#[from] LocalError),
    /// The caller supplied an invalid connection option.
    #[error("{0}")]
    Options(String),
    /// The HTTP exchange did not provide a trustworthy result.
    #[error("service connection failed: {0}")]
    Transport(#[source] wreq::Error),
    /// The service rejected a request.
    #[error("{error_message} ({code})")]
    Service {
        /// HTTP status from the service.
        status: u16,
        /// Stable service error code.
        code: String,
        /// Diagnostic from the service.
        error_message: String,
        /// Named, code-specific arguments. Never infer these from the diagnostic.
        parameters: std::collections::BTreeMap<String, String>,
    },
    /// The endpoint returned an HTTP failure without a valid service error envelope.
    #[error("service returned HTTP {0} without a protocol error")]
    HttpStatus(u16),
    /// The service response did not satisfy the protocol.
    #[error("invalid service response: {0}")]
    Protocol(String),
    /// The local filesystem, including pending-command storage, was unavailable.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The local pending command's identity is already assigned to another intent.
    #[error("pending command {0:?} already belongs to a different intent")]
    PendingConflict(String),
    /// The subscription closed before another frame could be read.
    #[error("service observation ended")]
    ObservationEnded,
}

impl Error {
    /// Return the stable code when the failure came from the service.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Service { code, .. } => Some(code),
            Self::Local(_)
            | Self::Options(_)
            | Self::Transport(_)
            | Self::HttpStatus(_)
            | Self::Protocol(_)
            | Self::Io(_)
            | Self::PendingConflict(_)
            | Self::ObservationEnded => None,
        }
    }

    /// Return whether an application request received a definitive client-error rejection.
    pub fn definitively_rejected(&self) -> bool {
        matches!(
            self,
            Self::Service {
                status: 400..=499,
                ..
            }
        ) && !matches!(
            self,
            Self::Service {
                status: 408 | 429,
                ..
            }
        )
    }

    pub(crate) fn transport(error: wreq::Error) -> Self {
        Self::Transport(error.without_uri())
    }
}

/// A headless authenticated client bound to one service endpoint.
#[derive(Clone)]
pub struct Client {
    endpoint: Url,
    authorization: HeaderValue,
    http: wreq::Client,
    pub(crate) channel: Option<std::sync::Arc<str>>,
    pub(crate) pending: Option<std::sync::Arc<PendingStore>>,
}

impl Client {
    /// Construct an explicit connection that always uses the given remote address.
    pub fn remote(endpoint: &str, token: &str) -> Result<Self, Error> {
        let endpoint = Url::parse(endpoint)
            .map_err(|_| Error::Options("service URL must be an absolute HTTP(S) URL".into()))?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(Error::Options(
                "service URL must use HTTP(S) without credentials, query, or fragment".into(),
            ));
        }
        if token.trim().is_empty() {
            return Err(Error::Options(
                "service authentication token is required".into(),
            ));
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| Error::Options("invalid service authentication token".into()))?;
        authorization.set_sensitive(true);
        let http = wreq::Client::builder()
            .no_proxy()
            .redirect(wreq::redirect::Policy::none())
            .retry(wreq::retry::Policy::never())
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(Error::transport)?;
        Ok(Self {
            endpoint,
            authorization,
            http,
            channel: None,
            pending: None,
        })
    }

    /// Discover or launch a managed service over an authenticated loopback connection.
    pub async fn local(service: &LocalService) -> Result<Self, Error> {
        let connection = service.connect().await?;
        Self::remote(connection.endpoint(), connection.token())
    }

    /// Return the connected endpoint without authentication material.
    pub fn endpoint(&self) -> &str {
        self.endpoint.as_str()
    }

    /// Read the authenticated service identity and active work.
    pub async fn service_status(&self) -> Result<ServiceStatus, Error> {
        self.get(["service", "status"], &()).await
    }

    /// Read the workspace's saved tool permission preference.
    pub async fn workspace_permission(
        &self,
        workspace: &Path,
    ) -> Result<Option<crate::PermissionMode>, Error> {
        self.get(["workspaces", "permissions"], &[("workspace", workspace)])
            .await
    }

    /// Save a tool permission mode and make it effective in active Sessions.
    pub async fn set_workspace_permission(
        &self,
        workspace: &Path,
        mode: crate::PermissionMode,
    ) -> Result<crate::PermissionMode, Error> {
        self.json(
            self.request(Method::PUT, ["workspaces", "permissions"])
                .query(&[("workspace", workspace)])
                .json(&mode),
        )
        .await
    }

    /// Ask the authenticated managed service to validate a model-default plan against its active config.
    pub async fn model_default_plan(
        &self,
        connection: &str,
        model: &str,
        config_sha256: &str,
    ) -> Result<ModelDefaultPlan, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            connection: &'a str,
            model: &'a str,
            config_sha256: &'a str,
        }

        self.get(
            ["service", "model-default-plan"],
            &Query {
                connection,
                model,
                config_sha256,
            },
        )
        .await
    }

    /// Resolve an authorized path on the service host.
    pub async fn workspace(&self, path: impl AsRef<Path>) -> Result<PathBuf, Error> {
        #[derive(Deserialize)]
        struct ResolvedWorkspace {
            workspace: PathBuf,
        }
        let response: ResolvedWorkspace = self
            .get(["workspaces", "resolve"], &[("workspace", path.as_ref())])
            .await?;
        Ok(response.workspace)
    }

    // The TUI can archive the input itself after a successful HTTP exchange.
    // Even a direct submission must verify any pending intent before sending.
    async fn submission<'a>(&self, command: &'a Command) -> Result<Submission<&'a Command>, Error> {
        if let Some(store) = &self.pending
            && let Some(saved) = store.load(command).await?
        {
            return Ok(saved);
        }
        Ok(Submission::new(command, self.channel.as_deref()))
    }

    /// Submit an immutable command and return its committed receipt.
    /// A workspace connection checks its pending record first and preserves the
    /// recorded channel. A different intent under the same ID fails locally.
    pub async fn submit(&self, command: &Command) -> Result<Acknowledgement, Error> {
        let submission = self.submission(command).await?;
        self.submit_inner(&submission, false).await
    }

    /// Look up a receipt without issuing or replaying a command.
    pub async fn receipt(
        &self,
        target: &Target,
        command_id: &str,
    ) -> Result<Option<Acknowledgement>, Error> {
        optional(
            self.get(
                ["sessions", &target.session_id, "receipts", command_id],
                &[("workspace", &target.workspace)],
            )
            .await,
            "receipt_not_found",
        )
    }

    /// Verify an existing receipt against the exact pending command, without initiating work.
    /// A local pending conflict fails before contacting the service.
    pub async fn recover(&self, command: &Command) -> Result<Option<Acknowledgement>, Error> {
        let submission = self.submission(command).await?;
        self.recover_inner(&submission).await
    }

    pub(crate) async fn recover_inner(
        &self,
        submission: &Submission<&Command>,
    ) -> Result<Option<Acknowledgement>, Error> {
        let command = submission.command;
        if self
            .receipt(&command.target, &command.command_id)
            .await?
            .is_none()
        {
            return Ok(None);
        }
        optional(
            self.submit_inner(submission, true).await,
            "receipt_not_found",
        )
    }

    /// Get the selected Agent and its Session state at a common durable cursor.
    pub async fn snapshot(&self, target: &Target) -> Result<Snapshot, Error> {
        self.get(
            ["sessions", &target.session_id, "snapshot"],
            &TargetQuery::new(target),
        )
        .await
    }

    /// Get a snapshot with bounded committed execution progress for Agents in the Session.
    pub async fn observation_snapshot(&self, target: &Target) -> Result<Snapshot, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
            progress: bool,
        }
        self.get(
            ["sessions", &target.session_id, "snapshot"],
            &Query {
                workspace: &target.workspace,
                agent: &target.agent,
                progress: true,
            },
        )
        .await
    }

    /// Read the selected Agent's current editable notes independently of its frozen snapshot.
    pub async fn memory_documents(&self, target: &Target) -> Result<MemoryDocuments, Error> {
        self.get(
            ["sessions", &target.session_id, "memory"],
            &TargetQuery::new(target),
        )
        .await
    }

    /// List Agent states in an existing Session.
    pub async fn agents(
        &self,
        workspace: &Path,
        session_id: &str,
    ) -> Result<Vec<AgentSummary>, Error> {
        #[derive(Deserialize)]
        struct Agents {
            agents: Vec<AgentSummary>,
        }
        let response: Agents = self
            .get(
                ["sessions", session_id, "agents"],
                &[("workspace", workspace)],
            )
            .await?;
        Ok(response.agents)
    }

    /// Browse Session Jobs as a host, optionally restricted to one owner.
    pub async fn jobs(
        &self,
        workspace: &Path,
        session_id: &str,
        agent: Option<&str>,
        before: Option<u64>,
    ) -> Result<JobPage, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: Option<&'a str>,
            before: Option<u64>,
        }
        self.get(
            ["sessions", session_id, "jobs"],
            &Query {
                workspace,
                agent,
                before,
            },
        )
        .await
    }

    /// List unresolved approvals for every Agent in a Session.
    pub async fn pending_approvals(
        &self,
        target: &Target,
    ) -> Result<Vec<crate::PendingApproval>, Error> {
        #[derive(Deserialize)]
        struct Approvals {
            approvals: Vec<crate::PendingApproval>,
        }
        let response: Approvals = self
            .get(
                ["sessions", &target.session_id, "permissions"],
                &[("workspace", &target.workspace)],
            )
            .await?;
        Ok(response.approvals)
    }

    /// Get the current state and any terminal outcome of one background Job.
    pub async fn job(&self, target: &Target, job_id: &str) -> Result<JobSnapshot, Error> {
        self.get(
            ["sessions", &target.session_id, "jobs", job_id],
            &TargetQuery::new(target),
        )
        .await
    }

    /// Cancel one background Job and return the state observed after cleanup.
    pub async fn cancel_job(
        &self,
        target: &Target,
        job_id: &str,
        requester: crate::StopRequester,
    ) -> Result<JobSnapshot, Error> {
        let request = self.request(
            Method::DELETE,
            ["sessions", &target.session_id, "jobs", job_id],
        );
        #[derive(Serialize)]
        struct CancelQuery<'a> {
            #[serde(flatten)]
            target: TargetQuery<'a>,
            requester: crate::StopRequester,
        }
        self.json(request.query(&CancelQuery {
            target: TargetQuery::new(target),
            requester,
        }))
        .await
    }

    /// List available Sessions, optionally filtered by workspace or text.
    pub async fn sessions(
        &self,
        workspace: Option<&Path>,
        search: Option<&str>,
    ) -> Result<Vec<SessionSummary>, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: Option<&'a Path>,
            search: Option<&'a str>,
        }
        #[derive(Deserialize)]
        struct Sessions {
            sessions: Vec<SessionSummary>,
        }
        let response: Sessions = self.get(["sessions"], &Query { workspace, search }).await?;
        Ok(response.sessions)
    }

    /// Delete a Session from an authorized workspace after the caller confirms the action.
    pub async fn delete(&self, workspace: &Path, session_id: &str) -> Result<(), Error> {
        let request = self.request(Method::DELETE, ["sessions", session_id]);
        let _: Value = self
            .json(request.query(&[("workspace", workspace)]))
            .await?;
        Ok(())
    }

    /// Read a bounded ledger page, optionally filtering to an Agent within that scanned page.
    pub async fn events(
        &self,
        workspace: &Path,
        session_id: &str,
        agent: Option<&str>,
        after: u64,
        limit: usize,
    ) -> Result<EventPage, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: Option<&'a str>,
            after: u64,
            limit: usize,
        }
        self.get(
            ["sessions", session_id, "events"],
            &Query {
                workspace,
                agent,
                after,
                limit,
            },
        )
        .await
    }

    /// Read the original text and images of an exact committed user message.
    pub async fn message_draft(
        &self,
        target: &Target,
        event_id: u64,
    ) -> Result<MessageDraft, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
        }
        self.get(
            [
                "sessions",
                &target.session_id,
                "events",
                &event_id.to_string(),
                "draft",
            ],
            &Query {
                workspace: &target.workspace,
                agent: &target.agent,
            },
        )
        .await
    }

    /// Read the original text and images of an input still in the Agent's queue.
    pub async fn queued_draft(
        &self,
        target: &Target,
        input_id: &str,
    ) -> Result<MessageDraft, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
        }
        self.get(
            ["sessions", &target.session_id, "queued", input_id, "draft"],
            &Query {
                workspace: &target.workspace,
                agent: &target.agent,
            },
        )
        .await
    }

    /// Read a raw ledger page up to an exclusive event cursor.
    pub async fn events_before(
        &self,
        workspace: &Path,
        session_id: &str,
        agent: Option<&str>,
        before: Option<u64>,
        limit: usize,
    ) -> Result<EventPage, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: Option<&'a str>,
            reverse: bool,
            before: Option<u64>,
            limit: usize,
        }
        self.get(
            ["sessions", session_id, "events"],
            &Query {
                workspace,
                agent,
                reverse: true,
                before,
                limit,
            },
        )
        .await
    }

    /// Read a page of displayable history up to an exclusive durable cursor.
    pub async fn history(
        &self,
        target: &Target,
        before: Option<u64>,
        limit: usize,
    ) -> Result<HistoryPage, Error> {
        self.history_page(target, before, limit, false).await
    }

    /// Read a bounded page of displayable history after an exclusive durable cursor.
    pub async fn history_after(
        &self,
        target: &Target,
        after: u64,
        limit: usize,
    ) -> Result<crate::ForwardHistoryPage, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
            after: u64,
            limit: usize,
        }
        self.get(
            ["sessions", &target.session_id, "history"],
            &Query {
                workspace: &target.workspace,
                agent: &target.agent,
                after,
                limit,
            },
        )
        .await
    }

    /// Read previews of active user messages for the selected Agent.
    pub async fn user_history(
        &self,
        target: &Target,
        before: Option<u64>,
        limit: usize,
    ) -> Result<HistoryPage, Error> {
        self.history_page(target, before, limit, true).await
    }

    async fn history_page(
        &self,
        target: &Target,
        before: Option<u64>,
        limit: usize,
        user_only: bool,
    ) -> Result<HistoryPage, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
            before: Option<u64>,
            limit: usize,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            user_only: bool,
        }
        self.get(
            ["sessions", &target.session_id, "history"],
            &Query {
                workspace: &target.workspace,
                agent: &target.agent,
                before,
                limit,
                user_only,
            },
        )
        .await
    }

    /// Read settled continuation points from all branches of the selected Agent.
    pub async fn history_destinations(
        &self,
        target: &Target,
        before: Option<u64>,
        limit: usize,
    ) -> Result<HistoryDestinations, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
            before: Option<u64>,
            limit: usize,
        }
        self.get(
            ["sessions", &target.session_id, "history", "destinations"],
            &Query {
                workspace: &target.workspace,
                agent: &target.agent,
                before,
                limit,
            },
        )
        .await
    }

    /// Preview the verified workspace file changes after a settled Turn.
    pub async fn file_rewind_preview(
        &self,
        target: &Target,
        event_id: u64,
    ) -> Result<crate::FileRewindPreview, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
        }
        self.get(
            [
                "sessions",
                &target.session_id,
                "history",
                "destinations",
                &event_id.to_string(),
                "files",
            ],
            &Query {
                workspace: &target.workspace,
                agent: &target.agent,
            },
        )
        .await
    }

    /// Read a bounded page of displayable entries in one committed rewind group.
    pub async fn rewind_group_history(
        &self,
        target: &Target,
        rewind_event_id: u64,
        before: Option<u64>,
        limit: usize,
    ) -> Result<RewindGroupPage, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
            before: Option<u64>,
            limit: usize,
        }
        let rewind_id = rewind_event_id.to_string();
        self.get(
            [
                "sessions",
                &target.session_id,
                "history",
                "rewinds",
                &rewind_id,
            ],
            &Query {
                workspace: &target.workspace,
                agent: &target.agent,
                before,
                limit,
            },
        )
        .await
    }

    /// Create a reconnectable observation scoped to one Agent and committed cursor.
    pub fn subscribe(&self, target: &Target, after: u64) -> Subscription {
        Subscription::new(self.clone(), target, SubscriptionScope::Agent, after)
    }

    /// Create a reconnectable observation across all Agents in one Session.
    pub fn subscribe_session(&self, target: &Target, after: u64) -> Subscription {
        Subscription::new(self.clone(), target, SubscriptionScope::Session, after)
    }

    /// Observe permission changes for the target's workspace before a Session exists.
    pub fn subscribe_workspace_permissions(&self, target: &Target) -> Subscription {
        Subscription::new(
            self.clone(),
            target,
            SubscriptionScope::WorkspacePermissions,
            0,
        )
    }

    /// Follow the selected Agent's full stream and bounded progress from other Agents in its Session.
    pub fn subscribe_with_agent_activity(&self, target: &Target, after: u64) -> Subscription {
        Subscription::new(
            self.clone(),
            target,
            SubscriptionScope::AgentWithActivity,
            after,
        )
    }

    /// Read a bounded byte range of retained tool output.
    pub async fn output(
        &self,
        target: &Target,
        output_id: &str,
        offset: u64,
        max_bytes: usize,
    ) -> Result<OutputChunk, Error> {
        #[derive(Serialize)]
        struct Query<'a> {
            workspace: &'a Path,
            agent: &'a str,
            offset: u64,
            max_bytes: usize,
        }
        #[derive(Deserialize)]
        struct Output {
            output: OutputChunk,
        }
        let response: Output = self
            .get(
                ["sessions", &target.session_id, "outputs", output_id],
                &Query {
                    workspace: &target.workspace,
                    agent: &target.agent,
                    offset,
                    max_bytes,
                },
            )
            .await?;
        Ok(response.output)
    }

    /// List the names and immutable references retained by the selected Agent.
    pub async fn named_values(&self, target: &Target) -> Result<Vec<NamedValue>, Error> {
        #[derive(Deserialize)]
        struct Values {
            values: Vec<NamedValue>,
        }
        let result: Values = self
            .get(
                ["sessions", &target.session_id, "values"],
                &TargetQuery::new(target),
            )
            .await?;
        Ok(result.values)
    }

    /// Save text, data, or an existing output under a Session name.
    pub async fn save_named_value(
        &self,
        target: &Target,
        name: &str,
        source: &NamedValueSource,
        replace: bool,
        create: Option<&AgentConfig>,
    ) -> Result<NamedValue, Error> {
        #[derive(Serialize)]
        struct SaveValue<'a> {
            #[serde(flatten)]
            target: TargetQuery<'a>,
            source: &'a NamedValueSource,
            replace: bool,
            create: Option<&'a AgentConfig>,
        }
        self.json(
            self.request(
                Method::PUT,
                ["sessions", &target.session_id, "values", name],
            )
            .json(&SaveValue {
                target: TargetQuery::new(target),
                source,
                replace,
                create,
            }),
        )
        .await
    }

    /// Build a same-origin browser link for the selected workspace and conversation.
    pub fn web_url(
        &self,
        workspace: &Path,
        session: Option<&str>,
        agent: Option<&str>,
    ) -> Result<Url, Error> {
        let workspace = workspace.to_str().ok_or_else(|| {
            Error::Options("browser links require a Unicode workspace path".into())
        })?;
        let mut url = self.endpoint.clone();
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("workspace", workspace);
            if let Some(session) = session {
                query.append_pair("session", session);
            }
            if let Some(agent) = agent {
                query.append_pair("agent", agent);
            }
        }
        Ok(url)
    }

    /// Request a one-time same-origin browser ticket and put it in the URL fragment.
    pub async fn browser_url(
        &self,
        workspace: &Path,
        session: Option<&str>,
        agent: Option<&str>,
    ) -> Result<Url, Error> {
        #[derive(Deserialize)]
        struct BrowserTicket {
            ticket: String,
        }
        let mut url = self.web_url(workspace, session, agent)?;
        let response: BrowserTicket = self
            .json(self.request(Method::POST, ["service", "browser-ticket"]))
            .await?;
        let ticket = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("ticket", &response.ticket)
            .finish();
        url.set_fragment(Some(&ticket));
        Ok(url)
    }

    pub(crate) async fn get<T, Q, const N: usize>(
        &self,
        path: [&str; N],
        query: &Q,
    ) -> Result<T, Error>
    where
        T: DeserializeOwned,
        Q: Serialize + ?Sized,
    {
        self.json(self.request(Method::GET, path).query(query))
            .await
    }

    pub(crate) fn request<const N: usize>(
        &self,
        method: Method,
        path: [&str; N],
    ) -> RequestBuilder {
        let mut url = self.endpoint.clone();
        url.path_segments_mut()
            .expect("validated hierarchical service URL")
            .pop_if_empty()
            .extend(path);
        self.http
            .request(method, url.as_str())
            .header(wreq::header::AUTHORIZATION, self.authorization.clone())
    }

    pub(crate) async fn submit_inner(
        &self,
        submission: &Submission<&Command>,
        replay_only: bool,
    ) -> Result<Acknowledgement, Error> {
        let command = submission.command;
        #[derive(Serialize)]
        struct Envelope<'a> {
            #[serde(flatten)]
            target: TargetQuery<'a>,
            command_id: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            channel: Option<&'a str>,
            #[serde(flatten)]
            action: &'a crate::Action,
        }
        let mut request = self.request(
            Method::POST,
            ["sessions", &command.target.session_id, "commands"],
        );
        if replay_only {
            request = request.query(&[("replay_only", true)]);
        }
        let action = match &command.action {
            crate::Action::Withdraw {
                input_command_id, ..
            } => std::borrow::Cow::Owned(crate::Action::Withdraw {
                input_command_id: input_command_id.clone(),
                draft: None,
            }),
            crate::Action::ReplaceQueued {
                input_command_id,
                text,
                image_markers,
                draft_images,
            } if !draft_images.is_empty() => {
                std::borrow::Cow::Owned(crate::Action::ReplaceQueued {
                    input_command_id: input_command_id.clone(),
                    text: text.clone(),
                    image_markers: image_markers.clone(),
                    draft_images: Vec::new(),
                })
            }
            action => std::borrow::Cow::Borrowed(action),
        };
        let acknowledgement: Acknowledgement = self
            .json(request.json(&Envelope {
                target: TargetQuery::new(&command.target),
                command_id: &command.command_id,
                channel: submission.channel.as_deref(),
                action: &action,
            }))
            .await?;
        if acknowledgement.receipt.command_id != command.command_id
            || acknowledgement.receipt.agent != command.target.agent
            || (replay_only && !acknowledgement.replayed)
        {
            return Err(Error::Protocol(
                "receipt does not identify the submitted command".into(),
            ));
        }
        Ok(acknowledgement)
    }

    async fn json<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T, Error> {
        let response = request
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(Error::transport)?;
        let status = response.status().as_u16();
        let bytes = checked(response)
            .await?
            .bytes()
            .await
            .map_err(Error::transport)?;
        if let Ok(envelope) = serde_json::from_slice::<ErrorEnvelope>(&bytes) {
            if !envelope.ok {
                return Err(service_error(status, envelope.error));
            }
        }
        serde_json::from_slice(&bytes).map_err(|error| Error::Protocol(error.to_string()))
    }
}

#[derive(Serialize)]
struct TargetQuery<'a> {
    workspace: &'a Path,
    agent: &'a str,
}

impl<'a> TargetQuery<'a> {
    fn new(target: &'a Target) -> Self {
        Self {
            workspace: &target.workspace,
            agent: &target.agent,
        }
    }
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    ok: bool,
    #[serde(flatten)]
    error: ApiError,
}

pub(crate) async fn checked(response: Response) -> Result<Response, Error> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    Err(match response.json::<ApiError>().await {
        Ok(error) => service_error(status.as_u16(), error),
        Err(_) => Error::HttpStatus(status.as_u16()),
    })
}

fn service_error(status: u16, error: ApiError) -> Error {
    Error::Service {
        status,
        code: error.code,
        error_message: error.message,
        parameters: error.parameters,
    }
}

fn optional<T>(result: Result<T, Error>, missing_code: &str) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.code() == Some(missing_code) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::extract::{Query, State};
    use axum::http::{HeaderMap, header};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde::Deserialize;
    use tokio::sync::Mutex;

    use super::{Client, ModelDefaultPlan};

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct PlanQuery {
        connection: String,
        model: String,
        config_sha256: String,
    }

    type CapturedPlan = Arc<Mutex<Option<(String, PlanQuery)>>>;

    async fn receive_plan(
        State(captured): State<CapturedPlan>,
        headers: HeaderMap,
        Query(query): Query<PlanQuery>,
    ) -> Json<ModelDefaultPlan> {
        let authorization = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        *captured.lock().await = Some((authorization, query));
        Json(ModelDefaultPlan {
            config_sha256: "a".repeat(64),
            already_default: false,
            register_previous_default: None,
        })
    }

    #[tokio::test]
    async fn model_default_plan_sends_authenticated_query_and_decodes_response() {
        let captured = Arc::new(Mutex::new(None));
        let app = Router::new()
            .route("/service/model-default-plan", get(receive_plan))
            .with_state(Arc::clone(&captured));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = Client::remote(&format!("http://{address}"), "local-token").unwrap();
        let plan = client
            .model_default_plan("my connection", "model/id", &"a".repeat(64))
            .await
            .unwrap();
        assert_eq!("a".repeat(64), plan.config_sha256);
        assert_eq!(
            Some((
                "Bearer local-token".to_owned(),
                PlanQuery {
                    connection: "my connection".into(),
                    model: "model/id".into(),
                    config_sha256: "a".repeat(64),
                }
            )),
            captured.lock().await.take()
        );
        server.abort();
    }
}
