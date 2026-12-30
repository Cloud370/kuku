use crate::i18n::ui;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kuku_client::{
    Action, AgentConfig, AgentStatus, Error, HistoryPage, ModelSelection, Observation,
    OutputReference, Snapshot, Target, UsageTotals, new_id,
};
use ratatui::layout::Rect;

use crate::config::StatusLineSettings;
use crate::contextual::{ContextFocus, ContextHit};
use crate::editor::Editor;
use crate::jobs::{Job, Restarted, Selection, Update};
use crate::menu::{Choice, ChoiceKind, CommandMenu, Picker, Prompt};
use crate::output::OutputViewer;
use crate::selection::TextSelection;
use crate::statusline::StatusLineEditor;
use crate::transcript::{HistoryRequest, Transcript};
use model_default::PendingDefaultSave;

mod activity;
pub(crate) mod agent_setup;
pub(crate) mod agents;
mod auth_repair;
pub(crate) mod background_jobs;
mod contextual;
mod delivery;
mod history;
pub(crate) mod history_jump;
pub(crate) mod images;
pub(crate) mod input_history;
mod language;
mod model_default;
mod model_editor;
mod model_preferences;
mod navigation;
mod notice;
mod pending;
pub(crate) mod permissions;
mod questions;
mod reading;
mod rewind;
pub(crate) mod send_route;
pub(crate) use rewind::REWIND_PAGE;
pub(crate) mod speed;
mod thinking;
mod timing;
mod values;

pub(crate) use activity::{Activity, OutputTokens, ServiceStatus, SubmissionStatus, WaitKind};
use activity::{ExecutionProgress, Watch};
use agents::AgentActivities;
use delivery::{Deliveries, PendingQueueAction};
pub(crate) use delivery::{DeliveryRow, QueueAction};
use navigation::AgentPickerState;
pub(crate) use notice::Notice;
pub(crate) use pending::{PendingItem, PendingStage};
pub(crate) use reading::KeyboardFocus;
pub(crate) use thinking::ThinkingPicker;
pub(crate) use timing::TurnTiming;

pub(crate) const DEFAULT_AGENT: &str = "main";
const CLEANUP_REFRESH: Duration = Duration::from_secs(1);
const CACHED_PANES: usize = 4;

#[derive(Debug, Clone, Copy)]
enum SnapshotRefresh {
    Current,
    AfterCommit(u64),
    Progress,
}

impl SnapshotRefresh {
    fn needed(self, snapshot: Option<&Snapshot>) -> bool {
        match self {
            Self::Current | Self::Progress => true,
            Self::AfterCommit(id) => snapshot.is_none_or(|snapshot| snapshot.cursor < id),
        }
    }

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Progress, _) | (_, Self::Progress) => Self::Progress,
            (Self::AfterCommit(first), Self::AfterCommit(second)) => {
                Self::AfterCommit(first.max(second))
            }
            (Self::Current, _) | (_, Self::Current) => Self::Current,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Address {
    pub(crate) session: String,
    pub(crate) agent: String,
}

impl Address {
    pub(crate) fn new(session: String, agent: String) -> Self {
        Self { session, agent }
    }

    pub(crate) fn main(session: String) -> Self {
        Self::new(session, DEFAULT_AGENT.to_owned())
    }

    fn from_target(target: &Target) -> Self {
        Self::new(target.session_id.clone(), target.agent.clone())
    }
}

#[derive(Debug, Default)]
pub(crate) struct Pane {
    pub(crate) exists: bool,
    pub(crate) title: String,
    pub(crate) draft: Editor,
    edited_draft: Option<rewind::EditedDraft>,
    edit_source: Option<(crate::menu::Ticket, u64)>,
    pub(crate) draft_revision: u64,
    pub(crate) transcript: Transcript,
    pub(crate) deliveries: Deliveries,
    pub(crate) keyboard_focus: KeyboardFocus,
    pub(crate) contextual_focus: ContextFocus,
    pub(crate) dismissed_cache_warning: Option<u64>,
    pub(crate) selected_queue_input: Option<String>,
    pub(crate) focused_request: Option<String>,
    pub(crate) permission_choice: Option<bool>,
    pub(crate) request_scroll: usize,
    pub(crate) request_detail_page_size: usize,
    pub(crate) snapshot: Option<Box<Snapshot>>,
    #[cfg(feature = "ui-lab")]
    pub(crate) replay_memory: Option<crate::interaction::memory::MemoryBanner>,
    pub(crate) task_excerpt: Option<String>,
    permission_state_floor: u64,
    // A cache may have missed request changes while a different observer was
    // attached. Require a fresh selected snapshot before accepting replies.
    request_state_unconfirmed: bool,
    observed_timing: Option<(u64, TurnTiming)>,
    pub(crate) pending_reply_copy: Option<u64>,
    pub(crate) pending_selected_reply_copy: Option<u64>,
    pub(crate) initial_config: AgentConfig,
    initial_model: Option<ModelSelection>,
    model_preview: model_default::Preview,
    config_receipt: Option<(u64, Box<AgentConfig>)>,
    pub(crate) model_problem: Option<String>,
    pub(crate) opening: bool,
    pub(crate) sending: bool,
    recall_values: Option<Vec<(String, OutputReference)>>,
    pub(crate) draft_images: Vec<images::DraftImage>,
    recall_images: Option<Vec<images::DraftImage>>,
    pub(crate) encoded_images: Vec<kuku_client::ImageAttachment>,
    pub(crate) clipboard_ticket: Option<u64>,
    image_send: Option<images::ImageSend>,
    next_image: usize,
    pub(crate) value_attachments: Vec<(String, OutputReference)>,
    pub(crate) value_saving: bool,
    creation_rejected: bool,
    stopping: Option<u64>,
    watch: Watch,
    progress: ExecutionProgress,
    submission: Option<(u64, SubmissionStatus)>,
    request_usage_floor: u64,
    last_event: u64,
    live_floor: u64,
    latest_reply_cursor: u64,
    retired_execution_floor: u64,
    execution: Option<u64>,
    latest_execution_started: Option<u64>,
    refresh_due: Option<SnapshotRefresh>,
    refresh_in_flight: bool,
    cleanup_at: Option<Instant>,
    history_in_flight: Option<HistoryRequest>,
    turn_jump: Option<crate::transcript::TurnEdge>,
    history_invalidated: bool,
    last_history_change: u64,
}

