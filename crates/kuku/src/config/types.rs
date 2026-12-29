use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

// ── Provider format (moved from provider/ to break reverse dependency) ──

/// Wire format selector for provider API protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderFormat {
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "openai-chat")]
    OpenAiChat,
    #[serde(rename = "openai-responses")]
    OpenAiResponses,
}

impl ProviderFormat {
    /// Default base URL used when the input is empty.
    pub fn default_base_url(self) -> &'static str {
        match self {
            Self::Anthropic => "https://api.anthropic.com",
            Self::OpenAiChat | Self::OpenAiResponses => "https://api.openai.com/v1",
        }
    }

    /// Standard terminal path segment for this wire protocol.
    pub fn request_suffix(self) -> &'static str {
        match self {
            Self::Anthropic => "/messages",
            Self::OpenAiChat => "/chat/completions",
            Self::OpenAiResponses => "/responses",
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderFormat::Anthropic => "anthropic",
            ProviderFormat::OpenAiChat => "openai-chat",
            ProviderFormat::OpenAiResponses => "openai-responses",
        }
    }
}

impl std::str::FromStr for ProviderFormat {
    type Err = &'static str;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "anthropic" => Ok(ProviderFormat::Anthropic),
            "openai-chat" => Ok(ProviderFormat::OpenAiChat),
            "openai-responses" => Ok(ProviderFormat::OpenAiResponses),
            _ => Err("format must be anthropic/openai-chat/openai-responses"),
        }
    }
}

// ── Raw config file ──

/// Raw deserialized contents of `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ConfigFile {
    pub default_model: Option<ModelRef>,

    #[serde(default)]
    pub model: BTreeMap<String, BTreeMap<String, ModelEntry>>,

    #[serde(default)]
    pub provider: BTreeMap<String, ProviderEntry>,

    #[serde(default)]
    pub discovery: Option<DiscoveryConfig>,

    #[serde(default, deserialize_with = "deserialize_handoff")]
    pub handoff: Option<HandoffConfig>,

    #[serde(default, deserialize_with = "deserialize_logs")]
    pub logs: Option<LogsConfig>,

    #[serde(default)]
    pub plugin: Option<PluginConfig>,

    #[serde(default)]
    pub update: Option<UpdateConfig>,
}

pub(crate) fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveryConfig {
    #[serde(default = "default_true")]
    pub auto_discover: bool,
    #[serde(default)]
    pub extra_user_paths: Vec<PathBuf>,
    #[serde(default)]
    pub extra_project_paths: Vec<PathBuf>,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            auto_discover: true,
            extra_user_paths: Vec::new(),
            extra_project_paths: Vec::new(),
        }
    }
}

/// Exact identity of a registered model on a named connection.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelRef {
    pub connection: String,
    pub model: String,
}

impl ModelRef {
    pub fn new(connection: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            connection: connection.into(),
            model: model.into(),
        }
    }

    /// The TOML path where reusable settings for this pair are registered.
    pub fn config_path(&self) -> String {
        format!(
            "model.{}.{}",
            toml_edit::Key::new(&self.connection),
            toml_edit::Key::new(&self.model),
        )
    }
}

/// Reusable settings for one model registered in `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelEntry {
    #[serde(default)]
    pub think: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub service_tier: Option<String>,
    #[serde(default)]
    pub context_window: Option<u32>,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub purpose: Option<String>,
    /// Requested media output for Agents using this route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<super::RequestedOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<super::RequestFields>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderEntry {
    pub format: ProviderFormat,
    #[serde(default)]
    pub base_url: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub api_key: String,
    #[serde(default, flatten)]
    pub options: super::provider::ProviderOptions,
}

impl fmt::Debug for ProviderEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let api_key = if self.api_key.starts_with('$') || self.api_key.starts_with("file:") {
            self.api_key.as_str()
        } else {
            "<redacted>"
        };
        f.debug_struct("ProviderEntry")
            .field("format", &self.format)
            .field("base_url", &super::journal_url(&self.base_url, false))
            .field("api_key", &api_key)
            .field("options", &self.options)
            .finish()
    }
}

// ── Validated / resolved config ──

/// Configuration for exact model identities and their connections.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub models: BTreeMap<ModelRef, ModelConfig>,
    pub providers: BTreeMap<String, ProviderConfig>,
    pub default_model: ModelRef,
    pub discovery: DiscoveryConfig,
    pub handoff: HandoffConfig,
    pub logs: LogsConfig,
    pub plugin: PluginConfig,
    pub update: UpdateConfig,
}

/// Automatic context compaction and history retained across route or workspace changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandoffConfig {
    pub enabled: bool,
    pub threshold: f64,
    pub keep_turns: usize,
}

impl Default for HandoffConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: 0.95,
            keep_turns: 2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogsConfig {
    pub max_age_days: u32,
    pub max_total_size_mb: u32,
}

impl Default for LogsConfig {
    fn default() -> Self {
        Self {
            max_age_days: 14,
            max_total_size_mb: 512,
        }
    }
}

