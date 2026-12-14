use crate::i18n::ui;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use kuku::adapter::ProbeBatch;
use kuku::config::{
    ApiKey, ModelPricing, ModelRef, ProviderFormat, ProviderProxy, RequestedOutput,
    SubscriptionAccount,
};

use crate::editor::Editor;
use crate::keys::Shortcut;

use super::config::Settings;
use super::models::Models;
use super::recovery::RepairDraft;
use super::{ConnectionChoice, CredentialSource, Finish, SetupMode};

pub(super) use super::editor::{edit_field, valid_env_name, valid_model_id, valid_stored_key};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SetupStep {
    Consent,
    ManualConfig,
    Connection,
    SubscriptionSignIn,
    Protocol,
    Address,
    AddressKind,
    Network,
    ProxyAddress,
    ModelSource,
    Discover,
    CheckingApi,
    TrialResults,
    ConfirmStop(StopTests),
    RecoveryModels,
    RecoveryActions,
    RecoveryDefault,
    DefaultModel,
    Model,
    Thinking,
    Service,
    Output,
    Pricing,
    Rates,
    Advanced,
    Override,
    CredentialSource,
    Credential,
    Review,
    ReviewSettings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StopTests {
    Save,
    BackFromReview,
    BackFromApiCheck,
}

impl StopTests {
    fn previous_step(self) -> SetupStep {
        match self {
            Self::Save | Self::BackFromReview => SetupStep::Review,
            Self::BackFromApiCheck => SetupStep::CheckingApi,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ReviewAction {
    SaveAndContinue,
    SaveAndExit,
    Save,
    SaveEarly,
    Settings,
    ApiType,
    Thinking,
    Service,
    Output,
    Advanced,
    TestModel,
    TestTools,
    RepairCredential,
    TrialResults,
    ViewRequests,
    FixModels,
    UseAnotherDefault,
    Pricing,
    Back,
}

impl ReviewAction {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::SaveAndContinue => ui().setup_continue(),
            Self::SaveAndExit => ui().setup_exit(),
            Self::Save => ui().setup_save(),
            Self::SaveEarly => ui().setup_early(),
            Self::Settings => ui().setup_settings(),
            Self::ApiType => ui().setup_api_type(),
            Self::Thinking => ui().setup_thinking(),
            Self::Service => ui().setup_tier(),
            Self::Output => ui().setup_output(),
            Self::Advanced => ui().setup_capabilities(),
            Self::TestModel => ui().setup_test_model(),
            Self::TestTools => ui().setup_test_tools(),
            Self::RepairCredential => ui().setup_paste(),
            Self::TrialResults => ui().setup_tests(),
            Self::ViewRequests => ui().setup_requests(),
            Self::FixModels => ui().setup_repair(),
            Self::UseAnotherDefault => ui().setup_other(),
            Self::Pricing => ui().setup_costs(),
            Self::Back => ui().setup_back(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SetupIntent {
    Default,
    Add,
    Edit(ModelRef),
}

/// This view stops before loading a provider. Selecting a real provider can
/// resolve environment variables, start a sign-in or launch a probe.
#[cfg(feature = "ui-lab")]
pub(crate) struct SetupPreview {
    settings: Settings,
    state: SetupState,
}

#[cfg(feature = "ui-lab")]
impl SetupPreview {
    pub(crate) fn new(providers: bool) -> Self {
        let settings = Settings::preview();
        let mut state = SetupState::initial(&settings, SetupIntent::Default);
        if providers {
            state.step = SetupStep::Connection;
        }
        Self { settings, state }
    }

    pub(crate) fn input(&mut self, event: &Event) -> bool {
        let Event::Key(key) = event else { return true };
        if !matches!(
            key.code,
            KeyCode::Esc
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Left
                | KeyCode::Right
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Enter
        ) {
            if key.code == KeyCode::F(1) {
                self.state.problem = Some(ui().lab_limited().into());
            }
            return true;
        }
        if self.state.step == SetupStep::Connection && key.code == KeyCode::Enter {
            self.state.problem = Some(ui().lab_limited().into());
            return true;
        }
        self.state
            .handle(event.clone(), &self.settings, SetupMode::FirstRun);
        self.state.finish.is_none()
    }

    pub(crate) fn draw(&mut self, frame: &mut ratatui::Frame<'_>) {
        super::ui::render(frame, &self.settings, &mut self.state, SetupMode::FirstRun);
    }
}

pub(super) struct SetupState {
    pub(super) choices: Vec<ConnectionChoice>,
    pub(super) selected: usize,
    loaded: usize,
    pub(super) intent: SetupIntent,
    pub(super) protocol: ProviderFormat,
    pub(super) protocol_fixed: bool,
    pub(super) protocol_picker_from_review: bool,
    pub(super) model_review_from: SetupStep,
    pub(super) full_url: bool,
    pub(super) address: Editor,
    pub(super) models_url: String,
    pub(super) proxy: ProviderProxy,
    pub(super) proxy_address: Editor,
    pub(super) model_pricing: std::collections::BTreeMap<String, ModelPricing>,
    pub(super) rate_fields: [Editor; 4],
    pub(super) authorized: bool,
    pub(super) discovery: ProbeBatch,
    pub(super) trials: ProbeBatch,
    pub(super) probe_repaint_at: Option<std::time::Instant>,
    pub(super) models: Models,
    pub(super) reasoning: Option<String>,
    pub(super) output: RequestedOutput,
    pub(super) reasoning_changed: bool,
    pub(super) selected_service: Option<(String, Option<String>)>,
    pub(super) output_changed: bool,
    pub(super) step: SetupStep,
    pub(super) model: Editor,
    pub(super) environment: Editor,
    pub(super) environment_detected: bool,
    pub(super) stored_key: Editor,
    pub(super) credential_source: CredentialSource,
    pub(super) subscription: Option<SubscriptionAccount>,
    pub(super) enrollment: Option<super::subscription::enrollment::Enrollment>,
    pub(super) review_selection: usize,
    pub(super) finish: Option<Finish>,
    pub(super) problem: Option<String>,
    pub(super) recovery_model: Option<String>,
    pub(super) repair: Option<RepairDraft>,
    saved_key_available: bool,
    subscription_available: bool,
    can_store_key: bool,
}

impl SetupState {
    #[cfg(test)]
    pub(super) fn new(settings: &Settings) -> Self {
        Self::for_intent(settings, SetupIntent::Default)
    }

    pub(super) fn for_intent(settings: &Settings, intent: SetupIntent) -> Self {
        let mut state = Self::initial(settings, intent);
        state.load_selection(settings);
        state
    }

    fn initial(settings: &Settings, intent: SetupIntent) -> Self {
        let edit = match &intent {
            SetupIntent::Edit(model) => Some(model),
            SetupIntent::Default | SetupIntent::Add => None,
        };
        let initial = edit.map_or_else(
            || settings.initial_choice(),
            |model| ConnectionChoice::Existing(model.connection.clone()),
        );
        let choices = settings.connection_choices();
        let selected = choices
            .iter()
            .position(|choice| *choice == initial)
            .unwrap_or(0);
        Self {
            choices,
            selected,
            loaded: selected,
            step: SetupStep::Consent,
            intent,
            protocol: ProviderFormat::OpenAiChat,
            protocol_fixed: true,
            protocol_picker_from_review: false,
            model_review_from: SetupStep::ModelSource,
            full_url: false,
            address: Editor::default(),
            models_url: String::new(),
            proxy: ProviderProxy::default(),
            proxy_address: Editor::default(),
            model_pricing: Default::default(),
            rate_fields: Default::default(),
            authorized: false,
            discovery: ProbeBatch::default(),
            trials: ProbeBatch::default(),
            probe_repaint_at: None,
            models: Models::default(),
            reasoning: None,
            output: RequestedOutput::Text,
            reasoning_changed: false,
            selected_service: None,
            output_changed: false,
            model: Editor::default(),
            environment: Editor::default(),
            environment_detected: false,
            stored_key: Editor::default(),
            credential_source: CredentialSource::Environment,
            subscription: None,
            enrollment: None,
            review_selection: 0,
            finish: None,
            problem: None,
            recovery_model: None,
            repair: None,
            saved_key_available: false,
            subscription_available: false,
            can_store_key: settings.can_store_key(),
        }
    }

    pub(super) fn choice(&self) -> &ConnectionChoice {
        &self.choices[self.selected]
    }

    pub(super) fn connection_label(&self, settings: &Settings) -> String {
        if self.choice() == &ConnectionChoice::Custom {
            if let Some(host) = super::connection_name::from_url(self.address.text()) {
                return host;
            }
        }
        settings.choice_label(self.choice())
    }

    pub(super) fn model_text(&self) -> Result<String, String> {
        valid_model_id(self.model.text())
    }

    pub(super) fn environment_name(&self) -> Option<String> {
        valid_env_name(self.environment.text()).ok()
    }

    pub(super) fn environment_set(&self) -> bool {
        self.environment_detected
    }

    pub(super) fn stored_key_is_entered(&self) -> bool {
        valid_stored_key(self.stored_key.text()).is_ok()
    }

    pub(super) fn stored_key_is_available(&self) -> bool {
        if self.stored_key.text().trim().is_empty() {
            self.saved_key_available
        } else {
            self.stored_key_is_entered()
        }
    }

    pub(super) fn credential_ready(&self) -> bool {
        if self.subscription.is_some() {
            return self.subscription_available;
        }
        match self.credential_source {
            CredentialSource::Environment => self.environment_set(),
            CredentialSource::StoredKey => self.stored_key_is_available(),
        }
    }

    pub(super) fn saved_key_hint(&self, settings: &Settings) -> Option<&'static str> {
        if !self.stored_key.text().is_empty() {
            return None;
        }
        if self.credential_source != CredentialSource::StoredKey || !self.saved_key_available {
            return None;
        }
        match settings.key_for(self.choice()) {
            Some(ApiKey::File(_) | ApiKey::Plaintext(_)) => Some(ui().setup_leave_blank()),
            _ => None,
        }
    }

    pub(super) fn handle(&mut self, event: Event, settings: &Settings, mode: SetupMode) {
        if self.finish.is_some()
            || matches!(event, Event::Key(key) if !Shortcut::accepts_event(key))
        {
            return;
        }
        if self.step == SetupStep::SubscriptionSignIn {
            self.subscription_input(event, settings);
            return;
        }
        let previous = self.step;
        match event {
            Event::Key(key) => self.key(key, settings, mode),
            Event::Paste(text) => {
                let Some(editor) = self.editor_mut() else {
                    return;
                };
                editor.insert(&text);
                if self.step == SetupStep::Address && !text.is_empty() {
                    self.full_url = false;
                }
                if self.step == SetupStep::Discover {
                    self.models.cursor = 0;
                }
                if self.step == SetupStep::Credential
                    && self.credential_source == CredentialSource::Environment
                {
                    self.refresh_environment_detection();
                }
                self.problem = None;
            }
            _ => {}
        }
        if self.step == SetupStep::Review
            && !matches!(previous, SetupStep::Review | SetupStep::TrialResults)
        {
            self.restore_review_action(mode, None);
        }
    }

    fn key(&mut self, mut key: KeyEvent, settings: &Settings, mode: SetupMode) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.finish = Some(Finish::Cancel);
            return;
        }
        if Shortcut::ESCAPE.matches(key) {
            if self.step == SetupStep::Consent {
                self.finish = Some(Finish::Cancel);
            } else {
                self.go_back(settings);
            }
            return;
        }
        if let Some(offset) = Shortcut::tab_offset(key) {
            match self.step {
                SetupStep::Consent
                | SetupStep::Connection
                | SetupStep::Protocol
                | SetupStep::AddressKind
                | SetupStep::Network
                | SetupStep::ModelSource
                | SetupStep::Discover
                | SetupStep::DefaultModel
                | SetupStep::Thinking
                | SetupStep::Service
                | SetupStep::Output
                | SetupStep::Pricing
                | SetupStep::Advanced
                | SetupStep::CredentialSource
                | SetupStep::Review
                | SetupStep::ReviewSettings
                | SetupStep::RecoveryModels
                | SetupStep::RecoveryActions
                | SetupStep::RecoveryDefault => {
                    key = KeyEvent::new(
                        if offset < 0 {
                            KeyCode::Up
                        } else {
                            KeyCode::Down
                        },
                        KeyModifiers::NONE,
                    );
                }
                _ => return,
            }
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('a') {
            if let Some(editor) = self.editor_mut() {
                editor.set_text(String::new());
            }
            if self.step == SetupStep::Address {
                self.full_url = false;
            }
            if self.step == SetupStep::Credential
                && self.credential_source == CredentialSource::Environment
            {
                self.refresh_environment_detection();
            }
            self.problem = None;
            return;
        }
        match self.step {
            SetupStep::Consent => match key.code {
                KeyCode::Up | KeyCode::Down => self.models.move_cursor(key.code, 2),
                KeyCode::Enter => {
                    if self.models.cursor == 0 {
                        self.authorized = true;
                        if matches!(self.intent, SetupIntent::Edit(_))
                            && self.subscription.is_some()
                        {
                            self.start_discovery(settings);
                            return;
                        }
                        self.step = if matches!(self.intent, SetupIntent::Edit(_)) {
                            SetupStep::Address
                        } else {
                            SetupStep::Connection
                        };
                    } else {
                        self.authorized = false;
                        self.step = SetupStep::ManualConfig;
                    }
                }
                _ => {}
            },
            SetupStep::ManualConfig => {
                if key.code == KeyCode::Enter {
                    self.finish = Some(Finish::Cancel);
                }
            }
            SetupStep::Connection => match key.code {
                KeyCode::Up | KeyCode::Left => self.change_choice(-1),
                KeyCode::Down | KeyCode::Right => self.change_choice(1),
                KeyCode::Enter => self.advance(settings),
                _ => {}
            },
            SetupStep::SubscriptionSignIn => unreachable!("handled as private sign-in input"),
            SetupStep::Protocol => self.choose_protocol(key, settings),
            SetupStep::Address => self.edit_address(key, settings),
            SetupStep::AddressKind => self.choose_address_kind(key, settings),
            SetupStep::Network => self.choose_network(key),
            SetupStep::ProxyAddress => self.edit_proxy(key),
            SetupStep::ModelSource => self.choose_source(key, settings),
            SetupStep::Discover => self.choose_discovered(key, settings),
            SetupStep::CheckingApi => {
                if key.code == KeyCode::Enter && !self.trials.pending() {
                    self.open_protocol_picker(false);
                }
            }
            SetupStep::TrialResults => self.trial_input(key),
            SetupStep::ConfirmStop(action) => self.confirm_stop(action, key, settings, mode),
            SetupStep::RecoveryModels | SetupStep::RecoveryActions | SetupStep::RecoveryDefault => {
                self.recovery_input(key, settings)
            }
            SetupStep::DefaultModel => self.choose_default(key, settings),
            SetupStep::Model => self.edit_model(key, settings),
            SetupStep::Thinking => self.choose_thinking(key, settings),
            SetupStep::Service => self.choose_service(key, settings),
            SetupStep::Output => self.choose_output(key),
            SetupStep::Pricing => self.choose_pricing(key),
            SetupStep::Rates => self.edit_rates(key),
            SetupStep::Advanced => self.choose_advanced(key, settings),
            SetupStep::Override => self.edit_override(key),
            SetupStep::CredentialSource => match key.code {
                KeyCode::Up | KeyCode::Left | KeyCode::Down | KeyCode::Right => {
                    let source = match self.credential_source {
                        CredentialSource::Environment => CredentialSource::StoredKey,
                        CredentialSource::StoredKey => CredentialSource::Environment,
                    };
                    if source == CredentialSource::StoredKey
                        && !settings.can_store_key()
                        && !self.saved_key_available
                    {
                        self.problem = Some(settings.storage_problem().to_owned());
                        return;
                    }
                    self.credential_source = source;
                    if source == CredentialSource::Environment {
                        self.refresh_environment_detection();
                    }
                    self.review_selection = 0;
                    self.problem = None;
                }
                KeyCode::Enter => self.advance(settings),
                _ => {}
            },
            SetupStep::Credential => self.edit_credential(key, settings),
            SetupStep::Review | SetupStep::ReviewSettings => match key.code {
                KeyCode::Up | KeyCode::Left => self.move_review(-1, mode),
                KeyCode::Down | KeyCode::Right => self.move_review(1, mode),
                KeyCode::Enter => self.choose_review(mode, settings),
                _ => {}
            },
        }
    }

    fn edit_model(&mut self, key: KeyEvent, settings: &Settings) {
        if Shortcut::ENTER.matches(key) {
            self.advance(settings);
        } else {
            edit_field(&mut self.model, key);
            self.problem = None;
        }
    }

    fn edit_credential(&mut self, key: KeyEvent, settings: &Settings) {
        if Shortcut::ENTER.matches(key) {
            self.advance(settings);
            return;
        }
        let editor = match self.credential_source {
            CredentialSource::Environment => &mut self.environment,
            CredentialSource::StoredKey => &mut self.stored_key,
        };
        match key.code {
            KeyCode::Left if self.credential_source == CredentialSource::Environment => {
                editor.left()
            }
            KeyCode::Right if self.credential_source == CredentialSource::Environment => {
                editor.right()
            }
            KeyCode::Home if self.credential_source == CredentialSource::Environment => {
                editor.home()
            }
            KeyCode::End if self.credential_source == CredentialSource::Environment => editor.end(),
            KeyCode::Backspace => editor.backspace(),
            KeyCode::Delete => editor.delete(),
            KeyCode::Char(character)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
            {
                editor.insert(&character.to_string());
                self.problem = None;
            }
            _ => {}
        }
        if self.credential_source == CredentialSource::Environment {
            self.refresh_environment_detection();
        }
    }

    fn editor_mut(&mut self) -> Option<&mut Editor> {
        match self.step {
            SetupStep::Model => Some(&mut self.model),
            SetupStep::Address => Some(&mut self.address),
            SetupStep::ProxyAddress => Some(&mut self.proxy_address),
            SetupStep::Discover => Some(&mut self.models.query),
            SetupStep::Override => Some(&mut self.models.override_value),
            SetupStep::Rates => self.rate_fields.get_mut(self.models.cursor),
            SetupStep::Credential => Some(match self.credential_source {
                CredentialSource::Environment => &mut self.environment,
                CredentialSource::StoredKey => &mut self.stored_key,
            }),
            _ => None,
        }
    }

    fn advance(&mut self, settings: &Settings) {
        self.problem = None;
        match self.step {
            SetupStep::Connection => {
                // Browsing providers must not erase a draft or carry credentials into another route.
                if self.loaded != self.selected {
                    self.load_selection(settings);
                }
                self.models.cursor = 0;
                if let ConnectionChoice::Subscription(channel) = self.choice() {
                    self.open_subscription(*channel);
                } else if self.subscription.is_some()
                    || (self.intent == SetupIntent::Add
                        && matches!(self.choice(), ConnectionChoice::Existing(_)))
                {
                    self.start_discovery(settings);
                } else {
                    self.step = SetupStep::Address;
                }
            }
            SetupStep::Model => self.advance_from_model(settings),
            SetupStep::CredentialSource => self.step = SetupStep::Credential,
            SetupStep::Credential => {
                let valid = match self.credential_source {
                    CredentialSource::Environment => {
                        match valid_env_name(self.environment.text()) {
                            Ok(_) => true,
                            Err(error) => {
                                self.problem = Some(error);
                                false
                            }
                        }
                    }
                    CredentialSource::StoredKey => {
                        if self.stored_key.text().trim().is_empty() {
                            self.saved_key_available
                        } else if !settings.can_store_key() {
                            self.problem = Some(settings.storage_problem().to_owned());
                            false
                        } else {
                            self.stored_key_is_entered()
                        }
                    }
                };
                if valid {
                    if self.apply_connection_repair(settings) {
                        return;
                    }
                    self.review_selection = 0;
                    self.models.cursor = 0;
                    if matches!(self.intent, SetupIntent::Edit(_)) {
                        self.step = SetupStep::ModelSource;
                    } else {
                        self.start_discovery(settings);
                    }
                } else if self.problem.is_none() {
                    self.problem = Some(if settings.can_store_key() {
                        ui().setup_input_key().into()
                    } else {
                        settings.storage_problem().to_owned()
                    });
                }
            }
            SetupStep::Consent
            | SetupStep::SubscriptionSignIn
            | SetupStep::ManualConfig
            | SetupStep::Protocol
            | SetupStep::Address
            | SetupStep::AddressKind
            | SetupStep::Network
            | SetupStep::ProxyAddress
            | SetupStep::ModelSource
            | SetupStep::Discover
            | SetupStep::CheckingApi
            | SetupStep::TrialResults
            | SetupStep::ConfirmStop(_)
            | SetupStep::RecoveryModels
            | SetupStep::RecoveryActions
            | SetupStep::RecoveryDefault
            | SetupStep::DefaultModel
            | SetupStep::Thinking
            | SetupStep::Service
            | SetupStep::Output
            | SetupStep::Pricing
            | SetupStep::Rates
            | SetupStep::Advanced
            | SetupStep::Override
            | SetupStep::Review
            | SetupStep::ReviewSettings => {}
        }
    }

    fn advance_from_model(&mut self, settings: &Settings) {
        match valid_model_id(self.model.text()) {
            Ok(model) => {
                self.model.set_text(model.clone());
                self.models.add_manual(model);
                self.advance_from_models(settings);
            }
            Err(error) => self.problem = Some(error),
        }
    }

    pub(super) fn previous(&mut self) {
        if self.step != SetupStep::Protocol || self.protocol_picker_from_review {
            self.problem = None;
        }
        if self.cancel_repair_at_start() {
            return;
        }
        self.models.cursor = usize::from(self.step == SetupStep::ManualConfig);
        self.step = match self.step {
            SetupStep::Consent => return,
            SetupStep::ManualConfig | SetupStep::Connection => SetupStep::Consent,
            SetupStep::SubscriptionSignIn
                if matches!(self.proxy, ProviderProxy::Explicit { .. }) =>
            {
                SetupStep::ProxyAddress
            }
            SetupStep::SubscriptionSignIn => SetupStep::Network,
            SetupStep::Protocol if self.protocol_picker_from_review => SetupStep::ReviewSettings,
            SetupStep::Protocol => SetupStep::CheckingApi,
            SetupStep::Address if matches!(self.intent, SetupIntent::Edit(_)) => SetupStep::Consent,
            SetupStep::Address => SetupStep::Connection,
            SetupStep::Network if self.enrollment.take().is_some() => SetupStep::Connection,
            SetupStep::AddressKind | SetupStep::Network => SetupStep::Address,
            SetupStep::ProxyAddress => SetupStep::Network,
            SetupStep::CredentialSource => SetupStep::Network,
            SetupStep::Credential => SetupStep::CredentialSource,
            SetupStep::ModelSource => {
                self.discovery.stop();
                if self.subscription.is_some() {
                    if matches!(self.intent, SetupIntent::Edit(_)) {
                        SetupStep::Consent
                    } else {
                        SetupStep::Connection
                    }
                } else if self.intent == SetupIntent::Add
                    && matches!(self.choice(), ConnectionChoice::Existing(_))
                {
                    SetupStep::Connection
                } else {
                    SetupStep::Credential
                }
            }
            SetupStep::TrialResults | SetupStep::ReviewSettings => {
                self.review_selection = 0;
                SetupStep::Review
            }
            SetupStep::RecoveryActions if self.failed_models().len() > 1 => {
                SetupStep::RecoveryModels
            }
            SetupStep::RecoveryActions | SetupStep::RecoveryModels | SetupStep::RecoveryDefault => {
                self.review_selection = 0;
                SetupStep::Review
            }
            SetupStep::ConfirmStop(action) => {
                self.review_selection = 0;
                action.previous_step()
            }
            SetupStep::Review if self.trials.pending() => {
                SetupStep::ConfirmStop(StopTests::BackFromReview)
            }
            SetupStep::CheckingApi if self.trials.pending() => {
                SetupStep::ConfirmStop(StopTests::BackFromApiCheck)
            }
            SetupStep::Model | SetupStep::Discover => SetupStep::ModelSource,
            SetupStep::CheckingApi | SetupStep::Review => {
                self.trials.stop();
                self.model_review_from
            }
            SetupStep::DefaultModel => SetupStep::Discover,
            SetupStep::Thinking
            | SetupStep::Service
            | SetupStep::Output
            | SetupStep::Advanced
            | SetupStep::Pricing => SetupStep::ReviewSettings,
            SetupStep::Rates => SetupStep::Pricing,
            SetupStep::Override => SetupStep::Advanced,
        };
        if self.credential_source == CredentialSource::Environment {
            self.refresh_environment_detection();
        }
    }

    fn go_back(&mut self, settings: &Settings) {
        let resume_api_check = self.step == SetupStep::ConfirmStop(StopTests::BackFromApiCheck);
        self.previous();
        if resume_api_check {
            self.update_api_check(settings);
        }
    }

    fn confirm_stop(
        &mut self,
        action: StopTests,
        key: KeyEvent,
        settings: &Settings,
        mode: SetupMode,
    ) {
        if key.code != KeyCode::Enter {
            self.models.move_cursor(key.code, 2);
        } else if self.models.cursor == 0 {
            self.go_back(settings);
        } else if action == StopTests::Save {
            self.step = SetupStep::Review;
            self.review_selection = 0;
            self.save(self.save_action(mode));
        } else {
            self.trials.stop();
            self.step = action.previous_step();
            self.previous();
        }
    }

    fn change_choice(&mut self, direction: isize) {
        let length = self.choices.len() as isize;
        self.selected = (self.selected as isize + direction).rem_euclid(length) as usize;
        self.problem = None;
    }

    pub(super) fn load_selection(&mut self, settings: &Settings) {
        self.loaded = self.selected;
        let choice = self.choice().clone();
        let original = self.configured_model(settings).filter(
            |model| matches!(&choice, ConnectionChoice::Existing(name) if *name == model.connection),
        ).cloned();
        let initial_model = original.as_ref().and_then(|model| settings.model(model));
        self.protocol = settings.protocol_for(&choice);
        self.protocol_fixed = choice != ConnectionChoice::Custom;
        let (address, full_url, models_url) = settings.address_for(&choice);
        self.address.set_text(address);
        self.full_url = full_url;
        self.models_url = models_url;
        self.proxy = match &choice {
            ConnectionChoice::Existing(name) => settings.providers()[name].options.proxy.clone(),
            _ => ProviderProxy::Environment,
        };
        self.model_pricing = match &choice {
            ConnectionChoice::Existing(name) => {
                settings.providers()[name].options.model_pricing.clone()
            }
            _ => Default::default(),
        };
        self.proxy_address.set_text(match &self.proxy {
            ProviderProxy::Explicit { url, .. } => url.clone(),
            _ => String::new(),
        });
        self.discovery.stop();
        self.trials.stop();
        self.discovery = ProbeBatch::default();
        self.trials = ProbeBatch::default();
        self.models = Models::default();
        self.model.set_text(match &self.intent {
            SetupIntent::Add if matches!(choice, ConnectionChoice::Existing(_)) => String::new(),
            _ => original.map_or_else(|| settings.model_for(&choice), |model| model.model.clone()),
        });
        self.reasoning = initial_model.map(|tier| {
            tier.reasoning_effort
                .clone()
                .unwrap_or_else(|| tier.think.as_str().into())
        });
        self.output = initial_model.map_or(RequestedOutput::Text, |tier| tier.output);
        self.reasoning_changed = false;
        self.selected_service = None;
        self.output_changed = false;
        self.environment.set_text(settings.environment_for(&choice));
        self.subscription = settings.subscription_for(&choice).cloned();
        self.subscription_available = settings.subscription_available(&choice);
        self.credential_source = settings.source_for(&choice);
        self.stored_key.set_text(String::new());
        self.saved_key_available = settings.saved_key_available(&choice);
        self.refresh_environment_detection();
    }

    pub(super) fn refresh_environment_detection(&mut self) {
        self.environment_detected = self.environment_name().is_some_and(|name| {
            ApiKey::Env(name)
                .resolve()
                .is_ok_and(|value| !value.trim().is_empty())
        });
    }

    fn move_review(&mut self, direction: isize, mode: SetupMode) {
        let count = self.review_choices(mode).len() as isize;
        self.review_selection =
            (self.review_selection as isize + direction).rem_euclid(count) as usize;
    }

    pub(super) fn selected_review_action(&self, mode: SetupMode) -> Option<ReviewAction> {
        if self.step != SetupStep::Review {
            return None;
        }
        self.review_choices(mode)
            .get(self.review_selection)
            .copied()
    }

    pub(super) fn restore_review_action(&mut self, mode: SetupMode, action: Option<ReviewAction>) {
        if self.step != SetupStep::Review {
            return;
        }
        let action = if !self.trials.pending() {
            match action {
                Some(ReviewAction::SaveEarly) => Some(ReviewAction::TrialResults),
                Some(ReviewAction::ViewRequests) | None
                    if super::probes::review_detail_hint(&self.trials).is_some() =>
                {
                    Some(ReviewAction::TrialResults)
                }
                other => other,
            }
        } else {
            action
        };
        if let Some(action) = action {
            self.review_selection = self
                .review_choices(mode)
                .iter()
                .position(|choice| *choice == action)
                .unwrap_or(0);
        }
    }

    fn save_action(&self, mode: SetupMode) -> ReviewAction {
        match mode {
            SetupMode::FirstRun if self.credential_ready() && !self.primary_failed() => {
                ReviewAction::SaveAndContinue
            }
            SetupMode::FirstRun => ReviewAction::SaveAndExit,
            SetupMode::Session => ReviewAction::Save,
        }
    }

    fn save(&mut self, action: ReviewAction) {
        self.discovery.stop();
        self.trials.stop();
        self.finish = Some(if action == ReviewAction::SaveAndExit {
            Finish::SaveAndExit
        } else {
            Finish::SaveAndContinue
        });
    }

    pub(super) fn review_choices(&self, mode: SetupMode) -> Vec<ReviewAction> {
        if self.step == SetupStep::ReviewSettings {
            let mut choices = vec![ReviewAction::Thinking, ReviewAction::Output];
            if self.subscription.is_none() {
                choices.push(ReviewAction::Pricing);
                choices.push(ReviewAction::ApiType);
            } else {
                choices.push(ReviewAction::Service);
            }
            choices.push(ReviewAction::Advanced);
            if self.authorized && self.credential_ready() && !self.trials.pending() {
                if self.subscription.is_some() {
                    choices.push(ReviewAction::TestModel);
                }
                choices.push(ReviewAction::TestTools);
            }
            if mode == SetupMode::FirstRun && self.credential_ready() && !self.trials.pending() {
                choices.push(ReviewAction::SaveAndExit);
            }
            return choices;
        }
        let mut choices = Vec::new();
        if self.trials.pending() {
            choices.push(ReviewAction::ViewRequests);
        } else {
            if mode == SetupMode::FirstRun && !self.credential_ready() {
                choices.push(if self.can_store_key && self.subscription.is_none() {
                    ReviewAction::RepairCredential
                } else {
                    ReviewAction::Back
                });
            }
            choices.push(self.save_action(mode));
            if self.trials.selected_rows().next().is_some() {
                choices.push(ReviewAction::TrialResults);
            }
        }
        choices.push(ReviewAction::Settings);
        if self.intent == SetupIntent::Default
            && self.primary_failed()
            && !self.verified_defaults().is_empty()
        {
            choices.push(ReviewAction::UseAnotherDefault);
        }
        if !self.failed_models().is_empty() {
            choices.push(ReviewAction::FixModels);
        }
        if self.trials.pending() {
            choices.push(ReviewAction::SaveEarly);
        }
        choices
    }

    fn choose_review(&mut self, mode: SetupMode, settings: &Settings) {
        let choices = self.review_choices(mode);
        let Some(action) = choices.get(self.review_selection).copied() else {
            self.review_selection = 0;
            self.problem = Some(ui().setup_action().into());
            return;
        };
        match action {
            ReviewAction::TestModel => self.test_model(settings),
            ReviewAction::TestTools => self.test_tools(settings),
            ReviewAction::SaveAndContinue | ReviewAction::SaveAndExit | ReviewAction::Save => {
                self.save(action);
            }
            ReviewAction::SaveEarly => {
                self.models.cursor = 0;
                self.step = SetupStep::ConfirmStop(StopTests::Save);
            }
            ReviewAction::Settings => {
                self.review_selection = 0;
                self.step = SetupStep::ReviewSettings;
            }
            ReviewAction::ApiType => {
                self.open_protocol_picker(true);
            }
            ReviewAction::Thinking => self.open_thinking(settings),
            ReviewAction::Service => self.open_service(settings),
            ReviewAction::Output => {
                self.models.cursor = usize::from(self.output == RequestedOutput::Image);
                self.step = SetupStep::Output;
            }
            ReviewAction::Advanced => {
                self.models.cursor = 0;
                self.step = SetupStep::Advanced;
            }
            ReviewAction::RepairCredential => {
                self.credential_source = CredentialSource::StoredKey;
                self.step = SetupStep::Credential;
                self.problem = None;
            }
            ReviewAction::TrialResults | ReviewAction::ViewRequests => {
                self.models.cursor =
                    super::probes::first_check_to_review(&self.trials).unwrap_or(0);
                self.step = SetupStep::TrialResults;
            }
            ReviewAction::FixModels => self.open_recovery(),
            ReviewAction::UseAnotherDefault => {
                self.models.cursor = 0;
                self.step = SetupStep::RecoveryDefault;
            }
            ReviewAction::Pricing => {
                self.models.cursor = self
                    .primary_model()
                    .as_deref()
                    .and_then(|model| self.model_pricing.get(model))
                    .map_or(0, |pricing| match pricing {
                        ModelPricing::Automatic => 0,
                        ModelPricing::Configured { .. } | ModelPricing::Routed { .. } => 1,
                        ModelPricing::UsageOnly => 2,
                    });
                self.step = SetupStep::Pricing;
            }
            ReviewAction::Back => self.previous(),
        }
    }
}
