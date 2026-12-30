use std::sync::Arc;

use serde_json::Value;

use crate::context::estimate_text_tokens as estimate_text;
use crate::context::runtime::FrozenSegment;
use crate::context::{CanonicalMessage, MessageBlock};
use crate::provider::config::ContextHeadroom;
use crate::provider::replay::{AssistantReplay, assistant_replay, chat_reasoning};
use crate::provider::types::{ProviderRequest, ResolvedProvider};

pub(super) const IMAGE_TOKENS: u32 = 1_200;

#[derive(Debug)]
pub(super) struct OwnedRequestBase {
    segment: Arc<FrozenSegment>,
    history: Vec<CanonicalMessage>,
    current_user_index: usize,
    max_output_tokens: Option<u32>,
    include_prefix: bool,
}

impl OwnedRequestBase {
    pub(super) fn new(
        segment: Arc<FrozenSegment>,
        history: Vec<CanonicalMessage>,
        current_input: &CanonicalMessage,
        max_output_tokens: Option<u32>,
        current_user_index: usize,
    ) -> crate::error::Result<Self> {
        let history_message = history.get(current_user_index).ok_or_else(|| {
            crate::error::Error::InvalidEventStream(
                "frozen request has no current history message".to_string(),
            )
        })?;
        if history_message != current_input {
            return Err(crate::error::Error::InvalidEventStream(
                "frozen request current input does not match history".to_string(),
            ));
        }
        Ok(Self {
            segment,
            history,
            current_user_index,
            max_output_tokens,
            include_prefix: true,
        })
    }

    pub(super) fn current_user_index(&self) -> usize {
        self.current_user_index
    }

    pub(super) fn request(&self) -> ProviderRequest<'_> {
        let segment = &self.segment;
        ProviderRequest {
            system_prompt: if self.include_prefix {
                &segment.system_prompt
            } else {
                ""
            },
            prelude_messages: if self.include_prefix {
                &segment.prelude
            } else {
                &[]
            },
            tools: if self.include_prefix {
                &segment.tools
            } else {
                &[]
            },
            history: &self.history,
            catalog: &segment.catalog,
            model: &segment.model,
            max_output_tokens: self.max_output_tokens,
        }
    }

    pub(super) fn with_checkpoint_history(
        &self,
        history: Vec<CanonicalMessage>,
        current_user_index: usize,
    ) -> Self {
        Self {
            segment: Arc::clone(&self.segment),
            history,
            current_user_index,
            max_output_tokens: self.max_output_tokens,
            include_prefix: self.include_prefix,
        }
    }

    pub(super) fn checkpoint_request(
        &self,
        mut history: Vec<CanonicalMessage>,
        instruction: String,
        reuse_prefix: bool,
    ) -> Self {
        let current_user_index = history.len();
        history.push(CanonicalMessage::user_text(instruction));
        Self {
            include_prefix: reuse_prefix,
            ..self.with_checkpoint_history(history, current_user_index)
        }
    }

    pub(super) fn estimated_input_tokens(&self, prefix: Option<(usize, u32)>) -> u32 {
        let request = self.request();
        let estimate = |messages: &[CanonicalMessage]| {
            estimate_messages(messages.iter(), !request.tools.is_empty())
        };
        if let Some((head, tokens)) = prefix
            && let Some(suffix) = request.history.get(head..)
        {
            return tokens.saturating_add(estimate(suffix));
        }
        let prelude =
            estimate_text(request.system_prompt).saturating_add(estimate(request.prelude_messages));
        let tools = request.tools.iter().fold(0u32, |total, tool| {
            total
                .saturating_add(estimate_text(&tool.name))
                .saturating_add(estimate_text(&tool.description))
                .saturating_add(estimate_json(&tool.input_schema))
        });
        prelude
            .saturating_add(tools)
            .saturating_add(estimate(request.history))
    }

    /// All tool images use the same planning allowance. A replacement at the
    /// attachment limit adds no extra image. If images disappear, the actual
    /// charge for them is unknown, so use a fresh estimate instead of guessing
    /// how much to subtract from the provider's measured prefix.
    pub(super) fn with_tool_images(&self, estimate: u32, measured: u32, attached: u32) -> u32 {
        match attached.checked_sub(measured) {
            Some(added) => estimate.saturating_add(added),
            None => self.estimated_input_tokens(None).saturating_add(attached),
        }
    }

    pub(super) fn limit_checkpoint_output(&mut self, available: u32) {
        self.max_output_tokens = self.max_output_tokens.map(|limit| limit.min(available));
    }

    pub(super) fn checkpoint_instruction(&self) -> crate::Result<Option<String>> {
        let catalog = &self.segment.catalog;
        catalog
            .runtime
            .get("compaction-instruction")
            .map(|_| catalog.render("runtime/compaction-instruction.md", minijinja::context! {}))
            .transpose()
    }

    pub(super) fn render_checkpoint(&self, checkpoint: &str) -> crate::Result<String> {
        self.segment.catalog.render(
            "runtime/compaction-context.md",
            minijinja::context! { checkpoint },
        )
    }

    pub(super) fn context_headroom(&self, resolved: &ResolvedProvider) -> ContextHeadroom {
        resolved.context_headroom(self.max_output_tokens)
    }
}

