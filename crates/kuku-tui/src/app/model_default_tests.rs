use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use kuku_client::{
    Action, AgentConfig, AgentSelection, AgentSnapshot, AgentStatus, AgentSummary, ApiError,
    Command, ModelCatalog, ModelSelection, ModelSummary, Snapshot, UsageTotals,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::super::model_preferences::Remembered;
use super::{App, Modal, PendingDefaultSave, PendingStage};
use crate::config::ModelChoice;
use crate::jobs::{Job, Update};
use crate::menu::PickerKind;
use kuku::config::ModelRef;

fn model() -> ModelSelection {
    ModelSelection {
        connection: "openai".into(),
        protocol: kuku::config::ProviderFormat::OpenAiResponses,
        model: "balanced-model".into(),
        context_window_tokens: None,
        max_output_tokens: None,
        settings: Default::default(),
        output: Default::default(),
        request_url: "https://example.test/v1/messages".into(),
        capabilities: Default::default(),
    }
}

#[test]
fn the_main_drafts_remembered_level_never_overrides_other_routes_or_unsupported_levels() {
    let mut app = App::new(PathBuf::new(), None);
    app.remembered = Some(Remembered::new(Default::default()));
    let mut chosen = model();
    chosen.capabilities.reasoning_efforts = vec!["none".into(), "high".into()];
    let route = ModelRef::new(&chosen.connection, &chosen.model);
    app.effects.clear();
    app.remember_model_choice(ModelChoice::Thinking(route.clone(), Some("none".into())));
    app.remember_model_choice(ModelChoice::Thinking(route.clone(), Some("high".into())));
    let restored = |app: &App, choice: &ModelSelection| {
        let mut config = app.pane().initial_config.clone();
        app.apply_model_preferences(
            &mut config,
            &ModelRef::new(&choice.connection, &choice.model),
            &choice.capabilities,
        );
        config.reasoning_effort
    };
    assert_eq!(restored(&app, &chosen).as_deref(), Some("high"));
    assert!(app.awaiting_draft_settings());
    app.pane_mut().initial_model = Some(chosen.clone());
    assert!(!app.awaiting_draft_settings());
    assert!(matches!(
        app.effects.as_slice(),
        [Job::SaveModelPreference(_)]
    ));
    app.exit();
    assert!(!app.quit);
    app.model_preference_saved(Ok(()));
    assert!(!app.quit);
    app.model_preference_saved(Ok(()));
    assert!(app.quit);
    let mut other = chosen.clone();
    other.connection.push_str("-two");
    assert_eq!(restored(&app, &other), None);
    other = chosen.clone();
    other.capabilities.reasoning_efforts.pop();
    assert_eq!(restored(&app, &other), None);
    app.pane_mut().initial_config.reasoning_effort = Some("none".into());
    assert_eq!(restored(&app, &chosen).as_deref(), Some("none"));
    app.select(
        crate::app::Address::new("session".into(), "audit".into()),
        true,
        String::new(),
    );
    assert_eq!(restored(&app, &chosen), None);
}

fn selection(connection: &str, model: &str) -> AgentSelection {
    AgentSelection {
        connection: connection.into(),
        protocol: kuku::config::ProviderFormat::OpenAiResponses,
        model: model.into(),
        context_window_tokens: Some(16_000),
        max_output_tokens: Some(1_000),
        settings: Default::default(),
        image_input: Default::default(),
        output: Default::default(),
        request_url: "https://example.test/v1/messages".into(),
        capabilities: Default::default(),
        tools: Vec::new(),
    }
}

fn snapshot(selection: AgentSelection, pending_selection: Option<AgentSelection>) -> Snapshot {
    let config = AgentConfig::default();
    let agent = AgentSnapshot {
        address: "main".into(),
        title: None,
        creation_event_id: 1,
        config: config.clone(),
        active_config: Some(config),
        status: AgentStatus::Running,
        pending_inputs: 0,
        running_jobs: 0,
        assignment: None,
        assignment_task: None,
        pending_delegations: Default::default(),
        waiting_for_delegation: None,
        admitted_task: Some("unchanged task".into()),
        queued_task: None,
        turn: Some(3),
        turn_started_at_ms: Some(1),
        turn_elapsed_ms: None,
        cache_warning: None,
        last_model_route: None,
        execution_id: Some(12),
        last_output: None,
        last_error: None,
        resume_blocked: false,
        job_cleanup_reviews: Vec::new(),
        permission: None,
        questions: Vec::new(),
        memory: Default::default(),
        usage: UsageTotals::default(),
    };
    let summary = AgentSummary {
        address: "main".into(),
        title: None,
        model: Some(selection.model.clone()),
        creation_event_id: 1,
        status: AgentStatus::Running,
        turn: Some(3),
        execution_id: Some(12),
        pending_inputs: 0,
        assignment: None,
        assignment_task: None,
        pending_delegations: Default::default(),
        waiting_for_delegation: None,
        admitted_task: Some("unchanged task".into()),
        queued_task: None,
        questions: Vec::new(),
        permission: None,
        last_output_preview: None,
        last_error_preview: None,
        progress: None,
    };
    Snapshot {
        tool_io: Default::default(),
        session_id: "session".into(),
        session_default_model: Some(ModelRef::new("openai", "model-a")),
        workspace: PathBuf::from("workspace"),
        cursor: 31,
        agent,
        agents: vec![summary],
        session_costs: Default::default(),
        pending: Vec::new(),
        selection: Some(selection),
        context: None,
        selection_error: None,
        pending_selection,
        pending_selection_error: None,
        cleaning_up: false,
        progress: None,
        reply_preview: None,
    }
}

#[test]
fn stale_preparation_cannot_reopen_confirmation_for_another_target() {
    let mut app = App::new(PathBuf::new(), None);
    let picker = app.picker(PickerKind::ModelDefault, Vec::new());
    let ticket = picker.ticket.id;
    let old_selection = app.selection();
    app.generation = app.generation.wrapping_add(1);
    app.prepared_model_default(ticket, old_selection, true, Err("ignored".into()));
    assert!(app.modal.is_none());
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::SaveDefault { .. }))
    );
}

