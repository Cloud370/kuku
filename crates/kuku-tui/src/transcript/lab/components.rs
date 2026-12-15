//! The offline host runs the native workspace reducer and renderers. It
//! deliberately has no Jobs executor, config paths, clipboard or connection.
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use kuku_client::{Error, MemoryDocuments, PermissionMode};
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    text::Line,
};
use std::time::{Instant, SystemTime};

use super::{
    Strip, Viewer, WorkspaceView,
    catalog::{Example, Part},
    colors::Colors,
    fixtures, styles,
};
use crate::{
    app::{App, KeyboardFocus, Modal},
    i18n::{Locale, ui},
    jobs::{Job, Search, Update},
    menu::{Choice, ChoiceKind, PickerKind},
    setup::{SetupPreview, ThinkingDefaults},
    theme::{MUTED, SIDEBAR, WARNING},
    transcript::ToolView,
    ui::ActivityClock,
};

pub(super) struct Workspace {
    part: Part,
    pub app: App,
    setup: Option<Box<SetupPreview>>,
    clock: ActivityClock,
    blocked: bool,
    pub refresh: bool,
}

impl Workspace {
    pub fn new(part: Part, style: u8) -> Box<Self> {
        let mut app = App::new("/workspace/reports".into(), None);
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
        let sidebar = matches!(
            part,
            Part::Replay | Part::Sidebar | Part::Job | Part::Stop | Part::Roster
        );
        app.sidebar.show = Some(sidebar);
        if sidebar {
            app.sync_jobs(true);
        }
        let mut setup = None;
        match part {
            Part::Replay => app.lab.as_mut().unwrap().editing = Some(false),
            Part::Sidebar => app
                .pane_mut()
                .draft
                .set_text("把三份结果合并到报告里。".into()),
            Part::Job => app.open_jobs(),
            Part::Stop => app.request_job_cancel("job-3".into()),
            Part::Roster => app.open_agents(),
            Part::Composer => app.pane_mut().draft.set_text(fixtures::DRAFT.into()),
            Part::Queue => app.focus_queue_input("queue-60".into()),
            Part::Commands => app.command_menu(),
            Part::Question => {
                app.pane_mut().draft.set_text(fixtures::DRAFT.into());
                app.answer_question(&app.selection().target, "question-1");
            }
            Part::Approval => {
                app.focus_request_id(app.selection().target, "permission-1".into());
            }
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
        let mut sample = Box::new(Self {
            app,
            part,
            setup,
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
                ) || app.question_prompt().is_some()
                    || app.modal.is_none()
                        && (app.pane().keyboard_focus == KeyboardFocus::Request
                            || app.composer_focused() && !app.pane().draft.text().starts_with('/')))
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
        let app = &mut self.app;
        for _ in 0..4 {
            if app.effects.is_empty() {
                break;
            }
            let effects = std::mem::take(&mut app.effects);
            for job in effects {
                let result = match job {
                    Job::Observe(s) if s == app.selection() => {
                        let main = (self.part == Part::Replay && !app.is_subagent())
                            .then(|| std::mem::take(&mut app.pane_mut().transcript));
                        fixtures::load(app, self.part);
                        if let Some(history) = main {
                            app.pane_mut().transcript = history;
                        }
                        app.sync_jobs(app.sidebar.show == Some(true));
                        continue;
                    }
                    Job::Browse(ticket, s, request) => {
                        let Some(response) = fixtures::browser(request, &s.target.agent) else {
                            continue;
                        };
                        Update::Browsed(ticket, s, Ok(response))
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
                    Job::Output(s, ticket, id, ..) => {
                        Update::Output(s, ticket, Ok(fixtures::output(&id)))
                    }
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
                    Job::Save(command) => {
                        self.blocked = true;
                        Update::Saved(command, Err(Error::Options(ui().lab_limited().into())))
                    }
                    Job::CancelBackground(s, id) => {
                        self.blocked = true;
                        Update::BackgroundJobCancelled(
                            s,
                            id,
                            Err(Error::Options(ui().lab_limited().into())),
                        )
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

    pub fn draw(
        &mut self,
        frame: &mut Frame<'_>,
        example: Example,
        view: &Viewer,
        colors: &Colors,
        buttons: &mut Vec<(Rect, KeyCode)>,
    ) {
        let [body, foot] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(frame.area());
        self.app.lab.as_mut().unwrap().view.change(view.style);
        self.render(frame, body);
        let locale = self.app.locale();
        let t = ui();
        let mut bar = Strip::new(frame, foot, buttons, SIDEBAR);
        if view.comparing() {
            styles::chooser(&mut bar, view.style);
            return;
        }
        bar.button(KeyCode::F(8), format!(" F8 {}  ", t.lab_catalog()), false);
        if self.has_conversation() {
            bar.button(KeyCode::F(9), format!(" F9 {}  ", t.lab_style()), false);
        }
        if self.blocked {
            bar.label(t.lab_limited().to_owned(), WARNING);
            return;
        }
        let reset = format!(" Alt+R {}  ", t.lab_reset());
        let lang = if locale == Locale::Zh {
            " F10 EN  "
        } else {
            " F10 中文  "
        };
        let reserve = Line::raw(&reset).width() + Line::raw(lang).width();
        let label = format!("   {}  ·  {}  ", t.lab_preview(), example.title());
        if Line::raw(&label).width() + reserve <= usize::from(bar.space.width) {
            bar.label(label, MUTED);
        }
        if self.setup.is_some() {
            let hint = format!("   {}  ", t.lab_boundary());
            if Line::raw(&hint).width() + reserve <= usize::from(bar.space.width) {
                bar.label(hint, MUTED);
            }
        }
        let palette = format!(" Alt+C {}  ", colors.name());
        let space = usize::from(bar.space.width).saturating_sub(reserve);
        let palette_w = Line::raw(&palette).width();
        if space > palette_w + 3 {
            bar.label(" ".repeat(space - palette_w), MUTED);
            bar.button(KeyCode::Char('c'), palette, false);
        } else if space > 0 {
            bar.label(" ".repeat(space), MUTED);
        }
        bar.button(KeyCode::Char('r'), reset, false);
        bar.button(KeyCode::F(10), lang, false);
    }
}
