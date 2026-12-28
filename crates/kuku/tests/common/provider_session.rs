use kuku::config::{ApiKey, Config, ProviderFormat, ThinkLevel};
use kuku::{AgentConfig, AgentSnapshot, AgentStatus, Input, Session, SessionOptions};

use crate::common;

pub fn provider_config(
    format: ProviderFormat,
    model: &str,
    base_url: String,
    api_key: ApiKey,
) -> Config {
    let mut config = common::test_config();
    let connection = match format {
        ProviderFormat::Anthropic => "anthropic",
        ProviderFormat::OpenAiChat | ProviderFormat::OpenAiResponses => "openai",
    };
    config.providers.retain(|name, _| name == connection);
    let provider = config.providers.get_mut(connection).unwrap();
    provider.format = format;
    provider.base_url = base_url;
    provider.api_key = api_key;
    provider.options = Default::default();
    let settings = common::set_test_model(&mut config, connection, model);
    settings.think = ThinkLevel::ProviderDefault;
    if format != ProviderFormat::Anthropic {
        settings.max_output_tokens = None;
    }
    config.discovery.auto_discover = false;
    config
}

pub async fn open_main(options: SessionOptions) -> Session {
    let session = Session::open(options).await.unwrap();
    session
        .create_agent("create", "main", AgentConfig::default())
        .unwrap();
    session
}

pub async fn send_and_wait(
    session: &Session,
    command: &str,
    text: &str,
    expected: AgentStatus,
) -> AgentSnapshot {
    session.send(Input::new(command, "main", text)).unwrap();
    let snapshot = session.wait_for_agent("main").await.unwrap();
    assert_eq!(expected, snapshot.status, "{:?}", snapshot.last_error);
    snapshot
}
