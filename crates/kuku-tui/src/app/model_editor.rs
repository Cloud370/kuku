use crossterm::event::Event;
use kuku_client::ModelSummary;

use crate::jobs::Job;
use crate::menu::{Choice, ChoiceKind, PickerKind};
use crate::setup::{ModelEditor, ModelEditorAction, SetupIntent};

use super::{App, Modal};

impl App {
    pub(super) fn need_model_setup(&mut self) {
        self.connecting = false;
        self.setup_required = true;
        self.connection_problem = None;
        self.open_models();
    }

    pub(crate) fn open_models(&mut self) {
        if self.setup_required {
            self.open_model_editor(SetupIntent::Default);
            return;
        }
        self.clear_model_default_if_closed();
        self.picker(PickerKind::Models, Vec::new());
        self.search(true);
    }

    pub(crate) fn use_model_route(&mut self, model: &ModelSummary) {
        if let Some(error) = &model.error {
            self.problem(error.message.clone());
            return;
        }
        let same_model = self.resolved_model_route().is_ok_and(|current| {
            current.connection == model.connection && current.model == model.model
        });
        if self.model_change_in_flight() {
            self.problem(ui().models_wait_setting());
            return;
        }
        let route = kuku::config::ModelRef::new(&model.connection, &model.model);
        if !self.is_subagent() {
            self.remember_model_choice(crate::config::ModelChoice::Last(Some(route.clone())));
        }
        let current = self.pane().config();
        let mut config = if same_model {
            if current.connection.as_ref() == Some(&model.connection)
                && current.model.as_ref() == Some(&model.model)
            {
                return;
            }
            current.clone()
        } else {
            self.route_config()
        };
        config.connection = Some(model.connection.clone());
        config.model = Some(model.model.clone());
        if !same_model && let Some(caps) = &model.capabilities {
            self.apply_model_preferences(&mut config, &route, caps);
        }
        self.configure(config);
    }

    pub(crate) fn open_model_editor(&mut self, intent: SetupIntent) {
        if self.remote {
            self.problem(ui().models_service_required());
            return;
        }
        if !self.setup_required && !self.require_service() {
            return;
        }
        let picker = self.picker(PickerKind::ModelActions, Vec::new());
        picker.loading = true;
        picker.header = ui().models_opening().into();
        let ticket = picker.ticket.id;
        self.effects.push(Job::OpenModelEditor(ticket, intent));
    }

    pub(crate) fn model_editor_input(
        &mut self,
        event: Event,
        open_link: fn(&str) -> std::io::Result<()>,
    ) {
        let Some(mut editor) = self.model_editor.take() else {
            return;
        };
        match editor.handle(event) {
            ModelEditorAction::None => {}
            ModelEditorAction::OpenGuide(url) => {
                // A detached launcher can exit unsuccessfully after returning.
                let failed = open_link(&url).is_err();
                self.show_link(url, failed);
            }
            ModelEditorAction::Cancel => {
                if !self.setup_required {
                    self.open_models();
                }
                return;
            }
            ModelEditorAction::Save => {
                let picker = self.picker(PickerKind::ModelActions, Vec::new());
                picker.loading = true;
                picker.header = ui().models_save_change().into();
                let ticket = picker.ticket.id;
                self.effects.push(Job::SaveModelEditor(ticket, editor));
                return;
            }
        }
        self.model_editor = Some(editor);
    }

    pub(super) fn model_editor_opened(
        &mut self,
        ticket: u64,
        result: Result<Box<ModelEditor>, String>,
    ) {
        if !self.model_editor_current(ticket) {
            return;
        }
        match result {
            Ok(editor) => {
                self.modal = None;
                self.model_editor = Some(editor);
            }
            Err(error) => {
                if self.setup_required {
                    self.modal = None;
                } else {
                    self.open_models();
                }
                self.problem(error);
            }
        }
    }

    pub(super) fn model_editor_saved(
        &mut self,
        ticket: u64,
        mut editor: Box<ModelEditor>,
        result: Result<bool, String>,
    ) {
        let current = self.model_editor_current(ticket);
        match result {
            Ok(_) if editor.is_first_run() => {
                if current {
                    self.modal = None;
                    if editor.exit_after_save() {
                        self.exit();
                        return;
                    }
                }
                self.reconnect();
            }
            Ok(applied) => {
                if current {
                    self.open_models();
                }
                self.model_setting_saved(Ok(applied));
            }
            Err(problem) if current => {
                editor.failed(problem);
                self.modal = None;
                self.model_editor = Some(editor);
            }
            Err(problem) => self.problem(problem),
        }
    }

