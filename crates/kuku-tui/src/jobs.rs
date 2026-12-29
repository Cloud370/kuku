use crate::i18n::ui;
use std::future::Future;
use std::path::PathBuf;

use kuku::config::ModelRef;
use kuku_client::local::BuildPolicy;
use kuku_client::local::RestartOutcome;
use kuku_client::{
    Acknowledgement, Action, AgentConfig, Client, Command, Connection, ConnectionOptions, Error,
    HistoryDestinations, HistoryKind, HistoryPage, JobSnapshot, ModelCatalog, ModelSelection,
    NamedValue, NamedValueKind, NamedValueSource, Observation, OutputChunk, PendingStore,
    RewindGroupPage, Snapshot, Target,
};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

use crate::app::input_history;
use crate::menu::{Choice, ChoiceKind, Ticket};
use crate::model_default::{self, PreparedDefaultSave};
use crate::setup::{
    CredentialRepairApplied, CredentialRepairPlan, CredentialRepairRequest,
    PreparedCredentialRepair, SavedCredentialRepair,
};
use crate::transcript::{HistoryRequest, REWIND_GROUP_PAGE, RewindGroupRequest};

pub(crate) mod background;
mod connect;
mod history;
pub(crate) use history::LoadedHistory;
mod observe;
mod search;
use search::find;

pub(crate) use search::subscription_labels;

const UPDATE_CAPACITY: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Selection {
    pub(crate) generation: u64,
    pub(crate) target: Target,
}

#[derive(Debug)]
pub(crate) enum Search {
    Skills(String),
    Paths(String),
    Sessions(String),
    Models(Option<ModelRef>),
    Values(Target),
    Server,
}

pub(crate) struct ValueSave {
    pub(crate) name: String,
    pub(crate) source: NamedValueSource,
    pub(crate) replace: bool,
    pub(crate) create: Option<AgentConfig>,
}

pub(crate) enum Job {
    PrepareRemoval(
        u64,
        Selection,
        kuku::config::ModelRef,
        crate::setup::removal::Scope,
    ),
    Remove(u64, Selection, Box<crate::setup::removal::Plan>),
    SaveModelPreference(crate::config::ModelChange),
    SaveLanguage(Option<crate::i18n::Language>, crate::i18n::Language),
    OpenModelEditor(u64, crate::setup::SetupIntent),
    SaveModelEditor(u64, Box<crate::setup::ModelEditor>),
    SaveModelSetting(crate::setup::ThinkingSetting),
    PrepareCredentialRepair {
        ticket: u64,
        selection: Selection,
        request: CredentialRepairRequest,
    },
    SaveCredentialRepair {
        ticket: u64,
        selection: Selection,
        plan: std::sync::Arc<CredentialRepairPlan>,
        key: String,
    },
    RestartCredentialRepair {
        ticket: u64,
        selection: Selection,
        saved: SavedCredentialRepair,
    },
    Connect,
    ReadInputHistory(PathBuf),
    WorkspacePermission {
        ticket: u64,
        workspace: PathBuf,
        mode: Option<kuku_client::PermissionMode>,
    },
    PendingApprovals(Selection),
    MemoryDocuments(Selection, u64),
    Observe(Selection),
    ObserveWorkspacePermissions(Selection),
    StopObserving,
    Refresh(Selection),
    RefreshProgress(Selection),
    History(Selection, HistoryRequest),
    RewindSource(Selection, Ticket, u64),
    QueuedDraft(Selection, String, crate::app::QueueAction),
    RecallImageDraft(Selection, u64),
    HistoryJump(Selection, Ticket, Option<u64>),
    FileRewindPreview(Selection, u64, u64),
    RewindGroupHistory(Selection, RewindGroupRequest),
    Find(Ticket, Search),
    SendRouteLabels(u64, [String; 2]),
    AgentModels(u64),
    ThinkingDefaults(u64, AgentConfig, ModelRef),
    CustomSpeed(
        u64,
        Box<crate::app::speed::SpeedTarget>,
        crate::setup::service_tier::SpeedWork,
    ),
    ClosePicker,
    PrepareDefault {
        ticket: u64,
        selection: Selection,
        route: ModelRef,
        follow_current: bool,
    },
    SaveDefault {
        ticket: u64,
        selection: Selection,
        plan: PreparedDefaultSave,
    },
    Save(Command),
    SaveValue(Selection, Box<ValueSave>),
    CancelBackground(Selection, String),
    Browse(u64, Selection, background::Request),
    StopBrowsing,
    Send(Command),
    Check(Command),
    Discard(Command),
    Pending,
    Model(AgentConfig, u64),
    CheckRememberedModel(u64, String),
    StartupSkills(u64),
    Output(Selection, u64, String, u64, usize),
    PrepareRestart(u64),
    Restart(Box<kuku_client::local::ServiceIdentity>),
    ReplySource(Selection, u64),
    Copy(String),
    PasteClipboard(Selection, u64, crate::clipboard::PasteSource),
    EncodeImages(Selection, crate::app::images::PrepareImages),
}