#[test]
fn confirmed_default_save_queues_file_persistence_not_agent_configuration() {
    let mut app = App::new(PathBuf::new(), None);
    app.pane_mut().initial_model = Some(model());
    let route = app.resolved_model_route().unwrap();
    let ticket = 41;
    app.pending_model_default = Some(PendingDefaultSave {
        ticket,
        selection: app.selection(),
        follow_current: true,
        plan: crate::model_default::test_plan(route),
    });
    app.confirm_model_default(ticket);
    assert!(matches!(app.effects.last(), Some(Job::SaveDefault { .. })));
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::Save(_) | Job::Send(_)))
    );
}

#[test]
fn changing_exact_model_resets_route_settings_and_preserves_other_agent_settings() {
    let mut app = App::new(PathBuf::new(), None);
    let current = model();
    let config = AgentConfig {
        connection: Some(current.connection.clone()),
        model: Some(current.model.clone()),
        max_output_tokens: Some(123),
        output: Some(kuku::config::RequestedOutput::Image),
        reasoning_effort: Some("high".into()),
        service_tier: Some("priority".into()),
        tools: Some(vec!["read_file".into()]),
        ..AgentConfig::default()
    };
    app.pane_mut().initial_model = Some(current.clone());
    app.pane_mut().initial_config = config.clone();
    let mut choice = ModelSummary {
        connection: current.connection.clone(),
        model: current.model,
        purpose: None,
        settings: None,
        output: None,
        request_url: None,
        capabilities: None,
        error: None,
    };

    app.use_model_route(&choice);
    assert_eq!(&config, app.pane().config());

    choice.connection = "other".into();
    app.use_model_route(&choice);
    assert_eq!(
        &AgentConfig {
            connection: Some(choice.connection),
            model: Some(choice.model),
            tools: config.tools,
            ..AgentConfig::default()
        },
        app.pane().config()
    );
}

