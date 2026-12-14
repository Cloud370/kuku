//! HTTP access, durable command recovery, and resumable observation for kuku clients.

mod connection;
mod http;
pub mod local;
mod pending;
mod subscription;
mod types;
mod workspace;

pub use connection::{Connection, ConnectionOptions};
pub use http::{Client, Error};
pub use kuku::adapter::ModelSelection;
pub use kuku::event::StoredEvent;
pub use kuku::execution::{
    CommandExecutionFacts, CommandInvocation, CommandResultKind, CommandShell, CommandStdin,
    CommandTermination, FileCommitState, FileMutationFacts, FileMutationKind, ImageMarker,
    InputImage, MAX_INPUT_IMAGES, MAX_MODEL_IMAGE_BYTES, OutputReference, ReportedTests,
    TestReportFormat,
};
pub use kuku::memory::{
    MemoryAction, MemoryChange, MemoryDocument, MemoryEdit, MemoryEntry, MemoryMode, MemoryOrigin,
    MemoryReference, MemoryScope, MemorySnapshot, MemoryStatus, MemoryUpdate,
};
pub use kuku::permission::PermissionMode;
pub use kuku::query::{ModelPhase, ToolIoPhase};
pub use kuku::session::runtime::SessionCostSummary;
pub use kuku::session::{FileRewindChange, FileRewindPreview};
pub use kuku::{
    AgentAssignment, AgentConfig, AgentSelection, AgentSnapshot, AgentStatus, DelegationStatus,
    IfUnanswered, Input, InputSource, InputStatus, InputTiming, JobPage, JobResult, JobSnapshot,
    JobStatus, MAX_INPUT_VALUES, MAX_VALUE_NAME_BYTES, NamedValue, NamedValueKind,
    NamedValueSource, OutputChunk, OutputSegment, OutputStream, PendingInput as QueuedInput,
    PermissionRequest, QuestionRequest, Receipt, StopRequester, StopSource, TurnSummary,
    UsageTotals, WorkspaceScriptActionFacts, WorkspaceScriptActionStatus, WorkspaceScriptFacts,
    WorkspaceScriptOperation, WorkspaceScriptResultKind,
};
pub use pending::PendingStore;
pub use subscription::{InputDelivery, Observation, Subscription, SubscriptionUpdate};
pub use types::{
    Acknowledgement, Action, AgentProgress, AgentSettlement, AgentSummary, ApiError, Command,
    EventPage, ForwardHistoryPage, HistoryDestination, HistoryDestinations, HistoryEntry,
    HistoryKind, HistoryPage, ImageAttachment, MemoryDocuments, MessageDraft, ModelDefaultPlan,
    ReplyPreview, RetryFailureKind, RetryMetadata, RetryPhase, RetrySource, RetryStopReason,
    RewindGroup, RewindGroupPage, ServiceStatus, SessionStatus, SessionSummary, Snapshot, Target,
    Timing,
};
pub use workspace::{ConnectionSummary, ModelCatalog, ModelSummary, SkillSummary};

/// An unresolved approval and its execution context.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PendingApproval {
    /// The exact request identity and action to approve or deny.
    pub request: PermissionRequest,
    /// Background Job waiting for the decision, when applicable.
    pub job_id: Option<String>,
}

/// Which queued inputs a person may remove from an interactive client.
/// Agent messages and delegated tasks require an explicit confirmation in the UI.
pub fn can_withdraw_input(source: &InputSource) -> bool {
    matches!(
        source,
        InputSource::User | InputSource::Agent(_) | InputSource::Delegation { .. }
    )
}

/// Generate a new independent Session or command identity.
pub fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
