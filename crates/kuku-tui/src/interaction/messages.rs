use crate::app::App;
use crate::i18n::ui;
use crate::jobs::Job;
use crate::menu::{Choice, ChoiceKind, MessageAction, PickerKind};
use crate::transcript::{
    DetailKey, MessageId, MessageInfo, MessageKind, RewindGroupAction, SelectedMessage,
};

impl App {
    pub(crate) fn open_messages_picker(&mut self) {
        self.open_messages_picker_at(None);
    }

    pub(super) fn back_to_messages(&mut self, selected: SelectedMessage) {
        self.open_messages_picker_at(Some(selected));
    }

    fn open_messages_picker_at(&mut self, previous: Option<SelectedMessage>) {
        let selection = self.selection();
        if previous
            .as_ref()
            .is_some_and(|message| message.selection != selection)
        {
            self.problem(ui().actions_message_gone());
            self.modal = None;
            return;
        }
        let entries = self
            .pane()
            .transcript
            .message_entries(&selection.target.agent);
        let mut choices: Vec<_> = entries
            .into_iter()
            .map(|entry| {
                Choice::new(
                    entry.label,
                    entry.detail,
                    ChoiceKind::MessageEntry(SelectedMessage {
                        selection: selection.clone(),
                        id: entry.id,
                    }),
                )
            })
            .collect();
        let rewind_groups = self.pane().transcript.rewind_group_choices();
        if !rewind_groups.is_empty() {
            choices.push(Choice::new(
                ui().shell_rewound(),
                ui().actions_excluded(),
                ChoiceKind::RewindSection,
            ));
            for group in rewind_groups {
                let summary = group.summary.clone();
                let detail = group.label.clone();
                let rewind_event_id = group.rewind_event_id;
                let make_group_choice = |label, action| {
                    Choice::new(
                        label,
                        detail.clone(),
                        ChoiceKind::RewindGroup {
                            selection: selection.clone(),
                            rewind_event_id,
                            action,
                        },
                    )
                };
                let action_label = if group.expanded {
                    ui().actions_collapse()
                } else {
                    ui().actions_expand()
                };
                choices.push(make_group_choice(
                    format!("{action_label} · {summary}"),
                    RewindGroupAction::Toggle,
                ));
                if group.can_retry {
                    choices.push(make_group_choice(
                        ui().actions_retry_status(summary.to_string()),
                        RewindGroupAction::Retry,
                    ));
                } else if group.can_load_more {
                    choices.push(make_group_choice(
                        ui().actions_earlier(summary.to_string()),
                        RewindGroupAction::More,
                    ));
                }
            }
        }
        let has_session = self.pane().exists;
        if has_session {
            choices.insert(
                0,
                Choice::new(
                    ui().actions_branches(),
                    ui().actions_branch_hint(),
                    ChoiceKind::OpenHistoryBranches,
                ),
            );
        }
        let first = usize::from(has_session && choices.len() > 1);
        let picker = self.picker(PickerKind::Messages, choices);
        picker.selected = first;
        picker.clamp_selection();
        picker.header = ui().actions_messages().into();
        if let Some(previous) = previous {
            if let Some(index) = picker
                .visible_choices()
                .iter()
                .position(|choice| matches!(&choice.kind, ChoiceKind::MessageEntry(message) if message.id == previous.id))
            {
                picker.selected = index;
            }
        }
    }