#[test]
fn resolved_pending_selection_is_saved_without_changing_current_execution() {
    let mut app = App::new(PathBuf::new(), None);
    let current = selection("openai", "model-a");
    let chosen = selection("anthropic", "model-b");
    let snapshot = snapshot(current, Some(chosen.clone()));
    app.pane_mut().exists = true;
    app.pane_mut().snapshot = Some(Box::new(snapshot.clone()));
    let initial_config = app.pane().initial_config.clone();

    let route = app.resolved_model_route().unwrap();
    assert_eq!("anthropic", route.connection);
    assert_eq!("model-b", route.model);

    let picker = app.picker(PickerKind::ModelDefault, Vec::new());
    let ticket = picker.ticket.id;
    let active_selection = app.selection();
    app.prepared_model_default(
        ticket,
        active_selection,
        true,
        Ok(crate::model_default::test_plan(ModelRef {
            connection: "anthropic".into(),
            model: "model-b".into(),
        })),
    );
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!("prepared default must open its confirmation");
    };
    assert!(picker.header.contains("Connection: anthropic"));
    assert!(picker.header.contains("Model: model-b"));
    assert!(!picker.header.contains("model-a"));
    app.confirm_model_default(ticket);
    let Some(Job::SaveDefault { plan, .. }) = app.effects.last() else {
        panic!("default save should be queued");
    };
    assert_eq!("anthropic", plan.route().connection);
    assert_eq!("model-b", plan.route().model);
    assert_eq!(initial_config, app.pane().initial_config);
    assert_eq!(Some(&snapshot), app.pane().snapshot.as_deref());
    assert_eq!(
        Some(12),
        app.pane().snapshot.as_ref().unwrap().agent.execution_id
    );
}

#[test]
fn pending_configuration_and_receipt_block_default_route() {
    let mut app = App::new(PathBuf::new(), None);
    let snapshot = snapshot(selection("openai", "model-a"), None);
    app.pane_mut().exists = true;
    app.pane_mut().snapshot = Some(Box::new(snapshot));
    let target = app.target(&app.active);
    let command = Command {
        target,
        command_id: "configure-1".into(),
        recovery: None,
        action: Action::Configure {
            config: Box::new(AgentConfig::default()),
        },
    };
    app.pending.insert(
        command.command_id.clone(),
        crate::app::PendingItem {
            command,
            stage: PendingStage::Saving,
            origin: None,
        },
    );
    assert!(app.resolved_model_route().is_err());
    app.pending.clear();
    app.pane_mut().config_receipt = Some((2, Box::new(AgentConfig::default())));
    assert!(app.pane().waiting_for_configuration());
    assert!(app.resolved_model_route().is_err());
}

#[test]
fn failed_pending_selection_and_draft_resolution_are_rejected() {
    let mut app = App::new(PathBuf::new(), None);
    let mut current = snapshot(selection("openai", "model-a"), None);
    current.pending_selection_error = Some(ApiError {
        parameters: Default::default(),
        code: "invalid_selection".into(),
        message: "unavailable".into(),
    });
    app.pane_mut().exists = true;
    app.pane_mut().snapshot = Some(Box::new(current));
    assert!(app.resolved_model_route().is_err());

    let mut draft = App::new(PathBuf::new(), None);
    draft.pane_mut().initial_model = Some(model());
    draft.pane_mut().model_problem = Some("preview failed".into());
    assert!(draft.resolved_model_route().is_err());
}