pub(super) fn estimated_message_tokens<'a>(
    messages: impl Iterator<Item = &'a CanonicalMessage>,
) -> u32 {
    // Measure checkpoint source material including tool-dependent Chat reasoning.
    estimate_messages(messages, true)
}

fn estimate_messages<'a>(
    messages: impl Iterator<Item = &'a CanonicalMessage>,
    has_tools: bool,
) -> u32 {
    messages.fold(0u32, |total, message| {
        let total = total.saturating_add(4);
        let replay = assistant_replay(message, None);
        let total = match replay {
            Some(AssistantReplay::Message(native)) => {
                return total.saturating_add(estimate_json(native));
            }
            Some(AssistantReplay::Items(items)) => {
                return total.saturating_add(estimate_array(items));
            }
            Some(AssistantReplay::Chat(native)) => chat_reasoning(native, has_tools)
                .map_or(total, |(key, value)| {
                    total.saturating_add(estimate_field(key, value))
                }),
            None => total,
        };
        message.blocks.iter().fold(total, |tokens, block| {
            let addition = match block {
                MessageBlock::Thinking(_) if matches!(replay, Some(AssistantReplay::Chat(_))) => 0,
                MessageBlock::Text(text) | MessageBlock::Thinking(text) => estimate_text(text),
                MessageBlock::ToolUse(call) => estimate_text(&call.name)
                    .saturating_add(estimate_json(&call.args))
                    .saturating_add(estimate_text(&call.id)),
                MessageBlock::ToolResult(result) => estimate_text(&result.model_content)
                    .saturating_add(estimate_text(&result.tool_call_id)),
                MessageBlock::ProviderReplay { .. } => 0,
                MessageBlock::InputImage(_) => IMAGE_TOKENS,
            };
            tokens.saturating_add(addition)
        })
    })
}

fn estimate_array(items: &[Value]) -> u32 {
    items.iter().fold(2u32, |total, value| {
        total.saturating_add(estimate_json(value)).saturating_add(1)
    })
}

fn estimate_field(key: &str, value: &Value) -> u32 {
    estimate_text(key)
        .saturating_add(estimate_json(value))
        .saturating_add(3)
}