pub(crate) enum Update {
    RemovalReady(
        u64,
        Selection,
        Result<Box<crate::setup::removal::Plan>, String>,
    ),
    Removed(u64, Selection, Result<(String, bool), String>),
    LanguageSaved(crate::i18n::Language, crate::config::LanguageSave),
    ClipboardPasted(Selection, u64, Result<crate::clipboard::Pasted, String>),
    ImagesEncoded(
        Selection,
        u64,
        Result<Vec<kuku_client::ImageAttachment>, String>,
    ),
    SetupRequired,
    InputHistoryLoaded(
        PathBuf,
        Result<Vec<crate::app::input_history::InputRecord>, String>,
    ),
    InputHistorySaved(PathBuf, Result<(), String>),
    ModelEditorOpened(u64, Result<Box<crate::setup::ModelEditor>, String>),
    ModelEditorSaved(u64, Box<crate::setup::ModelEditor>, Result<bool, String>),
    ModelSettingSaved(kuku::config::ModelRef, Result<bool, String>),
    ModelService(String),
    ModelPreferenceSaved(crate::config::ModelSave),
    PreparedCredentialRepair(u64, Selection, Result<PreparedCredentialRepair, String>),
    SavedCredentialRepair(u64, Selection, Result<CredentialRepairApplied, String>),
    Connected {
        endpoint: String,
        workspace: PathBuf,
    },
    ConnectFailed(Error),
    WorkspacePermission {
        ticket: u64,
        saving: bool,
        result: Result<Option<kuku_client::PermissionMode>, Error>,
    },
    PendingApprovals(Selection, Result<Vec<kuku_client::PendingApproval>, Error>),
    MemoryDocuments(Selection, u64, Result<kuku_client::MemoryDocuments, Error>),
    Loaded(Selection, Box<Snapshot>, HistoryPage),
    WatchConnected(Selection),
    WatchReconnecting(Selection, Error),
    WatchFailed(Selection, Error),
    Observation(Selection, Observation),
    Refreshed(Selection, Result<Box<Snapshot>, Error>),
    History(Selection, HistoryRequest, Result<LoadedHistory, Error>),
    QueuedDraft(
        Selection,
        String,
        crate::app::QueueAction,
        Result<kuku_client::MessageDraft, Error>,
    ),
    RecallImageDraft(Selection, u64, Result<kuku_client::MessageDraft, Error>),
    RewindSource(
        Selection,
        Ticket,
        u64,
        Result<kuku_client::MessageDraft, Error>,
    ),
    HistoryJump(
        Selection,
        Ticket,
        Option<u64>,
        Result<HistoryDestinations, Error>,
    ),
    FileRewindPreview(
        Selection,
        u64,
        Result<kuku_client::FileRewindPreview, Error>,
    ),
    RewindGroupHistory(
        Selection,
        RewindGroupRequest,
        Result<RewindGroupPage, Error>,
    ),
    Found(Ticket, Result<(Vec<Choice>, String), Error>),
    SendRouteLabels(u64, [Option<String>; 2]),
    AgentModels(u64, Result<ModelCatalog, Error>),
    ThinkingDefaults(u64, crate::setup::ThinkingDefaults),
    SpeedFinished(
        u64,
        Box<crate::app::speed::SpeedTarget>,
        Result<crate::setup::service_tier::SpeedResult, String>,
    ),
    PreparedDefault(u64, Selection, bool, Result<PreparedDefaultSave, String>),
    SavedDefault(u64, Selection, Result<bool, String>),
    Saved(Command, Result<(), Error>),
    ValueSaved(Selection, Option<String>, Result<NamedValue, Error>),
    BackgroundJobCancelled(Selection, String, Result<JobSnapshot, Error>),
    Browsed(u64, Selection, Result<background::Response, Error>),
    Sent(String, Result<Acknowledgement, Error>),
    Checked(String, Result<Option<Acknowledgement>, Error>),
    Discarded(String, Result<(), Error>),
    Pending(Result<Vec<Command>, Error>),
    DefaultModel(u64, Result<ModelSelection, Error>),
    RememberedModelChecked(u64, String, Result<ModelCatalog, Error>),
    StartupSkills(u64, Result<Vec<String>, Error>),
    Output(Selection, u64, Result<OutputChunk, Error>),
    RestartPrepared(u64, Result<kuku_client::local::ServiceIdentity, Error>),
    Restarted(Result<Restarted, Error>),
    ReplySource(Selection, u64, Result<String, Error>),
}