fn saved_update_keeps_current_agent_state(result: Result<bool, String>) {
    let mut app = App::new(PathBuf::new(), None);
    let snapshot = snapshot(selection("openai", "model-a"), None);
    app.pane_mut().exists = true;
    app.pane_mut().initial_config.instructions = Some("unchanged config".into());
    app.pane_mut().snapshot = Some(Box::new(snapshot));
    let before_config = app.pane().initial_config.clone();
    let before_snapshot = app.pane().snapshot.clone();
    let ticket = 73;
    let selection = app.selection();
    app.saving_model_default = Some((ticket, selection.clone()));
    app.saved_model_default(ticket, selection, result);
    assert_eq!(before_config, app.pane().initial_config);
    assert_eq!(before_snapshot, app.pane().snapshot);
}

#[test]
fn successful_default_save_update_keeps_current_agent_state() {
    saved_update_keeps_current_agent_state(Ok(true));
}

#[test]
fn failed_default_save_update_keeps_current_agent_state() {
    saved_update_keeps_current_agent_state(Err("save failed".into()));
}

#[test]
fn escape_closes_prepared_default_confirmation_without_queuing_a_write() {
    let mut app = App::new(PathBuf::new(), None);
    app.pane_mut().initial_model = Some(model());
    let picker = app.picker(PickerKind::ModelDefault, Vec::new());
    let ticket = picker.ticket.id;
    let selected = app.selection();
    let route = app.resolved_model_route().unwrap();
    app.prepared_model_default(
        ticket,
        selected.clone(),
        true,
        Ok(crate::model_default::test_plan(route)),
    );
    assert!(
        matches!(&app.modal, Some(Modal::Picker(picker)) if matches!(picker.kind, PickerKind::ModelDefault))
    );
    assert!(app.pending_model_default.is_some());
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!("confirmation must be open before Escape");
    };
    // A response can arrive just before Esc, before the first draw.
    assert_eq!(0, picker.choice_count());
    app.event(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        &Buffer::empty(Rect::new(0, 0, 60, 20)),
    );
    assert!(app.modal.is_none());
    assert!(app.pending_model_default.is_none());
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::SaveDefault { .. }))
    );
}

#[test]
fn new_drafts_restore_last_main_model_and_fast_across_subagent_changes() {
    use crate::app::Address;
    let mut app = App::new(PathBuf::new(), None);
    app.connecting = false;
    app.remembered = Some(Remembered::new(Default::default()));
    let mut chosen = model();
    chosen.capabilities.service_tiers = vec!["fast".into()];
    let mut route = ModelSummary {
        connection: chosen.connection.clone(),
        model: chosen.model.clone(),
        purpose: None,
        settings: None,
        output: None,
        request_url: None,
        capabilities: Some(chosen.capabilities.clone()),
        error: None,
    };
    app.use_model_route(&route);
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    app.open_speed(Some("fast".into()));
    assert_eq!(app.pane().config().service_tier.as_deref(), Some("fast"));
    app.select(
        Address::new("one".into(), "child".into()),
        false,
        String::new(),
    );
    route.model = "other".into();
    app.use_model_route(&route);
    let mut child = chosen.clone();
    child.model = route.model.clone();
    app.default_model_updated(app.model_version, Ok(child.clone()));
    app.open_speed(Some("fast".into()));
    assert_eq!(app.pane().config().service_tier.as_deref(), Some("fast"));
    assert!(app.last_model().is_none());
    app.effects.clear();
    app.select(
        Address::new("two".into(), "main".into()),
        false,
        String::new(),
    );
    assert!(app.awaiting_draft_settings());
    assert!(app.effects.iter().any(|e| matches!(e, Job::Model(c, _)
        if c.model.as_ref() == Some(&chosen.model) && c.connection.as_ref() == Some(&chosen.connection)
        && c.service_tier.is_none())));
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    assert_eq!(app.pane().config().service_tier.as_deref(), Some("fast"));
    assert!(app.awaiting_draft_settings());
    chosen.settings.service_tier = Some("fast".into());
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    assert!(!app.awaiting_draft_settings());
    app.use_model_route(&route);
    assert!(
        app.pane().config().service_tier.is_none(),
        "subagent tier leaked"
    );
    route.model = chosen.model.clone();
    app.default_model_updated(app.model_version, Ok(child));
    app.use_model_route(&route);
    app.default_model_updated(app.model_version, Ok(chosen));
    app.open_speed(None);
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!("speed picker")
    };
    app.choose_speed(
        picker.ticket.id,
        crate::app::speed::SpeedAction::Apply(None),
    );
    app.select(
        Address::new("three".into(), "main".into()),
        false,
        String::new(),
    );
    app.default_model_updated(app.model_version, Ok(model()));
    assert!(app.pane().config().service_tier.is_none());
    assert_eq!(app.pane().config().model, Some(route.model));
}

