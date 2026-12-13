use crate::app::App;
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
            self.problem("Selected message is no longer available");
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
                "Rewound · read-only",
                "Excluded from model context",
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
                    "Collapse group"
                } else {
                    "Expand group"
                };
                choices.push(make_group_choice(
                    format!("{action_label} · {summary}"),
                    RewindGroupAction::Toggle,
                ));
                if group.can_retry {
                    choices.push(make_group_choice(
                        format!("Retry · {summary}"),
                        RewindGroupAction::Retry,
                    ));
                } else if group.can_load_more {
                    choices.push(make_group_choice(
                        format!("Load earlier · {summary}"),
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
                    "Conversation branches",
                    "Return to a finished Turn or see file changes",
                    ChoiceKind::OpenHistoryBranches,
                ),
            );
        }
        let first = usize::from(has_session && choices.len() > 1);
        let picker = self.picker(PickerKind::Messages, choices);
        picker.selected = first;
        picker.clamp_selection();
        picker.header = "Active messages · Select an entry to see its actions".into();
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
            self.problem("Selected message is no longer available");
            return;
        };
        let header = self
            .pane()
            .transcript
            .message_entries(&message.selection.target.agent)
            .into_iter()
            .find(|entry| entry.id == message.id)
            .map_or_else(
                || "Selected message".to_owned(),
                |entry| format!("Selected · {} · {}", entry.label, entry.detail),
            );
        let mut choices = Vec::new();
        if info.editable_event.is_some() {
            choices.push(Choice::new(
                MessageAction::Edit.label(),
                "Open as a draft · Sending applies the edit",
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Edit,
                },
            ));
            choices.push(Choice::new(
                MessageAction::Rewind.label(),
                "Keep earlier conversation and queued inputs",
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Rewind,
                },
            ));
        }
        if !info.copy_text.is_empty() {
            choices.push(Choice::new(
                MessageAction::Copy.label(),
                "Copy this entry",
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Copy,
                },
            ));
        }
        if info.kind == MessageKind::Assistant {
            choices.push(Choice::new(
                MessageAction::Source.label(),
                "Show Markdown source for this entry",
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Source,
                },
            ));
        }
        if info.thinking.is_some() {
            choices.push(Choice::new(
                MessageAction::Thinking.label(),
                "Open thinking associated with this entry",
                ChoiceKind::MessageAction {
                    message: message.clone(),
                    action: MessageAction::Thinking,
                },
            ));
        }
        if let Some(key) = info.expandable.clone() {
            choices.push(Choice::new(
                MessageAction::Expand.label(),
                "Expand details for this entry",
                ChoiceKind::Detail {
                    key,
                    message: Some(message.clone()),
                },
            ));
        }
        if !info.outputs.is_empty() {
            choices.push(Choice::new(
                MessageAction::FullOutput.label(),
                "Open the saved output for this message",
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
            self.problem("Selected message is no longer available");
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
            MessageAction::Copy => self.problem("Selected entry has no copyable text"),
            MessageAction::Source if info.kind == MessageKind::Assistant => {
                if self.reveal_selected_message(&message) {
                    self.pane_mut().transcript.close_notes();
                    let showing_source = self
                        .pane_mut()
                        .transcript
                        .toggle_message_source(&message.id, &message.selection.target.agent);
                    if let Some(showing_source) = showing_source {
                        self.confirmation(if showing_source {
                            "Markdown source for selected message"
                        } else {
                            "Markdown preview"
                        });
                    } else {
                        self.problem("Selected message is no longer available");
                    }
                } else {
                    self.problem("Selected message is no longer available");
                }
            }
            MessageAction::Thinking => {
                let Some(key) = info.thinking else {
                    self.problem("Thinking for this message is no longer available");
                    return;
                };
                if self.reveal_selected_message(&message) {
                    self.pane_mut().transcript.show_message_preview(&message.id);
                    self.project_selected_message();
                    if !self.toggle_transcript_detail(&key) {
                        self.problem("Thinking for this message is no longer available");
                    }
                } else {
                    self.problem("Selected message is no longer available");
                }
            }
            MessageAction::Expand => {
                let Some(key) = info.expandable else {
                    self.problem("Details for this message are no longer available");
                    return;
                };
                self.toggle_detail_choice(key, Some(message));
            }
            MessageAction::FullOutput => {
                if info.outputs.is_empty() {
                    self.problem("Complete output for this tool is no longer available");
                    return;
                }
                self.show_outputs(info.outputs);
            }
            MessageAction::Source => {
                self.problem("Source is only available for assistant messages");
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
                self.problem("Selected message is no longer available");
                return;
            };
            if info.expandable.as_ref() != Some(&key) {
                self.problem("Details for this message are no longer available");
                return;
            }
            if !self.reveal_selected_message(&message) {
                self.problem("Selected message is no longer available");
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
            self.problem("These details are no longer available");
            return;
        }
        if !self.toggle_transcript_detail(&key) {
            self.problem("These details are no longer available");
        }
    }

    fn copy_selected_message(&mut self, message: SelectedMessage, info: MessageInfo) {
        self.pane_mut().pending_reply_copy = None;
        self.pane_mut().pending_selected_reply_copy = None;
        if info.kind == MessageKind::Assistant && info.fetch_source {
            let MessageId::Event(id) = message.id else {
                self.problem("Selected message is no longer available");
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
