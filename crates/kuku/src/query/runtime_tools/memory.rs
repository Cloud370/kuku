use serde::Deserialize;
use serde_json::{Value, json};

use crate::memory::{MemoryMode, MemoryRequest, MemoryScope, MemoryStatus, MemoryUpdate};
use crate::query::types::{PendingRun, QueuedToolCall};
use crate::tool::{ToolDefinition, ToolResultEnvelope};
use crate::{Error, Result, Session};

pub(super) fn definition() -> ToolDefinition {
    super::definition(
        "update_memory",
        include_str!("../../../prompts/tools/update-memory.md").trim(),
        json!({
            "type": "object",
            "properties": {
                "text": {"type": ["string", "null"], "minLength": 1},
                "before": {"type": "string", "minLength": 1},
                "heading": {"type": "string", "minLength": 1},
                "quote": {"type": "string", "minLength": 1},
                "source": {"type": "string", "minLength": 1},
                "scope": {"type": "string", "enum": ["project", "global"], "default": "project"},
                "suggest": {"type": "boolean", "default": false}
            },
            "required": ["text"],
            "oneOf": [{"required": ["quote"]}, {"required": ["source"]}],
            "additionalProperties": false
        }),
    )
}

fn request(args: &Value) -> Result<MemoryRequest> {
    if !args.is_object() {
        return Err(Error::InvalidArgument(
            "update_memory arguments must be an object".into(),
        ));
    }
    MemoryRequest::deserialize(args).map_err(|error| {
        Error::InvalidArgument(format!("invalid update_memory arguments: {error}"))
    })
}

fn summary(request: &MemoryRequest) -> String {
    let scope = match request.scope {
        MemoryScope::Global => "global",
        MemoryScope::Project => "project",
    };
    let action = match (&request.before, &request.text) {
        (Some(before), Some(text)) => format!("replace {before:?} with {text:?}"),
        (Some(before), None) => format!("remove {before:?}"),
        (None, Some(text)) => format!("add {text:?}"),
        (None, None) => unreachable!("missing memory target rejected before approval"),
    };
    let verb = if request.suggest { "Suggest" } else { "Update" };
    format!("{verb} {scope} memory · {action}")
}

pub(super) async fn prepare(pending: &mut PendingRun, queued: &mut QueuedToolCall) -> Result<()> {
    let args = &mut queued.tool_call.args;
    let mut request = request(args)?;
    let mode = super::runtime_session(pending)?
        .check_memory_write(
            pending.conversation.as_str(),
            pending.query.runtime_execution.expect("session execution"),
            pending.turn,
            &request,
        )
        .await?;
    // A suggestion awaiting approval must stay a suggestion if the policy later relaxes.
    request.suggest |= mode == MemoryMode::Suggest;
    args["suggest"] = request.suggest.into();
    args["scope"] = json!(request.scope);
    queued.display_summary = summary(&request);
    Ok(())
}

pub(super) async fn execute(
    session: &Session,
    pending: &mut PendingRun,
    tool_call_id: &str,
    args: &Value,
) -> Result<ToolResultEnvelope> {
    let update = session
        .update_memory(
            pending.conversation.as_str(),
            pending.query.runtime_execution.expect("session execution"),
            pending.turn,
            tool_call_id,
            request(args)?,
        )
        .await?;
    MemoryUpdate::tool_result(update.as_ref())
}

impl MemoryUpdate {
    pub(crate) fn tool_result(update: Option<&Self>) -> Result<ToolResultEnvelope> {
        let (summary, mut receipt) = match update {
            Some(update) => {
                let summary = match update.status {
                    MemoryStatus::Suggested => "memory suggestion pending review",
                    MemoryStatus::Saved => "memory saved",
                    _ => {
                        return Err(Error::InvalidEventStream(
                            "unexpected memory outcome".into(),
                        ));
                    }
                };
                let edit = &update.change.edit;
                (
                    summary,
                    json!({
                        "status": update.status, "id": update.id, "scope": edit.scope,
                        "before": edit.before, "text": edit.after,
                    }),
                )
            }
            None => ("memory unchanged", json!({"status": "unchanged"})),
        };
        let content = serde_json::to_string(&receipt)?;
        receipt["tool"] = "update_memory".into();
        Ok(ToolResultEnvelope::ok(summary, content, receipt))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deletion_requires_explicit_null_and_rejects_forged_provenance() {
        assert!(request(&json!(["new", null, null, "project", "new", null, false])).is_err());
        let mut args = json!({"before":"old", "quote":"forget the old setting"});
        assert!(request(&args).is_err());
        args["text"] = Value::Null;
        let deletion = request(&args).unwrap();
        assert_eq!(
            summary(&deletion),
            r#"Update project memory · remove "old""#
        );
        args["agent"] = "main".into();
        assert!(request(&args).is_err());
    }

    #[test]
    fn approval_shows_both_sides_and_the_actual_scope() {
        let edit = request(&json!({
            "before":"old", "text":"new", "scope":"global",
            "quote":"across projects", "suggest":true,
        }))
        .unwrap();
        assert_eq!(
            summary(&edit),
            r#"Suggest global memory · replace "old" with "new""#
        );
    }
}
