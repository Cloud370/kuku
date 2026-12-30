use std::fmt;
use std::sync::Arc;

use kuku::permission::ToolAuthorization;
use kuku::util::fingerprint;
use kuku::{
    AdapterFuture, RuntimeLimits, ToolAccess, ToolAdapter, ToolCancellation, ToolOutput, ToolSpec,
    ToolStatus,
};
use serde_json::{Value, json};

use super::{Error, Result, Session};

impl Session {
    /// Opt into text delegation to this exact session via `SessionOptions.tools`.
    /// Use a non-secret scope identifying the account and authority. Change it
    /// when that authority changes. Launch arguments and remote identifiers
    /// enter the authorized definition only through a fingerprint.
    ///
    /// The model supplies only `{"prompt":"..."}`. The adapter returns assistant
    /// text, never thoughts or embedded tool data. It retains at most 8 MiB and
    /// respects a smaller Session output budget. Incomplete text is flagged.
    pub fn tool(&self, name: &str, scope: &str) -> Result<Arc<dyn ToolAdapter>> {
        if scope.trim().is_empty() || scope.len() > 256 || scope.chars().any(char::is_control) {
            return Err(Error::Invalid("tool scope"));
        }
        let client = &self.0.client;
        let target = fingerprint(&(
            &client.0.target,
            &client.initialization()["agentInfo"],
            self.id(),
            scope,
        ))
        .map_err(|_| Error::Invalid("tool target"))?;
        let spec = ToolSpec::new(
            name,
            format!(
                "Send a text prompt to the ACP agent in scope {scope:?} (target {target}). Returns its reply."
            ),
            json!({
                "type":"object", "properties":{"prompt":{"type":"string","minLength":1}},
                "required":["prompt"], "additionalProperties":false
            }),
            ToolAccess::Execute,
        );
        Ok(Arc::new(Tool {
            session: self.clone(),
            spec,
        }))
    }
}

struct Tool {
    session: Session,
    spec: ToolSpec,
}

impl fmt::Debug for Tool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AcpTool").field(&self.spec.name).finish()
    }
}

impl ToolAdapter for Tool {
    fn definition(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn execute(
        &self,
        action: ToolAuthorization,
        cancellation: ToolCancellation,
    ) -> AdapterFuture<'_, ToolOutput> {
        self.execute_with_limits(action, cancellation, RuntimeLimits::default())
    }

    fn execute_with_limits(
        &self,
        action: ToolAuthorization,
        cancellation: ToolCancellation,
        limits: RuntimeLimits,
    ) -> AdapterFuture<'_, ToolOutput> {
        Box::pin(async move {
            let text = action.args["prompt"].as_str().unwrap_or_default();
            if action.binding.is_some()
                || action.workspace != self.session.0.client.0.workspace
                || action.tool.name != self.spec.name
                || action.tool.description != self.spec.description
                || action.tool.input_schema != self.spec.input_schema
                || action.args.as_object().is_none_or(|args| args.len() != 1)
                || text.trim().is_empty()
            {
                let message = "ACP authorization does not match the target, prompt or workspace";
                return Ok(ToolOutput {
                    status: ToolStatus::Blocked,
                    summary: message.into(),
                    ..ToolOutput::success(message)
                });
            }
            let limit = usize::try_from(limits.max_output_bytes)
                .unwrap_or(usize::MAX)
                .min(8 * 1024 * 1024);
            Ok(
                match self
                    .session
                    .run(text, Some(cancellation), Some(limit))
                    .await
                {
                    Ok((result, output)) => output.finish(&result["stopReason"]),
                    Err(error) => failure(error),
                },
            )
        })
    }
}

fn failure(error: Error) -> ToolOutput {
    let (status, outcome_unknown) = match error {
        Error::Closed | Error::Invalid(_) | Error::Unsupported(_) => (ToolStatus::Blocked, false),
        Error::QueueTimeout | Error::Remote(_) | Error::Launch(_) => (ToolStatus::Error, false),
        Error::Cancelled => (ToolStatus::Cancelled, false),
        Error::Disconnected | Error::Protocol(_) | Error::Timeout | Error::Cleanup => {
            (ToolStatus::Error, true)
        }
    };
    ToolOutput {
        status,
        summary: error.to_string(),
        outcome_unknown,
        cleanup_incomplete: matches!(error, Error::Cleanup),
        ..ToolOutput::success(error.to_string())
    }
}

pub(super) struct Output {
    remaining: Option<usize>,
    text: String,
    incomplete: bool,
}

impl Output {
    pub fn new(remaining: Option<usize>) -> Self {
        Self {
            remaining,
            text: String::new(),
            incomplete: false,
        }
    }

    pub fn push(&mut self, update: &Value) {
        let Some(remaining) = &mut self.remaining else {
            return;
        };
        if update["sessionUpdate"] != "agent_message_chunk" {
            return;
        }
        let content = &update["content"];
        if content["type"] != "text" || !content["text"].is_string() {
            self.incomplete = true;
            return;
        }
        let text = content["text"].as_str().expect("text content");
        let end = text.floor_char_boundary(text.len().min(*remaining));
        self.text.push_str(&text[..end]);
        if end < text.len() {
            self.incomplete = true;
            *remaining = 0;
        } else {
            *remaining -= end;
        }
    }

    fn finish(mut self, reason: &Value) -> ToolOutput {
        let (status, summary) = match reason.as_str() {
            Some("end_turn") if !self.incomplete => (ToolStatus::Ok, "ACP prompt completed"),
            Some("end_turn") => (ToolStatus::Error, "ACP reply incomplete"),
            Some("cancelled") => (ToolStatus::Cancelled, "ACP prompt cancelled"),
            Some("max_tokens") => (
                ToolStatus::Error,
                "ACP reply reached the output token limit",
            ),
            _ => (ToolStatus::Error, "ACP prompt stopped before completion"),
        };
        // Text-only providers receive the captured preview without the JSON facts.
        if self.incomplete {
            self.text.insert_str(
                0,
                "ACP reply incomplete (non-text content or byte limit).\n",
            );
        }
        if reason == "max_tokens" {
            self.incomplete = true;
            self.text
                .insert_str(0, "ACP reply incomplete (max_tokens).\n");
        }
        ToolOutput {
            status,
            summary: summary.into(),
            data: Some(json!({"stopReason":reason, "incomplete":self.incomplete})),
            ..ToolOutput::success(self.text)
        }
    }
}
