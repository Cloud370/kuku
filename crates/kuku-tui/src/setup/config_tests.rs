use std::fs;
use std::io::{self, Write};
use std::sync::{Arc, Barrier};

use kuku::config::{ApiKey, ModelRef, ProviderProxy, load_config};
use kuku::util::private_directory;
use kuku_client::ConnectionOptions;
use toml_edit::{DocumentMut, value};

use super::{Settings, save, save_with_hook, save_with_lookup, stage_key_with_sync};
use crate::setup::state::SetupState;
use crate::setup::{CredentialSource, should_offer_setup};

const INLINE_CONFIG: &str = r#"
default_model = { connection = "anthropic", model = "primary-model" }
unrelated_root = "keep"
model = { anthropic = { fallback = { max_output_tokens = 8192, think = "high" }, primary-model = { max_output_tokens = 8192, reasoning_effort = "low", service_tier = "flex" }, secondary = { max_output_tokens = 8192, think = "off" } } }
provider = { anthropic = { format = "anthropic", base_url = "https://api.anthropic.com", api_key = "$MY_MESSAGES_KEY" }, openai = { format = "openai-responses", base_url = "https://existing-openai.invalid/v1", api_key = "$MY_RESPONSES_KEY" } }
"#;

const STANDARD_CONFIG: &str = r#"
default_model = { connection = "anthropic", model = "primary-model" }

[provider.anthropic]
format = "anthropic"
base_url = "https://api.anthropic.com"
api_key = "$MY_MESSAGES_KEY"

[provider.openai]
format = "openai-responses"
base_url = "https://api.openai.com/v1"
api_key = "$MY_RESPONSES_KEY"
profile = "openai"

[model.anthropic.primary-model]
max_output_tokens = 8192

[model.anthropic.fallback]
max_output_tokens = 8192
think = "high"

[model.anthropic.secondary]
max_output_tokens = 8192
think = "off"
"#;

fn options(root: &std::path::Path, config: Option<std::path::PathBuf>) -> ConnectionOptions {
    let workspace = root.join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    ConnectionOptions {
        workspace: Some(workspace),
        data_dir: Some(root.join("service-data")),
        config,
        ..ConnectionOptions::default()
    }
}

fn select_environment(state: &mut SetupState) {
    state.credential_source = CredentialSource::Environment;
}

#[tokio::test]
async fn changing_a_connection_preserves_request_scoped_limits_on_other_models() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("existing.toml");
    let mut document: DocumentMut = STANDARD_CONFIG.parse().unwrap();
    document["model"]["anthropic"]["fallback"]
        .as_table_mut()
        .unwrap()
        .remove("max_output_tokens");
    fs::write(&config, document.to_string()).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    state.proxy = ProviderProxy::Direct;

    save(&settings, &state).unwrap();

    let saved = load_config(&config).unwrap().resolve().unwrap();
    assert_eq!(
        ProviderProxy::Direct,
        saved.providers["anthropic"].options.proxy
    );
    assert_eq!(
        Some(8192),
        saved.models[&saved.default_model].max_output_tokens
    );
    let fallback = ModelRef::new("anthropic", "fallback");
    assert_eq!(None, saved.models[&fallback].max_output_tokens);
}

#[tokio::test]
async fn changing_a_connection_rejects_invalid_settings_on_other_models() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("existing.toml");
    let mut document: DocumentMut = STANDARD_CONFIG.parse().unwrap();
    document["model"]["anthropic"]["fallback"]["service_tier"] = value("invalid-tier");
    let original = document.to_string();
    fs::write(&config, &original).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    state.proxy = ProviderProxy::Direct;

    let error = save(&settings, &state).unwrap_err().to_string();
    assert!(error.contains("model.anthropic.fallback"), "{error}");
    assert!(error.contains("invalid-tier"), "{error}");
    assert_eq!(original, fs::read_to_string(config).unwrap());
}

#[tokio::test]
async fn missing_default_file_credential_reopens_with_current_route_and_preserves_config() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let missing_key = directory.path().join("missing.credential");
    let mut document: DocumentMut = INLINE_CONFIG.parse().unwrap();
    document["provider"]["anthropic"]["api_key"] = value(format!("file:{}", missing_key.display()));
    let original = document.to_string();
    fs::write(&config, &original).unwrap();

    let settings = Settings::load_for_first_run(options(directory.path(), Some(config.clone())))
        .await
        .unwrap()
        .unwrap();
    let state = SetupState::new(&settings);

    assert_eq!(
        Some(&ModelRef::new("anthropic", "primary-model")),
        settings.default_model()
    );
    assert!(!settings.default_route_credential_available());
    assert!(should_offer_setup(
        Ok(false),
        settings.existing,
        settings.default_route_credential_available()
    ));
    assert!(matches!(
        state.choice(),
        crate::setup::ConnectionChoice::Existing(name) if name == "anthropic"
    ));
    assert_eq!("primary-model", state.model.text());
    assert_eq!(original, fs::read_to_string(config).unwrap());
}

async fn assert_first_run_uses_managed_data_dir(caller_home_name: Option<&str>) {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let missing_key = directory.path().join("missing.credential");
    let caller_home = caller_home_name.map(|name| directory.path().join(name));
    let mut document: DocumentMut = INLINE_CONFIG.parse().unwrap();
    document["provider"]["anthropic"]["api_key"] = value(format!("file:{}", missing_key.display()));
    let original = format!("{document}\n[discovery]\nextra_user_paths = [\"$KUKU_HOME\"]\n");
    fs::write(&config, original).unwrap();
    let environment = |name: &str| match name {
        "KUKU_HOME" => match &caller_home {
            Some(path) => Ok(path.to_string_lossy().into_owned()),
            None => Err(std::env::VarError::NotPresent),
        },
        _ => std::env::var(name),
    };

    let settings = Settings::load_for_first_run_with_lookup(
        options(directory.path(), Some(config.clone())),
        &environment,
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(
        vec![settings.data_dir.clone()],
        settings.raw.discovery.as_ref().unwrap().extra_user_paths
    );
    if let Some(caller_home) = &caller_home {
        assert_ne!(
            vec![caller_home.clone()],
            settings.raw.discovery.as_ref().unwrap().extra_user_paths
        );
    }
    assert!(!settings.default_route_credential_available());
    let mut state = SetupState::new(&settings);
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());
    save_with_lookup(&settings, &state, &environment, || {}).unwrap();
    assert!(
        fs::read_to_string(config)
            .unwrap()
            .contains("extra_user_paths = [\"$KUKU_HOME\"]")
    );
}

#[tokio::test]
async fn first_run_uses_managed_data_dir_for_kuku_home_references() {
    assert_first_run_uses_managed_data_dir(None).await;
}

