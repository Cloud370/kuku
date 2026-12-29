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
    defaults: Vec<DefaultSave>,
}

struct DefaultSave {
    clear: ModelChoice,
    superseded: bool,
}

impl Remembered {
    pub(super) fn new(choices: ModelPreferences) -> Self {
        Self {
            choices,
            writes: VecDeque::new(),
            defaults: Vec::new(),
        }
    }

    fn supersede_default_clear(&mut self, choice: &ModelChoice) {
        for save in &mut self.defaults {
            if save.clear.same_key(choice) {
                save.superseded = true;
            }
        }
    }
}

impl App {
    pub(super) fn saving_model_preferences(&self) -> bool {
        self.remembered
            .as_ref()
            .is_some_and(|settings| !settings.writes.is_empty() || !settings.defaults.is_empty())
    }

    // A shared save may finish after another choice, including a re-selection
    // of the same value. Only clear the preference it originally superseded.
    pub(super) fn begin_default_save(&mut self, clear: ModelChoice) -> bool {
        let Some(settings) = &mut self.remembered else {
            return true;
        };
        if settings
            .defaults
            .iter()
            .any(|save| save.clear.same_key(&clear))
        {
            self.problem(ui().models_saving());
            return false;
        }
        settings.defaults.push(DefaultSave {
            clear,
            superseded: false,
        });
        true
    }

    pub(super) fn finish_default_save(&mut self, clear: ModelChoice, saved: bool) -> bool {
        let pending = self.remembered.as_mut().and_then(|settings| {
            let index = settings
                .defaults
                .iter()
                .position(|save| save.clear == clear)?;
            Some(settings.defaults.swap_remove(index))
        });
        let current = pending.is_some_and(|save| !save.superseded);
        if !saved {
            self.quit_after_save = false;
        } else {
            if current {
                self.remember_model_choice(clear);
            }
            if self.quit_after_save {
                self.exit();
            }
        }
        current
    }

    // Serialize writes and expose the choice to /new immediately.
    pub(super) fn remember_model_choice(&mut self, choice: ModelChoice) {
        let Some(settings) = &mut self.remembered else {
            return;
        };
        settings.supersede_default_clear(&choice);
        // A matching cache entry may have been changed by another window.
        // Only coalesce with a write that still has to check the file.
        if settings.writes.len() > 1
            && settings
                .writes
                .back()
                .is_some_and(|change| change.choice == choice)
        {
            return;
        }
        let previous = settings.choices.replace(&choice);
        let change = ModelChange { previous, choice };
        if settings.writes.is_empty() {
            self.effects.push(Job::SaveModelPreference(change.clone()));
        }
        settings.writes.push_back(change);
    }

    pub(super) fn model_preference_saved(&mut self, result: crate::config::ModelSave) {
        let Some(settings) = &mut self.remembered else {
            return;
        };
        let Some(change) = settings.writes.pop_front() else {
            return;
        };
        if let Err((observed, _)) = &result {
            if let Some(current) = observed {
                // Don't silently overwrite a concurrent edit. A deliberate
                // retry will compare against the value we just observed.
                settings
                    .writes
                    .retain(|queued| !queued.choice.same_key(&change.choice));
                settings.supersede_default_clear(current);
                settings.choices.replace(current);
            } else if let Some(next) = settings
                .writes
                .iter_mut()
                .find(|queued| queued.choice.same_key(&change.choice))
            {
                next.previous = change.previous;
            } else {
                settings.choices.replace(&change.previous);
            }
        }
        if let Some(next) = settings.writes.front() {
            self.effects.push(Job::SaveModelPreference(next.clone()));
        }
        if let Err((_, error)) = result {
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
            && (pane.waiting_for_configuration()
                || (pane.initial_model.is_none() && self.remembered.is_some()))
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