#[derive(Deserialize)]
struct RawHandoffConfig {
    enabled: Option<bool>,
    threshold: Option<f64>,
    keep_turns: Option<usize>,
}

#[derive(Deserialize)]
struct RawLogsConfig {
    max_age_days: Option<u32>,
    max_total_size_mb: Option<u32>,
}

impl From<RawHandoffConfig> for HandoffConfig {
    fn from(raw: RawHandoffConfig) -> Self {
        let defaults = HandoffConfig::default();
        Self {
            enabled: raw.enabled.unwrap_or(defaults.enabled),
            threshold: raw.threshold.unwrap_or(defaults.threshold),
            keep_turns: raw.keep_turns.unwrap_or(defaults.keep_turns),
        }
    }
}

impl From<RawLogsConfig> for LogsConfig {
    fn from(raw: RawLogsConfig) -> Self {
        let defaults = LogsConfig::default();
        Self {
            max_age_days: raw.max_age_days.unwrap_or(defaults.max_age_days),
            max_total_size_mb: raw.max_total_size_mb.unwrap_or(defaults.max_total_size_mb),
        }
    }
}

/// Discovery of Skills in user and project packages.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PluginConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateConfig {
    pub source: String,
    pub channel: String,
    pub sources: BTreeMap<String, String>,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            source: "github".into(),
            channel: "stable".into(),
            sources: BTreeMap::new(),
        }
    }
}

fn deserialize_handoff<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<HandoffConfig>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<RawHandoffConfig>::deserialize(deserializer)?;
    Ok(raw.map(HandoffConfig::from))
}

fn deserialize_logs<'de, D>(deserializer: D) -> std::result::Result<Option<LogsConfig>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = Option::<RawLogsConfig>::deserialize(deserializer)?;
    Ok(raw.map(LogsConfig::from))
}

/// Reusable settings for a single connection and model pair.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelConfig {
    pub think: ThinkLevel,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
    /// Explicit context window for this route.
    pub context_window: Option<u32>,
    /// Optional ceiling for one model response.
    pub max_output_tokens: Option<u32>,
    pub purpose: String,
    /// Requested media output inherited by Agents on this route.
    pub output: super::RequestedOutput,
    pub request: Option<super::RequestFields>,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            think: ThinkLevel::ProviderDefault,
            reasoning_effort: None,
            service_tier: None,
            context_window: None,
            max_output_tokens: None,
            purpose: String::new(),
            output: super::RequestedOutput::default(),
            request: None,
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct ProviderConfig {
    pub format: ProviderFormat,
    pub base_url: String,
    pub api_key: ApiKey,
    pub options: super::provider::ProviderOptions,
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderConfig")
            .field("format", &self.format)
            .field("base_url", &super::journal_url(&self.base_url, false))
            .field("api_key", &self.api_key)
            .field("options", &self.options)
            .finish()
    }
}

#[derive(Clone, PartialEq)]
pub enum ApiKey {
    Env(String),
    File(PathBuf),
    Plaintext(String),
}

impl fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env(name) => f.debug_tuple("Env").field(name).finish(),
            Self::File(path) => f.debug_tuple("File").field(path).finish(),
            Self::Plaintext(_) => f.write_str("Plaintext(<redacted>)"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThinkLevel {
    /// Omit the effort setting and use the upstream default.
    #[serde(rename = "provider-default")]
    ProviderDefault,
    #[serde(rename = "off")]
    Off,
    #[serde(rename = "low")]
    Low,
    #[serde(rename = "medium")]
    Medium,
    #[serde(rename = "high")]
    High,
}

impl ThinkLevel {
    pub fn as_str(&self) -> &'static str {
        match self {
            ThinkLevel::ProviderDefault => "provider-default",
            ThinkLevel::Off => "off",
            ThinkLevel::Low => "low",
            ThinkLevel::Medium => "medium",
            ThinkLevel::High => "high",
        }
    }

    pub fn overhead_tokens(&self) -> u32 {
        match self {
            ThinkLevel::ProviderDefault | ThinkLevel::Off => 0,
            ThinkLevel::Low => 1024,
            ThinkLevel::Medium => 4096,
            ThinkLevel::High => 16000,
        }
    }
}

impl FromStr for ThinkLevel {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "provider-default" => Ok(ThinkLevel::ProviderDefault),
            "off" => Ok(ThinkLevel::Off),
            "low" => Ok(ThinkLevel::Low),
            "medium" => Ok(ThinkLevel::Medium),
            "high" => Ok(ThinkLevel::High),
            _ => Err(Error::ConfigLoad(format!(
                "unknown ThinkLevel: '{s}', must be provider-default/off/low/medium/high"
            ))),
        }
    }
}

/// Lightweight model registration and settings information.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ModelInfo {
    pub connection: String,
    pub purpose: String,
    /// Model identifier for this route.
    pub model: String,
    /// Effective reasoning when supplied by the resolver.
    pub reasoning_effort: Option<String>,
    /// Known reasoning choices for delegation.
    pub reasoning_choices: Vec<String>,
    /// Effective service tier when supplied by the resolver.
    pub service_tier: Option<String>,
    /// Known service choices. None indicates the route did not declare its capabilities.
    pub service_choices: Option<Vec<String>>,
    /// Input modalities declared for the selected model.
    pub input_modalities: Option<Vec<String>>,
    /// Output modalities declared for the selected model.
    pub output_modalities: Option<Vec<String>>,
    /// Effective image input when supplied by the resolver.
    pub image_input: super::ImageInputSupport,
    /// Requested output for this route.
    pub output: super::RequestedOutput,
}

