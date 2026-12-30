use std::fs;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use kuku_client::ConnectionOptions;
use ratatui::Terminal;
use ratatui::backend::TestBackend;

use super::config::Settings;
use super::state::{ReviewAction, SetupState, SetupStep};
use super::{CredentialSource, Finish, SetupMode};

fn options(root: &std::path::Path) -> ConnectionOptions {
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    ConnectionOptions {
        workspace: Some(workspace),
        data_dir: Some(root.join("data")),
        ..ConnectionOptions::default()
    }
}

fn screen(
    settings: &Settings,
    state: &mut SetupState,
    mode: SetupMode,
    width: u16,
    height: u16,
) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| super::ui::render(frame, settings, state, mode))
        .unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<Vec<_>>()
        .chunks(usize::from(width))
        .map(|row| row.concat())
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn stored_key_paste_is_masked_and_small_terminals_are_safe() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::Credential;
    state.credential_source = CredentialSource::StoredKey;
    let fixture = "fixture-only-not-a-real-key";
    state.handle(Event::Paste(fixture.into()), &settings, SetupMode::Session);

    let rendered = screen(&settings, &mut state, SetupMode::Session, 80, 24);
    assert!(!rendered.contains(fixture));
    assert!(rendered.contains("fixture"));
    assert!(rendered.contains("•l-key"));
    assert_eq!("•••••••", super::ui::mask_key("1234567"));
    assert_eq!("12••••78", super::ui::mask_key("12345678"));

    let small = screen(&settings, &mut state, SetupMode::Session, 24, 7);
    assert!(small.contains("Terminal too small"));
    assert!(small.contains("Esc / Ctrl+C cancels"));
    state.step = SetupStep::Credential;
    assert!(!super::ui::handle_small_terminal_event(
        &mut state,
        &Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
    ));
    assert!(super::ui::handle_small_terminal_event(
        &mut state,
        &Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
    ));
    assert_eq!(Some(Finish::Cancel), state.finish);
    assert_eq!(0, fs::read_dir(&settings.data_dir).unwrap().count());
}

#[tokio::test]
async fn chatgpt_test_model_uses_the_displayed_automatic_thinking_level() {
    use kuku::adapter::{ModelTrial, Probe};
    use kuku::config::{ProviderProxy, SubscriptionAccount, SubscriptionChannel};

    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let account =
        SubscriptionAccount::new(&settings.data_dir, SubscriptionChannel::ChatGpt, "test").unwrap();
    let connection = settings
        .save_subscription_connection(&account, &ProviderProxy::Direct)
        .unwrap();
    let settings = settings.reload().unwrap();
    let mut state = SetupState::new(&settings);
    state.selected = state.choices.iter().position(|choice| {
        matches!(choice, super::ConnectionChoice::Existing(name) if name == &connection)
    }).unwrap();
    state.load_selection(&settings);
    state.model.set_text("gpt-5".into());
    assert_eq!(
        state
            .displayed_selection(&settings)
            .unwrap()
            .reasoning
            .value(),
        Some("medium")
    );
    assert!(state.selected_reasoning.is_none());

    state.test_model(&settings);
    assert!(matches!(&state.trials.rows()[0].probe, Probe::Trial {
        check: ModelTrial::Text { effort: Some(effort), .. }, ..
    } if effort == "medium"));
    state.trials.stop();
}

#[tokio::test]
async fn source_selection_backtracking_and_cancel_do_not_write_config_or_keys() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.credential_source = CredentialSource::Environment;
    state.step = SetupStep::CredentialSource;
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(CredentialSource::StoredKey, state.credential_source);
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(SetupStep::Network, state.step);
    state.step = SetupStep::Consent;
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(Some(Finish::Cancel), state.finish);
    assert!(!settings.config_path.exists());
    assert!(!settings.credentials_dir.exists());
}

