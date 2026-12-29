use crate::i18n::ui;
use kuku::config::CustomServiceTier;
use kuku_client::{AgentConfig, ModelSelection, Snapshot};

use crate::jobs::{Job, Selection};
use crate::menu::{Choice, ChoiceKind, PickerKind};
use crate::setup::service_tier::{SpeedResult, SpeedWork, valid_tier};

use super::{App, Modal};

const COMMON_TIERS: [&str; 3] = ["flex", "fast", "ultrafast"];

#[derive(Clone, Debug)]
pub(crate) struct SpeedTarget {
    pub(crate) origin: Selection,
    pub(crate) config: AgentConfig,
    pub(crate) model: ModelSelection,
}

impl SpeedTarget {
    fn from_snapshot(origin: Selection, snapshot: &Snapshot) -> Result<Self, String> {
        if snapshot.pending_selection_error.is_some() || snapshot.selection_error.is_some() {
            return Err(ui().app_wait_tier().into());
        }
        let model = snapshot
            .pending_selection
            .as_ref()
            .or(snapshot.selection.as_ref())
            .ok_or(ui().app_wait_model())?;
        Ok(Self {
            origin,
            config: snapshot.agent.config.clone(),
            model: ModelSelection {
                request_url: model.request_url.clone(),
                connection: model.connection.clone(),
                protocol: model.protocol,
                model: model.model.clone(),
                context_window_tokens: model.context_window_tokens,
                max_output_tokens: model.max_output_tokens,
                settings: model.settings.clone(),
                capabilities: model.capabilities.clone(),
                output: model.output,
            },
        })
    }

    pub(crate) fn same_route(&self, model: &ModelSelection) -> bool {
        self.model.connection == model.connection
            && self.model.model == model.model
            && self.model.request_url == model.request_url
            && self.model.protocol == model.protocol
    }

    fn declared(&self, tier: &str) -> bool {
        use kuku::CapabilitySource::AdapterProfile;
        let caps = &self.model.capabilities;
        let common = COMMON_TIERS
            .iter()
            .any(|value| caps.equivalent_service_tiers(value, tier));
        caps.supports_service_tier(tier)
            && (!common
                || caps.service_tier_source != Some(AdapterProfile)
                || caps
                    .custom_service_tiers
                    .keys()
                    .any(|value| caps.equivalent_service_tiers(value, tier)))
    }

    fn choice(&self, tier: &str) -> Choice {
        let caps = &self.model.capabilities;
        let custom = caps
            .custom_service_tiers
            .iter()
            .find(|(value, _)| caps.equivalent_service_tiers(value, tier));
        let current = self
            .config
            .service_tier
            .as_deref()
            .is_some_and(|value| caps.equivalent_service_tiers(value, tier));
        let declared = self.declared(tier);
        let availability = match custom {
            Some((_, CustomServiceTier::Confirmed)) => ui().app_custom_tested(),
            Some((_, CustomServiceTier::Unverified)) => ui().app_custom(),
            None if declared => "",
            None => ui().app_unknown(),
        };
        let detail = if current {
            [ui().label_current(), availability]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            availability.into()
        };
        let action = if declared {
            SpeedAction::Apply(Some(tier.into()))
        } else {
            SpeedAction::Custom(tier.into())
        };
        speed_choice(tier, &detail, action)
    }

