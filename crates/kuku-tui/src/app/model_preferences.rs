//! Main-Agent choices are local to this TUI service. Shared defaults
//! and configurations of existing Agents have independent lifetimes.

use std::collections::VecDeque;

use kuku::ProviderCapabilities;
use kuku::config::{ModelRef, ThinkLevel};
use kuku_client::AgentConfig;

use super::App;
use crate::config::{ModelChange, ModelChoice, ModelPreferences};
use crate::i18n::ui;
use crate::jobs::Job;

pub(super) struct Remembered {
    choices: ModelPreferences,
    writes: VecDeque<ModelChange>,
}

impl Remembered {
    pub(super) fn new(choices: ModelPreferences) -> Self {
        Self {
            choices,
            writes: VecDeque::new(),
        }
    }
}

impl App {
    pub(super) fn saving_model_preferences(&self) -> bool {
        self.remembered
            .as_ref()
            .is_some_and(|settings| !settings.writes.is_empty())
    }

    // Serialize writes and expose the choice to /new immediately.
    pub(super) fn remember_model_choice(&mut self, choice: ModelChoice) {
        let Some(settings) = &mut self.remembered else {
            return;
        };
        let previous = settings.choices.replace(&choice);
        if previous == choice {
            return;
        }
        let change = ModelChange { previous, choice };
        if settings.writes.is_empty() {
            self.effects.push(Job::SaveModelPreference(change.clone()));
        }
        settings.writes.push_back(change);
    }

    pub(super) fn model_preference_saved(&mut self, result: Result<(), String>) {
        let Some(settings) = &mut self.remembered else {
            return;
        };
        let Some(change) = settings.writes.pop_front() else {
            return;
        };
        if result.is_err() {
            settings
                .writes
                .retain(|queued| !queued.choice.same_key(&change.choice));
            settings.choices.replace(&change.previous);
        }
        if let Some(next) = settings.writes.front() {
            self.effects.push(Job::SaveModelPreference(next.clone()));
        }
        if let Err(error) = result {
            self.quit_after_save = false;
            self.problem(ui().app_preference_save(crate::text::single_line(&error)));
        } else if self.quit_after_save {
            self.exit();
        }
    }

    pub(super) fn last_model(&self) -> Option<&ModelRef> {
        if self.is_subagent() {
            return None;
        }
        self.remembered.as_ref()?.choices.last.as_ref()
    }

    pub(super) fn awaiting_draft_settings(&self) -> bool {
        let pane = self.pane();
        !pane.exists
            && !self.is_subagent()
            && pane.initial_model.is_none()
            && pane.model_problem.is_none()
            && self.remembered.as_ref().is_some_and(|state| {
                let p = &state.choices;
                p.last.is_some() || !p.thinking.is_empty() || !p.tiers.is_empty()
            })
    }

    pub(super) fn apply_model_preferences(
        &self,
        config: &mut AgentConfig,
        route: &ModelRef,
        capabilities: &ProviderCapabilities,
    ) {
        if self.is_subagent() {
            return;
        }
        let Some(state) = &self.remembered else {
            return;
        };
        let p = &state.choices;
        if config.reasoning_effort.is_none()
            && let Some(choice) = p
                .thinking
                .get(&route.connection)
                .and_then(|m| m.get(&route.model))
            && choice != ThinkLevel::ProviderDefault.as_str()
            && capabilities
                .selectable_reasoning_efforts()
                .any(|level| level == choice)
        {
            config.reasoning_effort = Some(choice.clone());
        }
        if config.service_tier.is_none()
            && let Some(tier) = p
                .tiers
                .get(&route.connection)
                .and_then(|m| m.get(&route.model))
            && capabilities.supports_service_tier(tier)
        {
            config.service_tier = Some(tier.clone());
        }
    }
}
