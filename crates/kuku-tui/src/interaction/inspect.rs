use crate::app::{App, Modal};
use crate::i18n::ui;
use crate::jobs::Job;
use crate::menu::{Choice, ChoiceKind, Picker, PickerKind, PromptKind};
use crate::output::OutputViewer;
use crate::transcript::ToolView;

impl App {
    pub(crate) fn show_outputs(&mut self, mut outputs: Vec<ToolView>) {
        if outputs.len() == 1 {
            self.show_output(outputs.remove(0));
            return;
        }
        let choices = outputs
            .into_iter()
            .map(|tool| {
                let name = if tool.name.is_empty() {
                    ui().actions_tool().to_owned()
                } else {
                    tool.name.clone()
                };
                let detail = if tool.output_id.is_some() {
                    ui().actions_output(tool.summary.as_str())
                } else {
                    tool.summary.clone()
                };
                Choice::new(name, detail, ChoiceKind::Tool(tool))
            })
            .collect();
        let previous = self.take_picker();
        let picker = self.picker(PickerKind::Tools, choices);
        picker.header = ui().actions_outputs().into();
        picker.previous = previous;
    }

    pub(crate) fn show_output(&mut self, tool: ToolView) {
        let offset = tool.output_range.as_ref().map_or(0, |range| range.start);
        let id = self.modal_id();
        let mut viewer = OutputViewer::new(id, tool);
        viewer.previous = self.take_picker();
        self.modal = Some(Modal::Output(Box::new(viewer)));
        self.read_output(offset);
    }

    pub(crate) fn take_picker(&mut self) -> Option<Box<Picker>> {
        if let Some(Modal::Picker(picker)) = self.modal.take() {
            self.close_picker();
            Some(picker)
        } else {
            None
        }
    }

    pub(super) fn back_to_parent_picker(&mut self) -> bool {
        let previous = match &mut self.modal {
            Some(Modal::Output(viewer)) => viewer.previous.take(),
            Some(Modal::Picker(picker)) => picker.previous.take(),
            _ => None,
        };
        let Some(picker) = previous else {
            return false;
        };
        self.modal_selection.clear();
        self.modal = Some(Modal::Picker(picker));
        true
    }

    pub(super) fn back_to_output(&mut self) -> bool {
        let Some(Modal::Prompt(prompt)) = &mut self.modal else {
            return false;
        };
        let PromptKind::SaveValue {
            previous_output, ..
        } = &mut prompt.kind
        else {
            return false;
        };
        let Some(viewer) = previous_output.take() else {
            return false;
        };
        self.modal_selection.clear();
        self.modal = Some(Modal::Output(viewer));
        true
    }

    pub(super) fn read_output(&mut self, offset: u64) {
        if let Some(Modal::Output(viewer)) = &self.modal {
            if let Some((id, limit)) = viewer.read_request(offset) {
                self.effects
                    .push(Job::Output(self.selection(), viewer.id, id, offset, limit));
            }
        }
    }
}
