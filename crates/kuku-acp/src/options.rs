use kuku::adapter::inspect_model;
use kuku::config::{Config, ThinkLevel};
use kuku::{AgentConfig, ModelRef, ProviderCapabilities};
use serde_json::{Value, json};

const MODEL: &str = "model";
const REASONING: &str = "reasoning_effort";
const SERVICE: &str = "service_tier";

// An empty ACP value clears the Agent override. "default" and "auto" can
// themselves be native tiers, distinct from inheriting the route settings.
const INHERIT: &str = "";

fn choices<'a>(caps: &'a ProviderCapabilities, id: &str) -> Vec<&'a str> {
    let mut values: Vec<_> = match id {
        REASONING => caps
            .selectable_reasoning_efforts()
            .filter(|&level| level != ThinkLevel::ProviderDefault.as_str())
            .collect(),
        SERVICE => caps.service_tiers.iter().map(String::as_str).collect(),
        _ => return Vec::new(),
    };
    let mut seen = std::collections::HashSet::new();
    values.retain(|&value| !value.is_empty() && value.trim() == value && seen.insert(value));
    if id == SERVICE {
        values.sort_by_key(|value| match *value {
            "flex" | "batch" => 0,
            "priority" | "fast" => 2,
            "ultrafast" => 3,
            _ => 1,
        });
    }
    values
}

fn speed_label(value: &str, values: &[&str]) -> String {
    match value {
        "priority" | "fast" if values.contains(&"fast") && values.contains(&"priority") => {
            format!("Fast ({value})")
        }
        "priority" | "fast" => "Fast".into(),
        "ultrafast" => "Ultra Fast".into(),
        "default" => "Default".into(),
        "auto" => "Auto".into(),
        "flex" => "Flex".into(),
        _ => value.into(),
    }
}

fn matching_choice<'a>(
    caps: &ProviderCapabilities,
    id: &str,
    values: &[&'a str],
    requested: &str,
) -> Option<&'a str> {
    let mut choices = values.iter().copied();
    choices
        .clone()
        .find(|&value| value == requested)
        .or_else(|| {
            choices.find(|&value| id == SERVICE && caps.equivalent_service_tiers(value, requested))
        })
}

pub(crate) fn config_options(config: &Config, agent: &AgentConfig) -> Vec<Value> {
    let current = match (&agent.connection, &agent.model) {
        (Some(connection), Some(model)) => ModelRef::new(connection, model),
        _ => config.default_model().clone(),
    };
    // The SDK quotes both components of the TOML key as needed, so even
    // connection names and model IDs containing separators stay distinct.
    let models = config
        .models
        .keys()
        .map(|route| {
            json!({
                "value": route.config_path(),
                "name": format!("{} ({})", route.model, route.connection),
            })
        })
        .collect::<Vec<_>>();
    let mut options = vec![json!({
        "id": MODEL, "name": "Model", "category": "model", "type": "select",
        "currentValue": current.config_path(), "options": models,
    })];
    let Ok(selection) = inspect_model(config, agent) else {
        return options;
    };
    let caps = &selection.capabilities;
    let settings = &selection.settings;
    for (id, name, category, requested, effective) in [
        (
            REASONING,
            "Reasoning effort",
            "thought_level",
            agent.reasoning_effort.as_deref(),
            settings.reasoning_effort.as_deref(),
        ),
        (
            SERVICE,
            "Speed",
            "speed",
            agent.service_tier.as_deref(),
            settings.service_tier.as_deref(),
        ),
    ] {
        let values = choices(caps, id);
        if values.is_empty() {
            continue;
        }
        let current = requested.and_then(|value| matching_choice(caps, id, &values, value));
        let label = |value: &str| {
            if id == SERVICE {
                speed_label(value, &values)
            } else {
                value.to_owned()
            }
        };
        let default = match (current, effective) {
            (None, Some(value)) => format!("Model default ({})", label(value)),
            _ => "Model default".to_owned(),
        };
        let mut entries = vec![json!({"value": INHERIT, "name": default})];
        entries.extend(
            values
                .iter()
                .map(|value| json!({"value": value, "name": label(value)})),
        );
        options.push(json!({
            "id": id, "name": name, "category": category, "type": "select",
            "currentValue": current.unwrap_or(INHERIT), "options": entries,
        }));
    }
    options
}

pub(crate) fn select(
    config: &Config,
    agent: &AgentConfig,
    id: &str,
    value: &str,
) -> Result<AgentConfig, String> {
    let mut next = agent.clone();
    match id {
        MODEL => {
            let route = config
                .models
                .keys()
                .find(|route| route.config_path() == value)
                .ok_or_else(|| format!("Unknown model selection {value:?}"))?;
            next.connection = Some(route.connection.clone());
            next.model = Some(route.model.clone());
            // Resolve the destination before carrying over any explicit overrides.
            next.reasoning_effort = None;
            next.service_tier = None;
            let caps = inspect_model(config, &next)
                .map_err(|e| e.to_string())?
                .capabilities;
            let keep = |id, requested: &Option<String>| {
                matching_choice(&caps, id, &choices(&caps, id), requested.as_deref()?)
                    .map(str::to_owned)
            };
            next.reasoning_effort = keep(REASONING, &agent.reasoning_effort);
            next.service_tier = keep(SERVICE, &agent.service_tier);
        }
        REASONING | SERVICE => {
            let caps = inspect_model(config, agent)
                .map_err(|e| e.to_string())?
                .capabilities;
            let values = choices(&caps, id);
            if values.is_empty() || (value != INHERIT && !values.contains(&value)) {
                return Err(format!("Unsupported {id} value {value:?} for this model"));
            }
            let setting = (value != INHERIT).then(|| value.to_owned());
            if id == REASONING {
                next.reasoning_effort = setting;
            } else {
                next.service_tier = setting;
            }
        }
        _ => return Err(format!("Unknown session config option {id:?}")),
    }
    inspect_model(config, &next).map_err(|e| e.to_string())?;
    Ok(next)
}

#[cfg(test)]
mod tests;