#[tokio::test]
async fn first_run_overrides_set_caller_kuku_home_with_managed_data_dir() {
    assert_first_run_uses_managed_data_dir(Some("caller-home")).await;
}

#[tokio::test]
async fn default_route_credential_check_ignores_unrelated_provider_and_empty_values() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    fs::write(&config, INLINE_CONFIG).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config)))
        .await
        .unwrap();
    let mut resolved = Vec::new();

    assert!(
        !settings.default_route_credential_available_with(|key| match key {
            ApiKey::Env(name) => {
                resolved.push(name.clone());
                None
            }
            _ => unreachable!(),
        })
    );
    assert_eq!(vec!["MY_MESSAGES_KEY"], resolved);
    assert!(!settings.default_route_credential_available_with(|_| Some(String::new())));
    assert!(!settings.default_route_credential_available_with(|_| Some("  ".into())));
    assert!(should_offer_setup(
        Ok(false),
        true,
        settings.default_route_credential_available_with(|_| Some(String::new()))
    ));
    assert!(settings.default_route_credential_available_with(|_| {
        Some("fixture-only-not-a-real-key".into())
    }));
    assert!(should_offer_setup(Ok(false), true, false));
}

#[tokio::test]
async fn valid_plaintext_default_route_skips_repair_even_when_other_provider_key_is_missing() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let mut document: DocumentMut = INLINE_CONFIG.parse().unwrap();
    document["provider"]["anthropic"]["api_key"] = value("fixture-only-not-a-real-key");
    fs::write(&config, document.to_string()).unwrap();

    assert!(
        Settings::load_for_first_run(options(directory.path(), Some(config)))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn adding_a_model_keeps_a_chosen_inline_credential() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let mut document: DocumentMut = STANDARD_CONFIG.parse().unwrap();
    let key = "fixture-only-not-a-real-key";
    document["provider"]["anthropic"]["api_key"] = value(key);
    fs::write(&config, document.to_string()).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::for_intent(&settings, crate::setup::SetupIntent::Add);
    state.model.set_text("new-model".into());

    save(&settings, &state).unwrap();
    let parsed = load_config(&config).unwrap();
    assert_eq!(parsed.provider["anthropic"].api_key, key);
    assert_eq!(
        parsed.default_model,
        Some(ModelRef::new("anthropic", "primary-model"))
    );
    assert!(parsed.model["anthropic"].contains_key("new-model"));
    assert!(!settings.credentials_dir.exists());
}

#[tokio::test]
async fn valid_private_file_default_route_skips_first_run_repair() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let options = options(directory.path(), Some(config.clone()));
    let settings = Settings::load(options.clone()).await.unwrap();
    let mut staged =
        stage_key_with_sync(&settings, "fixture-only-not-a-real-key", |_, _| Ok(())).unwrap();
    let key_path = staged.path().to_owned();
    staged.keep = true;

    let mut document: DocumentMut = STANDARD_CONFIG.parse().unwrap();
    document["provider"]["anthropic"]["api_key"] = value(format!("file:{}", key_path.display()));
    fs::write(&config, document.to_string()).unwrap();

    assert!(
        Settings::load_for_first_run(options)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn credential_repair_keeps_unrelated_config_and_never_writes_key_text() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let missing_key = directory.path().join("missing.credential");
    let mut document: DocumentMut = INLINE_CONFIG.parse().unwrap();
    document["provider"]["anthropic"]["api_key"] = value(format!("file:{}", missing_key.display()));
    fs::write(&config, document.to_string()).unwrap();

    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    let key = "fixture-only-not-a-real-key";
    state.credential_source = CredentialSource::StoredKey;
    state.stored_key.set_text(key.into());
    save(&settings, &state).unwrap();

    let output = fs::read_to_string(&config).unwrap();
    assert!(!output.contains(key));
    assert!(output.contains("unrelated_root = \"keep\""));
    assert!(output.contains("api_key = \"$MY_RESPONSES_KEY\""));
    assert!(output.contains("service_tier = \"flex\""));
    let parsed = load_config(&config).unwrap();
    let api_key = &parsed.provider["anthropic"].api_key;
    let path = std::path::Path::new(api_key.strip_prefix("file:").unwrap());
    assert!(path.starts_with(&settings.credentials_dir));
    assert!(kuku::util::is_valid_private_key(path));
}

#[tokio::test]
async fn invalid_existing_config_is_not_replaced_by_first_run_setup() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("invalid.toml");
    let original = b"[model\ninvalid";
    fs::write(&config, original).unwrap();

    assert!(
        Settings::load_for_first_run(options(directory.path(), Some(config.clone())))
            .await
            .is_err()
    );
    assert_eq!(original, fs::read(config).unwrap().as_slice());
}

#[test]
fn credential_source_defaults_require_an_explicit_reference() {
    let environment = ApiKey::Env("MY_GATEWAY_KEY".into());
    let file = ApiKey::File(std::path::PathBuf::from("fixture.credential"));
    let plaintext = ApiKey::Plaintext("fixture-only-not-a-real-key".into());
    for can_store in [false, true] {
        assert_eq!(
            CredentialSource::Environment,
            super::preferred_source(Some(&environment), can_store)
        );
        assert_eq!(
            CredentialSource::StoredKey,
            super::preferred_source(Some(&plaintext), can_store)
        );
        assert_eq!(
            CredentialSource::StoredKey,
            super::preferred_source(Some(&file), can_store)
        );
    }
    assert_eq!(
        CredentialSource::StoredKey,
        super::preferred_source(None, true)
    );
    assert_eq!(
        CredentialSource::Environment,
        super::preferred_source(None, false)
    );
}

#[tokio::test]
async fn existing_settings_preserve_comments_models_and_connection_options() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let contents = STANDARD_CONFIG.replace(
        "[provider.anthropic]",
        "[provider.anthropic]\n# preserved provider comment",
    );
    let mut document: DocumentMut = contents.parse().unwrap();
    document["provider"]["anthropic"]["base_url"] = value("https://custom.invalid/v1");
    document["provider"]["anthropic"]["profile"] = value("anthropic");
    fs::write(&config, document.to_string()).unwrap();

    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    assert!(
        matches!(state.choice(), crate::setup::ConnectionChoice::Existing(name) if name == "anthropic")
    );
    state.model.set_text("updated-model".into());
    save(&settings, &state).unwrap();

    let output = fs::read_to_string(config).unwrap();
    assert!(output.contains("# preserved provider comment"));
    assert!(output.contains("base_url = \"https://custom.invalid/v1\""));
    assert!(output.contains("profile = \"anthropic\""));
    let parsed = load_config(&settings.config_path).unwrap();
    assert_eq!(
        Some(ModelRef::new("anthropic", "updated-model")),
        parsed.default_model
    );
    for name in ["primary-model", "fallback", "secondary", "updated-model"] {
        assert!(parsed.model["anthropic"].contains_key(name));
    }
    assert!(parsed.provider.contains_key("openai"));
}