pub(crate) enum Restarted {
    Ready,
    Busy(String),
}

enum Message {
    ModelService(String, Option<PathBuf>),
    Connection(Box<Result<Connection, Error>>),
    View(Box<Update>),
}

pub(crate) struct Jobs {
    options: ConnectionOptions,
    build: BuildPolicy<'static>,
    connection: Option<Connection>,
    model_service: Option<String>,
    tasks: JoinSet<()>,
    connector: Option<AbortHandle>,
    observer: Option<AbortHandle>,
    finder: Option<AbortHandle>,
    list_reader: Option<AbortHandle>,
    preview_reader: Option<AbortHandle>,
    sender: mpsc::Sender<Message>,
    receiver: mpsc::Receiver<Message>,
}

impl Jobs {
    pub(crate) fn new(options: ConnectionOptions, build: &'static str) -> Self {
        let (sender, receiver) = mpsc::channel(UPDATE_CAPACITY);
        Self {
            options,
            build: BuildPolicy::Start(build),
            connection: None,
            model_service: None,
            tasks: JoinSet::new(),
            connector: None,
            observer: None,
            finder: None,
            list_reader: None,
            preview_reader: None,
            sender,
            receiver,
        }
    }

    pub(crate) async fn next(&mut self) -> Option<Update> {
        let message = self.receiver.recv().await?;
        Some(self.apply(message))
    }

    pub(crate) fn try_next(&mut self) -> Option<Update> {
        let message = self.receiver.try_recv().ok()?;
        Some(self.apply(message))
    }