#[tokio::test]
async fn browsing_a_provider_does_not_reset_or_transfer_a_draft() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    let send = |s: &mut SetupState, key| {
        s.handle(
            Event::Key(KeyEvent::new(key, KeyModifiers::NONE)),
            &settings,
            SetupMode::FirstRun,
        )
    };
    crate::i18n::Locale::Zh.using(|| {
        let frame = screen(&settings, &mut state, SetupMode::FirstRun, 80, 24).replace(' ', "");
        assert!(frame.contains("模型初始化") && frame.contains("可能计费"));
        send(&mut state, KeyCode::Down);
        send(&mut state, KeyCode::Enter);
        send(&mut state, KeyCode::Esc);
        assert!(
            screen(&settings, &mut state, SetupMode::FirstRun, 80, 24)
                .replace(' ', "")
                .contains("›编辑配置文件")
        );
        assert!(!state.authorized);
    });
    send(&mut state, KeyCode::Up);
    send(&mut state, KeyCode::Enter);
    send(&mut state, KeyCode::Enter);
    state.address.set_text("https://local.test".into());
    state.stored_key.set_text("fixture-input".into());
    for key in [KeyCode::Esc, KeyCode::Down, KeyCode::Up, KeyCode::Enter] {
        send(&mut state, key);
    }
    assert_eq!(state.address.text(), "https://local.test");
    assert_eq!(state.stored_key.text(), "fixture-input");
    for key in [KeyCode::Esc, KeyCode::Down, KeyCode::Enter] {
        send(&mut state, key);
    }
    assert_ne!(state.address.text(), "https://local.test");
    assert!(state.stored_key.text().is_empty());
}

#[tokio::test]
async fn minimum_size_renders_the_working_connection_choices() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::Connection;
    let rendered = screen(&settings, &mut state, SetupMode::Session, 60, 20);
    assert!(rendered.contains("Choose a provider"));
    assert!(rendered.contains("Esc previous step"));
    let check_order = |frame: &str, labels: &[&str]| {
        let mut remaining = frame;
        for label in labels {
            remaining = remaining
                .split_once(label)
                .unwrap_or_else(|| panic!("missing or out-of-order {label} in\n{frame}"))
                .1;
        }
    };
    check_order(
        &rendered,
        &[
            "› New custom connection",
            "Preset · ChatGPT subscription",
            "Preset · DeepSeek official",
            "Preset · OpenRouter",
            "Preset · OpenAI API",
            "Preset · Claude",
        ],
    );
    crate::i18n::Locale::Zh.using(|| {
        let frame = screen(&settings, &mut state, SetupMode::Session, 60, 20);
        check_order(
            &frame.replace(' ', ""),
            &[
                "›新建自定义连接",
                "预设·ChatGPT订阅",
                "预设·DeepSeek官方",
                "预设·OpenRouter",
                "预设·OpenAI官方",
                "预设·Claude",
            ],
        );
    });

    state.step = SetupStep::Consent;
    let consent = screen(&settings, &mut state, SetupMode::FirstRun, 60, 20);
    assert!(consent.contains("Ctrl+P  Configuration guide"));
    assert!(
        consent
            .lines()
            .any(|line| line.contains("Esc Set up later") && line.contains("Enter choose"))
    );
    assert!(consent.contains("╭") && consent.contains("╯"));
}

#[tokio::test]
async fn minimum_size_keeps_save_and_settings_separate() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::Review;
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());

    state.model.set_text("fixture".into());
    state.address.set_text("https://fixture.test/v1".into());
    let init = screen(&settings, &mut state, SetupMode::Session, 60, 20);
    assert!(init.contains("Save models"));
    assert!(init.contains("API URL"));
    assert!(init.contains("Settings"));
    assert!(!init.contains("Model capabilities"));

    let first_run = screen(&settings, &mut state, SetupMode::FirstRun, 60, 20);
    assert!(first_run.contains("› Save and continue"));
    assert!(!first_run.contains("Save and exit"));
    assert!(!first_run.contains("Configured USD rates"));

    state.step = SetupStep::ReviewSettings;
    let settings_page = screen(&settings, &mut state, SetupMode::FirstRun, 60, 20);
    assert!(settings_page.contains("Thinking"));
    assert!(settings_page.contains("Costs"));
    assert!(settings_page.contains("Model capabilities"));
    assert!(settings_page.contains("Save and exit"));
}