#[tokio::test]
async fn saving_uses_sdk_environment_expansion_and_preserves_references() {
    const MODEL: &str = "MY_CONFIG_MODEL";
    const FORMAT: &str = "MY_CONFIG_FORMAT";
    const CONNECTION: &str = "MY_CONFIG_CONNECTION";
    const URL: &str = "MY_CONFIG_URL";
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let contents = format!(
        r#"
default_model = {{ connection = "${CONNECTION}", model = "${MODEL}" }}
[provider.anthropic]
format = "${FORMAT}"
base_url = "${URL}"
api_key = "$MY_CONFIG_KEY"
[model.anthropic."${MODEL}"]
max_output_tokens = 8192
think = "$THINK" # managed externally
service_tier = "$TIER" # keep this tier
"#
    );
    let environment = |name: &str| match name {
        MODEL => Ok("fixture-env-model".into()),
        "THINK" => Ok("provider-default".into()),
        "TIER" => Ok("auto".into()),
        FORMAT => Ok("anthropic".into()),
        CONNECTION => Ok("anthropic".into()),
        URL => Ok("https://fixture-url.invalid/v1".into()),
        _ => Err(std::env::VarError::NotPresent),
    };
    fs::write(&config, contents).unwrap();
    let settings = Settings::load_with_lookup(
        options(directory.path(), Some(config.clone())),
        &environment,
    )
    .await
    .unwrap();
    let state = SetupState::new(&settings);
    let (saved, _) = save_with_lookup(&settings, &state, &environment, || {}).unwrap();

    let output = fs::read_to_string(&config).unwrap();
    assert!(output.contains(&format!("connection = \"${CONNECTION}\"")));
    assert!(output.contains(&format!("model = \"${MODEL}\"")));
    assert!(output.contains(&format!("[model.anthropic.\"${MODEL}\"]")));
    assert!(output.contains(&format!("format = \"${FORMAT}\"")));
    assert!(output.contains(&format!("base_url = \"${URL}\"")));
    assert!(output.contains("api_key = \"$MY_CONFIG_KEY\""));
    assert!(output.contains(r#"think = "$THINK" # managed externally"#));
    assert!(output.contains(r#"service_tier = "$TIER" # keep this tier"#));
    assert!(!output.contains("reasoning_effort"));
    assert_eq!(
        saved.default_model,
        ModelRef::new("anthropic", "fixture-env-model")
    );
    assert_eq!(saved.models.len(), 1);
}

#[tokio::test]
async fn prefill_uses_configured_default_pair_and_preserves_options() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let mut document: DocumentMut = STANDARD_CONFIG.parse().unwrap();
    let pair = ModelRef::new("openai", "gateway/route-model");
    super::set_default_model(&mut document, &pair);
    let preferred = super::model_entry(&mut document, &pair).unwrap();
    preferred.insert("reasoning_effort", value("high"));
    preferred.insert("service_tier", value("priority"));
    fs::write(&config, document.to_string()).unwrap();

    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let state = SetupState::new(&settings);
    assert_eq!(Some(&pair), settings.default_model());
    assert!(
        matches!(state.choice(), crate::setup::ConnectionChoice::Existing(name) if name == "openai")
    );
    assert_eq!("gateway/route-model", state.model.text());
    save(&settings, &state).unwrap();

    let parsed = load_config(&config).unwrap();
    let preferred = &parsed.model["openai"]["gateway/route-model"];
    assert_eq!(Some("high"), preferred.reasoning_effort.as_deref());
    assert_eq!(Some("priority"), preferred.service_tier.as_deref());
}

#[tokio::test]
async fn settings_edit_inline_model_and_provider_tables() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("inline.toml");
    fs::write(&config, INLINE_CONFIG).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    state.environment.set_text("MIGRATED_API_KEY".into());
    save(&settings, &state).unwrap();

    let output = fs::read_to_string(&config).unwrap();
    assert!(output.contains("model = {"));
    assert!(output.contains("provider = {"));
    assert!(output.contains("unrelated_root = \"keep\""));
    let parsed = load_config(&config).unwrap();
    assert_eq!("$MIGRATED_API_KEY", parsed.provider["anthropic"].api_key);
    assert_eq!(
        "https://existing-openai.invalid/v1",
        parsed.provider["openai"].base_url
    );
    assert_eq!(
        Some("low"),
        parsed.model["anthropic"]["primary-model"]
            .reasoning_effort
            .as_deref()
    );
    assert_eq!(
        Some("flex"),
        parsed.model["anthropic"]["primary-model"]
            .service_tier
            .as_deref()
    );
}

fn assert_text_trial(
    state: &SetupState,
    settings: &Settings,
    id: &str,
    expected_effort: Option<&str>,
    expected_tier: Option<&str>,
) {
    use kuku::adapter::{ModelTrial, Probe};

    let plan = state.planned_trials(settings);
    let trial = plan.iter().find_map(|probe| match probe {
        Probe::Trial {
            model,
            check:
                ModelTrial::Text {
                    effort,
                    service_tier,
                },
            ..
        } if model == id => Some((effort.as_deref(), service_tier.as_deref())),
        _ => None,
    });
    assert_eq!(trial, Some((expected_effort, expected_tier)));
}

#[tokio::test]
async fn primary_model_edits_preserve_other_routes_and_distinguish_clearing_a_tier() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("models.toml");
    let model = "claude-sonnet-4-6";
    let fixture = STANDARD_CONFIG
        .replace(
            "[model.anthropic.primary-model]",
            "[model.anthropic.primary-model]\nreasoning_effort = \"low\"\nservice_tier = \"auto\"",
        )
        .replace("primary-model", model)
        .replace(
            "think = \"off\"",
            "think = \"off\"\nservice_tier = \"standard_only\" # retain",
        );
    fs::write(&config, fixture).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    state
        .models
        .selected
        .extend([model.into(), "secondary".into()]);
    let current = state.displayed_selection(&settings).unwrap();
    assert_eq!(current.reasoning.value(), Some("low"));
    assert_eq!(current.service_tier, Some("auto"));
    assert_text_trial(&state, &settings, model, Some("low"), Some("auto"));

    state.selected_service = Some((model.into(), Some("standard_only".into())));
    state.selected_reasoning = Some("medium".into());
    assert_text_trial(
        &state,
        &settings,
        model,
        Some("medium"),
        Some("standard_only"),
    );

    state.selected_reasoning = None;
    state.selected_service = Some((model.into(), None));
    state.models.default = Some("secondary".into());
    let current = state.displayed_selection(&settings).unwrap();
    assert_eq!(current.reasoning.value(), Some("off"));
    assert_eq!(current.service_tier, Some("standard_only"));
    assert_text_trial(&state, &settings, model, Some("low"), Some("auto"));

    state.models.default = Some(model.into());
    state.selected_reasoning = Some("provider-default".into());
    let current = state.displayed_selection(&settings).unwrap();
    assert_eq!(current.reasoning.value(), Some("provider-default"));
    assert_eq!(current.service_tier, None);
    assert_text_trial(&state, &settings, model, None, None);
    // The SDK maps the saved portable "off" to the provider's "none".
    assert_text_trial(
        &state,
        &settings,
        "secondary",
        Some("none"),
        Some("standard_only"),
    );
    let (saved, _) = save(&settings, &state).unwrap();
    let primary = saved.model(saved.default_model()).unwrap();
    assert_eq!(
        primary.reasoning_effort.as_deref(),
        Some("provider-default")
    );
    assert_eq!(primary.service_tier, None);
    assert!(
        fs::read_to_string(config)
            .unwrap()
            .contains(r#"service_tier = "standard_only" # retain"#)
    );
}

#[tokio::test]
async fn preset_save_adds_an_inline_provider_without_overwriting_existing() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("inline.toml");
    fs::write(&config, INLINE_CONFIG).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    let preset = crate::setup::ProviderPreset::OpenAi;
    state.selected = state
        .choices
        .iter()
        .position(|choice| *choice == crate::setup::ConnectionChoice::Preset(preset))
        .unwrap();
    state.model.set_text(preset.default_model().into());
    state.load_selection(&settings);
    select_environment(&mut state);
    state.environment.set_text("OPENAI_SETUP_KEY".into());
    let selection = state.displayed_selection(&settings).unwrap();
    assert_eq!(selection.reasoning.value(), Some("medium"));
    assert_text_trial(&state, &settings, preset.default_model(), None, None);
    let (saved, _) = save(&settings, &state).unwrap();
    assert_eq!(
        saved
            .model(saved.default_model())
            .unwrap()
            .reasoning_effort
            .as_deref(),
        selection.reasoning.value()
    );

    let output = fs::read_to_string(&config).unwrap();
    assert!(output.contains("provider = {"));
    assert!(output.contains("openai_setup = {"));
    let parsed = load_config(&config).unwrap();
    assert_eq!(
        "https://existing-openai.invalid/v1",
        parsed.provider["openai"].base_url
    );
    assert_eq!("$OPENAI_SETUP_KEY", parsed.provider["openai_setup"].api_key);
    assert_eq!(
        Some(ModelRef::new("openai_setup", preset.default_model())),
        parsed.default_model
    );
}

#[tokio::test]
async fn adding_an_existing_model_id_on_another_connection_keeps_both_pairs() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("inline.toml");
    let mut document: DocumentMut = INLINE_CONFIG.parse().unwrap();
    let id = "gateway/gpt-6.1-terra";
    let original = ModelRef::new("anthropic", id);
    super::model_entry(&mut document, &original)
        .unwrap()
        .insert("max_output_tokens", value(8192));
    fs::write(&config, document.to_string()).unwrap();

    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::for_intent(&settings, crate::setup::SetupIntent::Add);
    state.selected = state.choices.iter().position(|choice| {
        matches!(choice, crate::setup::ConnectionChoice::Existing(name) if name == "openai")
    }).unwrap();
    state.load_selection(&settings);
    state.model.set_text(id.into());
    let (resolved, _) = save(&settings, &state).unwrap();

    let added = ModelRef::new("openai", id);
    let parsed = load_config(&config).unwrap();
    assert!(parsed.model["anthropic"].contains_key(id));
    assert!(parsed.model["openai"].contains_key(id));
    assert!(resolved.models.contains_key(&original));
    assert!(resolved.models.contains_key(&added));
    assert_eq!(
        Some(ModelRef::new("anthropic", "primary-model")),
        parsed.default_model
    );
}