impl Pane {
    pub(crate) fn request_state_unconfirmed(&self) -> bool {
        self.request_state_unconfirmed
    }

    pub(crate) fn permission(&self) -> Option<&kuku_client::PermissionRequest> {
        self.snapshot
            .as_ref()
            .filter(|snapshot| {
                !self.request_state_unconfirmed
                    && snapshot.cursor >= self.permission_state_floor
                    && snapshot.agent.status == AgentStatus::Waiting
            })?
            .agent
            .permission
            .as_ref()
    }

    pub(crate) fn pending_request_id(&self) -> Option<&str> {
        self.permission().map(|request| request.id.as_str())
    }

    // Focus can outlive a snapshot. Never present or confirm a choice for
    // a replacement request that happens to occupy the same card.
    pub(crate) fn focused_permission_id(&self) -> Option<&str> {
        let id = self.focused_request.as_deref()?;
        (self.keyboard_focus == KeyboardFocus::Request && self.pending_request_id() == Some(id))
            .then_some(id)
    }

    // A request can already have changed in the durable observation stream
    // while the corresponding snapshot refresh is still in flight.
    fn note_permission_change(&mut self, id: u64, operation: Option<&str>) {
        if matches!(
            operation,
            Some("permission_waiting" | "permission_replied" | "agent_stopped" | "turn_settled")
        ) {
            self.permission_state_floor = self.permission_state_floor.max(id);
        }
    }

    pub(crate) fn execution(&self) -> Option<u64> {
        self.execution
    }

    fn interruption_pending(&self) -> bool {
        self.stopping.is_some() && self.stopping == self.execution
    }

    fn finish_interrupt(&mut self, execution: u64) {
        if self.stopping == Some(execution) {
            self.stopping = None;
        }
    }

    pub(crate) fn observation_problem(&self) -> Option<&str> {
        self.watch.problem()
    }

    pub(crate) fn current_request_usage(&self) -> Option<&UsageTotals> {
        self.snapshot
            .as_ref()
            .filter(|snapshot| snapshot.cursor >= self.request_usage_floor)
            .map(|snapshot| &snapshot.agent.usage)
    }

    pub(crate) fn config(&self) -> &AgentConfig {
        if let Some((_, config)) = &self.config_receipt {
            return config;
        }
        self.snapshot
            .as_ref()
            .map_or(&self.initial_config, |snapshot| &snapshot.agent.config)
    }

    pub(crate) fn reasoning(
        &self,
    ) -> Option<(&kuku::ProviderSettings, &kuku::ProviderCapabilities)> {
        if self.waiting_for_configuration() {
            return None;
        }
        self.snapshot
            .as_ref()
            .and_then(|snapshot| {
                snapshot
                    .pending_selection
                    .as_ref()
                    .map(|model| (&model.settings, &model.capabilities))
            })
            .or_else(|| self.effective_model_settings())
    }

    pub(crate) fn waiting_for_configuration(&self) -> bool {
        self.config_receipt.is_some()
            || (!self.exists
                && (self.sending
                    || self.value_saving
                    || self.model_preview == model_default::Preview::Refresh))
    }

    pub(crate) fn effective_model_identity(&self) -> Option<(&str, &str, Option<&str>)> {
        if let Some(snapshot) = &self.snapshot {
            snapshot.selection.as_ref().map(|model| {
                (
                    model.model.as_str(),
                    model.connection.as_str(),
                    model.settings.reasoning_effort.as_deref(),
                )
            })
        } else {
            self.initial_model.as_ref().map(|model| {
                (
                    model.model.as_str(),
                    model.connection.as_str(),
                    model.settings.reasoning_effort.as_deref(),
                )
            })
        }
    }

    pub(crate) fn effective_model_label(&self) -> Option<String> {
        if let Some((model, connection, effort)) = self.effective_model_identity() {
            Some(model_label(connection, model, effort))
        } else if self.snapshot.is_none() {
            let config = self.config();
            config
                .connection
                .as_deref()
                .zip(config.model.as_deref())
                .map(|(connection, model)| {
                    model_label(connection, model, config.reasoning_effort.as_deref())
                })
        } else {
            None
        }
    }

    fn model_route_changed(&self, config: &AgentConfig) -> bool {
        let current = self.config();
        (&config.connection, &config.model) != (&current.connection, &current.model)
    }