// ── Config methods ──

impl Config {
    /// The exact default model for a new Session.
    pub fn default_model(&self) -> &ModelRef {
        &self.default_model
    }

    /// Look up settings for a registered connection and model pair.
    pub fn model(&self, selection: &ModelRef) -> Option<&ModelConfig> {
        self.models.get(selection)
    }

    /// Look up a provider by name.
    pub fn provider(&self, name: &str) -> Option<&ProviderConfig> {
        self.providers.get(name)
    }

    /// Return the context compaction and history retention settings.
    pub fn handoff(&self) -> HandoffConfig {
        self.handoff.clone()
    }

    /// Return the logs configuration.
    pub fn logs(&self) -> LogsConfig {
        self.logs.clone()
    }

    /// Inspect all registered models and their configured settings.
    pub fn model_infos(&self) -> Vec<ModelInfo> {
        self.model_infos_from(0).collect()
    }

    pub(crate) fn model_infos_from(&self, offset: usize) -> impl Iterator<Item = ModelInfo> + '_ {
        self.models
            .iter()
            .skip(offset)
            .map(|(selection, config)| ModelInfo {
                connection: selection.connection.clone(),
                purpose: config.purpose.clone(),
                model: selection.model.clone(),
                reasoning_effort: config.reasoning_effort.clone(),
                reasoning_choices: Vec::new(),
                service_tier: config.service_tier.clone(),
                service_choices: None,
                input_modalities: None,
                output_modalities: None,
                image_input: super::ImageInputSupport::Unconfirmed,
                output: config.output,
            })
    }

    /// Redacted display suitable for `kuku config show`.
    pub fn redacted_display(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "default_model = {{ connection = {}, model = {} }}\n\n",
            toml_edit::value(&self.default_model.connection),
            toml_edit::value(&self.default_model.model),
        ));

        for (selection, config) in &self.models {
            out.push_str(&format!("[{}]\n", selection.config_path()));
            out.push_str(&format!("think = \"{}\"\n", config.think.as_str()));
            if let Some(effort) = &config.reasoning_effort {
                out.push_str(&format!("reasoning_effort = {effort:?}\n"));
            }
            if let Some(service_tier) = &config.service_tier {
                out.push_str(&format!(
                    "service_tier = {}\n",
                    toml_edit::value(service_tier)
                ));
            }
            if config.output == super::RequestedOutput::Image {
                out.push_str("output = \"image\"\n");
            }
            if let Some(window) = config.context_window {
                out.push_str(&format!("context_window = {window}\n"));
            }
            if let Some(max_output_tokens) = config.max_output_tokens {
                out.push_str(&format!("max_output_tokens = {max_output_tokens}\n"));
            }
            if !config.purpose.is_empty() {
                out.push_str(&format!(
                    "purpose = {}\n",
                    toml_edit::value(&config.purpose)
                ));
            }
            out.push('\n');
        }

        for (name, provider) in &self.providers {
            out.push_str(&format!("[provider.{}]\n", toml_edit::Key::new(name)));
            out.push_str(&format!("format = \"{}\"\n", provider.format.as_str()));
            if !provider.base_url.is_empty() {
                let base = super::journal_url(&provider.base_url, false);
                out.push_str(&format!("base_url = {base:?}\n"));
            }
            if let Some(endpoint) = &provider.options.endpoint_url {
                let endpoint = super::journal_url(endpoint, true);
                out.push_str(&format!("endpoint_url = {endpoint:?}\n"));
            }
            if let Some(models) = &provider.options.models_url {
                let models = super::journal_url(models, true);
                out.push_str(&format!("models_url = {models:?}\n"));
            }
            if let Some(account) = &provider.options.subscription {
                out.push_str(&format!(
                    "subscription = {{ channel = {:?}, credential_file = {} }}\n",
                    account.channel().as_str(),
                    toml_edit::value(account.credential_file().display().to_string())
                ));
                out.push('\n');
                continue;
            }
            match &provider.api_key {
                ApiKey::Plaintext(_) => out.push_str("api_key = \"<redacted>\"\n"),
                ApiKey::Env(env) => out.push_str(&format!(
                    "api_key = {}\n",
                    toml_edit::value(format!("${env}"))
                )),
                ApiKey::File(path) => {
                    let reference = format!("file:{}", path.display());
                    out.push_str(&format!("api_key = {}\n", toml_edit::value(reference)));
                }
            }
            out.push('\n');
        }

        out.push_str("[logs]\n");
        out.push_str(&format!("max_age_days = {}\n", self.logs.max_age_days));
        out.push_str(&format!(
            "max_total_size_mb = {}\n\n",
            self.logs.max_total_size_mb
        ));
        out
    }
}
