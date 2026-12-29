use crate::config::ModelChoice;
use crate::i18n::ui;
use kuku::config::ModelRef;
use kuku_client::{Action, AgentConfig, Error, ModelCatalog, ModelSelection};

use crate::jobs::{Job, Selection};
use crate::menu::PickerKind;
use crate::model_default::PreparedDefaultSave;

use super::{App, Modal, Pane, PendingStage};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Preview {
    #[default]
    Current,
    Remembered,
    Refresh,
}

pub(super) struct PendingDefaultSave {
    ticket: u64,
    selection: Selection,
    follow_current: bool,
    plan: PreparedDefaultSave,
}

#[cfg(test)]
#[path = "model_default_tests.rs"]
mod tests;

impl Pane {
    pub(crate) fn next_model_label(&self, width: usize) -> Option<String> {
        if self.next_thinking().is_some() {
            return None;
        }
        let snapshot = self.snapshot.as_ref()?;
        let model = snapshot.pending_selection.as_ref()?;
        if snapshot.selection.as_ref().is_some_and(|active| {
            active.connection == model.connection
                && active.model == model.model
                && active.protocol == model.protocol
                && active.request_url == model.request_url
                && active.settings.service_tier != model.settings.service_tier
        }) {
            let tier = crate::text::service_tier_label(model.settings.service_tier.as_deref());
            return Some(crate::text::shorten(&ui().models_next_tier(tier), width));
        }
        let route = if model.capabilities.subscription_channel.is_some() {
            crate::text::single_line(&model.model)
        } else {
            crate::text::single_line(&format!("{}/{}", model.connection, model.model))
        };
        let effort = crate::text::effort_label(model.settings.reasoning_effort.as_deref());
        let prefix = format!("{} · ", ui().models_next_request());
        Some(format!(
            "{prefix}{}",
            crate::text::with_suffix(
                &route,
                &effort,
                width.saturating_sub(unicode_width::UnicodeWidthStr::width(prefix.as_str()))
            )
        ))
    }
}

