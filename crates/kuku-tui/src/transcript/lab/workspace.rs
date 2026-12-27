//! The offline host runs the native workspace reducer and renderers. It
//! deliberately has no Jobs executor, config paths, clipboard or connection.
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use kuku_client::{
    Action, AgentStatus, Command, Error, HistoryEntry, HistoryKind, JobSnapshot, MemoryDocuments,
    Observation, PendingApproval, PermissionMode,
};
use ratatui::{Frame, buffer::Buffer, layout::Rect};
use std::time::{Instant, SystemTime};

use super::{WorkspaceView, catalog::Part, fixtures, scenes::Step};
use crate::{
    app::{App, Modal},
    i18n::{Locale, ui},
    jobs::{Job, Search, Update},
    menu::{Choice, ChoiceKind, PickerKind},
    setup::{SetupPreview, ThinkingDefaults},
    transcript::ToolView,
    ui::ActivityClock,
};

pub(super) struct Workspace {
    part: Part,
    pub app: App,
    pub setup: Option<Box<SetupPreview>>,
    pub jobs: Vec<JobSnapshot>,
    pub reply: Option<Command>,
    clock: ActivityClock,
    pub blocked: bool,
    pub refresh: bool,
}

impl Workspace {
    pub fn new(part: Part, style: u8) -> Box<Self> {
        let mut app = App::with_session("/workspace/reports".into(), None, "lab-demo".into());
        app.update(Update::Connected {
            endpoint: "offline".into(),
            workspace: app.workspace.clone(),
        });
        // Complete only the read needed to initialize the local permission editor.
        for effect in std::mem::take(&mut app.effects) {
            if let Job::WorkspacePermission {
                ticket, mode: None, ..
            } = effect
            {
                app.update(Update::WorkspacePermission {
                    ticket,
                    saving: false,
                    result: Ok(Some(PermissionMode::Ask)),
                });
            }
        }
        app.lab = Some(WorkspaceView::embedded(style));
        app.preview_language(ui());
        fixtures::load(&mut app, part);
        let sidebar = matches!(part, Part::Replay | Part::Roster);
        // Leave the replay on its layout default until the user toggles the sidebar.
        app.sidebar.show = (part != Part::Replay).then_some(sidebar);
        let mut setup = None;
        match part {
            Part::Replay => app.lab.as_mut().unwrap().editing = Some(false),
            Part::Roster => app.open_agents(),
            Part::Composer => app.pane_mut().draft.set_text(fixtures::DRAFT.into()),
            Part::Queue => app.focus_queue_input("queue-60".into()),
            Part::Commands => app.command_menu(),
            Part::Permissions => app.open_permissions(),
            Part::Memory => app.open_memory(),
            Part::Model => app.open_models(),
            Part::Thinking => app.open_thinking(),
            Part::Setup => app.open_language(true),
            Part::Providers => setup = Some(Box::new(SetupPreview::new(true))),
            Part::Language => app.open_language(false),
            Part::Messages => app.open_messages_picker(),
            Part::Output => app.show_output(ToolView {
                name: "run_command".into(),
                invocation: "python3 report.py --check".into(),
                summary: "test_retry · exit 1".into(),
                output_id: Some("out_42".into()),
                ..Default::default()
            }),
            Part::Status => app.edit_statusline(Ok(Default::default())),
            Part::Notifications => app.open_notifications(),
            Part::Help => app.modal = Some(Modal::Help(Default::default())),
            Part::Failure => {
                app.connection_problem = Some("localhost · connection refused".into());
                app.pane_mut().draft.set_text(fixtures::DRAFT.into());
            }
        }
        if sidebar && !app.focus_layout() {
            app.sync_jobs(true);
        }
        let mut sample = Box::new(Self {
            app,
            part,
            setup,
            jobs: vec![],
            reply: None,
            clock: Default::default(),
            blocked: false,
            refresh: false,
        });
        sample.resolve();
        sample
    }