    fn choices(&self, query: &str) -> Vec<Choice> {
        let inherit = if self.config.service_tier.is_none() {
            self.model
                .settings
                .service_tier
                .as_deref()
                .unwrap_or(ui().setup_provider_default())
        } else {
            ""
        };
        let mut choices = vec![speed_choice(
            ui().app_follow(),
            inherit,
            SpeedAction::Apply(None),
        )];
        let caps = &self.model.capabilities;
        choices.extend(COMMON_TIERS.into_iter().map(|value| self.choice(value)));
        choices.extend(
            caps.service_tiers
                .iter()
                .filter(|tier| {
                    !COMMON_TIERS
                        .iter()
                        .any(|value| caps.equivalent_service_tiers(tier, value))
                })
                .map(|tier| self.choice(tier)),
        );
        if !query.is_empty() {
            let search = kuku::util::search::Query::new(query);
            let mut ranked = choices
                .into_iter()
                .filter_map(|choice| {
                    let follow = matches!(choice.kind, ChoiceKind::Speed(SpeedAction::Apply(None)));
                    let mut rank = search.rank(&choice.label);
                    // The picker shows a single row for equivalent tiers such as
                    // fast and priority. Match every declared spelling on that row.
                    if COMMON_TIERS.contains(&choice.label.as_str()) {
                        let aliases = caps.service_tiers.iter().filter(|tier| {
                            tier.as_str() != choice.label
                                && caps.equivalent_service_tiers(tier, &choice.label)
                        });
                        rank = rank
                            .into_iter()
                            .chain(aliases.filter_map(|tier| search.rank(tier)))
                            .min();
                    }
                    Some(((rank?, follow), choice))
                })
                .collect::<Vec<_>>();
            ranked.sort_by_key(|(key, _)| *key);
            choices = ranked.into_iter().map(|(_, choice)| choice).collect();
        }
        if valid_tier(query)
            && !COMMON_TIERS.contains(&query)
            && !caps.service_tiers.iter().any(|value| value == query)
        {
            if self.declared(query) {
                choices.insert(0, self.choice(query));
            } else {
                choices.push(speed_choice(
                    &ui().app_add_tier(query.to_string()),
                    ui().app_unknown(),
                    SpeedAction::Custom(query.into()),
                ));
            }
        }
        choices
    }
}

#[derive(Debug, Clone)]
pub(crate) enum SpeedAction {
    Apply(Option<String>),
    Custom(String),
    Probe(String),
    UseUnverified(String),
}

fn speed_choice(label: &str, detail: &str, action: SpeedAction) -> Choice {
    Choice::new(label, detail, ChoiceKind::Speed(action))
}

impl App {
    pub(crate) fn open_speed(&mut self, requested: Option<String>) {
        if !self.require_service() {
            return;
        }
        if self.model_change_in_flight() {
            self.problem(ui().app_wait_settings());
            return;
        }
        let target = match self.speed_target() {
            Ok(target) => Box::new(target),
            Err(error) => {
                self.problem(error);
                return;
            }
        };
        match requested {
            Some(tier) if target.declared(&tier) => self.apply_speed(&target, Some(tier)),
            Some(tier) => self.confirm_custom_speed(target, tier, false),
            None => {
                let choices = target.choices("");
                let picker = self.picker(PickerKind::Speed, choices);
                picker.header = format!("{} · {}", target.origin.target.agent, target.model.model);
                picker.speed = Some(target);
            }
        }
    }