    fn set_snapshot(&mut self, snapshot: Box<Snapshot>) -> Option<u64> {
        if self
            .snapshot
            .as_ref()
            .is_some_and(|current| current.cursor > snapshot.cursor)
        {
            return None;
        }
        let mut execution_started = None;
        // A live frame can precede its corresponding committed observation;
        // don't let an older HTTP response retire that execution or phase.
        if snapshot.cursor >= self.last_event
            && snapshot.cursor >= self.live_floor
            && snapshot.cursor >= self.latest_reply_cursor
            && self
                .execution
                .is_none_or(|execution| snapshot.cursor >= execution)
        {
            let execution = snapshot.execution_id();
            if execution != self.execution {
                self.progress = ExecutionProgress::from_snapshot(snapshot.progress.as_ref());
                self.retired_execution_floor = self.retired_execution_floor.max(
                    execution.map_or(snapshot.cursor, |execution| execution.saturating_sub(1)),
                );
                self.execution = execution;
            } else if let Some(progress) = &snapshot.progress {
                self.progress
                    .reconcile_snapshot(progress, snapshot.cursor == self.latest_reply_cursor);
            }
            for (id, phase) in &snapshot.tool_io {
                self.progress.observe_tool_io(id, *phase);
            }
            if let Some(execution) = execution {
                self.latest_execution_started = Some(
                    self.latest_execution_started
                        .map_or(execution, |latest| latest.max(execution)),
                );
                execution_started = Some(execution);
            }
        }
        if self
            .config_receipt
            .as_ref()
            .is_some_and(|(cursor, _)| snapshot.cursor >= *cursor)
        {
            self.config_receipt = None;
        }
        self.model_problem = snapshot
            .selection_error
            .as_ref()
            .or(snapshot.pending_selection_error.as_ref())
            .map(|error| error.message.clone());
        self.cleanup_at = snapshot
            .cleaning_up
            .then(|| Instant::now() + CLEANUP_REFRESH);
        self.deliveries.snapshot(&snapshot);
        if self.snapshot.as_ref().is_none_or(|old| {
            old.agent.assignment_task != snapshot.agent.assignment_task
                || old.agent.admitted_task != snapshot.agent.admitted_task
        }) {
            self.task_excerpt = snapshot
                .agent
                .assignment_task
                .as_deref()
                .or(snapshot.agent.admitted_task.as_deref())
                .filter(|_| snapshot.agent.address != DEFAULT_AGENT)
                .map(crate::markup::excerpt);
        }
        self.snapshot = Some(snapshot);
        execution_started
    }
}

fn model_label(connection: &str, model: &str, effort: Option<&str>) -> String {
    let route = format!("{connection}/{model}");
    effort.map_or_else(|| route.clone(), |effort| format!("{route} · {effort}"))
}

#[derive(Debug)]
pub(crate) enum Modal {
    Jobs,
    Language(language::LanguagePicker),
    Help(crate::ui::help::Guide),
    Picker(Box<Picker>),
    Prompt(Box<Prompt>),
    Output(Box<OutputViewer>),
    StatusLineEditor(StatusLineEditor),
    Notifications(crate::notifications::NotificationEditor),
    Permissions(permissions::PermissionEditor),
    Memory(Box<crate::interaction::memory::MemoryPanel>),
    Approvals(permissions::ApprovalEditor),
    ExitConfirmation,
    SendRouteConfirmation(Box<send_route::SendRouteConfirmation>),
}

impl Modal {
    pub(crate) fn composer_anchored(&self) -> bool {
        match self {
            Self::Picker(picker) => !matches!(
                picker.kind,
                crate::menu::PickerKind::HistoryJump | crate::menu::PickerKind::Link { .. }
            ),
            Self::Prompt(prompt) => !matches!(prompt.kind, crate::menu::PromptKind::HistoryJump(_)),
            Self::Help(_) | Self::Output(_) => false,
            _ => true,
        }
    }
}