    pub(crate) fn start(&mut self, job: Job) {
        while self.tasks.try_join_next().is_some() {}
        match job {
            Job::PrepareRemoval(ticket, selection, route, scope) => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::RemovalReady(
                        ticket,
                        selection,
                        crate::setup::removal::Plan::prepare(
                            options,
                            connection.as_ref(),
                            route,
                            scope,
                        )
                        .await,
                    )
                });
            }
            Job::Remove(ticket, selection, plan) => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::Removed(
                        ticket,
                        selection,
                        plan.save(&options, connection.as_ref()).await,
                    )
                });
            }
            Job::OpenModelEditor(ticket, intent) => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::ModelEditorOpened(
                        ticket,
                        crate::setup::ModelEditor::open(&options, connection.as_ref(), intent)
                            .await
                            .map(Box::new),
                    )
                });
            }
            Job::SaveModelEditor(ticket, editor) => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    let result = editor.save(&options, connection.as_ref()).await;
                    Update::ModelEditorSaved(ticket, editor, result)
                });
            }
            Job::SaveModelPreference(change) => {
                let options = self.options.clone();
                let service = self.model_service.clone().expect("bound model service");
                self.spawn(async move {
                    let result = crate::i18n::blocking(move || {
                        crate::config::save_model_preference(&options, &service, &change)
                    })
                    .await
                    .unwrap_or_else(|error| Err((None, error.to_string())));
                    Update::ModelPreferenceSaved(result)
                });
            }
            Job::SaveLanguage(previous, choice) => {
                let options = self.options.clone();
                self.spawn(async move {
                    let result = crate::i18n::blocking(move || {
                        crate::config::save_language(&options, previous, choice)
                    })
                    .await
                    .unwrap_or_else(|error| Err((previous, error.to_string())));
                    Update::LanguageSaved(choice, result)
                });
            }
            Job::SaveModelSetting(change) => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::ModelSettingSaved(
                        change.target.route.clone(),
                        crate::setup::save_setting(&options, connection.as_ref(), change).await,
                    )
                });
            }
            Job::Connect => self.connect(),
            Job::ReadInputHistory(path) => {
                let source = path.clone();
                let task =
                    tokio::task::spawn_blocking(move || crate::app::input_history::read(&source));
                self.spawn(async move {
                    let result = task
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|result| result.map_err(|error| error.to_string()));
                    Update::InputHistoryLoaded(path, result)
                });
            }
            Job::Observe(selection) => {
                Self::abort(&mut self.observer);
                if let Some(connection) = &self.connection {
                    self.observer = Some(self.tasks.spawn(observe::watch(
                        connection.clone(),
                        self.build,
                        selection,
                        self.sender.clone(),
                    )));
                }
            }
            Job::ObserveWorkspacePermissions(selection) => {
                Self::abort(&mut self.observer);
                if let Some(connection) = &self.connection {
                    self.observer = Some(self.tasks.spawn(observe::watch_workspace_permissions(
                        connection.client.clone(),
                        selection,
                        self.sender.clone(),
                    )));
                }
            }
            Job::StopObserving => Self::abort(&mut self.observer),
            Job::StopBrowsing => {
                Self::abort(&mut self.list_reader);
                Self::abort(&mut self.preview_reader);
            }
            Job::Browse(ticket, selection, request) => {
                let client = self.connection.as_ref().map(|link| link.client.clone());
                let list = matches!(request, background::Request::List { .. });
                let handle = self.spawn(async move {
                    let result = match client {
                        Some(client) => request.read(&client, selection.target.clone()).await,
                        None => Err(Error::ObservationEnded),
                    };
                    Update::Browsed(ticket, selection, result)
                });
                let slot = if list {
                    &mut self.list_reader
                } else {
                    &mut self.preview_reader
                };
                Self::abort(slot);
                *slot = Some(handle);
            }
            Job::Find(ticket, query) => {
                Self::abort(&mut self.finder);
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.finder = Some(self.spawn(async move {
                    Update::Found(ticket, find(&options, connection.as_ref(), query).await)
                }));
            }
            Job::SendRouteLabels(ticket, names) => {
                Self::abort(&mut self.finder);
                let connection = self.connection.clone();
                self.finder = Some(self.spawn(async move {
                    let labels = search::send_route_labels(connection.as_ref(), &names).await;
                    Update::SendRouteLabels(ticket, labels)
                }));
            }
            Job::ThinkingDefaults(ticket, config, route) => {
                Self::abort(&mut self.finder);
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.finder = Some(self.spawn(async move {
                    Update::ThinkingDefaults(
                        ticket,
                        crate::setup::thinking_defaults(
                            &options,
                            connection.as_ref(),
                            config,
                            route,
                        )
                        .await,
                    )
                }));
            }
            Job::CustomSpeed(ticket, target, work) => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                let probing = matches!(work, crate::setup::service_tier::SpeedWork::Probe(_));
                if probing {
                    Self::abort(&mut self.finder);
                }
                let task = self.spawn(async move {
                    let result = crate::setup::service_tier::custom_service_tier(
                        &options,
                        connection.as_ref(),
                        &target,
                        work,
                    )
                    .await;
                    Update::SpeedFinished(ticket, target, result)
                });
                if probing {
                    self.finder = Some(task);
                }
            }
            Job::ClosePicker => Self::abort(&mut self.finder),
            history @ (Job::RewindSource(..) | Job::HistoryJump(..) | Job::MemoryDocuments(..)) => {
                Self::abort(&mut self.finder);
                if let Some(connection) = self.connection.clone() {
                    self.finder = Some(self.spawn(run_connected(history, connection, None)));
                }
            }
            Job::PrepareDefault {
                ticket,
                selection,
                route,
                follow_current,
            } => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::PreparedDefault(
                        ticket,
                        selection,
                        follow_current,
                        model_default::prepare(&options, connection.as_ref(), route).await,
                    )
                });
            }
            Job::SaveDefault {
                ticket,
                selection,
                plan,
            } => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::SavedDefault(
                        ticket,
                        selection,
                        model_default::save(&options, connection.as_ref(), plan).await,
                    )
                });
            }
            Job::PrepareCredentialRepair {
                ticket,
                selection,
                request,
            } => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::PreparedCredentialRepair(
                        ticket,
                        selection,
                        crate::setup::prepare_credential_repair(
                            &options,
                            connection.as_ref(),
                            request,
                        )
                        .await,
                    )
                });
            }
            Job::SaveCredentialRepair {
                ticket,
                selection,
                plan,
                key,
            } => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::SavedCredentialRepair(
                        ticket,
                        selection,
                        crate::setup::save_credential_repair(
                            &options,
                            connection.as_ref(),
                            plan,
                            key,
                        )
                        .await,
                    )
                });
            }
            Job::RestartCredentialRepair {
                ticket,
                selection,
                saved,
            } => {
                let options = self.options.clone();
                self.spawn(async move {
                    Update::SavedCredentialRepair(
                        ticket,
                        selection,
                        Ok(crate::setup::apply_credential_repair(&options, saved).await),
                    )
                });
            }
            Job::PrepareRestart(ticket) => {
                let options = self.options.clone();
                let connection = self.connection.clone();
                self.spawn(async move {
                    Update::RestartPrepared(
                        ticket,
                        prepare_restart(&options, connection.as_ref()).await,
                    )
                });
            }
            Job::Restart(identity) => {
                let options = self.options.clone();
                self.spawn(async move { Update::Restarted(restart(&options, &identity).await) });
            }
            Job::PasteClipboard(selection, ticket, source) => {
                self.spawn(async move {
                    let workspace = selection.target.workspace.clone();
                    let result = crate::i18n::blocking(move || source.read(&workspace))
                        .await
                        .unwrap_or_else(|error| Err(error.to_string()));
                    Update::ClipboardPasted(selection, ticket, result)
                });
            }
            Job::EncodeImages(selection, preparation) => {
                self.spawn(async move {
                    let ticket = preparation.ticket;
                    let result = crate::i18n::blocking(move || preparation.encode())
                        .await
                        .unwrap_or_else(|error| Err(error.to_string()));
                    Update::ImagesEncoded(selection, ticket, result)
                });
            }
            Job::Copy(_) => unreachable!("clipboard belongs to the terminal"),
            connected => {
                if let Some(connection) = self.connection.clone() {
                    let history = match &connected {
                        Job::Send(command) | Job::Check(command)
                            if matches!(&command.action, Action::Send { .. }) =>
                        {
                            input_history::InputHistory::new(&self.options)
                                .path_for(
                                    &command.target.workspace,
                                    self.options
                                        .remote
                                        .as_ref()
                                        .map(|_| connection.client.endpoint()),
                                )
                                .map(|path| (path, self.sender.clone()))
                        }
                        _ => None,
                    };
                    self.spawn(run_connected(connected, connection, history));
                }
            }
        }
    }

    fn abort(handle: &mut Option<AbortHandle>) {
        if let Some(handle) = handle.take() {
            handle.abort();
        }
    }

    fn apply(&mut self, message: Message) -> Update {
        match message {
            Message::ModelService(service, config) => {
                // Pin the authenticated file before the next onboarding check
                // or managed launch, even if the original service has stopped.
                self.options.config = config;
                self.model_service = Some(service.clone());
                Update::ModelService(service)
            }
            Message::Connection(result) => match *result {
                Ok(connection) => {
                    self.build = self.build.for_reconnect();
                    let endpoint = connection.client.endpoint().to_owned();
                    let workspace = connection.workspace.clone();
                    self.connection = Some(connection);
                    Update::Connected {
                        endpoint,
                        workspace,
                    }
                }
                Err(error) => {
                    self.connection = None;
                    Update::ConnectFailed(error)
                }
            },
            Message::View(update) => *update,
        }
    }

    fn spawn(&mut self, execute: impl Future<Output = Update> + Send + 'static) -> AbortHandle {
        let sender = self.sender.clone();
        self.tasks.spawn(ui().run(async move {
            push(&sender, execute.await).await;
        }))
    }
}