    pub(super) fn model_setting_saved(&mut self, result: Result<bool, String>) {
        match result {
            Ok(true) => {
                if self.pane().exists {
                    self.effects.push(Job::Refresh(self.selection()));
                } else {
                    self.preview_model();
                }
                self.confirmation(ui().models_applied());
            }
            Ok(false) => self.message(ui().models_pending()),
            Err(problem) => self.problem(problem),
        }
    }

    fn model_editor_current(&self, ticket: u64) -> bool {
        matches!(&self.modal, Some(Modal::Picker(picker))
            if picker.kind == PickerKind::ModelActions && picker.ticket.id == ticket)
    }
}

use crate::{
    i18n::ui,
    jobs::Selection,
    setup::removal::{Plan, Scope},
};
use kuku::config::ModelRef;

impl App {
    pub(crate) fn removal_scope(&mut self, route: &ModelRef) {
        let t = ui();
        if !matches!(&self.modal,Some(Modal::Picker(p)) if p.kind==PickerKind::Models) {
            return;
        }
        let Some(Modal::Picker(parent)) = self.modal.take() else {
            return;
        };
        let picker = self.picker(
            PickerKind::RemovalScope,
            vec![
                Choice::new(
                    t.models_only(),
                    route.model.clone(),
                    ChoiceKind::Remove(Scope::Model),
                ),
                Choice::new(
                    t.models_provider(),
                    route.connection.clone(),
                    ChoiceKind::Remove(Scope::Provider),
                ),
            ],
        );
        picker.previous = Some(parent);
    }

    pub(crate) fn choose_removal(&mut self, choice: ChoiceKind, ticket: u64) {
        if !matches!(&self.modal,Some(Modal::Picker(p)) if p.ticket.id==ticket && matches!(p.kind,PickerKind::RemovalScope|PickerKind::RemovalReview))
        {
            return;
        }
        let Some(Modal::Picker(mut picker)) = self.modal.take() else {
            return;
        };
        let t = ui();
        match choice {
            ChoiceKind::Remove(scope) if picker.kind == PickerKind::RemovalScope => {
                let Some(ChoiceKind::ModelRoute { model, .. }) =
                    picker.previous.as_ref().and_then(|p| p.selected_choice())
                else {
                    return;
                };
                let route = ModelRef::new(model.connection, model.model);
                let review = self.picker(PickerKind::RemovalReview, Vec::new());
                review.previous = Some(picker);
                review.header = t.models_checking().into();
                review.loading = true;
                let id = review.ticket.id;
                self.effects
                    .push(Job::PrepareRemoval(id, self.selection(), route, scope));
            }
            ChoiceKind::ConfirmRemoval => {
                let Some((selection, plan)) = picker.removal.take() else {
                    return;
                };
                if selection != self.selection()
                    || self.remote
                    || !self.available()
                    || plan.blocker().is_some()
                {
                    self.problem(t.models_outdated());
                    return;
                }
                let pending = self.picker(PickerKind::ModelActions, Vec::new());
                pending.loading = true;
                pending.header = t.models_removing().into();
                let id = pending.ticket.id;
                self.effects.push(Job::Remove(id, selection, plan));
            }
            _ => self.modal = picker.previous.map(Modal::Picker),
        }
    }

    pub(super) fn removal_ready(
        &mut self,
        ticket: u64,
        selection: Selection,
        result: Result<Box<Plan>, String>,
    ) {
        let current = self.resolved_model_route().ok();
        let attached = selection == self.selection();
        let Some(Modal::Picker(p)) = &mut self.modal else {
            return;
        };
        if p.ticket.id != ticket || p.kind != PickerKind::RemovalReview {
            return;
        }
        let t = ui();
        p.loading = false;
        if !attached {
            self.modal = None;
            self.problem(t.models_outdated());
            return;
        }
        match result {
            Err(error) => p.problem = Some(error),
            Ok(plan) => {
                p.header = plan.description(current.as_ref());
                if let Some(reason) = plan.blocker() {
                    p.problem = Some(reason.into());
                } else {
                    p.removal = Some((selection, plan));
                }
            }
        }
        // The confirmation is enabled only by a layout with space for the review.
    }

    pub(super) fn removed(
        &mut self,
        ticket: u64,
        selection: Selection,
        result: Result<(String, bool), String>,
    ) {
        let visible = self.model_editor_current(ticket);
        if visible {
            self.modal = None;
        }
        let t = ui();
        match result {
            Ok((name, true)) => {
                if visible && self.selection() == selection {
                    self.open_models();
                } else if matches!(&self.modal,Some(Modal::Picker(p)) if p.kind==PickerKind::Models)
                {
                    self.search(true);
                }
                if self.pane().exists {
                    self.effects.push(Job::Refresh(self.selection()));
                } else {
                    self.preview_model();
                }
                self.confirmation(t.models_done(crate::text::single_line(&name)));
            }
            Ok((_, false)) => self.message(t.models_wait()),
            Err(error) => self.problem(error),
        }
    }
}