pub(crate) struct App {
    pub(crate) sidebar: crate::ui::sidebar::Sidebar,
    pub(crate) background: background_jobs::Browser,
    pub(crate) palette: crate::theme::Palette,
    #[cfg(feature = "ui-lab")]
    pub(crate) replaying: bool,
    language: language::State,
    pub(crate) active: Address,
    pub(crate) panes: HashMap<Address, Pane>,
    pub(crate) related_agents: AgentActivities,
    pub(crate) questions: questions::Questions,
    pub(crate) workspace: PathBuf,
    pub(crate) startup_skills: StartupSkills,
    pub(crate) input_history: input_history::InputHistory,
    pub(crate) endpoint: Option<String>,
    pub(crate) remote: bool,
    pub(crate) model_editor: Option<Box<crate::setup::ModelEditor>>,
    pub(crate) credential_repair: Option<Box<crate::setup::CredentialRepair>>,
    pub(crate) connection_problem: Option<String>,
    pub(crate) connecting: bool,
    pub(crate) setup_required: bool,
    pub(crate) restarting: bool,
    pub(crate) notice: Option<Notice>,
    pub(crate) alias_hint: Option<Notice>,
    pub(crate) taught_commands: HashSet<CommandMenu>,
    pub(crate) modal: Option<Modal>,
    pub(crate) statusline_settings: StatusLineSettings,
    pub(crate) notification_settings: crate::config::NotificationSettings,
    pub(crate) terminal_bell: crate::notifications::TerminalBell,
    pub(crate) permission_mode: Option<kuku_client::PermissionMode>,
    permission_mode_loading: bool,
    permission_mode_refresh_pending: bool,
    permission_mode_saving: bool,
    permission_mode_ticket: u64,
    approvals: Vec<kuku_client::PendingApproval>,
    approvals_session: Option<String>,
    approval_refresh: Option<Selection>,
    approval_refresh_dirty: bool,
    approval_after_mode_save: Option<(Address, String)>,
    pub(crate) text_selection: TextSelection,
    pub(crate) modal_selection: TextSelection,
    pub(crate) pending: HashMap<String, PendingItem>,
    pub(crate) queued_draft_reads: HashSet<(Target, String)>,
    pub(crate) editor_width: usize,
    pub(crate) transcript_area: (usize, usize),
    pub(crate) delivery_area: Rect,
    pub(crate) delivery_hits: Vec<(Range<u16>, String)>,
    pub(crate) memory_area: Rect,
    pub(crate) request_area: Rect,
    pub(crate) request_hit: Option<(Target, String)>,
    pub(crate) permission_choice_areas: [Rect; 2],
    pub(crate) contextual_hits: Vec<ContextHit>,
    pub(crate) reading_area: Rect,
    pub(crate) composer_area: Rect,
    pub(crate) recipient_area: Rect,
    pub(crate) modal_editor_width: usize,
    pub(crate) modal_page: usize,
    pub(crate) modal_info_rows: usize,
    pub(crate) quit: bool,
    pub(crate) effects: Vec<Job>,
    pub(crate) generation: u64,
    next_modal: u64,
    model_version: u64,
    startup_models: std::collections::BTreeMap<String, crate::config::ModelPreferences>,
    remembered: Option<model_preferences::Remembered>,
    pending_model_default: Option<PendingDefaultSave>,
    saving_model_default: Option<(u64, Selection)>,
    pending_queue_action: Option<PendingQueueAction>,
    checking: VecDeque<String>,
    outstanding_checks: usize,
    quit_after_save: bool,
    resolved_workspace: bool,
    pub(crate) cached: VecDeque<Address>,
    agent_picker: Option<AgentPickerState>,
    pub(crate) rewind_armed: Option<Instant>,
    pub(crate) wait_for_enter_release: bool,
    pub(crate) agent_enter_guard: bool,
}

#[derive(Debug, Default)]
pub(crate) enum StartupSkills {
    #[default]
    Loading,
    Ready(Vec<String>),
    Unavailable,
}

impl App {
    pub(crate) fn new(workspace: PathBuf, endpoint: Option<String>) -> Self {
        Self::with_session(workspace, endpoint, new_id())
    }

    pub(crate) fn with_session(
        workspace: PathBuf,
        endpoint: Option<String>,
        session: String,
    ) -> Self {
        let active = Address::main(session);
        let remote = endpoint.is_some();
        Self {
            language: Default::default(),
            palette: Default::default(),
            #[cfg(feature = "ui-lab")]
            replaying: false,
            sidebar: Default::default(),
            background: Default::default(),
            panes: HashMap::from([(active.clone(), Pane::default())]),
            related_agents: AgentActivities::default(),
            questions: questions::Questions::default(),
            cached: VecDeque::from([active.clone()]),
            active,
            workspace,
            startup_skills: StartupSkills::default(),
            input_history: input_history::InputHistory::default(),
            remote,
            endpoint,
            connection_problem: None,
            connecting: true,
            setup_required: false,
            restarting: false,
            notice: None,
            alias_hint: None,
            taught_commands: HashSet::new(),
            modal: None,
            statusline_settings: StatusLineSettings::default(),
            notification_settings: crate::config::NotificationSettings::default(),
            terminal_bell: crate::notifications::TerminalBell::default(),
            permission_mode: Some(kuku_client::PermissionMode::Full),
            permission_mode_loading: false,
            permission_mode_refresh_pending: false,
            permission_mode_saving: false,
            permission_mode_ticket: 0,
            approvals: Vec::new(),
            approvals_session: None,
            approval_refresh: None,
            approval_refresh_dirty: false,
            approval_after_mode_save: None,
            text_selection: TextSelection::default(),
            modal_selection: TextSelection::default(),
            pending: HashMap::new(),
            queued_draft_reads: HashSet::new(),
            editor_width: 80,
            transcript_area: (80, 16),
            delivery_area: Rect::ZERO,
            delivery_hits: Vec::new(),
            memory_area: Rect::ZERO,
            request_area: Rect::ZERO,
            request_hit: None,
            permission_choice_areas: [Rect::ZERO; 2],
            contextual_hits: Vec::new(),
            reading_area: Rect::ZERO,
            composer_area: Rect::ZERO,
            recipient_area: Rect::ZERO,
            modal_editor_width: 60,
            modal_page: 6,
            modal_info_rows: 4,
            quit: false,
            effects: vec![Job::Connect],
            model_editor: None,
            credential_repair: None,
            generation: 0,
            next_modal: 0,
            model_version: 0,
            startup_models: Default::default(),
            remembered: None,
            pending_model_default: None,
            saving_model_default: None,
            pending_queue_action: None,
            checking: VecDeque::new(),
            outstanding_checks: 0,
            quit_after_save: false,
            resolved_workspace: false,
            agent_picker: None,
            rewind_armed: None,
            wait_for_enter_release: false,
            agent_enter_guard: false,
        }
    }

    pub(crate) fn pane(&self) -> &Pane {
        self.panes.get(&self.active).expect("active pane")
    }

    pub(crate) fn pane_mut(&mut self) -> &mut Pane {
        self.panes.get_mut(&self.active).expect("active pane")
    }

    pub(crate) fn available(&self) -> bool {
        !self.connecting && !self.setup_required && self.connection_problem.is_none()
    }

