use serde_json::Value;

use crate::config::ProviderFormat;
use crate::context::{CanonicalMessage, MessageBlock, Role};

use super::prepare::invalid_response;
use super::types::ProviderFailure;

const MAX_REPLAY_BYTES: usize = 512 * 1024;
pub(crate) const MAX_REPLAY_ITEMS: usize = 1024;

#[derive(Default)]
pub(crate) struct ReplayBudget {
    bytes: usize,
}

impl ReplayBudget {
    pub(crate) fn add(&mut self, value: &Value) -> Result<(), ProviderFailure> {
        self.add_with_minimum(value, 0)
    }

    pub(super) fn add_with_minimum(
        &mut self,
        value: &Value,
        minimum_bytes: usize,
    ) -> Result<(), ProviderFailure> {
        let bytes = serde_json::to_vec(value)
            .map_err(|_| invalid_response("could not encode native replay data"))?
            .len()
            .max(minimum_bytes);
        self.bytes = self
            .bytes
            .checked_add(bytes)
            .ok_or_else(|| invalid_response("native replay data exceeds the byte limit"))?;
        if self.bytes > MAX_REPLAY_BYTES {
            return Err(invalid_response(
                "native replay data exceeds the byte limit",
            ));
        }
        Ok(())
    }
}

pub(crate) fn validate_replay_size(value: &Value) -> Result<(), ProviderFailure> {
    ReplayBudget::default().add(value)
}

pub(crate) fn native_replay(
    message: &CanonicalMessage,
    protocol: ProviderFormat,
) -> Option<&Value> {
    find_replay(message, Some(protocol)).map(|(_, value)| value)
}

fn find_replay(
    message: &CanonicalMessage,
    protocol: Option<ProviderFormat>,
) -> Option<(ProviderFormat, &Value)> {
    message.blocks.iter().find_map(|block| match block {
        MessageBlock::ProviderReplay {
            protocol: source,
            value,
        } if protocol.is_none_or(|target| target == *source) => Some((*source, value)),
        _ => None,
    })
}

/// Messages and Responses replace the canonical assistant turn. Chat augments it.
pub(crate) enum AssistantReplay<'a> {
    Message(&'a Value),
    Items(&'a [Value]),
    Chat(&'a Value),
}

/// Budgeting can use the recorded protocol: preparation rejects mixed protocols.
pub(crate) fn assistant_replay(
    message: &CanonicalMessage,
    protocol: Option<ProviderFormat>,
) -> Option<AssistantReplay<'_>> {
    if message.role != Role::Assistant {
        return None;
    }
    let (protocol, value) = find_replay(message, protocol)?;
    match protocol {
        ProviderFormat::Anthropic => (value.get("role").and_then(Value::as_str)
            == Some("assistant")
            && value.get("content").is_some_and(Value::is_array))
        .then_some(AssistantReplay::Message(value)),
        ProviderFormat::OpenAiResponses => {
            Some(AssistantReplay::Items(value.get("output")?.as_array()?))
        }
        ProviderFormat::OpenAiChat => Some(AssistantReplay::Chat(value)),
    }
}

pub(crate) fn chat_reasoning(value: &Value, has_tools: bool) -> Option<(&'static str, &Value)> {
    if let Some(details) = value.get("reasoning_details") {
        Some(("reasoning_details", details))
    } else if has_tools {
        Some(("reasoning_content", value.get("reasoning_content")?))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaped_native_fragments_share_one_bounded_budget() {
        let mut budget = ReplayBudget::default();
        let escaped = Value::String("\n".repeat(MAX_REPLAY_BYTES / 8));
        budget.add(&escaped).unwrap();
        budget.add(&escaped).unwrap();
        budget.add(&escaped).unwrap();
        assert!(budget.add(&escaped).is_err());
        assert!(validate_replay_size(&Value::String("x".repeat(MAX_REPLAY_BYTES))).is_err());
    }
}
