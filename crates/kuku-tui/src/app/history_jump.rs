use kuku_client::{
    Action, AgentStatus, Error, FileRewindPreview, HistoryDestination, HistoryDestinations,
};

use super::{App, Modal};
use crate::jobs::{Job, Selection};
use crate::menu::{
    Choice, ChoiceKind, Picker, PickerKind, PromptKind, RewindHistory, RewindLoad, Ticket,
};

impl App {
    pub(crate) fn open_history_jump(&mut self) {
        let pane = self.pane();
        if pane.original_message().is_some() {
            self.problem("Send the edited draft or press Esc before switching branches");
            return;
        }
        if !pane.exists {
            self.problem("Open a Session before switching conversation history");
            return;
        }
        if pane.snapshot.as_ref().is_some_and(|snapshot| {
            snapshot.cleaning_up
                || matches!(
                    snapshot.agent.status,
                    AgentStatus::Running | AgentStatus::Waiting
                )
        }) {
            self.problem("Wait for the Agent to finish, or stop it before switching");
            return;
        }
        if pane
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.agent.pending_inputs > 0)
        {
            self.problem(if self.has_queued_input() {
                "Queued input blocks switching · select it in Pending inputs and press Delete"
            } else {
                "Pending runtime input blocks switching · use Continue to process it"
            });
            return;
        }
        if !self.require_service() {
            return;
        }
        let selection = self.selection();
        let previous = match self.take_picker() {
            Some(mut picker) if picker.kind == PickerKind::HistoryJump => picker.previous.take(),
            picker => picker,
        };
        let picker = self.picker(PickerKind::HistoryJump, Vec::new());
        picker.previous = previous;
        picker.rewind_history = Some(RewindHistory {
            selection: selection.clone(),
            next_before: None,
            load: RewindLoad::Page {
                before: None,
                pending_up: 0,
            },
            window_limited: false,
        });
        picker.header = "Loading recent turns…".into();
        let ticket = picker.begin_search();
        self.effects.push(Job::HistoryJump(selection, ticket, None));
    }

    pub(super) fn apply_history_jump(
        &mut self,
        selection: Selection,
        ticket: Ticket,
        before: Option<u64>,
        result: Result<HistoryDestinations, Error>,
    ) {
        let choices = result.map(|page| {
            let choices = page
                .points
                .into_iter()
                .filter(|destination| {
                    destination.point.can_continue
                        && before.is_none_or(|cursor| destination.point.event_id < cursor)
                })
                .map(|destination| {
                    let preview = destination
                        .point
                        .preview
                        .as_deref()
                        .map_or_else(String::new, crate::text::single_line);
                    Choice::new(
                        format!("Turn {}", destination.point.number),
                        preview,
                        ChoiceKind::HistoryJumpReview(destination),
                    )
                })
                .collect();
            (choices, page.next_before)
        });
        self.apply_rewind_page(selection, ticket, before, choices);
    }

    pub(crate) fn review_history_jump(&mut self, destination: HistoryDestination) {
        if !destination.point.can_continue
            || matches!(&self.modal, Some(Modal::Picker(picker)) if picker.loading)
        {
            return;
        }
        let selection = self.selection();
        let existing_draft =
            !self.pane().draft.text().is_empty() || !self.pane().value_attachments.is_empty();
        let title = format!("Switch to Turn {}", destination.point.number);
        let previous = match self.modal.take() {
            Some(Modal::Picker(picker)) => Some(picker),
            _ => None,
        };
        self.modal_selection.clear();
        self.effects.push(Job::ClosePicker);
        self.prompt(
            PromptKind::HistoryJump(Box::new(HistoryJumpPrompt {
                selection: selection.clone(),
                destination,
                previous,
                existing_draft,
                files: None,
            })),
            title,
            "",
        );
    }

    pub(crate) fn back_from_history_jump(&mut self) -> bool {
        let Some(prompt) = self.history_jump_prompt() else {
            return false;
        };
        self.modal = prompt.previous.take().map(Modal::Picker);
        self.modal_selection.clear();
        true
    }

    pub(crate) fn toggle_history_jump_files(&mut self) {
        let request = self.modal_id();
        let Some(prompt) = self.history_jump_prompt() else {
            return;
        };
        if !prompt.can_restore_files() {
            return;
        }
        if prompt.file_restore_selected() {
            prompt.files = None;
        } else {
            prompt.files = Some(Preview::Loading(request));
            let job = Job::FileRewindPreview(
                prompt.selection.clone(),
                request,
                prompt.destination.point.event_id,
            );
            self.effects.push(job);
        }
        if let Some(Modal::Prompt(prompt)) = &mut self.modal {
            prompt.instructions_top = 0;
        }
    }

    pub(super) fn history_jump_files(
        &mut self,
        selection: Selection,
        ticket: u64,
        result: Result<FileRewindPreview, Error>,
    ) {
        if selection == self.selection() {
            if let Some(files) = self
                .history_jump_prompt()
                .and_then(|prompt| prompt.files.as_mut())
            {
                files.complete(ticket, result);
            }
        }
    }

    pub(crate) fn confirm_history_jump(&mut self) {
        let selection = self.selection();
        let Some(prompt) = self.history_jump_prompt() else {
            return;
        };
        if prompt.selection != selection {
            self.modal = None;
            return;
        }
        if !prompt.ready() || !self.require_service() {
            return;
        }
        let Some(Modal::Prompt(prompt)) = self.modal.take() else {
            unreachable!("checked history confirmation");
        };
        let PromptKind::HistoryJump(prompt) = prompt.kind else {
            unreachable!("checked history confirmation");
        };
        let file_restore = prompt.files.and_then(|files| match files {
            Preview::Ready(files) if !files.changes.is_empty() => Some(files.fingerprint),
            _ => None,
        });
        self.issue(
            self.active.clone(),
            Action::HistoryJump {
                target_event_id: prompt.destination.point.event_id,
                file_restore,
            },
        );
    }

    fn history_jump_prompt(&mut self) -> Option<&mut HistoryJumpPrompt> {
        let Some(Modal::Prompt(prompt)) = &mut self.modal else {
            return None;
        };
        match &mut prompt.kind {
            PromptKind::HistoryJump(review) => Some(review),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(crate) enum Preview<T> {
    Loading(u64),
    Ready(T),
    Failed(String),
}

impl<T> Preview<T> {
    fn complete(&mut self, ticket: u64, result: Result<T, Error>) {
        if matches!(self, Self::Loading(current) if *current == ticket) {
            *self = match result {
                Ok(value) => Self::Ready(value),
                Err(error) => Self::Failed(error.to_string()),
            };
        }
    }
}

#[derive(Debug)]
pub(crate) struct HistoryJumpPrompt {
    selection: Selection,
    previous: Option<Box<Picker>>,
    pub(crate) destination: HistoryDestination,
    pub(crate) existing_draft: bool,
    pub(crate) files: Option<Preview<FileRewindPreview>>,
}

impl HistoryJumpPrompt {
    pub(crate) fn can_restore_files(&self) -> bool {
        self.destination.current_branch
    }

    pub(crate) fn file_restore_selected(&self) -> bool {
        self.files
            .as_ref()
            .is_some_and(|files| !matches!(files, Preview::Ready(plan) if plan.changes.is_empty()))
    }

    pub(crate) fn ready(&self) -> bool {
        self.files
            .as_ref()
            .is_none_or(|files| matches!(files, Preview::Ready(_)))
    }
}