    pub(crate) fn update_speed_choices(&mut self) {
        let Some(Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        if let Some(target) = &picker.speed {
            picker.selected = 0;
            picker.set_local(target.choices(picker.query.text().trim()));
        }
    }

    pub(crate) fn choose_speed(&mut self, ticket: u64, action: SpeedAction) {
        let Some(Modal::Picker(picker)) = &self.modal else {
            return;
        };
        let Some(target) = picker.speed.as_ref().filter(|_| ticket == picker.ticket.id) else {
            return;
        };
        let target = target.clone();
        match action {
            SpeedAction::Apply(tier) => self.apply_speed(&target, tier),
            SpeedAction::Custom(tier) => self.confirm_custom_speed(target, tier, false),
            SpeedAction::Probe(tier) => self.start_speed_work(target, SpeedWork::Probe(tier)),
            SpeedAction::UseUnverified(tier) => {
                self.start_speed_work(target, SpeedWork::Save(tier, CustomServiceTier::Unverified))
            }
        }
    }

    fn confirm_custom_speed(&mut self, target: Box<SpeedTarget>, tier: String, accepted: bool) {
        if self.remote {
            self.close_picker();
            self.problem(ui().app_custom_host());
            return;
        }
        let mut choices = Vec::new();
        if !accepted {
            choices.push(speed_choice(
                ui().app_probe(),
                ui().app_quota(),
                SpeedAction::Probe(tier.clone()),
            ));
        }
        choices.push(speed_choice(
            if accepted {
                ui().app_no_probe()
            } else {
                ui().app_skip()
            },
            ui().app_switch(),
            SpeedAction::UseUnverified(tier.clone()),
        ));
        let picker = self.picker(PickerKind::CustomSpeed, choices);
        picker.header = if accepted {
            ui().app_accepted(tier.to_string())
        } else {
            format!(
                "{tier} · {} · {}",
                target.origin.target.agent, target.model.model
            )
        };
        picker.speed = Some(target);
    }

    fn start_speed_work(&mut self, target: Box<SpeedTarget>, work: SpeedWork) {
        if !self.speed_target_current(&target) {
            self.close_picker();
            self.problem(ui().app_changed());
            return;
        }
        let picker = self.picker(PickerKind::CustomSpeed, Vec::new());
        picker.header = match &work {
            SpeedWork::Probe(tier) => ui().app_probing(tier.to_string()),
            SpeedWork::Save(tier, _) => ui().app_saving_tier(tier.to_string()),
        };
        picker.loading = true;
        let ticket = picker.ticket.id;
        self.effects.push(Job::CustomSpeed(ticket, target, work));
    }

    pub(super) fn speed_work_finished(
        &mut self,
        ticket: u64,
        target: Box<SpeedTarget>,
        result: Result<SpeedResult, String>,
    ) {
        let open = matches!(&self.modal, Some(Modal::Picker(picker)) if picker.ticket.id == ticket);
        match result {
            Ok(SpeedResult::Confirmed(tier)) if open => {
                self.start_speed_work(target, SpeedWork::Save(tier, CustomServiceTier::Confirmed));
            }
            Ok(SpeedResult::Unconfirmed(tier)) if open => {
                self.confirm_custom_speed(target, tier, true)
            }
            Ok(SpeedResult::Other(actual)) if open => {
                self.speed_problem(ui().app_actual(actual.to_string()));
            }
            Ok(SpeedResult::Saved(tier)) if open => self.apply_speed(&target, Some(tier)),
            Ok(SpeedResult::Saved(tier)) => {
                self.confirmation(ui().app_saved_tier(tier.to_string()))
            }
            Err(error) if open => self.speed_problem(error),
            Err(error) => self.problem(error),
            _ => {}
        }
    }

    fn speed_problem(&mut self, problem: String) {
        if let Some(Modal::Picker(picker)) = &mut self.modal {
            picker.loading = false;
            picker.problem = Some(problem);
        }
    }

    fn apply_speed(&mut self, target: &SpeedTarget, tier: Option<String>) {
        self.close_picker();
        if !self.speed_target_current(target) {
            self.problem(ui().app_changed());
            return;
        }
        let label = tier.as_deref().unwrap_or(ui().app_follow_tier());
        let agent = &target.origin.target.agent;
        let message = ui().app_tier_selected(agent.to_string(), label.to_string());
        if !self.is_subagent() {
            let route = kuku::config::ModelRef::new(&target.model.connection, &target.model.model);
            self.remember_model_choice(crate::config::ModelChoice::Tier(route, tier.clone()));
        }
        if target.config.service_tier != tier {
            let mut config = target.config.clone();
            config.service_tier = tier;
            self.configure(config);
        }
        self.confirmation(message);
    }

    fn speed_target(&self) -> Result<SpeedTarget, String> {
        let pane = self.pane();
        let origin = self.selection();
        if let Some(snapshot) = &pane.snapshot {
            SpeedTarget::from_snapshot(origin, snapshot)
        } else if let Some(model) = &pane.initial_model {
            Ok(SpeedTarget {
                origin,
                config: pane.config().clone(),
                model: model.clone(),
            })
        } else {
            Err(ui().app_choose_model().into())
        }
    }

    fn speed_target_current(&self, target: &SpeedTarget) -> bool {
        target.origin == self.selection()
            && !self.model_change_in_flight()
            && self.speed_target().is_ok_and(|current| {
                current.config == target.config && target.same_route(&current.model)
            })
    }
}