#[tokio::test]
async fn credential_source_status_is_visible_at_minimum_size() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::CredentialSource;
    state.credential_source = CredentialSource::Environment;
    state.environment.set_text("MY_GATEWAY_KEY".into());
    state.environment_detected = false;

    let missing = screen(&settings, &mut state, SetupMode::Session, 60, 20);
    assert!(missing.contains("Environment · not detected · MY_GATEWAY_KEY"));
    assert!(missing.contains("Paste API key (save locally)"));
    assert!(missing.contains("Keys are tested after you choose a model."));

    state.environment_detected = true;
    let detected = screen(&settings, &mut state, SetupMode::Session, 60, 20);
    assert!(detected.contains("Environment · detected · MY_GATEWAY_KEY"));

    state.environment.set_text("K".repeat(200));
    state.environment_detected = false;
    let long_name = screen(&settings, &mut state, SetupMode::Session, 60, 20);
    assert!(long_name.contains("Environment · not detected ·"));
}

#[tokio::test]
async fn environment_detection_refreshes_after_edits_paste_and_back_navigation() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.credential_source = CredentialSource::Environment;
    state.step = SetupStep::Credential;
    state
        .environment
        .set_text("KUKU_SETUP_PASTE_FIXTURE".into());
    let pasted_name = "KUKU_SETUP_PASTE_FIXTUREX";
    let pasted_expected = std::env::var(pasted_name).is_ok_and(|value| !value.trim().is_empty());
    state.handle(Event::Paste("X".into()), &settings, SetupMode::FirstRun);
    assert_eq!(pasted_expected, state.environment_set());

    state.environment.set_text("KUKU_SETUP_BACKSPACE_X".into());
    let edited_name = "KUKU_SETUP_BACKSPACE_";
    let edited_expected = std::env::var(edited_name).is_ok_and(|value| !value.trim().is_empty());
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(edited_expected, state.environment_set());

    state.environment.set_text("KUKU_SETUP_BACK_FIXTURE".into());
    let back_expected =
        std::env::var("KUKU_SETUP_BACK_FIXTURE").is_ok_and(|value| !value.trim().is_empty());
    state.environment_detected = !back_expected;
    state.step = SetupStep::Review;
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(SetupStep::ModelSource, state.step);
    assert_eq!(back_expected, state.environment_set());
}

#[tokio::test]
async fn first_run_missing_credential_defaults_to_paste_repair() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::Review;
    state.credential_source = CredentialSource::Environment;
    state.environment.set_text("MY_GATEWAY_KEY".into());
    state.environment_detected = false;

    assert_eq!(
        ReviewAction::RepairCredential,
        state.review_choices(SetupMode::FirstRun)[0]
    );
    assert_eq!(
        ReviewAction::SaveAndExit,
        state.review_choices(SetupMode::FirstRun)[1]
    );
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(SetupStep::Credential, state.step);
    assert_eq!(CredentialSource::StoredKey, state.credential_source);
    assert_eq!(None, state.finish);

    state.step = SetupStep::Review;
    state.credential_source = CredentialSource::Environment;
    state.environment_detected = false;
    state.review_selection = 1;
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(Some(Finish::SaveAndExit), state.finish);
}

#[tokio::test]
async fn explicit_environment_choice_is_not_automatically_replaced() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::CredentialSource;
    state.credential_source = CredentialSource::StoredKey;
    state.environment.set_text("MISSING_FIXTURE_KEY".into());
    state.environment_detected = false;
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(CredentialSource::Environment, state.credential_source);

    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(SetupStep::Credential, state.step);
    assert_eq!(CredentialSource::Environment, state.credential_source);
}

#[tokio::test]
async fn blank_paste_stays_on_credential_input_and_ready_sources_continue() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::Credential;
    state.credential_source = CredentialSource::StoredKey;
    state.handle(Event::Paste(String::new()), &settings, SetupMode::FirstRun);
    state.handle(
        Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        &settings,
        SetupMode::FirstRun,
    );
    assert_eq!(SetupStep::Credential, state.step);
    assert_eq!(None, state.finish);

    state.step = SetupStep::Review;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());
    state.credential_source = CredentialSource::StoredKey;
    assert_eq!(
        ReviewAction::SaveAndContinue,
        state.review_choices(SetupMode::FirstRun)[0]
    );
    state.stored_key.set_text(String::new());
    state.credential_source = CredentialSource::Environment;
    state.environment_detected = true;
    assert_eq!(
        ReviewAction::SaveAndContinue,
        state.review_choices(SetupMode::FirstRun)[0]
    );
}