#[tokio::test]
async fn new_configuration_saves_only_the_selected_connection_and_model() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path(), None))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    state.environment.set_text("MY_GATEWAY_KEY".into());
    state.address.set_text("https://provider.invalid/v1".into());
    state.model.set_text("fixture/model-1.0".into());
    save(&settings, &state).unwrap();

    let parsed = load_config(&settings.config_path).unwrap();
    assert_eq!(
        Some(ModelRef::new("provider.invalid", "fixture/model-1.0")),
        parsed.default_model
    );
    assert_eq!(1, parsed.model.len());
    assert_eq!(1, parsed.model["provider.invalid"].len());
    assert!(parsed.model["provider.invalid"].contains_key("fixture/model-1.0"));
    assert_eq!(1, parsed.provider.len());
    assert_eq!(
        "https://provider.invalid/v1",
        parsed.provider["provider.invalid"].base_url
    );
    assert_eq!(
        "$MY_GATEWAY_KEY",
        parsed.provider["provider.invalid"].api_key
    );
}

#[tokio::test]
async fn saved_image_probe_allows_the_tui_to_submit_an_attachment() {
    use crate::app::{App, Modal};
    use crate::clipboard::{Pasted, decode_image};
    use crate::jobs::{Job, Update};
    use crate::menu::PickerKind;
    use kuku::config::{ImageInputSupport, MediaAdapterSupport, ProviderFormat};
    use kuku_client::{Action, AgentConfig, Timing};

    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path(), None))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    state.environment.set_text("MY_GATEWAY_KEY".into());
    state.address.set_text("https://provider.invalid/v1".into());
    state.model.set_text("vision-model".into());
    state.protocol = ProviderFormat::OpenAiResponses;
    let connection = state.connection(&settings).unwrap();
    let probe = kuku::test_support::completed_image_probe;
    assert!(
        probe(connection.clone(), "vision-model", false)
            .image_test_scope(&connection, "vision-model")
            .is_none()
    );
    state.trials = probe(connection.clone(), "vision-model", true);
    assert!(
        state
            .trials
            .image_test_scope(&connection, "other-model")
            .is_none()
    );
    let mut changed_route = connection;
    changed_route.base_url = "https://other.invalid/v1".into();
    assert!(
        state
            .trials
            .image_test_scope(&changed_route, "vision-model")
            .is_none()
    );
    save(&settings, &state).unwrap();

    let saved = load_config(&settings.config_path)
        .unwrap()
        .resolve()
        .unwrap();
    let model = kuku::adapter::inspect_model(&saved, &AgentConfig::default()).unwrap();
    assert_eq!(
        model.capabilities.image_input_support(true),
        ImageInputSupport::Supported
    );
    assert_eq!(
        model.capabilities.media_adapter,
        MediaAdapterSupport::ResponsesImageInput
    );

    let workspace = directory.path().join("workspace");
    let mut app = App::new(workspace.clone(), None);
    app.update(Update::Connected {
        endpoint: "http://127.0.0.1:6789".into(),
        workspace,
    });
    app.complete_test_permissions();
    let version = app
        .effects
        .iter()
        .find_map(|job| match job {
            Job::Model(_, version) => Some(*version),
            _ => None,
        })
        .unwrap();
    app.update(Update::DefaultModel(version, Ok(model)));
    app.effects.clear();
    app.paste_transfer(String::new());
    let Some(Job::PasteClipboard(target, ticket, _)) = app.effects.pop() else {
        panic!("clipboard request missing");
    };
    let mut png = io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(1, 1)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    app.update(Update::ClipboardPasted(
        target,
        ticket,
        Ok(Pasted::Image(decode_image(png.into_inner()).unwrap())),
    ));
    app.send(Timing::Steer);
    let Some(Modal::Picker(picker)) = app.modal.as_ref() else {
        panic!("verified Responses attachment did not reach the image picker");
    };
    assert_eq!(picker.kind, PickerKind::Images);
    let choice = picker.selected_choice().unwrap();
    let ticket = picker.ticket.id;
    app.choose(PickerKind::Images, choice, ticket);
    let Some(Job::EncodeImages(target, preparation)) = app.effects.pop() else {
        panic!("image encoding missing");
    };
    let ticket = preparation.ticket;
    app.update(Update::ImagesEncoded(target, ticket, preparation.encode()));
    assert!(app.effects.iter().any(|job| {
        matches!(job, Job::Save(command) if matches!(&command.action, Action::Send { images, .. } if images.len() == 1))
    }));
}