fn model_configuration_error() -> kuku_client::Error {
    kuku_client::Error::Service {
        status: 400,
        code: "model_configuration".into(),
        error_message: "cannot resolve route".into(),
        parameters: Default::default(),
    }
}

fn catalog_with_unresolved_model() -> ModelCatalog {
    let chosen = model();
    ModelCatalog {
        default_model: ModelRef::new("shared", "default"),
        connections: Vec::new(),
        models: vec![ModelSummary {
            connection: chosen.connection,
            model: chosen.model,
            purpose: None,
            settings: None,
            output: None,
            request_url: None,
            capabilities: None,
            error: Some(ApiError {
                code: "model_configuration".into(),
                message: "output limit required".into(),
                parameters: Default::default(),
            }),
        }],
    }
}

#[test]
fn unavailable_recent_model_falls_back_only_for_automatic_selection() {
    let mut app = App::new(PathBuf::new(), None);
    app.connecting = false;
    app.remembered = Some(Remembered::new(Default::default()));
    app.remember_model_choice(ModelChoice::Last(Some(ModelRef::new("old", model().model))));
    app.preview_model();
    let version = app.model_version;
    app.default_model_updated(version, Err(model_configuration_error()));
    let Some(Job::CheckRememberedModel(check, problem)) = app.effects.pop() else {
        panic!("missing catalog check");
    };
    assert_eq!(check, version);
    assert!(app.awaiting_draft_settings());
    app.update(Update::RememberedModelChecked(
        check,
        problem,
        Ok(catalog_with_unresolved_model()),
    ));
    assert_ne!(version, app.model_version);
    assert!(
        matches!(app.effects.last(), Some(Job::Model(config,_)) if config.model.is_none() && config.connection.is_none())
    );
    app.default_model_updated(version, Ok(model()));
    assert!(app.pane().initial_model.is_none(), "stale result");
    app.default_model_updated(app.model_version, Ok(model()));
    assert!(app.pane().initial_model.is_some());
    app.pane_mut().initial_config.model = Some("specific".into());
    app.pane_mut().initial_config.connection = Some("other".into());
    app.preview_model();
    let explicit = app.model_version;
    app.effects.clear();
    app.default_model_updated(explicit, Err(model_configuration_error()));
    assert!(app.effects.is_empty());
    assert_eq!(app.model_version, explicit);
    assert!(app.pane().model_problem.is_some());
}

fn remembered_draft() -> App {
    let mut app = App::new(PathBuf::new(), None);
    app.connecting = false;
    app.complete_test_permissions();
    let chosen = model();
    app.startup_models.insert(
        "local".into(),
        crate::config::ModelPreferences {
            last: Some(ModelRef::new(chosen.connection, chosen.model)),
            ..Default::default()
        },
    );
    app.update(Update::ModelService("local".into()));
    app.preview_model();
    app.pane_mut().draft.insert("Keep the draft");
    app.effects.clear();
    app
}