    pub(crate) fn resolved_workspace(&self) -> Option<&Path> {
        if !self.resolved_workspace {
            return None;
        }
        let configured = self.pane().snapshot.as_ref().and_then(|snapshot| {
            let agent = &snapshot.agent;
            agent
                .active_config
                .as_ref()
                .unwrap_or(&agent.config)
                .workspace
                .as_deref()
        });
        Some(configured.unwrap_or(&self.workspace))
    }

    pub(crate) fn selection(&self) -> Selection {
        Selection {
            generation: self.generation,
            target: self.target(&self.active),
        }
    }

    pub(crate) fn modal_id(&mut self) -> u64 {
        self.next_modal = self.next_modal.wrapping_add(1);
        self.next_modal
    }

    pub(crate) fn require_service(&mut self) -> bool {
        if self.available() {
            true
        } else {
            self.problem(if self.connecting {
                ui().welcome_connecting()
            } else if self.setup_required {
                ui().app_setup_hint()
            } else {
                ui().app_offline()
            });
            false
        }
    }

    pub(crate) fn new_draft(&mut self) {
        self.select(Address::main(new_id()), false, String::new());
    }

    pub(crate) fn interrupt(&mut self) {
        self.stop_execution(false);
    }

    pub(crate) fn interrupt_current_turn(&mut self) {
        self.stop_execution(true);
    }

    fn stop_execution(&mut self, continue_queued: bool) {
        if self.pane().interruption_pending() {
            return;
        }
        if let Some(execution_id) = self.pane().execution() {
            if self.require_service() {
                self.pane_mut().stopping = Some(execution_id);
                let action = if continue_queued {
                    Action::Interrupt {
                        execution_id,
                        requester: kuku_client::StopRequester::User,
                    }
                } else {
                    Action::Cancel {
                        execution_id,
                        requester: kuku_client::StopRequester::User,
                    }
                };
                self.issue(self.active.clone(), action);
            }
        }
    }

    pub(crate) fn exit(&mut self) {
        if self
            .pending
            .values()
            .any(|item| matches!(item.stage, PendingStage::Saving))
            || self.panes.values().any(|pane| pane.value_saving)
            || self.saving_model_preferences()
        {
            self.quit_after_save = true;
            self.message(ui().app_pending());
        } else {
            self.quit = true;
        }
    }

    fn restart_prepared(
        &mut self,
        ticket: u64,
        result: Result<kuku_client::local::ServiceIdentity, Error>,
    ) {
        let Some(Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        if picker.kind != crate::menu::PickerKind::Restart || picker.ticket.id != ticket {
            return;
        }
        picker.loading = false;
        match result {
            Ok(identity) => {
                picker.header = ui().app_restart_prompt(identity.endpoint.as_str());
                picker.set_local(vec![
                    Choice::new(
                        ui().app_restart(),
                        ui().app_settle(),
                        ChoiceKind::ConfirmRestart(Box::new(identity)),
                    ),
                    Choice::new(ui().models_cancel(), "", ChoiceKind::Close),
                ]);
                picker.selected = 1;
            }
            Err(error) => picker.problem = Some(crate::feedback::message(&error)),
        }
    }

    pub(crate) fn reconnect(&mut self) {
        if self.connecting || self.restarting {
            return;
        }
        self.connecting = true;
        self.setup_required = false;
        self.connection_problem = None;
        self.notice = None;
        self.related_agents.invalidate(self.pane().last_event);
        self.generation = self.generation.wrapping_add(1);
        self.effects.push(Job::Connect);
    }

    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        self.notice
            .as_ref()
            .and_then(Notice::deadline)
            .into_iter()
            .chain(self.alias_hint.as_ref().and_then(Notice::deadline))
            .chain(self.pane().cleanup_at)
            .chain(self.background.deadline)
            .chain(self.sidebar.deadline)
            .chain(self.image_countdown_deadline(Instant::now()))
            .chain(
                self.model_editor
                    .as_ref()
                    .and_then(|editor| editor.probe_deadline()),
            )
            .min()
    }

    pub(crate) fn tick(&mut self) -> bool {
        let now = Instant::now();
        let expired = Notice::expire(&mut self.notice, now);
        let alias_expired = Notice::expire(&mut self.alias_hint, now);
        if self
            .pane()
            .cleanup_at
            .is_some_and(|at| at <= Instant::now())
        {
            self.pane_mut().cleanup_at = None;
            self.refresh();
        }
        let probes = self
            .model_editor
            .as_mut()
            .is_some_and(|editor| editor.poll_probes());
        let jobs = self.tick_jobs(now);
        let pulse = self.sidebar.tick(now);
        self.tick_image_countdown(now) || pulse || jobs || expired || alias_expired || probes
    }

    pub(crate) fn update(&mut self, update: Update) {
        self.locale().using(|| self.apply_update(update));
    }

