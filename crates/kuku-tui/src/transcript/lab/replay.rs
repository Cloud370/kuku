//! The replay cursor owns the current workspace. Catalog entries can point
//! at a recorded frame or open a standalone production component.
use super::{
    Viewer, Workspace,
    catalog::{EXAMPLES, Example, Part},
    invalid,
    scenes::{self, Scene, Step},
};
use crate::{
    app::Address,
    i18n::ui,
    jobs::Update,
    keys::{AgentDirection, Shortcut},
};
use crossterm::event::{Event, KeyCode, MouseButton, MouseEventKind};
use kuku_client::{Acknowledgement, Action, HistoryKind, Receipt};
use ratatui::{buffer::Buffer, layout::Position};
use serde_json::json;
use std::{
    io,
    time::{Duration, Instant},
};

pub(super) struct Replay {
    pub scenes: Vec<Scene>,
    pub index: usize,
    pub host: Box<Workspace>,
    pub main: Address,
    pub cursor: usize,
    pub deadline: Option<Instant>,
    pub example: Option<Example>,
    pub stopped: bool,
}

impl Replay {
    pub fn new(id: Option<&str>, frame: Option<usize>, style: u8) -> io::Result<Self> {
        let scenes = scenes::all();
        let id = id.unwrap_or("flow");
        let example = EXAMPLES.iter().copied().find(|e| e.id == id);
        if example.is_some() && frame.is_some() {
            return Err(invalid(ui().lab_no_frame().into()));
        }
        let index = if example.is_some() {
            0
        } else {
            scenes.iter().position(|s| s.id == id).ok_or_else(|| {
                invalid(format!(
                    "--scene {id} · {}",
                    EXAMPLES
                        .iter()
                        .map(|e| e.id)
                        .chain(scenes.iter().map(|s| s.id))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })?
        };
        if frame.is_some_and(|n| !(1..=scenes[index].steps.len()).contains(&n)) {
            return Err(invalid(format!(
                "--frame {} · 1..={}",
                frame.unwrap(),
                scenes[index].steps.len()
            )));
        }
        let (index, frame, part) = Self::target(&scenes, index, frame, example);
        let host = Workspace::new(part, style);
        let mut out = Self {
            main: host.app.active.clone(),
            host,
            scenes,
            index,
            cursor: 0,
            deadline: None,
            example,
            stopped: false,
        };
        out.start(frame);
        Ok(out)
    }

    fn target(
        scenes: &[Scene],
        index: usize,
        frame: Option<usize>,
        example: Option<Example>,
    ) -> (usize, Option<usize>, Part) {
        let Some(e) = example else {
            return (index, frame, Part::Replay);
        };
        if e.part != Part::Replay {
            return (index, None, e.part);
        }
        scenes
            .iter()
            .enumerate()
            .find_map(|(i, s)| {
                let (_, n) = s.checkpoints.iter().find(|(id, _)| *id == e.id)?;
                Some((i, Some(*n), Part::Replay))
            })
            .expect("catalog checkpoint")
    }

    pub fn scene(&self) -> &Scene {
        &self.scenes[self.index]
    }

    fn start(&mut self, frame: Option<usize>) {
        if let Some(n) = frame {
            if self.example.is_some_and(|e| e.id == "sidebar") {
                self.host.app.sidebar.show = Some(true);
            }
            // Once positioned, the frame itself identifies the active checkpoint.
            self.example = None;
            self.seek(n);
        } else if self.example.is_none() {
            if self.scene().id == "flow" {
                self.seek(1);
                self.schedule();
            } else {
                self.seek(self.scene().steps.len());
            }
        }
    }

    fn reset(&mut self, part: Part) {
        let mut host = self
            .host
            .app
            .locale()
            .using(|| Workspace::new(part, self.view().style));
        for (address, pane) in &mut self.host.app.panes {
            if !pane.draft.text().is_empty() {
                host.app.panes.entry(address.clone()).or_default().draft =
                    std::mem::take(&mut pane.draft);
            }
        }
        if part == Part::Replay && self.cursor > 0 {
            host.app.sidebar = std::mem::take(&mut self.host.app.sidebar);
        }
        self.host = host;
        self.stopped = false;
        self.cursor = 0;
        self.deadline = None;
    }

    pub fn seek(&mut self, frame: usize) {
        self.deadline = None;
        let frame = frame.clamp(1, self.scene().steps.len());
        if self.stopped && frame >= self.cursor {
            return;
        }
        if frame < self.cursor {
            self.reset(Part::Replay);
        }
        let scene = &self.scenes[self.index];
        for n in self.cursor + 1..=frame {
            self.host.apply(&scene.steps[n - 1], n);
        }
        self.cursor = frame;
    }

    pub fn playback_keys(&self) -> bool {
        use crate::app::Modal;
        if self.cursor == self.scene().steps.len() {
            return false;
        }
        let app = &self.host.app;
        match &app.modal {
            Some(Modal::Jobs) => !app.background.searching && app.background.confirm.is_none(),
            Some(Modal::Approvals(_)) => true,
            Some(Modal::Prompt(_)) => app
                .question_prompt()
                .is_some_and(|q| q.editor.text().is_empty()),
            _ => false,
        }
    }

    pub fn in_conversation(&self) -> bool {
        self.cursor > 0
            && self.host.app.active == self.main
            && (self.view().style == 1 || self.host.app.focus_layout())
    }

    pub fn motion_sample(&self) -> bool {
        self.in_conversation() && self.scene().id == "motion"
    }

    pub fn schedule(&mut self) {
        self.deadline = self.scene().steps.get(self.cursor).map(|step| {
            let ms = match step {
                _ if self.motion_sample() => match step.entry().map(|e| e.kind) {
                    Some(HistoryKind::ToolResult) => 2050,
                    Some(HistoryKind::Assistant) => 2700,
                    _ => 210,
                },
                _ if self.scene().id == "review" => match step {
                    Step::Live { event, .. } => match event["type"].as_str() {
                        Some("tool_start") => 55,
                        Some("text") => 105,
                        _ => 170,
                    },
                    _ => match step.entry().map(|e| e.kind) {
                        Some(HistoryKind::ToolCall) => 150,
                        Some(HistoryKind::ToolResult) => 760,
                        Some(HistoryKind::TurnSummary) => 110,
                        Some(HistoryKind::User) => 950,
                        _ => 420,
                    },
                },
                Step::Live { event, .. } if event["type"] == "text" => 205,
                Step::Live { .. } => 350,
                Step::Key(KeyCode::Down) => 450,
                _ if self.host.app.question_prompt().is_some()
                    || matches!(self.host.app.modal, Some(crate::app::Modal::Approvals(_))) =>
                {
                    4200
                }
                _ if self.host.app.modal.is_some() => 2200,
                _ => 570,
            };
            Instant::now() + Duration::from_millis(ms)
        });
    }

    pub fn change(&mut self, index: usize, example: Option<Example>) {
        let (index, frame, part) = Self::target(&self.scenes, index, None, example);
        self.example = example;
        self.index = index;
        self.reset(part);
        self.start(frame);
    }

    // Accept only replies to the pending request. A changed choice has no
    // recorded continuation, so never append the original success after a denial.
    pub(super) fn accept_reply(&mut self) {
        let Some(command) = self.host.reply.take() else {
            return;
        };
        let (id, kind, text, allow) = match command.action {
            Action::ReplyPermission { request_id, allow } => {
                (request_id, HistoryKind::PermissionReply, None, Some(allow))
            }
            Action::ReplyQuestion { request_id, text } => {
                (request_id, HistoryKind::QuestionReply, Some(text), None)
            }
            _ => unreachable!("only request replies are admitted"),
        };
        let (offset, mut entry) = self.scene().steps[self.cursor..]
            .iter()
            .enumerate()
            .find_map(|(i, step)| {
                if let Some(e) = step.entry()
                    && matches!(
                        e.kind,
                        HistoryKind::PermissionReply
                            | HistoryKind::QuestionReply
                            | HistoryKind::QuestionDefaulted
                    )
                    && e.details["request_id"] == id
                {
                    Some((i, Box::new(e.clone())))
                } else {
                    None
                }
            })
            .expect("recorded request has a resolution");
        self.stopped = entry.kind != kind
            || entry.text != text
            || allow.is_some_and(|a| entry.details["allow"] != a);
        entry.kind = kind;
        entry.text = text;
        if let Some(allow) = allow {
            entry.details.insert("allow".into(), json!(allow));
        }
        let receipt = Receipt {
            command_id: command.command_id.clone(),
            event_id: entry.id,
            agent: command.target.agent,
        };
        self.host.app.update(Update::Sent(
            command.command_id,
            Ok(Acknowledgement {
                receipt,
                replayed: false,
                status: None,
                warnings: vec![],
            }),
        ));
        let frame = entry.id;
        self.host
            .commit(frame, Some(entry), None, self.stopped, None);
        // A rejected invocation never produces the recorded running job.
        if self.stopped
            && allow == Some(false)
            && let Some(result) = self
                .scene()
                .steps
                .get(self.cursor + offset + 1)
                .and_then(Step::entry)
            && result.kind == HistoryKind::ToolResult
        {
            let mut denied = result.clone();
            denied.details.retain(|k, _| {
                matches!(k.as_str(), "tool" | "tool_call_id" | "turn_number" | "ts")
            });
            denied.details.insert("status".into(), json!("error"));
            denied
                .details
                .insert("summary".into(), json!(ui().history_denied()));
            self.host
                .commit(denied.id, Some(Box::new(denied)), None, true, None);
        }
        self.host.resolve();
        self.cursor += offset + 1;
        if !self.stopped {
            self.schedule();
        }
    }

    pub(super) fn view(&self) -> &Viewer {
        &self.host.app.lab.as_ref().expect("offline workspace").view
    }

    pub(super) fn view_mut(&mut self) -> &mut Viewer {
        &mut self.host.app.lab.as_mut().expect("offline workspace").view
    }

    pub(super) fn editing(&self) -> bool {
        self.host
            .app
            .lab
            .as_ref()
            .is_some_and(|lab| lab.editing == Some(true))
    }

    pub(super) fn edit(&mut self, enabled: bool) {
        self.host
            .app
            .lab
            .as_mut()
            .expect("offline workspace")
            .editing = Some(enabled);
    }

    pub(super) fn return_to_main(&mut self) {
        if self.host.app.active != self.main {
            self.host.app.select(self.main.clone(), true, String::new());
            self.host.resolve();
        }
    }

    pub(super) fn transcript_key(&mut self, key: KeyCode) {
        let app = &mut self.host.app;
        let pane = app.panes.get_mut(&app.active).expect("active pane");
        let view = &mut app.lab.as_mut().expect("offline workspace").view;
        view.key(key, Some(&mut pane.transcript));
    }

    pub(super) fn workspace_input(&mut self, input: &Event, screen: &Buffer) -> bool {
        let app = &self.host.app;
        if app.modal.is_none() && app.composer_focused() && self.host.setup.is_none() {
            match input {
                Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
                    self.edit(app.composer_area.contains(Position::new(m.column, m.row)))
                }
                Event::Paste(_) => self.edit(true),
                Event::Key(k) if self.editing() && k.code == KeyCode::Esc => {
                    self.edit(false);
                    return true;
                }
                Event::Key(k) if self.editing() && k.code == KeyCode::Enter => {
                    self.host.app.pane_mut().draft.insert("\n");
                    return true;
                }
                Event::Key(k)
                    if !self.editing()
                        && !matches!(k.code, KeyCode::F(1..=7))
                        && AgentDirection::from_key(*k).is_none()
                        && !Shortcut::ACTIONS.matches(*k)
                        && !Shortcut::CYCLE_THINKING.matches(*k) =>
                {
                    return false;
                }
                _ => {}
            }
        }
        self.host.input(input, screen);
        true
    }
}