#[test]
fn registered_or_unverified_model_keeps_the_draft_and_retries_the_exact_route() {
    for result in [
        Ok(catalog_with_unresolved_model()),
        Err(kuku_client::Error::Options("catalog unavailable".into())),
    ] {
        let mut app = remembered_draft();
        let pinned = app.pane().initial_config.clone();
        app.default_model_updated(app.model_version, Err(model_configuration_error()));
        let Some(Job::CheckRememberedModel(version, problem)) = app.effects.pop() else {
            panic!("missing catalog check");
        };
        assert!(!app.save_value("sample", None));
        app.send(kuku_client::Timing::Steer);
        assert!(app.effects.is_empty());
        app.update(Update::RememberedModelChecked(version, problem, result));
        assert_eq!(app.pane().initial_config, pinned);
        assert!(app.pane().model_problem.is_some());
        assert!(!app.save_value("sample", None));
        app.send(kuku_client::Timing::Steer);
        assert_eq!(app.pane().draft.text(), "Keep the draft");
        assert!(matches!(app.effects.as_slice(), [Job::Model(config, _)] if config == &pinned));
    }
}

#[test]
fn late_missing_model_check_cannot_clear_a_new_selection() {
    let mut app = remembered_draft();
    app.default_model_updated(app.model_version, Err(model_configuration_error()));
    let Some(Job::CheckRememberedModel(version, problem)) = app.effects.pop() else {
        panic!("missing catalog check");
    };
    app.configure(AgentConfig {
        connection: Some("other".into()),
        model: Some("new".into()),
        ..Default::default()
    });
    let mut catalog = catalog_with_unresolved_model();
    catalog.models.clear();
    app.update(Update::RememberedModelChecked(
        version,
        problem,
        Ok(catalog),
    ));
    assert_eq!(
        app.pane().initial_config.connection.as_deref(),
        Some("other")
    );
    assert_eq!(app.pane().initial_config.model.as_deref(), Some("new"));
    assert!(matches!(app.effects.as_slice(), [Job::Model(_, _)]));
}

#[test]
fn failed_remembered_preview_retries_the_same_route_before_first_send() {
    let mut app = remembered_draft();
    let chosen = model();
    let failed = app.model_version;
    app.default_model_updated(
        failed,
        Err(kuku_client::Error::Service {
            status: 500,
            code: "internal_error".into(),
            error_message: "temporarily unavailable".into(),
            parameters: Default::default(),
        }),
    );
    assert!(app.pane().model_problem.is_some());
    app.send(kuku_client::Timing::Steer);
    assert_eq!(app.pane().draft.text(), "Keep the draft");
    assert!(
        matches!(app.effects.as_slice(), [Job::Model(config, version)]
        if *version != failed && config.connection.as_ref() == Some(&chosen.connection)
            && config.model.as_ref() == Some(&chosen.model))
    );
    app.default_model_updated(failed, Ok(chosen.clone()));
    assert!(!app.save_value("sample", None));
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    app.send(kuku_client::Timing::Steer);
    assert!(matches!(app.effects.last(), Some(Job::Save(command))
        if matches!(&command.action, Action::Send { create: Some(config), .. }
            if config.connection.as_ref() == Some(&chosen.connection)
                && config.model.as_ref() == Some(&chosen.model))));
}

#[test]
fn unresolved_first_send_reserves_the_target_until_discard_finishes() {
    let mut app = remembered_draft();
    app.default_model_updated(app.model_version, Ok(model()));
    app.send(kuku_client::Timing::Steer);
    let Some(Job::Save(command)) = app.effects.pop() else {
        panic!("missing initial submission");
    };
    let id = command.command_id.clone();
    app.update(Update::Saved(command, Ok(())));
    assert!(matches!(app.effects.pop(), Some(Job::Send(_))));
    app.update(Update::Sent(
        id.clone(),
        Err(kuku_client::Error::Service {
            status: 503,
            code: "unavailable".into(),
            error_message: "no receipt".into(),
            parameters: Default::default(),
        }),
    ));
    assert!(!app.pane().sending);
    app.pane_mut().draft.insert("second draft");
    assert!(!app.save_value("sample", None));
    app.pending_check(&id);
    assert!(matches!(app.effects.pop(), Some(Job::Check(_))));
    app.update(Update::Checked(id.clone(), Ok(None)));
    assert!(!app.save_value("sample", None));
    app.pending_discard(&id);
    assert!(matches!(app.effects.pop(), Some(Job::Discard(_))));
    assert!(!app.save_value("sample", None));
    assert_eq!(app.pane().draft.text(), "second draft");
    assert!(app.effects.is_empty());
    app.update(Update::Discarded(id, Ok(())));
    assert!(app.save_value("sample", None));
    assert!(matches!(app.effects.pop(), Some(Job::SaveValue(_, value)) if value.create.is_some()));
}