    pub fn language(&mut self, locale: Locale) {
        self.app.preview_language(locale);
        // Pickers cache their localized rows. Rebuild the same list without
        // replacing the pane, the editor or its selection.
        locale.using(|| {
            let Some(Modal::Picker(picker)) = &mut self.app.modal else {
                return;
            };
            let open: fn(&mut App) = match picker.kind {
                PickerKind::Models => App::open_models,
                PickerKind::Commands => App::command_menu,
                PickerKind::Thinking => App::open_thinking,
                PickerKind::Agents => App::open_agents,
                PickerKind::Messages => App::open_messages_picker,
                _ => return,
            };
            let selected = picker.selected;
            let query = std::mem::take(&mut picker.query);
            open(&mut self.app);
            if let Some(Modal::Picker(picker)) = &mut self.app.modal {
                picker.query = query;
                if picker.kind == PickerKind::Commands {
                    self.app.search(false);
                }
            }
            self.resolve();
            if let Some(Modal::Picker(picker)) = &mut self.app.modal {
                picker.selected = selected;
                picker.clamp_selection();
            }
        });
    }

    pub fn input(&mut self, event: &Event, screen: &Buffer) -> bool {
        let app = &mut self.app;
        if let Event::Key(k) = event
            && k.kind == KeyEventKind::Release
        {
            return true;
        }
        self.blocked = false;
        if let Some(setup) = &mut self.setup {
            return app.locale().using(|| setup.input(event));
        }
        if let Event::Key(k) = event {
            if k.code == KeyCode::Esc && app.modal.is_none() && app.composer_focused() {
                return false;
            }
            if k.code == KeyCode::Enter
                && !k.modifiers.contains(KeyModifiers::SHIFT)
                && (matches!(
                    app.modal,
                    Some(
                        Modal::StatusLineEditor(_)
                            | Modal::Notifications(_)
                            | Modal::Permissions(_)
                    )
                ) || app.modal.is_none()
                    && app.composer_focused()
                    && !app.pane().draft.text().starts_with('/'))
            {
                self.blocked = true;
                return true;
            }
        }
        let first = matches!(&app.modal,Some(Modal::Language(picker)) if picker.first);
        app.locale().using(|| {
            app.handle_event(event.clone(), screen, |_| {
                Err(std::io::Error::other(ui().lab_limited()))
            })
        });
        if app.quit {
            return false;
        }
        if first && app.modal.is_none() {
            self.setup = Some(Box::new(SetupPreview::new(false)));
        }
        self.resolve();
        true
    }

    /// Only project known reads. Never promote a sample action to a real job.
    pub fn resolve(&mut self) {
        let limited = || Error::Options(ui().lab_limited().into());
        let app = &mut self.app;
        for _ in 0..4 {
            if app.effects.is_empty() {
                break;
            }
            let effects = std::mem::take(&mut app.effects);
            for job in effects {
                let result = match job {
                    Job::Observe(s) if s == app.selection() => {
                        if self.part == Part::Replay
                            && !app.is_subagent()
                            && let Some(snapshot) = app.pane().snapshot.clone()
                        {
                            // Playback pauses while the user inspects a peer. The cached
                            // main pane still owns the exact history and pending requests.
                            app.pane_mut().opening = false;
                            app.update(Update::WatchConnected(s.clone()));
                            app.update(Update::Refreshed(s, Ok(snapshot)));
                        } else {
                            fixtures::load(app, self.part);
                        }
                        app.sync_jobs(app.sidebar.show.unwrap_or_else(|| !app.focus_layout()));
                        continue;
                    }
                    Job::PendingApprovals(s) => {
                        let requests = app
                            .pane()
                            .permission()
                            .cloned()
                            .map(|request| PendingApproval {
                                request,
                                job_id: None,
                            })
                            .into_iter()
                            .collect();
                        Update::PendingApprovals(s, Ok(requests))
                    }
                    Job::Refresh(s) | Job::RefreshProgress(s) => Update::Refreshed(
                        s,
                        app.pane().snapshot.clone().ok_or(Error::ObservationEnded),
                    ),
                    Job::Browse(ticket, s, request) => {
                        let response = fixtures::browser(request, &s.target.agent, &self.jobs);
                        Update::Browsed(ticket, s, response.ok_or_else(limited))
                    }
                    Job::Find(ticket, query) => {
                        let choices = match query {
                            Search::Models(current) => {
                                crate::jobs::model_choices(fixtures::models(), current.as_ref())
                            }
                            Search::Skills(q) => {
                                let name = "kuku-docs";
                                let filter = q.trim_start_matches('/').trim_start_matches("skill:");
                                let skill = name.contains(filter).then(|| {
                                    Choice::new(
                                        format!("/skill:{name}"),
                                        ui().service_skill("kuku".to_owned()),
                                        ChoiceKind::Skill(name.into()),
                                    )
                                });
                                (skill.into_iter().collect(), String::new())
                            }
                            _ => (Vec::new(), String::new()),
                        };
                        Update::Found(ticket, Ok(choices))
                    }
                    Job::ThinkingDefaults(ticket, ..) => Update::ThinkingDefaults(
                        ticket,
                        ThinkingDefaults {
                            inherited: None,
                            save: None,
                        },
                    ),
                    Job::MemoryDocuments(s, ticket) => Update::MemoryDocuments(
                        s,
                        ticket,
                        Ok(MemoryDocuments {
                            workspace: app.workspace.clone(),
                            documents: vec![fixtures::document()],
                        }),
                    ),
                    Job::Output(s, ticket, id, ..) => Update::Output(
                        s,
                        ticket,
                        fixtures::output(&id, &self.jobs).ok_or_else(limited),
                    ),
                    Job::ClosePicker
                    | Job::StopBrowsing
                    | Job::StopObserving
                    | Job::SaveLanguage(..) => continue,
                    Job::OpenModelEditor(..) => {
                        self.setup = Some(Box::new(SetupPreview::new(true)));
                        continue;
                    }
                    Job::PrepareDefault {
                        ticket,
                        selection,
                        follow_current,
                        ..
                    } => Update::PreparedDefault(
                        ticket,
                        selection,
                        follow_current,
                        Err(ui().lab_limited().into()),
                    ),
                    Job::PrepareRemoval(ticket, s, ..) => {
                        Update::RemovalReady(ticket, s, Err(ui().lab_limited().into()))
                    }
                    Job::Save(command)
                        if matches!(
                            command.action,
                            Action::ReplyQuestion { .. } | Action::ReplyPermission { .. }
                        ) =>
                    {
                        self.reply = Some(command);
                        continue;
                    }
                    Job::Save(command) => {
                        self.blocked = true;
                        Update::Saved(command, Err(limited()))
                    }
                    Job::CancelBackground(s, id) => {
                        self.blocked = true;
                        Update::BackgroundJobCancelled(s, id, Err(limited()))
                    }
                    _ => {
                        self.blocked = true;
                        continue;
                    }
                };
                app.update(result);
            }
        }
        app.effects.clear();
        // This is a recorded page. Reading it later cannot extend a sample job.
        app.background.fetched_at = None;
    }