impl App {
    pub(crate) fn resolved_model_route(&self) -> Result<ModelRef, &'static str> {
        let pane = self.pane();
        if pane.exists {
            if self.model_change_in_flight() {
                return Err(ui().models_busy());
            }
            let snapshot = pane.snapshot.as_ref().ok_or(ui().models_wait_agent())?;
            if snapshot.pending_selection_error.is_some() || snapshot.selection_error.is_some() {
                return Err(ui().models_wait_agent());
            }
            let selection = snapshot
                .pending_selection
                .as_ref()
                .or(snapshot.selection.as_ref())
                .ok_or(ui().models_no_model())?;
            Ok(ModelRef {
                connection: selection.connection.clone(),
                model: selection.model.clone(),
            })
        } else {
            if pane.waiting_for_configuration() {
                return Err(ui().models_draft_busy());
            }
            if pane.model_problem.is_some() {
                return Err(ui().models_draft_select());
            }
            let selection = pane
                .initial_model
                .as_ref()
                .ok_or(ui().models_draft_wait())?;
            Ok(ModelRef {
                connection: selection.connection.clone(),
                model: selection.model.clone(),
            })
        }
    }

    pub(crate) fn prepare_model_default(&mut self, selected: Option<ModelRef>) {
        if self.remote {
            self.problem(ui().models_service_required());
            return;
        }
        if !self.require_service() {
            return;
        }
        if self.saving_model_default.is_some() {
            self.problem(ui().models_saving());
            return;
        }
        let follow_current = selected.is_none();
        let route = match selected.map_or_else(|| self.resolved_model_route(), Ok) {
            Ok(route) => route,
            Err(problem) => {
                self.problem(problem);
                return;
            }
        };
        self.pending_model_default = None;
        let selection = self.selection();
        let picker = self.picker(PickerKind::ModelDefault, Vec::new());
        picker.loading = true;
        picker.header = ui().models_read_config().into();
        let ticket = picker.ticket.id;
        self.effects.push(Job::PrepareDefault {
            ticket,
            selection,
            route,
            follow_current,
        });
    }

    pub(crate) fn confirm_model_default(&mut self, ticket: u64) {
        let Some(pending) = self.pending_model_default.take() else {
            self.problem(ui().models_expired());
            return;
        };
        if pending.ticket != ticket || pending.selection != self.selection() {
            self.problem(ui().models_agent_stale());
            return;
        }
        if pending.follow_current
            && !self
                .resolved_model_route()
                .is_ok_and(|route| route == *pending.plan.route())
        {
            self.problem(ui().models_route_stale());
            return;
        }
        if !self.begin_default_save(ModelChoice::Last(None)) {
            return;
        }
        self.saving_model_default = Some((ticket, pending.selection.clone()));
        self.effects.push(Job::SaveDefault {
            ticket,
            selection: pending.selection,
            plan: pending.plan,
        });
    }

    pub(crate) fn cancel_model_default(&mut self, ticket: u64) {
        if self
            .pending_model_default
            .as_ref()
            .is_some_and(|pending| pending.ticket == ticket)
        {
            self.pending_model_default = None;
        }
    }

    pub(crate) fn clear_model_default_if_closed(&mut self) {
        let confirmation_open = matches!(
            &self.modal,
            Some(Modal::Picker(picker)) if matches!(&picker.kind, PickerKind::ModelDefault)
        );
        if !confirmation_open
            || self
                .pending_model_default
                .as_ref()
                .is_some_and(|pending| pending.selection != self.selection())
        {
            self.pending_model_default = None;
        }
    }

    pub(super) fn prepared_model_default(
        &mut self,
        ticket: u64,
        selection: Selection,
        follow_current: bool,
        result: Result<PreparedDefaultSave, String>,
    ) {
        let current_modal = matches!(
            self.modal,
            Some(Modal::Picker(ref picker))
                if matches!(picker.kind, PickerKind::ModelDefault) && picker.ticket.id == ticket
        );
        if !current_modal {
            return;
        }
        if selection != self.selection() {
            self.modal = None;
            self.problem(ui().models_target_changed());
            return;
        }
        match result {
            Ok(plan)
                if !follow_current
                    || self
                        .resolved_model_route()
                        .is_ok_and(|route| route == *plan.route()) =>
            {
                let header = plan.confirmation_header();
                if let Some(Modal::Picker(picker)) = &mut self.modal {
                    picker.loading = false;
                    picker.problem = None;
                    picker.header = header;
                    // The review enables confirmation only after the impact fits.
                }
                self.pending_model_default = Some(PendingDefaultSave {
                    ticket,
                    selection,
                    follow_current,
                    plan,
                });
            }
            Ok(_) => {
                self.modal = None;
                self.problem(ui().models_selection_changed());
            }
            Err(problem) => {
                if let Some(Modal::Picker(picker)) = &mut self.modal {
                    picker.loading = false;
                    picker.problem = Some(problem);
                    picker.header = ui().models_retry().into();
                }
            }
        }
    }

    pub(super) fn saved_model_default(
        &mut self,
        ticket: u64,
        selection: Selection,
        result: Result<bool, String>,
    ) {
        let active_save =
            self.saving_model_default
                .as_ref()
                .is_some_and(|(active_ticket, active_selection)| {
                    *active_ticket == ticket && *active_selection == selection
                });
        if !active_save {
            return;
        }
        self.saving_model_default = None;
        let current = self.finish_default_save(ModelChoice::Last(None), result.is_ok());
        match result {
            Ok(_) if !current && self.notice.as_ref().is_some_and(|notice| notice.error) => {}
            Ok(true) => {
                if current && !self.pane().exists {
                    self.preview_model();
                }
                self.confirmation(ui().models_default_applied());
            }
            Ok(false) => self.message(ui().models_default_pending()),
            Err(problem) => self.problem(problem),
        }
    }

    pub(super) fn model_change_in_flight(&self) -> bool {
        let target = self.target(&self.active);
        self.pane().waiting_for_configuration()
            || self.pending.values().any(|item| {
                item.command.target == target
                    && matches!(item.command.action, Action::Configure { .. })
                    && !matches!(item.stage, PendingStage::Rejected(_))
            })
    }

    pub(crate) fn configure(&mut self, mut config: AgentConfig) {
        if self.pane().exists {
            if self.model_change_in_flight() {
                self.problem(ui().models_wait_setting());
                return;
            }
            self.issue(
                self.active.clone(),
                Action::Configure {
                    config: Box::new(config),
                },
            );
        } else {
            let pane = self.pane_mut();
            let keep = pane.initial_model.is_some()
                && !pane.model_route_changed(&config)
                && pane.initial_config.reasoning_effort != config.reasoning_effort;
            // Changing settings on a draft that follows the shared default
            // targets the route displayed when the user made that choice.
            if config.connection.is_none()
                && config.model.is_none()
                && let Some(model) = &pane.initial_model
            {
                config.connection = Some(model.connection.clone());
                config.model = Some(model.model.clone());
            }
            pane.initial_config = config;
            self.request_model_preview(if keep {
                Preview::Refresh
            } else {
                Preview::Current
            });
        }
    }

    pub(super) fn preview_model(&mut self) {
        let pane = self.pane();
        if pane.model_preview == Preview::Remembered {
            // A retry belongs to the draft, even if a preference write
            // failed or another window changed the saved selection.
            self.request_model_preview(Preview::Remembered);
        } else if pane.initial_config.model.is_none()
            && pane.initial_config.connection.is_none()
            && let Some(route) = self.last_model().cloned()
        {
            let config = &mut self.pane_mut().initial_config;
            config.connection = Some(route.connection);
            config.model = Some(route.model);
            self.request_model_preview(Preview::Remembered);
        } else {
            self.request_model_preview(Preview::Current);
        }
    }

    fn request_model_preview(&mut self, preview: Preview) {
        if self.require_service() {
            self.model_version = self.model_version.wrapping_add(1);
            let config = self.pane().initial_config.clone();
            let pane = self.pane_mut();
            pane.model_preview = preview;
            if preview != Preview::Refresh {
                pane.model_problem = None;
                pane.initial_model = None;
            }
            self.effects.push(Job::Model(config, self.model_version));
        }
    }

    pub(super) fn default_model_updated(
        &mut self,
        version: u64,
        result: Result<ModelSelection, Error>,
    ) {
        if version != self.model_version || self.pane().exists {
            return;
        }
        if self.pane().model_preview == Preview::Remembered
            && let Err(
                error @ Error::Service {
                    status: 400, code, ..
                },
            ) = &result
            && matches!(code.as_str(), "model_configuration" | "invalid_request")
        {
            // A registered model with invalid settings can fail the same way
            // as a deleted one. Keep the draft pinned until the catalog answers.
            self.effects.push(Job::CheckRememberedModel(
                version,
                crate::feedback::message(error),
            ));
            return;
        }
        let preview = std::mem::take(&mut self.pane_mut().model_preview);
        if let Ok(model) = &result
            && preview != Preview::Refresh
        {
            let mut config = self.pane().initial_config.clone();
            let route = ModelRef::new(&model.connection, &model.model);
            self.apply_model_preferences(&mut config, &route, &model.capabilities);
            if config != self.pane().initial_config {
                config.connection = Some(route.connection);
                config.model = Some(route.model);
                self.pane_mut().initial_config = config;
                self.request_model_preview(Preview::Refresh);
                return;
            }
        }
        let pane = self.pane_mut();
        match result {
            Ok(model) => {
                pane.initial_model = Some(model);
                pane.model_problem = None;
            }
            Err(error) => {
                if preview == Preview::Remembered {
                    pane.model_preview = preview;
                }
                pane.initial_model = None;
                pane.model_problem = Some(crate::feedback::message(&error));
            }
        }
    }

    pub(super) fn remembered_model_checked(
        &mut self,
        version: u64,
        problem: String,
        result: Result<ModelCatalog, Error>,
    ) {
        let pane = self.pane();
        if version != self.model_version
            || pane.exists
            || pane.model_preview != Preview::Remembered
            || !self.available()
        {
            return;
        }
        let config = &pane.initial_config;
        if let Ok(catalog) = result
            && let (Some(connection), Some(model)) = (&config.connection, &config.model)
            && !catalog
                .models
                .iter()
                .any(|entry| &entry.connection == connection && &entry.model == model)
        {
            self.message(ui().models_last_unavailable());
            let config = &mut self.pane_mut().initial_config;
            config.connection = None;
            config.model = None;
            self.request_model_preview(Preview::Current);
        } else {
            self.pane_mut().model_problem = Some(problem);
        }
    }
}