#[tokio::test]
async fn all_provider_presets_generate_parseable_configs() {
    for preset in crate::setup::ProviderPreset::ALL {
        let directory = tempfile::tempdir().unwrap();
        let settings = Settings::load(options(directory.path(), None))
            .await
            .unwrap();
        let mut state = SetupState::new(&settings);
        select_environment(&mut state);
        state.selected = state
            .choices
            .iter()
            .position(|choice| *choice == crate::setup::ConnectionChoice::Preset(preset))
            .unwrap();
        state.load_selection(&settings);
        select_environment(&mut state);
        state.model.set_text(preset.default_model().into());
        assert!(state.environment.text().is_empty());
        state.environment.set_text("MY_PRESET_KEY".into());
        save(&settings, &state).unwrap();

        let parsed = load_config(&settings.config_path).unwrap();
        assert_eq!(
            Some(ModelRef::new(preset.connection(), preset.default_model())),
            parsed.default_model
        );
        assert!(parsed.model[preset.connection()].contains_key(preset.default_model()));
        assert_eq!(
            "$MY_PRESET_KEY",
            parsed.provider[preset.connection()].api_key
        );
    }
}

#[tokio::test]
async fn provider_preset_does_not_read_an_old_credential_variable() {
    if !kuku::test_support::isolate_test(
        module_path!(),
        "provider_preset_does_not_read_an_old_credential_variable",
        |command| {
            command.env("OPENAI_API_KEY", "fixture-old-key");
        },
    ) {
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path(), None))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    let preset = crate::setup::ConnectionChoice::Preset(crate::setup::ProviderPreset::OpenAi);
    state.selected = state
        .choices
        .iter()
        .position(|choice| *choice == preset)
        .unwrap();
    state.load_selection(&settings);

    assert_eq!(CredentialSource::StoredKey, state.credential_source);
    assert!(state.environment.text().is_empty());
    assert!(!state.credential_ready());
    assert!(save(&settings, &state).is_err());
    assert!(!settings.config_path.exists());
}

#[tokio::test]
async fn invalid_model_and_environment_name_do_not_write_config() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path(), None))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);

    state.model.set_text("$MODEL".into());
    assert!(save(&settings, &state).is_err());
    state.model.set_text("valid-model".into());
    select_environment(&mut state);
    state.environment.set_text("NOT A NAME".into());
    assert!(save(&settings, &state).is_err());
    assert!(!settings.config_path.exists());
}

#[test]
fn stored_key_input_rejects_control_characters_without_echoing_them() {
    let error = super::super::state::valid_stored_key("fixture-key\twith-control").unwrap_err();
    assert!(!error.contains("fixture-key"));
}

fn private_key(directory: &std::path::Path, contents: &[u8]) -> std::path::PathBuf {
    fs::create_dir_all(directory.parent().unwrap()).unwrap();
    private_directory(directory).unwrap();
    let mut file = tempfile::NamedTempFile::new_in(directory).unwrap();
    file.write_all(contents).unwrap();
    file.as_file().sync_all().unwrap();
    #[cfg(windows)]
    kuku::util::set_config_temp_security(None, file.path(), file.as_file()).unwrap();
    file.keep().unwrap().1
}

fn config_with_file_key(config: &std::path::Path, path: &std::path::Path) {
    let mut document: DocumentMut = STANDARD_CONFIG.parse().unwrap();
    document["provider"]["anthropic"]["api_key"] = value(format!("file:{}", path.display()));
    fs::write(config, document.to_string()).unwrap();
}

#[tokio::test]
async fn existing_private_file_credentials_keep_their_paths() {
    for in_workspace in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let connection_options = options(directory.path(), None);
        let source_dir = if in_workspace {
            connection_options
                .workspace
                .as_ref()
                .unwrap()
                .join("old-credentials")
        } else {
            directory.path().join("other-data/credentials")
        };
        let source = private_key(&source_dir, b"fixture-only-not-a-real-key");
        let config = directory.path().join("existing.toml");
        config_with_file_key(&config, &source);
        let settings = Settings::load(options(directory.path(), Some(config.clone())))
            .await
            .unwrap();
        let state = SetupState::new(&settings);
        assert!(state.credential_ready());
        assert!(
            state
                .saved_key_hint(&settings)
                .unwrap()
                .contains("keep your saved key")
        );

        save(&settings, &state).unwrap();

        let parsed = load_config(&config).unwrap();
        let Some(migrated) = parsed.provider["anthropic"].api_key.strip_prefix("file:") else {
            panic!("stored key source was not preserved");
        };
        let migrated = std::path::Path::new(migrated);
        assert_eq!(migrated, source.as_path());
        assert!(!settings.credentials_dir.exists());
        assert!(source.exists());
        assert!(
            !fs::read_to_string(config)
                .unwrap()
                .contains("fixture-only-not-a-real-key")
        );
    }
}