    pub fn has_conversation(&self) -> bool {
        self.setup.is_none()
            && self.app.modal.as_ref().is_none_or(Modal::composer_anchored)
            && !matches!(&self.app.modal, Some(Modal::Language(p)) if p.first)
            && !matches!(&self.app.modal, Some(Modal::Jobs) if self.app.background.zoom)
    }

    pub fn render(&mut self, frame: &mut Frame<'_>, body: Rect) {
        let app = &mut self.app;
        let locale = app.locale();
        locale.using(|| {
            if let Some(setup) = &mut self.setup {
                setup.draw(frame);
            } else if !body.is_empty() {
                let activity = self.clock.sample(app, Instant::now(), SystemTime::now());
                crate::ui::render_workspace(frame, body, app, activity);
            }
        });
        // Revealing the sidebar can request its first Jobs page during layout.
        // Paint the returned data once, without an idle animation timer.
        self.refresh = app.effects.iter().any(|job| matches!(job, Job::Browse(..)));
        if !app.effects.is_empty() {
            locale.using(|| self.resolve());
        }
    }

    pub fn apply(&mut self, step: &Step, frame: usize) {
        // Each recorded start includes both the committed dispatch that
        // drives Agent activity and the live preview for the transcript.
        if let Step::Live { event, .. } = step
            && event["type"] == "tool_start"
            && let Some(id) = event["id"].as_str()
        {
            self.commit(frame as u64, None, None, false, Some(id));
        }
        let app = &mut self.app;
        let s = app.selection();
        match step {
            // Do not replay a panel shortcut into the composer if the user closed it.
            Step::Key(KeyCode::Enter | KeyCode::Esc | KeyCode::Char('x'))
                if !matches!(app.modal, Some(Modal::Jobs)) =>
            {
                return;
            }
            Step::Key(KeyCode::Down) if app.question_prompt().is_none() => return,
            Step::Key(key) => {
                self.input(&Event::Key((*key).into()), &Buffer::empty(Rect::ZERO));
                return;
            }
            Step::Live { turn, event } => {
                let observation = Observation::Live {
                    agent: app.active.agent.clone(),
                    execution_id: app.pane().execution().unwrap_or(frame as u64),
                    cursor: frame as u64,
                    turn: Some(*turn),
                    turn_number: Some(*turn),
                    event: event.clone(),
                };
                app.update(Update::Observation(s, observation));
            }
            Step::Commit { entry, job } => {
                self.commit(frame as u64, entry.clone(), job.as_deref(), false, None)
            }
        }
        self.resolve();
    }