#[tokio::test]
async fn unsafe_storage_shows_environment_guidance_and_never_defaults_to_save() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    let data = workspace.join("data");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("credentials"), "").unwrap();
    let options = ConnectionOptions {
        workspace: Some(workspace),
        data_dir: Some(data),
        ..ConnectionOptions::default()
    };
    let settings = Settings::load(options).await.unwrap();
    assert!(!settings.can_store_key());
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::Review;
    state.credential_source = CredentialSource::Environment;
    state.environment_detected = false;

    assert_eq!(
        ReviewAction::Back,
        state.review_choices(SetupMode::FirstRun)[0]
    );
    assert_eq!(
        ReviewAction::SaveAndExit,
        state.review_choices(SetupMode::FirstRun)[1]
    );
    let rendered = screen(&settings, &mut state, SetupMode::FirstRun, 60, 20);
    assert!(rendered.contains("Set the API key variable before starting."));
    assert!(rendered.contains("Save and exit"));
}

#[tokio::test]
async fn review_settings_return_to_save_and_keep_the_secondary_exit() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.step = SetupStep::Review;
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let mode = SetupMode::FirstRun;

    state.handle(key(KeyCode::Down), &settings, mode);
    state.handle(key(KeyCode::Enter), &settings, mode);
    assert_eq!(SetupStep::ReviewSettings, state.step);

    state.handle(key(KeyCode::Enter), &settings, mode);
    assert_eq!(SetupStep::Thinking, state.step);
    state.handle(key(KeyCode::Enter), &settings, mode);
    assert_eq!(SetupStep::ReviewSettings, state.step);
    state.handle(key(KeyCode::Esc), &settings, mode);
    assert_eq!(SetupStep::Review, state.step);
    assert_eq!(0, state.review_selection);

    state.handle(key(KeyCode::Down), &settings, mode);
    state.handle(key(KeyCode::Enter), &settings, mode);
    state.handle(key(KeyCode::Up), &settings, mode);
    state.handle(key(KeyCode::Enter), &settings, mode);
    assert_eq!(Some(Finish::SaveAndExit), state.finish);
}

#[tokio::test]
async fn discovery_failure_preserves_the_form_and_search_preserves_selection() {
    use kuku::adapter::DiscoveredModel;

    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path())).await.unwrap();
    let mut state = SetupState::new(&settings);
    let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
    state.step = SetupStep::ModelSource;
    state
        .address
        .set_text("https://fixture.example/gateway/infer".into());
    state.full_url = true;
    state.models_url = "https://fixture.example/catalog/models".into();
    state.credential_source = CredentialSource::StoredKey;
    state.stored_key.set_text("fixture-key".into());
    state.handle(key(KeyCode::Enter), &settings, SetupMode::FirstRun);
    assert!(state.discovery.rows().is_empty());
    assert_eq!("fixture-key", state.stored_key.text());
    assert_eq!(
        "https://fixture.example/gateway/infer",
        state.address.text()
    );

    state.models.found = ["alpha", "beta"]
        .into_iter()
        .map(|id| DiscoveredModel {
            id: id.into(),
            name: None,
            capabilities: Default::default(),
        })
        .collect();
    state.step = SetupStep::Discover;
    for query in ["alpha", "beta"] {
        state.models.query.set_text(query.into());
        state.handle(key(KeyCode::Char(' ')), &settings, SetupMode::FirstRun);
    }
    state.handle(key(KeyCode::Enter), &settings, SetupMode::FirstRun);
    assert_eq!(SetupStep::DefaultModel, state.step);
    state.handle(key(KeyCode::Down), &settings, SetupMode::FirstRun);
    state.handle(key(KeyCode::Enter), &settings, SetupMode::FirstRun);
    assert_eq!(Some("beta"), state.primary_model().as_deref());
    assert_eq!(vec!["alpha", "beta"], state.model_ids().unwrap());
    let (config, _) = super::config::save(&settings, &state).unwrap();
    assert_eq!("beta", config.default_model.model);
    assert_eq!(2, config.models.len());
}