#[tokio::test]
async fn safe_existing_file_reference_is_kept_without_creating_another_key() {
    let directory = tempfile::tempdir().unwrap();
    let connection_options = options(directory.path(), None);
    let credentials = connection_options
        .data_dir
        .as_ref()
        .unwrap()
        .join("credentials");
    let source = private_key(&credentials, b"fixture-only-not-a-real-key");
    let config = directory.path().join("existing.toml");
    config_with_file_key(&config, &source);
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let state = SetupState::new(&settings);

    save(&settings, &state).unwrap();

    let parsed = load_config(&config).unwrap();
    assert!(parsed.provider["anthropic"].api_key == format!("file:{}", source.display()));
    assert_eq!(1, fs::read_dir(credentials).unwrap().count());
}

#[tokio::test]
async fn route_changes_choose_new_defaults_but_credential_edits_preserve_settings() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("existing.toml");
    let mut document: DocumentMut = STANDARD_CONFIG.parse().unwrap();
    document["model"]["anthropic"]["primary-model"]["reasoning_effort"] = value("low");
    document["model"]["anthropic"]["primary-model"]["service_tier"] = value("flex");
    fs::write(&config, document.to_string()).unwrap();

    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    state.environment.set_text("NEW_API_KEY".into());
    save(&settings, &state).unwrap();
    let after_credentials: DocumentMut = fs::read_to_string(&config).unwrap().parse().unwrap();
    assert!(
        after_credentials["model"]["anthropic"]["primary-model"]
            .get("reasoning_effort")
            .is_some()
    );
    assert!(
        after_credentials["model"]["anthropic"]["primary-model"]
            .get("service_tier")
            .is_some()
    );

    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    select_environment(&mut state);
    state.model.set_text("changed-route-model".into());
    save(&settings, &state).unwrap();
    let after_route: DocumentMut = fs::read_to_string(config).unwrap().parse().unwrap();
    assert_eq!(
        after_route["model"]["anthropic"]["primary-model"].to_string(),
        after_credentials["model"]["anthropic"]["primary-model"].to_string()
    );
    assert_eq!(
        after_route["model"]["anthropic"]["changed-route-model"]["reasoning_effort"].as_str(),
        Some("none")
    );
    assert!(
        after_route["model"]["anthropic"]["changed-route-model"]
            .get("service_tier")
            .is_none()
    );
}

#[tokio::test]
async fn credential_repair_preserves_unchanged_model_environment_references() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let missing_key = directory.path().join("missing.credential");
    let fixture = INLINE_CONFIG
        .replacen(
            "connection = \"anthropic\"",
            "connection = \"$ROUTE_PROVIDER\"",
            1,
        )
        .replacen("model = \"primary-model\"", "model = \"$ROUTE_MODEL\"", 1)
        .replace("primary-model = {", "\"$ROUTE_MODEL\" = {");
    let mut document: DocumentMut = fixture.parse().unwrap();
    document["provider"]["anthropic"]["api_key"] = value(format!("file:{}", missing_key.display()));
    fs::write(&config, document.to_string()).unwrap();
    let environment = |name: &str| match name {
        "ROUTE_PROVIDER" => Ok("anthropic".into()),
        "ROUTE_MODEL" => Ok("model-from-environment".into()),
        _ => Err(std::env::VarError::NotPresent),
    };
    let settings = Settings::load_for_first_run_with_lookup(
        options(directory.path(), Some(config.clone())),
        &environment,
    )
    .await
    .unwrap()
    .unwrap();
    let mut state = SetupState::new(&settings);
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());

    save_with_lookup(&settings, &state, &environment, || {}).unwrap();
    let credential_only: DocumentMut = fs::read_to_string(&config).unwrap().parse().unwrap();
    assert_eq!(
        Some("$ROUTE_PROVIDER"),
        credential_only["default_model"]["connection"].as_str()
    );
    assert_eq!(
        Some("$ROUTE_MODEL"),
        credential_only["default_model"]["model"].as_str()
    );
    let fields = &credential_only["model"]["anthropic"]["$ROUTE_MODEL"];
    assert_eq!(Some("low"), fields["reasoning_effort"].as_str());
    assert_eq!(Some("flex"), fields["service_tier"].as_str());

    let settings = Settings::load_with_lookup(
        options(directory.path(), Some(config.clone())),
        &environment,
    )
    .await
    .unwrap();
    let mut state = SetupState::new(&settings);
    state.model.set_text("intentional-new-model".into());
    save_with_lookup(&settings, &state, &environment, || {}).unwrap();
    let edited: DocumentMut = fs::read_to_string(config).unwrap().parse().unwrap();
    assert_eq!(
        Some("anthropic"),
        edited["default_model"]["connection"].as_str()
    );
    assert_eq!(
        Some("intentional-new-model"),
        edited["default_model"]["model"].as_str()
    );
    assert_eq!(
        edited["model"]["anthropic"]["$ROUTE_MODEL"].to_string(),
        fields.to_string()
    );
    assert!(
        edited["model"]["anthropic"]["intentional-new-model"]
            .get("service_tier")
            .is_none()
    );
}

#[tokio::test]
async fn intentional_route_change_pins_selected_route_across_environment_divergence() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    let missing_key = directory.path().join("missing.credential");
    let mut document: DocumentMut = INLINE_CONFIG.parse().unwrap();
    document["default_model"]["connection"] = value("$ROUTE_PROVIDER");
    document["default_model"]["model"] = value("$ROUTE_MODEL");
    document["provider"]["anthropic"]["api_key"] = value(format!("file:{}", missing_key.display()));
    let original = format!("{document}\n[discovery]\nextra_user_paths = [\"$KUKU_HOME\"]\n");
    fs::write(&config, original).unwrap();
    let caller_environment = |name: &str| match name {
        "ROUTE_PROVIDER" => Ok("anthropic".into()),
        "ROUTE_MODEL" => Ok("caller-model".into()),
        _ => Err(std::env::VarError::NotPresent),
    };
    let service_environment = |name: &str| match name {
        "ROUTE_PROVIDER" => Ok("openai".into()),
        "ROUTE_MODEL" => Ok("service-model".into()),
        _ => Err(std::env::VarError::NotPresent),
    };
    let settings = Settings::load_for_first_run_with_lookup(
        options(directory.path(), Some(config.clone())),
        &caller_environment,
    )
    .await
    .unwrap()
    .unwrap();
    let mut state = SetupState::new(&settings);
    state.model.set_text("selected-model".into());
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());

    save_with_lookup(&settings, &state, &caller_environment, || {}).unwrap();

    let written: DocumentMut = fs::read_to_string(&config).unwrap().parse().unwrap();
    assert_eq!(
        "anthropic",
        written["default_model"]["connection"].as_str().unwrap()
    );
    assert_eq!(
        "selected-model",
        written["default_model"]["model"].as_str().unwrap()
    );

    let service_settings = Settings::load_with_lookup(
        options(directory.path(), Some(config)),
        &service_environment,
    )
    .await
    .unwrap();
    assert_eq!(
        Some(&ModelRef::new("anthropic", "selected-model")),
        service_settings.default_model()
    );
}