    fn apply_update(&mut self, update: Update) {
        match update {
            Update::LanguageSaved(language, result) => self.language_saved(language, result),
            Update::ClipboardPasted(selection, ticket, result) => {
                self.clipboard_pasted(selection, ticket, result);
            }
            Update::ImagesEncoded(selection, ticket, result) => {
                self.images_encoded(selection, ticket, result);
            }
            Update::InputHistoryLoaded(path, result) => self.input_history_loaded(path, result),
            Update::InputHistorySaved(path, result) => self.input_history_saved(path, result),
            Update::SetupRequired => self.need_model_setup(),
            Update::Connected {
                endpoint,
                workspace,
            } => {
                self.connected(endpoint, workspace);
                self.credential_repair_connected();
            }
            Update::ConnectFailed(error) => {
                self.connect_failed(error);
                self.credential_repair_connect_failed();
            }
            Update::WorkspacePermission {
                ticket,
                saving,
                result,
            } => {
                if self.permission_mode_ticket == ticket {
                    self.workspace_permission_loaded(saving, result);
                }
            }
            Update::Loaded(selection, snapshot, page) if selection == self.selection() => {
                self.loaded(snapshot, page);
                // A new observation starts after its snapshot cursor. Jobs can
                // have changed while the stream was disconnected.
                self.refresh_jobs();
                self.refresh_memory_view();
                self.refresh_approvals();
            }
            Update::MemoryDocuments(selection, ticket, result) => {
                if selection == self.selection()
                    && let Some(Modal::Memory(panel)) = &mut self.modal
                    && panel.ticket == ticket
                {
                    panel.documents_loaded(match result {
                        Ok(current) if current.workspace == panel.workspace => {
                            Ok(current.documents)
                        }
                        Ok(_) => Err(ui().app_workspace_changed().into()),
                        Err(error) => Err(crate::feedback::message(&error)),
                    });
                }
            }
            Update::PendingApprovals(selection, result) => {
                self.approvals_loaded(selection, result);
            }
            Update::WatchConnected(selection) if selection == self.selection() => {
                self.pane_mut().watch = Watch::Connected;
            }
            Update::WatchReconnecting(selection, error) if selection == self.selection() => {
                self.drop_watch(Watch::Reconnecting(
                    ui().app_lost(crate::feedback::message(&error)),
                ));
            }
            Update::WatchFailed(selection, error) if selection == self.selection() => {
                self.watch_failed(error);
            }
            Update::Observation(selection, Observation::WorkspacePermission { mode })
                if selection == self.selection() =>
            {
                self.observe_workspace_permission(mode);
            }
            Update::Observation(selection, event) if selection == self.selection() => {
                let last_event = self.pane().last_event;
                self.terminal_bell
                    .observe(&event, last_event, self.notification_settings.active());
                self.observe_approval_transition(&event, last_event);
                self.observe(event)
            }
            Update::Refreshed(selection, result) if selection == self.selection() => {
                self.refreshed(result);
                self.refresh_memory_view();
            }
            Update::History(selection, request, result) => {
                self.apply_history_update(selection, request, result);
            }
            Update::RecallImageDraft(selection, event_id, result) => {
                self.recalled_image_draft(selection, event_id, result);
            }
            Update::QueuedDraft(selection, input_id, action, result) => {
                self.queued_draft_loaded(selection, input_id, action, result);
            }
            Update::RewindSource(selection, ticket, event_id, result) => {
                self.apply_rewind_source_update(selection, ticket, event_id, result);
            }
            Update::HistoryJump(selection, ticket, before, result) => {
                self.apply_history_jump(selection, ticket, before, result);
            }
            Update::FileRewindPreview(selection, ticket, result) => {
                self.history_jump_files(selection, ticket, result);
            }
            Update::RewindGroupHistory(selection, request, result) => {
                self.apply_rewind_group_history_update(selection, request, result);
            }
            Update::SendRouteLabels(ticket, labels) => self.send_route_labels(ticket, labels),
            Update::Found(ticket, result) => {
                if let Some(Modal::Picker(picker)) = &mut self.modal {
                    if picker.ticket == ticket {
                        match result {
                            Ok((choices, status)) => picker.set_results(choices, status),
                            Err(error) => {
                                picker.loading = false;
                                picker.problem = Some(crate::feedback::message(&error));
                            }
                        }
                    }
                }
            }
            Update::SpeedFinished(ticket, target, result) => {
                self.speed_work_finished(ticket, target, result)
            }
            Update::ThinkingDefaults(ticket, defaults) => self.thinking_defaults(ticket, defaults),
            Update::AgentModels(ticket, result) => self.agent_models_loaded(ticket, result),
            Update::RemovalReady(ticket, selection, result) => {
                self.removal_ready(ticket, selection, result)
            }
            Update::Removed(ticket, selection, result) => self.removed(ticket, selection, result),
            Update::ModelEditorOpened(ticket, result) => self.model_editor_opened(ticket, result),
            Update::ModelEditorSaved(ticket, editor, result) => {
                self.model_editor_saved(ticket, editor, result)
            }
            Update::ModelService(service) => {
                let choices = std::mem::take(&mut self.startup_models)
                    .remove(&service)
                    .unwrap_or_default();
                self.remembered = Some(model_preferences::Remembered::new(choices));
            }
            Update::ModelPreferenceSaved(result) => self.model_preference_saved(result),
            Update::ModelSettingSaved(route, result) => {
                let current = self.finish_default_save(
                    crate::config::ModelChoice::Thinking(route, None),
                    result.is_ok(),
                );
                if current
                    || result.is_err()
                    || !self.notice.as_ref().is_some_and(|notice| notice.error)
                {
                    self.model_setting_saved(result);
                }
            }
            Update::PreparedCredentialRepair(ticket, selection, result) => {
                self.credential_repair_prepared(ticket, selection, result)
            }
            Update::SavedCredentialRepair(ticket, selection, result) => {
                self.credential_repair_saved(ticket, selection, result)
            }
            Update::PreparedDefault(ticket, selection, follow_current, result) => {
                self.prepared_model_default(ticket, selection, follow_current, result)
            }
            Update::SavedDefault(ticket, selection, result) => {
                self.saved_model_default(ticket, selection, result)
            }
            Update::Saved(command, result) => self.saved(command, result),
            Update::ValueSaved(selection, text, result) => {
                self.value_saved(selection, text, result)
            }
            Update::Browsed(ticket, selection, result) if selection == self.selection() => {
                self.browsed(ticket, result)
            }
            Update::BackgroundJobCancelled(selection, id, result)
                if selection == self.selection() =>
            {
                self.job_cancelled(id, result)
            }
            Update::Sent(id, result) => match result {
                Ok(ack) => self.acknowledged(&id, ack),
                Err(error) => self.command_failed(&id, error, false),
            },
            Update::Checked(id, result) => self.checked(&id, result),
            Update::Discarded(id, result) => self.discarded(&id, result),
            Update::Pending(result) => match result {
                Ok(commands) => self.recover_pending(commands),
                Err(error) => self.problem(ui().app_storage(crate::feedback::message(&error))),
            },
            Update::DefaultModel(version, result) => self.default_model_updated(version, result),
            Update::RememberedModelChecked(version, problem, result) => {
                self.remembered_model_checked(version, problem, result)
            }
            Update::StartupSkills(generation, result)
                if generation == self.generation && !self.pane().exists =>
            {
                self.startup_skills = match result {
                    Ok(names) => StartupSkills::Ready(names),
                    Err(_) => StartupSkills::Unavailable,
                };
            }
            Update::Output(selection, id, result) => self.output_loaded(selection, id, result),
            Update::RestartPrepared(ticket, result) => self.restart_prepared(ticket, result),
            Update::Restarted(result) => {
                self.restarting = false;
                match result {
                    Ok(Restarted::Ready) => self.reconnect(),
                    Ok(Restarted::Busy(work)) => self.problem(ui().app_deferred(work.to_string())),
                    Err(error) => self.problem(ui().app_service(crate::feedback::message(&error))),
                }
            }
            Update::ReplySource(selection, id, result) => self.copied_reply(selection, id, result),
            Update::Loaded(..)
            | Update::WatchConnected(..)
            | Update::WatchReconnecting(..)
            | Update::WatchFailed(..)
            | Update::Observation(..)
            | Update::Refreshed(..)
            | Update::BackgroundJobCancelled(..)
            | Update::Browsed(..)
            | Update::StartupSkills(..) => {}
        }
        self.sync_pending_picker();
        self.sync_agent_picker();
        self.resume_queue_action();
    }