    pub fn commit(
        &mut self,
        id: u64,
        entry: Option<Box<HistoryEntry>>,
        job: Option<&JobSnapshot>,
        stopped: bool,
        dispatch: Option<&str>,
    ) {
        use HistoryKind::*;
        let kind = entry.as_ref().map_or(Other, |e| e.kind);
        let turn = entry
            .as_ref()
            .and_then(|e| e.turn)
            .or_else(|| job.map(|j| j.turn));
        let request_id = entry
            .as_ref()
            .and_then(|e| e.details.get("request_id")?.as_str())
            .map(str::to_owned);
        let closing = matches!(kind, QuestionReply | QuestionDefaulted | PermissionReply);
        if closing
            && (matches!(self.app.modal, Some(Modal::Approvals(_)))
                || self.app.question_prompt().is_some())
        {
            self.input(&Event::Key(KeyCode::Esc.into()), &Buffer::empty(Rect::ZERO));
        }
        let app = &mut self.app;
        let selection = app.selection();
        let operation = if let Some(job) = job {
            self.jobs.retain(|j| j.id != job.id);
            self.jobs.insert(0, job.clone());
            self.jobs.sort_by_key(|j| j.finished_at.is_some());
            Some(if job.finished_at.is_some() {
                "job_finished"
            } else {
                "job_started"
            })
        } else {
            match kind {
                Question => Some("question_asked"),
                Permission => Some("permission_waiting"),
                QuestionDefaulted => Some("question_defaulted"),
                QuestionReply => Some("question_replied"),
                PermissionReply => Some("permission_replied"),
                TurnSummary => Some("turn_settled"),
                User if entry.as_ref().is_some_and(|e| e.is_user_input()) => {
                    Some("execution_started")
                }
                _ => None,
            }
        };
        let snapshot = operation.map(|_| {
            let mut next = app.pane().snapshot.clone().expect("loaded lab");
            next.cursor = id;
            let agent = &mut next.agent;
            if let Some(entry) = &entry {
                agent.turn = turn;
                match kind {
                    Question => agent
                        .questions
                        .push(serde_json::from_value(entry.details["request"].clone()).unwrap()),
                    Permission => {
                        agent.permission =
                            Some(serde_json::from_value(entry.details["request"].clone()).unwrap())
                    }
                    QuestionDefaulted | QuestionReply => agent
                        .questions
                        .retain(|q| request_id.as_ref() != Some(&q.id)),
                    PermissionReply => agent.permission = None,
                    TurnSummary => agent.execution_id = None,
                    User if entry.is_user_input() => agent.execution_id = Some(id),
                    _ => {}
                }
            }
            agent.running_jobs = self
                .jobs
                .iter()
                .filter(|j| j.agent == agent.address && j.finished_at.is_none())
                .count();
            agent.status = if stopped {
                agent.execution_id = None;
                AgentStatus::Stopped
            } else if agent.permission.is_some() || !agent.questions.is_empty() {
                AgentStatus::Waiting
            } else if agent.execution_id.is_some() {
                AgentStatus::Running
            } else {
                AgentStatus::Idle
            };
            if let Some(main) = next.agents.iter_mut().find(|a| a.address == agent.address) {
                main.status = agent.status;
                main.execution_id = agent.execution_id;
                main.turn = agent.turn;
            }
            next
        });
        app.update(Update::Observation(
            selection.clone(),
            Observation::Committed {
                id,
                agent: Some(job.map_or_else(|| app.active.agent.clone(), |j| j.agent.clone())),
                turn,
                request_id,
                kind: match kind {
                    Assistant => "model.response",
                    ToolCall => "tool.call",
                    ToolResult => "tool.result",
                    _ if dispatch.is_some() => "runtime.tool_dispatched",
                    _ => "runtime.state",
                }
                .into(),
                operation: operation.map(str::to_owned),
                entry,
                live_commit: false,
                state_changed: false,
                turn_started_at_ms: None,
                tool_call_id: dispatch.map(str::to_owned),
                rewind_command_id: None,
                delivery: None,
                settlement: None,
                cleanup_pending: None,
            },
        ));
        if let Some(snapshot) = snapshot {
            app.update(Update::Refreshed(selection, Ok(snapshot)));
        }
    }
}