    pub(super) fn open_message_actions(&mut self, message: SelectedMessage) {
        let Some(info) = self.resolve_message(&message) else {
            self.problem(ui().actions_message_gone());
            return;
        };
        let header = self
            .pane()
            .transcript
            .message_entries(&message.selection.target.agent)
            .into_iter()
            .find(|entry| entry.id == message.id)
            .map_or_else(
                || ui().actions_selected().to_owned(),
                |entry| ui().actions_selected_info(entry.label, entry.detail),
            );
        let mut choices = Vec::new();
        if info.editable_event.is_some() {
            choices.push(Choice::new(
                MessageAction::Edit.label(),
                ui().actions_edit(),
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Edit,
                },
            ));
            choices.push(Choice::new(
                MessageAction::Rewind.label(),
                ui().actions_keep(),
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Rewind,
                },
            ));
        }
        if !info.copy_text.is_empty() {
            choices.push(Choice::new(
                MessageAction::Copy.label(),
                ui().actions_copy(),
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Copy,
                },
            ));
        }
        if info.kind == MessageKind::Assistant {
            choices.push(Choice::new(
                MessageAction::Source.label(),
                ui().actions_markdown(),
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Source,
                },
            ));
        }
        if info.thinking.is_some() {
            choices.push(Choice::new(
                MessageAction::Thinking.label(),
                ui().actions_thinking(),
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Thinking,
                },
            ));
        }
        if let Some(key) = info.expandable.clone() {
            choices.push(Choice::new(
                MessageAction::Expand.label(),
                ui().actions_details(),
                ChoiceKind::Detail {
                    key,
                    message: Some(message.clone()),
                },
            ));
        }
        if !info.outputs.is_empty() {
            choices.push(Choice::new(
                MessageAction::FullOutput.label(),
                ui().actions_open_output(),
                ChoiceKind::MessageAction {
                    message,
                    action: MessageAction::FullOutput,
                },
            ));
        }
        self.picker(PickerKind::MessageActions, choices).header = header;
    }

    pub(super) fn execute_message_action(
        &mut self,
        message: SelectedMessage,
        action: MessageAction,
    ) {
        let Some(info) = self.resolve_message(&message) else {
            self.problem(ui().actions_message_gone());
            return;
        };
        match action {
            MessageAction::Edit => {
                if let Some(event_id) = info.editable_event {
                    self.browse_message_edits(Some(event_id));
                }
            }
            MessageAction::Rewind => {
                if let Some(target_event_id) = info.editable_event {
                    self.close_picker();
                    self.wait_for_enter_release = true;
                    self.issue(
                        self.active.clone(),
                        kuku_client::Action::RewindMessage {
                            target_event_id,
                            text: None,
                            draft_images: Vec::new(),
                            restore_files: false,
                        },
                    );
                }
            }
            MessageAction::Copy if !info.copy_text.is_empty() => {
                self.copy_selected_message(message, info)
            }
            MessageAction::Copy => self.problem(ui().actions_empty()),
            MessageAction::Source if info.kind == MessageKind::Assistant => {
                if self.reveal_selected_message(&message) {
                    self.pane_mut().transcript.close_notes();
                    let showing_source = self
                        .pane_mut()
                        .transcript
                        .toggle_message_source(&message.id, &message.selection.target.agent);
                    if let Some(showing_source) = showing_source {
                        self.confirmation(if showing_source {
                            ui().actions_source()
                        } else {
                            ui().actions_preview()
                        });
                    } else {
                        self.problem(ui().actions_message_gone());
                    }
                } else {
                    self.problem(ui().actions_message_gone());
                }
            }
            MessageAction::Thinking => {
                let Some(key) = info.thinking else {
                    self.problem(ui().actions_thinking_gone());
                    return;
                };
                if self.reveal_selected_message(&message) {
                    self.pane_mut().transcript.show_message_preview(&message.id);
                    self.project_selected_message();
                    if !self.toggle_transcript_detail(&key) {
                        self.problem(ui().actions_thinking_gone());
                    }
                } else {
                    self.problem(ui().actions_message_gone());
                }
            }
            MessageAction::Expand => {
                let Some(key) = info.expandable else {
                    self.problem(ui().actions_detail_gone());
                    return;
                };
                self.toggle_detail_choice(key, Some(message));
            }
            MessageAction::FullOutput => {
                if info.outputs.is_empty() {
                    self.problem(ui().actions_output_gone());
                    return;
                }
                self.show_outputs(info.outputs);
            }
            MessageAction::Source => {
                self.problem(ui().actions_source_only());
            }
        }
    }

    pub(super) fn toggle_detail_choice(
        &mut self,
        key: DetailKey,
        message: Option<SelectedMessage>,
    ) {
        let selected_message = message.is_some();
        if let Some(message) = message {
            let Some(info) = self.resolve_message(&message) else {
                self.problem(ui().actions_message_gone());
                return;
            };
            if info.expandable.as_ref() != Some(&key) {
                self.problem(ui().actions_detail_gone());
                return;
            }
            if !self.reveal_selected_message(&message) {
                self.problem(ui().actions_message_gone());
                return;
            }
            self.project_selected_message();
        }
        if !selected_message
            && !self
                .pane()
                .transcript
                .visible_detail_choices()
                .iter()
                .any(|(choice, _, _)| choice == &key)
        {
            self.problem(ui().actions_gone_details());
            return;
        }
        if !self.toggle_transcript_detail(&key) {
            self.problem(ui().actions_gone_details());
        }
    }

    fn copy_selected_message(&mut self, message: SelectedMessage, info: MessageInfo) {
        self.pane_mut().pending_reply_copy = None;
        self.pane_mut().pending_selected_reply_copy = None;
        if info.kind == MessageKind::Assistant && info.fetch_source {
            let MessageId::Event(id) = message.id else {
                self.problem(ui().actions_message_gone());
                return;
            };
            if self.require_service() {
                let pane = self.pane_mut();
                pane.pending_reply_copy = Some(id);
                pane.pending_selected_reply_copy = Some(id);
                self.effects.push(Job::ReplySource(message.selection, id));
            }
            return;
        }
        self.copy_text(info.copy_text);
    }

    fn resolve_message(&self, message: &SelectedMessage) -> Option<MessageInfo> {
        if message.selection != self.selection() {
            return None;
        }
        self.pane()
            .transcript
            .message_info(&message.id, &message.selection.target.agent)
    }

    fn reveal_selected_message(&mut self, message: &SelectedMessage) -> bool {
        if message.selection != self.selection() {
            return false;
        }
        self.pane_mut()
            .transcript
            .reveal_message(&message.id, &message.selection.target.agent)
    }

    fn project_selected_message(&mut self) {
        let (width, height) = self.transcript_area;
        self.pane_mut().transcript.project(width, height);
    }
}