    pub(crate) fn target(&self, address: &Address) -> Target {
        Target {
            workspace: self.workspace.clone(),
            session_id: address.session.clone(),
            agent: address.agent.clone(),
        }
    }

    fn renew_draft_identity(&mut self) {
        let replacement = Address::main(new_id());
        let previous = std::mem::replace(&mut self.active, replacement.clone());
        let mut pane = self.panes.remove(&previous).expect("active draft");
        pane.creation_rejected = false;
        self.cached.retain(|address| address != &previous);
        self.panes.insert(replacement, pane);
        self.cache_active_pane();
    }

    fn connected(&mut self, endpoint: String, workspace: PathBuf) {
        self.connecting = false;
        self.endpoint = Some(endpoint);
        if self.resolved_workspace && self.workspace != workspace {
            self.connection_problem =
                Some(ui().app_resolved(crate::text::single_line_path(&workspace)));
            return;
        }
        self.workspace = workspace;
        self.resolved_workspace = true;
        self.bind_input_history();
        self.connection_problem = None;
        self.begin_observing();
        self.permission_mode = None;
        self.approval_after_mode_save = None;
        self.permission_mode_refresh_pending = false;
        self.permission_mode_saving = false;
        self.refresh_workspace_permission();
        self.effects.push(Job::Pending);
    }

    fn begin_observing(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.model_version = self.model_version.wrapping_add(1);
        self.invalidate_approval_view();
        self.related_agents.invalidate(0);
        let pane = self.pane_mut();
        pane.request_state_unconfirmed = pane.exists;
        pane.opening = false;
        pane.watch = Watch::Detached;
        pane.refresh_in_flight = false;
        pane.refresh_due = None;
        pane.history_in_flight = None;
        pane.turn_jump = None;
        pane.history_invalidated = false;
        if !self.available() {
            self.effects.push(Job::StopObserving);
        } else if self.pane().exists {
            let pane = self.pane_mut();
            pane.opening = true;
            pane.watch = Watch::Connecting;
            self.effects.push(Job::Observe(self.selection()));
        } else {
            self.effects
                .push(Job::ObserveWorkspacePermissions(self.selection()));
            self.preview_model();
            self.startup_skills = StartupSkills::Loading;
            self.effects.push(Job::StartupSkills(self.generation));
        }
    }

    fn cache_active_pane(&mut self) {
        self.cached.retain(|address| address != &self.active);
        self.cached.push_back(self.active.clone());
        if self.cached.len() > CACHED_PANES {
            if let Some(old) = self
                .cached
                .pop_front()
                .and_then(|address| self.panes.get_mut(&address))
            {
                old.transcript.suspend();
                old.snapshot = None;
                old.initial_model = None;
            }
        }
    }

    fn snapshot_matches_selection(&self, snapshot: &Snapshot) -> bool {
        snapshot.session_id == self.active.session
            && snapshot.agent.address == self.active.agent
            && snapshot.workspace == self.workspace
    }

