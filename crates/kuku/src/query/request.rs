use std::sync::Arc;

use serde_json::Value;

use crate::context::estimate_text_tokens as estimate_text;
use crate::context::runtime::FrozenSegment;
use crate::context::{CanonicalMessage, MessageBlock};
use crate::provider::config::ContextHeadroom;
use crate::provider::types::{ProviderRequest, ResolvedProvider};

#[derive(Debug, Clone)]
pub(super) struct OwnedRequestBase {
    segment: Arc<FrozenSegment>,
    history: Arc<Vec<CanonicalMessage>>,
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
            history: Arc::new(history),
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

    pub(super) fn replace_checkpoint_history(
        &mut self,
        history: Vec<CanonicalMessage>,
        current_user_index: usize,
    ) {
        self.history = Arc::new(history);
        self.current_user_index = current_user_index;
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
            segment: Arc::clone(&self.segment),
            history: Arc::new(history),
            current_user_index,
            max_output_tokens: self.max_output_tokens,
            include_prefix: reuse_prefix,
        }
    }

    pub(super) fn estimated_input_tokens(&self) -> u32 {
        let request = self.request();
        let prelude = estimate_text(request.system_prompt)
            .saturating_add(estimated_message_tokens(request.prelude_messages.iter()));
        let tools = request.tools.iter().fold(0u32, |total, tool| {
            total
                .saturating_add(estimate_text(&tool.name))
                .saturating_add(estimate_text(&tool.description))
                .saturating_add(estimate_json(&tool.input_schema))
        });
        prelude
            .saturating_add(tools)
            .saturating_add(estimated_message_tokens(request.history.iter()))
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
    messages.fold(0u32, |total, message| {
        message
            .blocks
            .iter()
            .fold(total.saturating_add(4), |tokens, block| {
                let addition = match block {
                    MessageBlock::Text(text) | MessageBlock::Thinking(text) => estimate_text(text),
                    MessageBlock::ToolUse(call) => estimate_text(&call.name)
                        .saturating_add(estimate_json(&call.args))
                        .saturating_add(estimate_text(&call.id)),
                    MessageBlock::ToolResult(result) => estimate_text(&result.model_content)
                        .saturating_add(estimate_text(&result.tool_call_id)),
                    MessageBlock::ProviderReplay { value, .. } => estimate_json(value),
                    MessageBlock::InputImage(_) => 1_200,
                };
                tokens.saturating_add(addition)
            })
    })
}

fn estimate_json(value: &Value) -> u32 {
    match value {
        Value::String(text) => estimate_text(text).saturating_add(2),
        Value::Array(items) => items.iter().fold(2u32, |total, value| {
            total.saturating_add(estimate_json(value)).saturating_add(1)
        }),
        Value::Object(fields) => fields.iter().fold(2u32, |total, (key, value)| {
            total
                .saturating_add(estimate_text(key))
                .saturating_add(estimate_json(value))
                .saturating_add(3)
        }),
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::frozen::snapshot_fixture;

    #[test]
    fn effective_context_limit_reserves_thinking_overhead() {
        let current = CanonicalMessage::user_text("task");
        let (segment, mut resolved, _) = snapshot_fixture();
        resolved.max_context_tokens = 10_000;
        resolved.route_context_window = Some(10_000);
        resolved.max_output_tokens = Some(1_000);
        resolved.think_level = crate::config::ThinkLevel::Medium;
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
        assert!(isolated.estimated_input_tokens() < summary.estimated_input_tokens());

        let mut replacement = task.clone();
        assert!(std::ptr::eq(
            replacement.request().history,
            original.history
        ));
        replacement.replace_checkpoint_history(
            vec![CanonicalMessage::user_text("checkpoint"), current.clone()],
            1,
        );
        assert_eq!(replacement.current_user_index(), 1);
        assert_eq!(
            replacement.request().history[replacement.current_user_index()],
            current
        );
        assert_eq!(
            replacement.request().prelude_messages,
            original.prelude_messages
        );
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
                transparency: Some(false),
            },
        )]);
        let skill = CanonicalMessage::user_text("skill instructions");
        let mut task = OwnedRequestBase::new(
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
        task.replace_checkpoint_history(
            vec![
                CanonicalMessage::user_text("checkpoint"),
                input.clone(),
                skill.clone(),
            ],
            1,
        );
        assert_eq!(task.request().history[task.current_user_index()], input);
        task.replace_checkpoint_history(vec![input, skill.clone()], 1);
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
