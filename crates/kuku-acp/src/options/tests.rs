use kuku::config::parse_config_text;

use super::*;

fn config() -> Config {
    parse_config_text(
        r#"
default_model = { connection = "one", model = "a.b" }
[provider.one]
format = "openai-chat"
base_url = "https://private.invalid/v1"
api_key = "private-credential"
reasoning_efforts = ["low", "high", "low"]
service_tiers = ["ultrafast", "priority", "default", "flex"]
[model.one."a.b"]
reasoning_effort = "low"
service_tier = "priority"

[provider."one.a"]
format = "openai-chat"
base_url = "https://other.invalid/v1"
api_key = "other"
[provider."one.a".model_capabilities."a.b".manual]
reasoning_efforts = ["high", "max"]
service_tiers = ["batch"]
[model."one.a"."a.b"]
[model."one.a".b]
"#,
    )
    .unwrap()
    .resolve()
    .unwrap()
}

fn values(option: &Value) -> Vec<&str> {
    option["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["value"].as_str().unwrap())
        .collect()
}

#[test]
fn standard_selectors_distinguish_routes_and_inherit_native_defaults() {
    let config = config();
    let agent = AgentConfig::default();
    let options = config_options(&config, &agent);
    assert_eq!(options.len(), 3);
    for (option, (id, category)) in options.iter().zip([
        ("model", "model"),
        ("reasoning_effort", "thought_level"),
        ("service_tier", "speed"),
    ]) {
        assert_eq!(option["id"], id);
        assert_eq!(option["type"], "select");
        assert_eq!(option["category"], category);
        assert!(values(option).contains(&option["currentValue"].as_str().unwrap()));
        for value in values(option) {
            let changed = select(&config, &agent, id, value).unwrap();
            let refreshed = config_options(&config, &changed);
            assert_eq!(
                refreshed.iter().find(|o| o["id"] == id).unwrap()["currentValue"],
                value
            );
        }
    }
    assert_eq!(
        options[0]["currentValue"],
        config.default_model().config_path()
    );
    let routes = values(&options[0]);
    assert_eq!(routes.len(), 3);
    assert_ne!(routes[0], routes[1]);
    assert_ne!(routes[0], routes[2]);
    assert_eq!(values(&options[1]), ["", "low", "high"]);
    assert_eq!(
        values(&options[2]),
        ["", "flex", "default", "priority", "ultrafast"]
    );
    assert_eq!(options[2]["options"][3]["name"], "Fast");
    assert_eq!(options[2]["options"][4]["name"], "Ultra Fast");
    assert_eq!(options[1]["options"][0]["name"], "Model default (low)");
    assert_eq!(options[2]["options"][0]["name"], "Model default (Fast)");
    assert!(!json!(options).to_string().contains("private"));
}

#[test]
fn switching_connections_rechecks_each_override_and_refreshes_the_complete_list() {
    let config = config();
    let agent = AgentConfig {
        instructions: Some("keep this".into()),
        no_skills: true,
        ..AgentConfig::default()
    };
    let thinking = select(&config, &agent, REASONING, "high").unwrap();
    let both = select(&config, &thinking, SERVICE, "default").unwrap();
    assert_eq!(both.reasoning_effort.as_deref(), Some("high"));
    assert_eq!(both.service_tier.as_deref(), Some("default"));
    assert_eq!(select(&config, &both, SERVICE, "").unwrap(), thinking);
    assert_eq!(select(&config, &thinking, REASONING, "").unwrap(), agent);

    let other = ModelRef::new("one.a", "a.b").config_path();
    let switched = select(&config, &both, MODEL, &other).unwrap();
    assert_eq!(switched.connection.as_deref(), Some("one.a"));
    assert_eq!(switched.model.as_deref(), Some("a.b"));
    assert_eq!(switched.reasoning_effort, both.reasoning_effort);
    assert_eq!(switched.service_tier, None);
    assert_eq!(switched.instructions, agent.instructions);
    assert!(switched.no_skills);
    let options = config_options(&config, &switched);
    assert_eq!(options.len(), 3);
    assert_eq!(options[0]["currentValue"], other);
    assert_eq!(options[1]["currentValue"], "high");
    assert_eq!(values(&options[1]), ["", "high", "max"]);
    assert_eq!(values(&options[2]), ["", "batch"]);
    assert!(select(&config, &switched, SERVICE, "priority").is_err());
    assert!(select(&config, &switched, REASONING, "low").is_err());

    let plain = ModelRef::new("one.a", "b").config_path();
    let cleared = select(&config, &both, MODEL, &plain).unwrap();
    assert_eq!(cleared.reasoning_effort, None);
    assert_eq!(cleared.service_tier, None);
    assert_eq!(config_options(&config, &cleared).len(), 1);
    for (id, value) in [
        (REASONING, "high"),
        (SERVICE, "fast"),
        (SERVICE, ""),
        (MODEL, "a.b"),
        ("unknown", "anything"),
    ] {
        assert!(select(&config, &cleared, id, value).is_err());
    }
}

#[test]
fn sdk_aliases_do_not_authorize_unlisted_client_values() {
    let mut config = config();
    config.providers.get_mut("one").unwrap().options.profile =
        kuku::config::ProviderProfile::OpenAi;
    let agent = AgentConfig {
        service_tier: Some("fast".into()),
        ..AgentConfig::default()
    };
    let options = config_options(&config, &agent);
    assert_eq!(options[2]["currentValue"], "priority");
    assert!(select(&config, &agent, SERVICE, "fast").is_err());
    assert!(select(&config, &agent, REASONING, "provider-default").is_err());
    assert!(select(&config, &agent, REASONING, " high ").is_err());
}