    fn loaded(&mut self, mut snapshot: Box<Snapshot>, page: HistoryPage) {
        if !self.snapshot_matches_selection(&snapshot) {
            self.problem(ui().app_wrong_agent());
            return;
        }
        let active = self.active.clone();
        self.related_agents.invalidate(snapshot.cursor);
        self.questions.reconcile(&mut snapshot);
        self.related_agents.snapshot_roster(&snapshot);
        self.related_agents
            .snapshot_activity(&snapshot, &active.agent);
        let pane = self.pane_mut();
        pane.exists = true;
        pane.opening = false;
        pane.request_state_unconfirmed = false;
        let mut progress = ExecutionProgress::from_snapshot(snapshot.progress.as_ref());
        for (id, phase) in &snapshot.tool_io {
            progress.observe_tool_io(id, *phase);
        }
        let previous_cursor = pane.last_event;
        pane.last_event = snapshot.cursor;
        pane.live_floor = snapshot.cursor;
        pane.latest_reply_cursor = 0;
        pane.retired_execution_floor = snapshot
            .execution_id()
            .map_or(snapshot.cursor, |execution| execution.saturating_sub(1));
        for entry in &page.entries {
            if entry.id > previous_cursor && entry.is_user_input() && entry.agent == active.agent {
                pane.remember_history_entry(entry);
            }
        }
        if let Some(entry) = page
            .entries
            .iter()
            .rev()
            .find(|entry| entry.is_user_input() && entry.agent == snapshot.agent.address)
        {
            pane.record_submission(entry.id, SubmissionStatus::Accepted);
        }
        let reply = snapshot.reply_preview.take().filter(|reply| {
            snapshot.agent.status == AgentStatus::Running
                && snapshot.execution_id() == Some(reply.execution_id)
                && snapshot.agent.turn == Some(reply.turn)
        });
        let execution_started = pane.set_snapshot(snapshot);
        pane.progress = progress;
        pane.transcript.replace_recent(page);
        if let Some(reply) = reply {
            pane.apply_reply_preview(reply);
        }
        if pane.history_in_flight.is_none() {
            if let Some(request) = pane.transcript.restore_request() {
                pane.history_in_flight = Some(request);
                self.effects.push(Job::History(self.selection(), request));
            }
        }
        if let Some(execution_id) = execution_started {
            self.clear_execution_notice_on_start(&active, execution_id);
        }
    }

    fn drop_watch(&mut self, state: Watch) {
        self.background.invalidate_review();
        self.invalidate_approval_view();
        self.related_agents.invalidate(self.pane().last_event);
        let pane = self.pane_mut();
        pane.opening = false;
        pane.request_state_unconfirmed = true;
        if pane.refresh_in_flight {
            // This HTTP request may have captured state before the disconnect.
            // It cannot be the fresh state which re-enables request actions.
            pane.refresh_due = Some(SnapshotRefresh::Progress);
        }
        pane.watch = state;
        pane.progress.disconnected();
        pane.transcript.clear_preview();
    }

    fn refresh(&mut self) {
        self.request_refresh(SnapshotRefresh::Current);
    }

    fn request_refresh(&mut self, refresh: SnapshotRefresh) {
        if !self.available() || !self.pane().exists {
            return;
        }
        let pane = self.pane_mut();
        if !refresh.needed(pane.snapshot.as_deref()) {
            return;
        }
        if pane.refresh_in_flight {
            pane.refresh_due = Some(pane.refresh_due.map_or(refresh, |due| due.merge(refresh)));
        } else {
            pane.refresh_in_flight = true;
            let selection = self.selection();
            self.effects.push(match refresh {
                SnapshotRefresh::Progress => Job::RefreshProgress(selection),
                SnapshotRefresh::Current | SnapshotRefresh::AfterCommit(_) => {
                    Job::Refresh(selection)
                }
            });
        }
    }

    fn refreshed(&mut self, result: Result<Box<Snapshot>, Error>) {
        let active = self.active.clone();
        let pane = self.pane_mut();
        pane.refresh_in_flight = false;
        let refresh_due = pane.refresh_due.take();
        let mut requests_reconfirmed = false;
        let execution_started = match result {
            Ok(snapshot) if !self.snapshot_matches_selection(&snapshot) => {
                self.problem(ui().app_wrong_agent());
                None
            }
            Ok(mut snapshot) => {
                self.questions.reconcile(&mut snapshot);
                self.related_agents.snapshot_roster(&snapshot);
                if matches!(self.pane().watch, Watch::Connected | Watch::Connecting) {
                    self.related_agents
                        .snapshot_activity(&snapshot, &active.agent);
                }
                let pane = self.pane_mut();
                if pane.request_state_unconfirmed
                    && !pane.opening
                    && matches!(pane.watch, Watch::Connected)
                    && snapshot.cursor >= pane.last_event
                    && refresh_due.is_none_or(|due| !due.needed(Some(&snapshot)))
                {
                    pane.request_state_unconfirmed = false;
                    requests_reconfirmed = true;
                }
                snapshot.reply_preview = None;
                pane.set_snapshot(snapshot)
            }
            Err(error) => {
                self.problem(ui().app_agent_error(crate::feedback::message(&error)));
                None
            }
        };
        if let Some(refresh) = refresh_due {
            self.request_refresh(refresh);
        }
        if requests_reconfirmed {
            self.refresh_approvals();
        }
        if let Some(execution_id) = execution_started {
            self.clear_execution_notice_on_start(&active, execution_id);
        }
    }
}
