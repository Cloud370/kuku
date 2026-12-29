use std::path::PathBuf;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use kuku_client::{
    Action, AgentConfig, AgentSelection, AgentSnapshot, AgentStatus, AgentSummary, ApiError,
    Command, ModelSelection, ModelSummary, Snapshot, UsageTotals,
};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use super::super::model_preferences::Remembered;
use super::{App, Modal, PendingDefaultSave, PendingStage};
use crate::config::ModelChoice;
use crate::jobs::Job;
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
    assert!(app.send_route_is_updating());
    app.pane_mut().initial_model = Some(chosen.clone());
    assert!(!app.send_route_is_updating());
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
    assert!(app.send_route_is_updating());
    assert!(app.effects.iter().any(|e| matches!(e, Job::Model(c, _)
        if c.model.as_ref() == Some(&chosen.model) && c.connection.as_ref() == Some(&chosen.connection)
        && c.service_tier.is_none())));
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    assert_eq!(app.pane().config().service_tier.as_deref(), Some("fast"));
    assert!(app.send_route_is_updating());
    chosen.settings.service_tier = Some("fast".into());
    app.default_model_updated(app.model_version, Ok(chosen.clone()));
    assert!(!app.send_route_is_updating());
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

#[test]
fn unavailable_recent_model_falls_back_only_for_automatic_selection() {
    let mut app = App::new(PathBuf::new(), None);
    app.connecting = false;
    app.remembered = Some(Remembered::new(Default::default()));
    app.remember_model_choice(ModelChoice::Last(Some(ModelRef::new("old", "missing"))));
    app.preview_model();
    let error = || kuku_client::Error::Service {
        status: 400,
        code: "model_configuration".into(),
        error_message: "removed".into(),
        parameters: Default::default(),
    };
    let version = app.model_version;
    app.default_model_updated(version, Err(error()));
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
    app.default_model_updated(explicit, Err(error()));
    assert_eq!(app.model_version, explicit);
    assert!(app.pane().model_problem.is_some());
}