async fn run_connected(
    job: Job,
    connection: Connection,
    history: Option<(PathBuf, mpsc::Sender<Message>)>,
) -> Update {
    let client = &connection.client;
    match job {
        Job::WorkspacePermission {
            ticket,
            workspace,
            mode,
        } => {
            let result = match mode {
                Some(mode) => client
                    .set_workspace_permission(&workspace, mode)
                    .await
                    .map(Some),
                None => client.workspace_permission(&workspace).await,
            };
            Update::WorkspacePermission {
                ticket,
                saving: mode.is_some(),
                result,
            }
        }
        Job::PendingApprovals(selection) => {
            let result = client.pending_approvals(&selection.target).await;
            Update::PendingApprovals(selection, result)
        }
        Job::MemoryDocuments(selection, ticket) => {
            let result = client.memory_documents(&selection.target).await;
            Update::MemoryDocuments(selection, ticket, result)
        }
        Job::Refresh(selection) => {
            let result = client.snapshot(&selection.target).await.map(Box::new);
            Update::Refreshed(selection, result)
        }
        Job::RefreshProgress(selection) => {
            let result = client
                .observation_snapshot(&selection.target)
                .await
                .map(Box::new);
            Update::Refreshed(selection, result)
        }
        Job::History(selection, request) => {
            let result = history::load(client, &selection.target, request).await;
            Update::History(selection, request, result)
        }
        Job::RecallImageDraft(selection, event_id) => {
            let result = client.message_draft(&selection.target, event_id).await;
            Update::RecallImageDraft(selection, event_id, result)
        }
        Job::QueuedDraft(selection, input_id, action) => {
            let result = client.queued_draft(&selection.target, &input_id).await;
            Update::QueuedDraft(selection, input_id, action, result)
        }
        Job::RewindSource(selection, ticket, event_id) => {
            let result = client.message_draft(&selection.target, event_id).await;
            Update::RewindSource(selection, ticket, event_id, result)
        }
        Job::HistoryJump(selection, ticket, before) => {
            let result = client
                .history_destinations(&selection.target, before, 24)
                .await;
            Update::HistoryJump(selection, ticket, before, result)
        }
        Job::FileRewindPreview(selection, ticket, event_id) => {
            let result = client
                .file_rewind_preview(&selection.target, event_id)
                .await;
            Update::FileRewindPreview(selection, ticket, result)
        }
        Job::RewindGroupHistory(selection, request) => {
            let result = client
                .rewind_group_history(
                    &selection.target,
                    request.rewind_event_id,
                    request.before,
                    REWIND_GROUP_PAGE,
                )
                .await;
            Update::RewindGroupHistory(selection, request, result)
        }
        Job::Save(command) => {
            let save = command.clone();
            let result = tokio::task::spawn_blocking(move || connection.pending.save(&save)).await;
            Update::Saved(command, disk_result(result))
        }
        Job::SaveValue(selection, save) => {
            let result = client
                .save_named_value(
                    &selection.target,
                    &save.name,
                    &save.source,
                    save.replace,
                    save.create.as_ref(),
                )
                .await;
            let text = if let NamedValueSource::Text(text) = save.source {
                Some(text)
            } else {
                None
            };
            Update::ValueSaved(selection, text, result)
        }
        Job::CancelBackground(selection, id) => {
            let result = client
                .cancel_job(&selection.target, &id, kuku_client::StopRequester::User)
                .await;
            Update::BackgroundJobCancelled(selection, id, result)
        }
        Job::Send(command) => {
            let id = command.command_id.clone();
            let result = if let Some(history) = history {
                match client.submit(&command).await {
                    Ok(ack) => {
                        archive_input(connection.pending, history, command);
                        Ok(ack)
                    }
                    Err(error) if error.definitively_rejected() => {
                        let removal = tokio::task::spawn_blocking(move || {
                            connection.pending.remove(&command)
                        });
                        Err(disk_result(removal.await).err().unwrap_or(error))
                    }
                    Err(error) => Err(error),
                }
            } else {
                connection.pending.submit_saved(client, &command).await
            };
            Update::Sent(id, result)
        }
        Job::Check(command) => {
            let id = command.command_id.clone();
            let result = if let Some(history) = history {
                match client.recover(&command).await {
                    Ok(Some(ack)) => {
                        archive_input(connection.pending, history, command);
                        Ok(Some(ack))
                    }
                    result => result,
                }
            } else {
                connection.pending.reconcile(client, &command).await
            };
            Update::Checked(id, result)
        }
        Job::Discard(command) => {
            let id = command.command_id.clone();
            let result =
                tokio::task::spawn_blocking(move || connection.pending.remove(&command)).await;
            Update::Discarded(id, disk_result(result))
        }
        Job::Pending => {
            let workspace = connection.workspace;
            let result = tokio::task::spawn_blocking(move || connection.pending.list()).await;
            Update::Pending(disk_result(result).map(|commands| {
                commands
                    .into_iter()
                    .filter(|command| command.target.workspace == workspace)
                    .collect()
            }))
        }
        Job::Model(config, version) => {
            Update::DefaultModel(version, client.resolve_model(&config).await)
        }
        Job::CheckRememberedModel(version, problem) => {
            Update::RememberedModelChecked(version, problem, client.models().await)
        }
        Job::AgentModels(ticket) => Update::AgentModels(ticket, client.models().await),
        Job::StartupSkills(generation) => {
            let result = client
                .skills(&connection.workspace, None)
                .await
                .map(|skills| skills.into_iter().map(|skill| skill.name).collect());
            Update::StartupSkills(generation, result)
        }
        Job::PrepareDefault { .. } | Job::SaveDefault { .. } => {
            unreachable!("default-save jobs are handled before connected jobs")
        }
        Job::Output(selection, id, output_id, offset, limit) => {
            let result = client
                .output(&selection.target, &output_id, offset, limit)
                .await;
            Update::Output(selection, id, result)
        }
        Job::ReplySource(selection, id) => {
            let result = history_text(client, &selection.target, id, HistoryKind::Assistant).await;
            Update::ReplySource(selection, id, result)
        }
        Job::OpenModelEditor(..)
        | Job::PrepareRemoval(..)
        | Job::Remove(..)
        | Job::SaveModelEditor(..)
        | Job::SaveModelPreference(..)
        | Job::SaveLanguage(..)
        | Job::SaveModelSetting(..)
        | Job::PrepareCredentialRepair { .. }
        | Job::SaveCredentialRepair { .. }
        | Job::RestartCredentialRepair { .. }
        | Job::Connect
        | Job::ReadInputHistory(..)
        | Job::Observe(_)
        | Job::ObserveWorkspacePermissions(_)
        | Job::Browse(..)
        | Job::StopBrowsing
        | Job::StopObserving
        | Job::Find(_, _)
        | Job::SendRouteLabels(..)
        | Job::ThinkingDefaults(..)
        | Job::CustomSpeed(..)
        | Job::ClosePicker
        | Job::PrepareRestart(_)
        | Job::Restart(_)
        | Job::PasteClipboard(..)
        | Job::EncodeImages(..)
        | Job::Copy(_) => unreachable!("job requires service options or terminal"),
    }
}