#[tokio::test]
async fn stored_keys_are_referenced_by_path_not_written_to_config() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    fs::write(&config, STANDARD_CONFIG).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());
    save(&settings, &state).unwrap();

    let output = fs::read_to_string(config).unwrap();
    assert!(!output.contains("fixture-only-not-a-real-key"));
    let parsed = load_config(&settings.config_path)
        .unwrap()
        .resolve()
        .unwrap();
    let ApiKey::File(path) = &parsed.providers["anthropic"].api_key else {
        panic!("expected an explicit file credential source");
    };
    assert!(path.starts_with(&settings.credentials_dir));
    assert_eq!(
        "fixture-only-not-a-real-key",
        fs::read_to_string(path).unwrap()
    );
}

#[tokio::test]
async fn concurrent_config_edit_removes_only_the_newly_staged_key() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    fs::write(&config, STANDARD_CONFIG).unwrap();
    let settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut state = SetupState::new(&settings);
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());

    let error = save_with_hook(&settings, &state, || {
        fs::write(&config, "external concurrent edit").unwrap();
    })
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("configuration changed since it was read")
    );
    assert_eq!(
        "external concurrent edit",
        fs::read_to_string(config).unwrap()
    );
    assert_eq!(0, fs::read_dir(&settings.credentials_dir).unwrap().count());
}

#[tokio::test]
async fn simultaneous_settings_saves_allow_only_one_writer() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("custom.toml");
    fs::write(&config, STANDARD_CONFIG).unwrap();
    let first_settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let second_settings = Settings::load(options(directory.path(), Some(config.clone())))
        .await
        .unwrap();
    let mut first_state = SetupState::new(&first_settings);
    select_environment(&mut first_state);
    first_state.model.set_text("writer-one-model".into());
    let mut second_state = SetupState::new(&second_settings);
    select_environment(&mut second_state);
    second_state.model.set_text("writer-two-model".into());
    let barrier = Arc::new(Barrier::new(2));

    let first_barrier = Arc::clone(&barrier);
    let first = std::thread::spawn(move || {
        first_barrier.wait();
        save(&first_settings, &first_state)
    });
    let second_barrier = Arc::clone(&barrier);
    let second = std::thread::spawn(move || {
        second_barrier.wait();
        save(&second_settings, &second_state)
    });
    let first = first.join().unwrap();
    let second = second.join().unwrap();

    assert!(first.is_ok() != second.is_ok());
    let saved = load_config(&config).unwrap();
    assert!(matches!(
        saved.default_model.unwrap().model.as_str(),
        "writer-one-model" | "writer-two-model"
    ));
}

#[tokio::test]
async fn staged_key_is_removed_when_publication_sync_fails() {
    let directory = tempfile::tempdir().unwrap();
    let settings = Settings::load(options(directory.path(), None))
        .await
        .unwrap();

    let error = stage_key_with_sync(
        &settings,
        "fixture-only-not-a-real-key",
        |path, directory_created| {
            assert_eq!(path.parent(), Some(settings.credentials_dir.as_path()));
            assert!(path.is_file());
            assert!(
                kuku::util::is_valid_private_key(path),
                "staged credentials must be private before publication sync"
            );
            assert!(directory_created);
            Err(io::Error::other("fixture sync failure"))
        },
    )
    .err()
    .unwrap();

    assert!(
        error
            .to_string()
            .contains("cannot sync private credential storage")
    );
    assert!(!error.to_string().contains("fixture-only-not-a-real-key"));
    assert_eq!(0, fs::read_dir(&settings.credentials_dir).unwrap().count());
}

#[tokio::test]
async fn stored_keys_are_private_when_data_directory_is_inside_workspace() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let options = ConnectionOptions {
        workspace: Some(workspace.clone()),
        data_dir: Some(workspace.join("data")),
        ..ConnectionOptions::default()
    };
    let settings = Settings::load(options).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.address.set_text("https://provider.invalid/v1".into());
    state.model.set_text("fixture-model".into());
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());

    assert!(settings.can_store_key());
    let (config, _) = save(&settings, &state).unwrap();
    let provider = &config.providers[&config.default_model.connection];
    let ApiKey::File(path) = &provider.api_key else {
        panic!("expected a private credential reference");
    };
    assert_eq!(path.parent(), Some(settings.credentials_dir.as_path()));
    assert!(kuku::util::is_valid_private_key(path));
    assert_eq!(
        "fixture-only-not-a-real-key",
        fs::read_to_string(path).unwrap()
    );
    assert!(
        !fs::read_to_string(&settings.config_path)
            .unwrap()
            .contains("fixture-only-not-a-real-key")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn credentials_directory_symlink_is_rejected_without_following_it() {
    use std::os::unix::fs::symlink;

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    let data_dir = directory.path().join("data");
    let outside = directory.path().join("outside");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&data_dir).unwrap();
    fs::create_dir(&outside).unwrap();
    symlink(&outside, data_dir.join("credentials")).unwrap();
    let options = ConnectionOptions {
        workspace: Some(workspace),
        data_dir: Some(data_dir),
        ..ConnectionOptions::default()
    };
    let settings = Settings::load(options).await.unwrap();
    let mut state = SetupState::new(&settings);
    state.credential_source = CredentialSource::StoredKey;
    state
        .stored_key
        .set_text("fixture-only-not-a-real-key".into());

    assert!(save(&settings, &state).is_err());
    assert_eq!(0, fs::read_dir(outside).unwrap().count());
}