#[test]
fn saving_a_first_value_waits_for_both_route_and_tier_resolution() {
    let mut app = remembered_draft();
    let mut chosen = model();
    chosen.capabilities.service_tiers = vec!["fast".into()];
    let route = ModelRef::new(&chosen.connection, &chosen.model);
    app.remember_model_choice(ModelChoice::Tier(route, Some("fast".into())));
    app.effects.clear();
    assert!(!app.save_value("sample", None));
    assert!(app.effects.is_empty());
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    assert!(!app.save_value("sample", None));
    assert!(!app.pane().value_saving);
    assert_eq!(app.pane().draft.text(), "Keep the draft");
    chosen.settings.service_tier = Some("fast".into());
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    assert!(app.save_value("sample", None));
    assert!(app.model_change_in_flight());
    let Some(Job::SaveValue(_, save)) = app.effects.pop() else {
        panic!("expected the first named value");
    };
    let config = save.create.unwrap();
    assert_eq!(config.connection, Some(chosen.connection));
    assert_eq!(config.model, Some(chosen.model));
    assert_eq!(config.service_tier.as_deref(), Some("fast"));
}

fn confirm_default(app: &mut App, ticket: u64) -> crate::jobs::Selection {
    let selection = app.selection();
    app.pending_model_default = Some(PendingDefaultSave {
        ticket,
        selection: selection.clone(),
        follow_current: false,
        plan: crate::model_default::test_plan(ModelRef::new("shared", "default")),
    });
    app.confirm_model_default(ticket);
    assert!(matches!(app.effects.last(), Some(Job::SaveDefault { .. })));
    selection
}

#[test]
fn late_shared_default_preserves_a_newer_main_choice_for_new_drafts() {
    let mut app = remembered_draft();
    let selection = confirm_default(&mut app, 41);
    app.use_model_route(&ModelSummary {
        connection: "other".into(),
        model: "later".into(),
        purpose: None,
        settings: None,
        output: None,
        request_url: None,
        capabilities: Some(Default::default()),
        error: None,
    });
    app.model_preference_saved(Ok(()));
    app.effects.clear();
    app.saved_model_default(41, selection, Ok(true));
    assert!(app.effects.is_empty());
    app.new_draft();
    assert!(app.effects.iter().any(|effect| matches!(effect, Job::Model(config, _)
        if config.connection.as_deref() == Some("other") && config.model.as_deref() == Some("later"))));
}

#[test]
fn exit_waits_for_shared_default_and_its_preference_clear() {
    let mut app = remembered_draft();
    let selection = confirm_default(&mut app, 42);
    app.exit();
    assert!(!app.quit);
    app.saved_model_default(42, selection, Ok(false));
    assert!(!app.quit);
    assert!(app.last_model().is_none());
    app.model_preference_saved(Ok(()));
    assert!(app.quit);
}

#[test]
fn conflict_during_shared_save_cancels_the_clear_and_pending_exit() {
    let mut app = remembered_draft();
    app.remember_model_choice(ModelChoice::Last(Some(ModelRef::new("here", "local"))));
    let selection = confirm_default(&mut app, 44);
    app.effects.clear();
    app.exit();
    let other = ModelRef::new("other", "external");
    app.update(Update::ModelPreferenceSaved(Err((
        Some(ModelChoice::Last(Some(other.clone()))),
        "conflict".into(),
    ))));
    app.update(Update::SavedDefault(44, selection, Ok(true)));
    assert!(!app.quit && !app.quit_after_save);
    assert!(app.notice.as_ref().is_some_and(|notice| notice.error));
    assert_eq!(app.last_model(), Some(&other));
    assert!(app.effects.is_empty());
    assert!(!app.saving_model_preferences());
}