fn archive_input(
    pending: PendingStore,
    (path, sender): (PathBuf, mpsc::Sender<Message>),
    command: Command,
) {
    let destination = path.clone();
    let received_at = input_history::receipt_time();
    let task = tokio::task::spawn_blocking(move || {
        input_history::archive_acknowledged(&destination, &pending, &command, received_at)
    });
    tokio::spawn(async move {
        let result = disk_result(task.await).map_err(|error| error.to_string());
        push(&sender, Update::InputHistorySaved(path, result)).await;
    });
}

async fn history_text(
    client: &Client,
    target: &Target,
    id: u64,
    kind: HistoryKind,
) -> Result<String, Error> {
    let page = client
        .history(target, Some(id.saturating_add(1)), 1)
        .await?;
    history_entry_text(page, target, id, kind)
}

fn history_entry_text(
    page: HistoryPage,
    target: &Target,
    id: u64,
    kind: HistoryKind,
) -> Result<String, Error> {
    page.entries
        .into_iter()
        .find(|entry| entry.id == id && entry.kind == kind && entry.agent == target.agent)
        .and_then(|entry| entry.text)
        .ok_or_else(|| Error::Protocol(ui().service_missing().into()))
}

async fn push(sender: &mpsc::Sender<Message>, update: Update) -> bool {
    sender.send(Message::View(Box::new(update))).await.is_ok()
}