#[tokio::test]
async fn removing_a_provider_preserves_shared_keys_and_rejects_stale_or_default_targets() {
    let directory = tempfile::tempdir().unwrap();
    let original_path = directory.path().join("settings.toml");
    let key = private_key(&directory.path().join("keys"), b"fixture-only");
    let mut document: DocumentMut = INLINE_CONFIG.parse().unwrap();
    for name in ["anthropic", "openai"] {
        document["provider"][name]["api_key"] = value(format!("file:{}", key.display()));
    }
    document["model"]["openai"] = document["model"]["anthropic"].clone();
    let before = format!("# Keep this comment\n{document}");
    fs::write(&original_path, &before).unwrap();
    let settings = Settings::load(options(directory.path(), Some(original_path.clone())))
        .await
        .unwrap();
    assert!(settings.remove_provider("anthropic").is_err());
    assert!(settings.remove_provider("missing").is_err());
    assert_eq!(fs::read_to_string(&original_path).unwrap(), before);

    let changed = format!("{before}\n# Another editor\n");
    fs::write(&original_path, &changed).unwrap();
    assert!(settings.remove_provider("openai").is_err());
    assert_eq!(fs::read_to_string(&original_path).unwrap(), changed);

    let latest = settings.reload().unwrap();
    latest.remove_provider("openai").unwrap();
    let saved = latest.reload().unwrap();
    assert!(!saved.raw.model.contains_key("openai"));
    assert!(!saved.raw.provider.contains_key("openai"));
    assert_eq!(
        saved.raw.model["anthropic"],
        settings.raw.model["anthropic"]
    );
    assert_eq!(
        saved.raw.provider["anthropic"],
        settings.raw.provider["anthropic"]
    );
    assert_eq!(saved.default_model(), settings.default_model());
    let text = fs::read_to_string(&original_path).unwrap();
    assert!(text.contains("# Keep this comment") && text.contains("# Another editor"));
    assert!(text.contains("unrelated_root = \"keep\""));
    assert_eq!(fs::read_to_string(key).unwrap(), "fixture-only");
}

#[tokio::test]
async fn removing_a_model_cleans_only_its_exact_registration_and_metadata() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let original = r#"
default_model = { connection = "work.host", model = "stable" }

[provider."work.host"]
format = "openai-responses"
base_url = "https://example.invalid/v1"
api_key = "$FAKE_KEY"
model_pricing = { "vendor/alpha.1" = { mode = "usage-only" }, stable = { mode = "automatic" } }

[provider."work.host".model_capabilities."vendor/alpha.1"]
image_test_scope = "test"

[provider."work.host".model_price_catalogs."vendor/alpha.1"]
url = "https://example.invalid/models"
quotes = []

[model."work.host"."vendor/alpha.1"]
reasoning_effort = "high"

[model."work.host"."vendor/alpha.10"]
max_output_tokens = 1024

[provider.other]
format = "openai-responses"
base_url = "https://other.invalid/v1"
api_key = "$FAKE_KEY"

[model.other."vendor/alpha.1"]
max_output_tokens = 1024
"#;
    fs::write(&path, original).unwrap();
    let settings = Settings::load(options(directory.path(), Some(path.clone())))
        .await
        .unwrap();
    let target = ModelRef::new("work.host", "vendor/alpha.1");
    assert!(
        settings
            .remove_model(settings.default_model().unwrap())
            .unwrap_err()
            .contains("Alt+D")
    );
    assert!(
        settings
            .remove_model(&ModelRef::new("work.host", "absent"))
            .is_err()
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let hash = settings.remove_model(&target).unwrap();
    assert_eq!(hash, kuku::config::config_sha256(&fs::read(&path).unwrap()));
    let saved = settings.reload().unwrap();
    assert!(saved.model(&target).is_none());
    assert_eq!(saved.default_model(), settings.default_model());
    assert_eq!(saved.raw.model["other"], settings.raw.model["other"]);
    assert_eq!(saved.raw.model["work.host"].len(), 1);
    assert_eq!(
        saved.raw.model["work.host"]["vendor/alpha.10"],
        settings.raw.model["work.host"]["vendor/alpha.10"]
    );
    let options = &saved.provider("work.host").unwrap().options;
    assert!(options.model_price_catalogs.is_empty() && options.model_capabilities.is_empty());
    assert_eq!(options.model_pricing.len(), 1);
    assert!(options.model_pricing.contains_key("stable"));
    assert!(settings.remove_model(&target).is_err());
    saved
        .remove_model(&ModelRef::new("other", "vendor/alpha.1"))
        .unwrap();
    let updated = saved.reload().unwrap();
    assert!(updated.provider("other").is_some());
    assert!(
        updated
            .model(&ModelRef::new("other", "vendor/alpha.1"))
            .is_none()
    );
}

#[tokio::test]
async fn removing_one_subscription_keeps_the_other_and_both_credentials() {
    use kuku::config::{SubscriptionAccount, SubscriptionChannel};

    let directory = tempfile::tempdir().unwrap();
    let mut settings = Settings::load(options(directory.path(), None))
        .await
        .unwrap();
    let mut files = Vec::new();
    for alias in ["first", "other"] {
        let account =
            SubscriptionAccount::new(&settings.data_dir, SubscriptionChannel::ChatGpt, alias)
                .unwrap();
        settings
            .save_subscription_connection(&account, &ProviderProxy::Direct)
            .unwrap();
        settings = settings.reload().unwrap();
        files.push(account.credential_file().to_owned());
    }
    fs::create_dir_all(files[0].parent().unwrap()).unwrap();
    for file in &files {
        fs::write(file, "synthetic-login").unwrap();
    }
    settings.remove_provider("chatgpt-first").unwrap();
    let remaining = settings.reload().unwrap();
    assert_eq!(remaining.providers().len(), 1);
    assert!(remaining.provider("chatgpt-other").is_some());
    remaining.remove_provider("chatgpt-other").unwrap();
    assert!(remaining.reload().unwrap().providers().is_empty());
    for file in &files {
        assert_eq!(fs::read_to_string(file).unwrap(), "synthetic-login");
    }
}

#[tokio::test]
async fn removing_a_model_never_guesses_an_environment_reference_from_the_local_value() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("settings.toml");
    let original =
        format!("{STANDARD_CONFIG}\n[model.openai.\"$FIRST\"]\n[model.openai.\"$SECOND\"]\n");
    fs::write(&path, &original).unwrap();
    let settings = Settings::load_with_lookup(
        options(directory.path(), Some(path.clone())),
        &|name| match name {
            "FIRST" => Ok("alpha".into()),
            "SECOND" => Ok("beta".into()),
            _ => Err(std::env::VarError::NotPresent),
        },
    )
    .await
    .unwrap();
    assert_eq!(settings.registration_keys("openai"), ["$FIRST", "$SECOND"]);
    let result = settings.remove_model(&ModelRef::new("openai", "alpha"));
    assert!(result.unwrap_err().contains("environment variable"));
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    settings.remove_provider("openai").unwrap();
    assert!(!settings.reload().unwrap().raw.model.contains_key("openai"));
}