#[test]
fn stale_window_detects_external_choice_on_clear_and_can_retry() {
    use crate::config::{ModelChange, save_model_preference};
    let home = tempfile::tempdir().unwrap();
    let options = kuku_client::ConnectionOptions {
        data_dir: Some(home.path().to_owned()),
        ..Default::default()
    };
    let mut app = App::new(PathBuf::new(), None);
    app.update(Update::ModelService("local".into()));
    let other = ModelRef::new("other", "external");
    save_model_preference(
        &options,
        "local",
        &ModelChange {
            previous: ModelChoice::Last(None),
            choice: ModelChoice::Last(Some(other.clone())),
        },
    )
    .unwrap();
    for expected in [Some(&other), None] {
        let selection = confirm_default(&mut app, 43);
        app.saved_model_default(43, selection, Ok(false));
        let Some(Job::SaveModelPreference(change)) = app.effects.pop() else {
            panic!("even a locally empty preference needs a disk check");
        };
        let result = save_model_preference(&options, "local", &change);
        assert_eq!(result.is_err(), expected.is_some());
        app.model_preference_saved(result);
        assert_eq!(app.last_model(), expected);
    }
}

#[test]
fn failed_write_rebases_a_later_choice_on_the_stored_route() {
    let mut app = remembered_draft();
    let stored = app.last_model().cloned();
    let later = ModelChoice::Last(Some(ModelRef::new("other", "later")));
    app.remember_model_choice(ModelChoice::Last(None));
    app.remember_model_choice(later.clone());
    app.model_preference_saved(Err((None, "busy".into())));
    let Some(Job::SaveModelPreference(change)) = app.effects.pop() else {
        panic!("lost the later selection");
    };
    assert_eq!(change.previous, ModelChoice::Last(stored));
    assert_eq!(change.choice, later);
    app.model_preference_saved(Err((None, "busy".into())));
    assert_eq!(
        ModelChoice::Last(app.last_model().cloned()),
        change.previous
    );
}

#[test]
fn restoring_a_rejected_first_send_uses_the_commands_route() {
    let mut app = remembered_draft();
    let chosen = model();
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    app.send(kuku_client::Timing::Steer);
    let Some(Job::Save(command)) = app.effects.pop() else {
        panic!("missing first send");
    };
    let old = app.active.clone();
    app.remember_model_choice(ModelChoice::Last(Some(ModelRef::new("other", "new"))));
    app.new_draft();
    app.panes.remove(&old);
    app.effects.clear();
    app.restore_rejected(&command.command_id);
    assert_eq!(app.pane().draft.text(), "Keep the draft");
    assert!(app.effects.iter().any(|effect| matches!(effect, Job::Model(config, _)
        if config.model.as_ref() == Some(&chosen.model) && config.connection.as_ref() == Some(&chosen.connection))));
    assert_eq!(app.last_model().unwrap().model, "new");
}

#[test]
fn late_shared_thinking_save_keeps_the_newer_choice_for_that_route() {
    let mut app = remembered_draft();
    let route = app.last_model().unwrap().clone();
    let clear = ModelChoice::Thinking(route.clone(), None);
    assert!(app.begin_default_save(clear.clone()));
    app.remember_model_choice(ModelChoice::Thinking(route, Some("high".into())));
    app.model_preference_saved(Ok(()));
    assert!(!app.finish_default_save(clear, true));
    let mut chosen = model();
    chosen.capabilities.reasoning_efforts = vec!["high".into()];
    app.default_model_updated(app.model_version, Ok(chosen));
    assert_eq!(
        app.pane().config().reasoning_effort.as_deref(),
        Some("high")
    );
    assert!(!app.saving_model_preferences());
}