fn value_choice(value: NamedValue) -> Choice {
    let kind = match value.kind {
        NamedValueKind::Text => ui().setup_text(),
        NamedValueKind::Json => "JSON",
        NamedValueKind::Bytes => ui().service_bytes(),
        NamedValueKind::Output => ui().service_output(),
    };
    Choice::new(
        value.name.clone(),
        ui().service_size(kind.to_string(), value.reference.bytes),
        ChoiceKind::Value(value),
    )
}

async fn prepare_restart(
    options: &ConnectionOptions,
    connection: Option<&Connection>,
) -> Result<kuku_client::local::ServiceIdentity, Error> {
    let service = options.local_service()?;
    let current = service
        .status()
        .await?
        .ok_or_else(|| Error::Options(ui().service_not_running().into()))?;
    if connection.is_some_and(|connection| {
        !crate::local_settings::same_service_endpoint(
            connection.client.endpoint(),
            current.endpoint(),
        )
    }) {
        return Err(Error::Options(ui().service_changed().into()));
    }
    Ok(current.identity())
}

async fn restart(
    options: &ConnectionOptions,
    identity: &kuku_client::local::ServiceIdentity,
) -> Result<Restarted, Error> {
    match options
        .local_service()?
        .restart_if_current(identity)
        .await?
    {
        RestartOutcome::Restarted(_) => Ok(Restarted::Ready),
        RestartOutcome::Deferred(status) => {
            Ok(Restarted::Busy(busy(&status.busy, status.draining)))
        }
    }
}