fn estimate_json(value: &Value) -> u32 {
    match value {
        Value::String(text) => estimate_text(text).saturating_add(2),
        Value::Array(items) => estimate_array(items),
        Value::Object(fields) => fields.iter().fold(2u32, |total, (key, value)| {
            total.saturating_add(estimate_field(key, value))
        }),
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProviderFormat;
    use crate::provider::{anthropic, openai_compat, openai_responses};
    use crate::query::frozen::snapshot_fixture;
    use serde_json::json;

    fn replay_request(
        protocol: ProviderFormat,
        reply: CanonicalMessage,
        has_tools: bool,
    ) -> OwnedRequestBase {
        let (mut segment, _, _) = snapshot_fixture();
        segment.protocol = protocol.as_str().into();
        if has_tools {
            segment.tools.push(crate::context::ToolSchema {
                name: "read".into(),
                description: "read".into(),
                input_schema: json!({}),
            });
        }
        let current = CanonicalMessage::user_text("task");
        OwnedRequestBase::new(
            Arc::new(segment),
            vec![current.clone(), reply],
            &current,
            None,
            0,
        )
        .unwrap()
    }

    #[test]
    fn full_and_measured_estimates_charge_only_the_rendered_native_reply() {
        let text = "x".repeat(4_000);
        for (protocol, value) in [
            (
                ProviderFormat::Anthropic,
                json!({"role":"assistant","content":[
                    {"type":"thinking","thinking":"plan","signature":"signed"},
                    {"type":"text","text":text}
                ]}),
            ),
            (
                ProviderFormat::OpenAiResponses,
                json!({"output":[
                    {"type":"reasoning","encrypted_content":"opaque"},
                    {"type":"message","role":"assistant","content":[{"type":"output_text","text":text}]}
                ]}),
            ),
        ] {
            let reply = CanonicalMessage::assistant(vec![
                MessageBlock::Thinking("plan".into()),
                MessageBlock::Text(text.clone()),
                MessageBlock::ProviderReplay {
                    protocol,
                    value: value.clone(),
                },
            ]);
            let base = replay_request(protocol, reply, false);
            let request = base.request();
            let prompt_cost = estimated_message_tokens(request.history[..1].iter());
            let cost = match protocol {
                ProviderFormat::Anthropic => {
                    let body = anthropic::render_body(&request);
                    assert_eq!(body["messages"][1], value);
                    estimate_json(&value)
                }
                ProviderFormat::OpenAiResponses => {
                    let body = openai_responses::render_body(&request);
                    assert_eq!(
                        &body["input"].as_array().unwrap()[1..],
                        value["output"].as_array().unwrap().as_slice()
                    );
                    estimate_json(&value["output"])
                }
                ProviderFormat::OpenAiChat => unreachable!(),
            } + 4;
            assert_eq!(base.estimated_input_tokens(None), prompt_cost + cost);
            assert_eq!(base.estimated_input_tokens(Some((1, 1_000))), 1_000 + cost);
            assert_eq!(estimated_message_tokens(request.history[1..].iter()), cost);
        }
    }

    #[test]
    fn chat_counts_text_tools_and_only_the_selected_reasoning_field() {
        let mut reply = CanonicalMessage::assistant(vec![
            MessageBlock::Text("answer".into()),
            MessageBlock::ToolUse(crate::context::ToolUse {
                id: "call".into(),
                name: "read".into(),
                args: json!({"path":"file"}),
            }),
        ]);
        let canonical = estimated_message_tokens(std::iter::once(&reply));
        reply
            .blocks
            .push(MessageBlock::Thinking("plan".repeat(100)));
        for (has_tools, value, field) in [
            (false, json!({"reasoning_content":"plan"}), None),
            (
                true,
                json!({"reasoning_content":"plan"}),
                Some("reasoning_content"),
            ),
            (
                false,
                json!({"reasoning_details":[{"text":"plan"}]}),
                Some("reasoning_details"),
            ),
            (
                true,
                json!({"reasoning_details":[{"text":"plan"}],"reasoning_content":"other"}),
                Some("reasoning_details"),
            ),
        ] {
            let mut reply = reply.clone();
            reply.blocks.push(MessageBlock::ProviderReplay {
                protocol: ProviderFormat::OpenAiChat,
                value: value.clone(),
            });
            let base = replay_request(ProviderFormat::OpenAiChat, reply, has_tools);
            let body = openai_compat::render_body(&base.request());
            let rendered = &body["messages"][2];
            assert_eq!(rendered["content"], "answer");
            assert_eq!(rendered["tool_calls"][0]["id"], "call");
            for key in ["reasoning_content", "reasoning_details"] {
                assert_eq!(
                    rendered.get(key),
                    field.filter(|name| *name == key).map(|name| &value[name])
                );
            }
            let extra = field.map_or(0, |key| estimate_field(key, &value[key]));
            assert_eq!(
                base.estimated_input_tokens(Some((1, 100))),
                100 + canonical + extra
            );
        }
    }

    #[test]
    fn unusable_native_replay_leaves_canonical_text_in_the_budget() {
        let mut reply = CanonicalMessage::assistant(vec![MessageBlock::Text("answer".repeat(100))]);
        let expected = estimated_message_tokens(std::iter::once(&reply));
        for (protocol, value) in [
            (
                ProviderFormat::Anthropic,
                json!({"role":"user","content":[]}),
            ),
            (
                ProviderFormat::Anthropic,
                json!({"role":"assistant","content":"invalid"}),
            ),
            (ProviderFormat::OpenAiResponses, json!({"output":false})),
        ] {
            reply
                .blocks
                .push(MessageBlock::ProviderReplay { protocol, value });
            assert_eq!(estimated_message_tokens(std::iter::once(&reply)), expected);
            reply.blocks.pop();
        }
    }

    #[test]
    fn image_estimate_tracks_replacements_additions_and_evictions() {
        let current = CanonicalMessage::user_text("Inspect");
        let (segment, _, _) = snapshot_fixture();
        let base =
            OwnedRequestBase::new(Arc::new(segment), vec![current.clone()], &current, None, 0)
                .unwrap();
        let full = 4 * IMAGE_TOKENS;
        assert_eq!(6_000, base.with_tool_images(6_000, full, full));
        assert_eq!(
            7_200,
            base.with_tool_images(6_000, full - IMAGE_TOKENS, full)
        );
        assert_eq!(
            base.estimated_input_tokens(None) + IMAGE_TOKENS,
            base.with_tool_images(6_000, full, IMAGE_TOKENS)
        );
    }

    #[test]
    fn effective_context_limit_reserves_thinking_overhead() {
        let current = CanonicalMessage::user_text("task");
        let (segment, mut resolved, _) = snapshot_fixture();
        resolved.max_context_tokens = 10_000;
        resolved.route_context_window = Some(10_000);
        resolved.max_output_tokens = Some(1_000);
        resolved.settings.reasoning_effort = Some("medium".into());
        let base = OwnedRequestBase::new(
            Arc::new(segment),
            vec![current.clone()],
            &current,
            resolved.max_output_tokens,
            0,
        )
        .unwrap();
        assert_eq!(3_428, base.context_headroom(&resolved).input_budget());
    }

    #[test]
    fn checkpoint_shares_the_frozen_prefix_and_keeps_the_task_for_retry() {
        let current = CanonicalMessage::user_text("active task");
        let (mut segment, _, _) = snapshot_fixture();
        segment.system_prompt = "system".into();
        segment.prelude.push(CanonicalMessage::user_text("policy"));
        segment.tools.push(crate::context::ToolSchema {
            name: "fixture".into(),
            description: "Fixture".into(),
            input_schema: serde_json::json!({"type": "object"}),
        });
        let segment = Arc::new(segment);
        let task = OwnedRequestBase::new(
            Arc::clone(&segment),
            vec![current.clone()],
            &current,
            Some(1_024),
            0,
        )
        .unwrap();
        let original = task.request();
        assert!(std::ptr::eq(original.catalog, &segment.catalog));
        assert!(std::ptr::eq(original.history, task.request().history));
        let mut summary =
            task.checkpoint_request(original.history.to_vec(), "summarize".into(), true);
        summary.limit_checkpoint_output(256);
        assert_eq!(summary.current_user_index(), 1);
        let warm = summary.request();
        assert!(std::ptr::eq(warm.catalog, original.catalog));
        assert!(std::ptr::eq(warm.system_prompt, original.system_prompt));
        assert!(std::ptr::eq(
            warm.prelude_messages,
            original.prelude_messages
        ));
        assert!(std::ptr::eq(warm.tools, original.tools));
        assert_eq!(warm.history[0], current);
        assert_eq!(warm.history[1], CanonicalMessage::user_text("summarize"));
        assert_eq!(warm.max_output_tokens, Some(256));

        let isolated = task.checkpoint_request(Vec::new(), "summarize".into(), false);
        let cold = isolated.request();
        assert!(std::ptr::eq(cold.catalog, original.catalog));
        assert!(cold.system_prompt.is_empty());
        assert!(cold.prelude_messages.is_empty());
        assert!(cold.tools.is_empty());
        assert_eq!(cold.history, [CanonicalMessage::user_text("summarize")]);
        assert!(isolated.estimated_input_tokens(None) < summary.estimated_input_tokens(None));

        let replacement = task.with_checkpoint_history(
            vec![CanonicalMessage::user_text("checkpoint"), current.clone()],
            1,
        );
        assert_eq!(replacement.current_user_index(), 1);
        assert_eq!(
            replacement.request().history[replacement.current_user_index()],
            current
        );
        assert!(std::ptr::eq(
            replacement.request().prelude_messages,
            original.prelude_messages
        ));
        assert!(std::ptr::eq(replacement.request().tools, original.tools));
        assert!(std::ptr::eq(
            replacement.request().system_prompt,
            original.system_prompt
        ));
        assert_eq!(task.request().history, [current]);
        assert_eq!(task.request().max_output_tokens, Some(1_024));
    }

    #[test]
    fn current_images_follow_the_input_index_across_compaction() {
        let (segment, _, _) = snapshot_fixture();
        let input = CanonicalMessage::user(vec![MessageBlock::InputImage(
            crate::execution::InputImage {
                mime: crate::execution::ImageMime::Png,
                digest: "image".into(),
                bytes: 1,
                marker: None,
                source_dir: None,
                source_workspace_hash: None,
                transparency: Some(false),
            },
        )]);
        let skill = CanonicalMessage::user_text("skill instructions");
        let task = OwnedRequestBase::new(
            Arc::new(segment),
            vec![input.clone(), skill.clone()],
            &input,
            None,
            0,
        )
        .unwrap();
        assert_eq!(task.request().history[task.current_user_index()], input);
        let summary =
            task.checkpoint_request(task.request().history.to_vec(), "summarize".into(), true);
        assert_eq!(
            summary.request().history[summary.current_user_index()],
            CanonicalMessage::user_text("summarize")
        );
        let task = task.with_checkpoint_history(
            vec![
                CanonicalMessage::user_text("checkpoint"),
                input.clone(),
                skill.clone(),
            ],
            1,
        );
        assert_eq!(task.request().history[task.current_user_index()], input);
        let task = task.with_checkpoint_history(vec![input, skill.clone()], 1);
        assert_eq!(task.request().history[task.current_user_index()], skill);
    }

    #[test]
    fn frozen_request_rejects_divergent_current_input() {
        let (segment, _, _) = snapshot_fixture();
        let result = OwnedRequestBase::new(
            Arc::new(segment),
            vec![CanonicalMessage::user_text("different task")],
            &CanonicalMessage::user_text("task"),
            None,
            0,
        );
        assert!(matches!(
            result,
            Err(crate::error::Error::InvalidEventStream(message))
                if message.contains("current input does not match")
        ));
    }
}