fn busy(items: &[String], draining: bool) -> String {
    if !items.is_empty() {
        ui().service_busy(items.join(", "))
    } else if draining {
        ui().service_draining().into()
    } else {
        ui().activity_ready().into()
    }
}

fn disk_result<T>(result: Result<Result<T, Error>, tokio::task::JoinError>) -> Result<T, Error> {
    result.map_err(|error| std::io::Error::other(format!("client storage task: {error}")))?
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use kuku_client::{ConnectionOptions, HistoryEntry, HistoryKind, HistoryPage, Target};

    use super::{Jobs, Message, Update, history_entry_text};

    #[tokio::test]
    async fn reconnect_uses_the_authenticated_config_for_onboarding_and_launch() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("custom.toml");
        std::fs::write(
            &config,
            r#"
default_model = { connection = "fixture", model = "first-model" }
[provider.fixture]
format = "openai-responses"
base_url = "https://fixture.invalid/v1"
api_key = "fixture-only-not-a-real-key"
"#,
        )
        .unwrap();
        let config = config.canonicalize().unwrap();
        let options = ConnectionOptions {
            data_dir: Some(home.path().join("data")),
            ..Default::default()
        };
        let local = options.local_service().unwrap();
        assert_ne!(local.config_path(), config);
        assert!(crate::onboarding::required(&options).await.unwrap());
        let key = crate::config::local_model_service(local.data_dir(), &config);
        let mut jobs = Jobs::new(options, "test");
        let bound = jobs.apply(Message::ModelService(key.clone(), Some(config.clone())));
        assert!(matches!(bound, Update::ModelService(service) if service == key));
        assert!(!crate::onboarding::required(&jobs.options).await.unwrap());
        assert_eq!(jobs.options.local_service().unwrap().config_path(), config);
    }

    #[test]
    fn message_source_requires_the_exact_event_agent_and_role_and_keeps_the_full_text() {
        let target = Target {
            workspace: PathBuf::from("workspace"),
            session_id: "session".into(),
            agent: "main".into(),
        };
        let text = "x".repeat(crate::transcript::MAX_BODY_BYTES + 17);
        let entry = HistoryEntry {
            id: 17,
            agent: "main".into(),
            turn: Some(1),
            kind: HistoryKind::User,
            text: Some(text.clone()),
            source: Some(kuku_client::InputSource::User),
            turn_summary: None,
            details: Default::default(),
        };
        let page = |entry| HistoryPage {
            entries: vec![entry],
            rewind_groups: Vec::new(),
            next_before: None,
        };
        assert_eq!(
            text,
            history_entry_text(page(entry.clone()), &target, 17, HistoryKind::User).unwrap()
        );
        for invalid in [
            HistoryEntry {
                id: 16,
                ..entry.clone()
            },
            HistoryEntry {
                agent: "reviewer".into(),
                ..entry.clone()
            },
            HistoryEntry {
                kind: HistoryKind::Assistant,
                ..entry.clone()
            },
            HistoryEntry {
                text: None,
                ..entry.clone()
            },
        ] {
            assert!(history_entry_text(page(invalid), &target, 17, HistoryKind::User).is_err());
        }
        let assistant = HistoryEntry {
            kind: HistoryKind::Assistant,
            ..entry
        };
        assert_eq!(
            text,
            history_entry_text(page(assistant), &target, 17, HistoryKind::Assistant).unwrap()
        );
    }
}
