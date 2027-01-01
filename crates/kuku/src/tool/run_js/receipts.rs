//! Optional details in the existing host receipts. Never spend this allowance
//! on behalf of the VM, the model or the mandatory dispatch and outcome facts.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::tool::ToolResultEnvelope;
use crate::util::json::write_bounded_json;

use super::host::{MAX_ACTION_SUMMARY_BYTES, MAX_SCRIPT_FACT_BYTES};
use super::vm::{MAX_INLINE_RETURN_DEPTH, fits_inline_depth};
use super::{MAX_ACTION_FACT_BYTES, MAX_RECEIPT_PREVIEW_BYTES, ScriptOperation};

pub(crate) struct ReceiptBudget {
    remaining: AtomicUsize,
    preview: usize,
}

impl ReceiptBudget {
    pub(crate) fn new(host_bytes: usize, preview: usize) -> Self {
        Self {
            remaining: AtomicUsize::new(host_bytes.min(MAX_SCRIPT_FACT_BYTES)),
            preview: preview.min(MAX_RECEIPT_PREVIEW_BYTES),
        }
    }

    // Calls can complete out of order. Charge the serialized size, including
    // JSON escaping, before cloning a value into an event.
    fn charge(&self, bytes: usize) -> bool {
        self.remaining
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(bytes)
            })
            .is_ok()
    }

    fn retain(&self, value: &Value, limit: usize) -> bool {
        let limit = limit.min(self.remaining.load(Ordering::Relaxed));
        if limit == 0 {
            return false;
        }
        write_bounded_json(value, limit, Vec::new()).is_ok_and(|bytes| {
            (bytes.len() <= 2 * MAX_INLINE_RETURN_DEPTH
                || fits_inline_depth(value, MAX_INLINE_RETURN_DEPTH))
                && self.charge(bytes.len())
        })
    }

    fn arguments(&self, args: &Value, facts: &mut Value) {
        if self.retain(args, MAX_ACTION_FACT_BYTES) {
            facts["arguments"] = args.clone();
            return;
        }
        // Partial strings or argument arrays would look like a different
        // command or file body. Keep only complete, small selectors.
        let mut kept = json!({});
        for field in ["program", "cwd", "path", "id", "name"] {
            if let Some(value) = args[field]
                .as_str()
                .filter(|v| v.len() <= MAX_ACTION_SUMMARY_BYTES)
            {
                kept[field] = value.into();
            }
        }
        facts["arguments"] = if self.retain(&kept, MAX_ACTION_FACT_BYTES) {
            kept
        } else {
            json!({})
        };
        facts["arguments_truncated"] = true.into();
    }

    pub(crate) fn blocked(&self, args: &Value, facts: &mut Value) {
        self.arguments(args, facts);
        let reason = facts["reason"].take();
        if let Some(text) = reason.as_str() {
            self.preview(text, false, facts);
        }
        facts["reason"] = reason;
    }

    pub(crate) fn dispatch(&self, args: &Value) -> crate::Result<Value> {
        // Hash the exact prepared object without materializing a second copy
        // of a potentially multi-megabyte write or adapter request.
        let mut hash = Sha256::new();
        serde_json::to_writer(&mut hash, args)?;
        let mut facts = json!({"args_sha256":format!("{:x}", hash.finalize())});
        self.arguments(args, &mut facts);
        Ok(facts)
    }

    pub(crate) fn read_arguments(&self, args: &Value) -> Value {
        if self.retain(args, MAX_ACTION_SUMMARY_BYTES) {
            json!({"arguments":args})
        } else {
            json!({"arguments_truncated":true})
        }
    }

    pub(crate) fn read_preview(
        &self,
        op: &ScriptOperation,
        result: &ToolResultEnvelope,
        facts: &mut Value,
    ) {
        let detail = result.structured.as_ref().unwrap_or(&Value::Null);
        let mut truncated = result.truncated;
        let rows = match op {
            ScriptOperation::ReadOutput => detail["segments"].as_array(),
            ScriptOperation::FindFiles => detail["paths"].as_array(),
            _ => None,
        };
        let mut body = String::new();
        let text = if let Some(rows) = rows {
            for row in rows {
                let text = row
                    .as_str()
                    .or_else(|| row["text"].as_str())
                    .unwrap_or_default();
                if body.len() == self.preview {
                    truncated = true;
                    break;
                }
                if !body.is_empty() && *op == ScriptOperation::FindFiles {
                    body.push('\n');
                }
                let take = text.floor_char_boundary(self.preview.saturating_sub(body.len()));
                body.push_str(&text[..take]);
                if take < text.len() {
                    truncated = true;
                    break;
                }
            }
            body.as_str()
        } else if detail["kind"] == "file_stream" {
            // Whole-file streaming is explicitly metadata-only, even for a
            // multi-page scan. Retain the observed byte range, never its rows.
            truncated = true;
            &result.summary
        } else {
            detail["raw_text"].as_str().unwrap_or(&result.model_content)
        };
        self.preview(text, truncated, facts);
    }

    // An edit's complete after-image is for the host diff only. Remove it
    // before the result crosses into the VM, even if the budget is exhausted.
    pub(crate) fn take_edit(&self, result: &mut ToolResultEnvelope, facts: &mut Value) {
        if let Some(detail) = result.structured.as_mut().and_then(Value::as_object_mut)
            && let Some(text) = detail.remove("raw_text_after")
        {
            if self.retain(&text, MAX_ACTION_FACT_BYTES) {
                facts["raw_text_after"] = text;
            } else {
                facts["raw_text_after_truncated"] = true.into();
            }
        }
    }

    pub(crate) fn outcome(&self, result: &ToolResultEnvelope, facts: &mut Value) {
        let detail = result.structured.as_ref().unwrap_or(&Value::Null);
        let content = detail["model_content"]
            .as_str()
            .unwrap_or(&result.model_content);
        let content = if content.is_empty() {
            &result.summary
        } else {
            content
        };
        self.preview(content, detail["model_content_truncated"] == true, facts);
        if result.summary != content {
            let summary =
                &result.summary[..result.summary.floor_char_boundary(MAX_ACTION_SUMMARY_BYTES)];
            if self.retain_text(summary) {
                facts["summary"] = summary.into();
            }
        }
        if detail["commit_state"].is_string()
            && let Some(change @ Value::Object(_)) = detail.get("change")
            && self.retain(change, MAX_ACTION_FACT_BYTES)
        {
            facts["change"] = change.clone();
        }
        if detail["kind"] == "host_tool_result" {
            if let Some(data @ Value::Object(_)) = detail.get("data") {
                if self.retain(data, MAX_ACTION_FACT_BYTES) {
                    facts["data"] = data.clone();
                } else {
                    facts["data_truncated"] = true.into();
                }
            } else if detail["data_truncated"] == true {
                facts["data_truncated"] = true.into();
            }
        }
    }

    fn preview(&self, text: &str, truncated: bool, facts: &mut Value) {
        let preview = &text[..text.floor_char_boundary(self.preview)];
        let keep = self.retain_text(preview);
        facts["model_content"] = if keep { preview } else { "" }.into();
        if truncated || !keep || preview.len() < text.len() {
            facts["model_content_truncated"] = true.into();
        }
    }

    fn retain_text(&self, text: &str) -> bool {
        let limit = self.remaining.load(Ordering::Relaxed);
        text.len() + 2 <= limit
            && write_bounded_json(&text, limit, Vec::new())
                .is_ok_and(|bytes| self.charge(bytes.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_and_deep_inputs_keep_selectors_and_an_exact_digest() {
        let budget = ReceiptBudget::new(65536, 2048);
        let mut deep = Value::Null;
        for _ in 0..=MAX_INLINE_RETURN_DEPTH {
            deep = Value::Array(vec![deep]);
        }
        for args in [
            json!({"program":"cmd","cwd":"/work","args":["-c","界".repeat(400000)]}),
            json!({"program":"cmd","cwd":"/work","args":deep}),
        ] {
            let facts = budget.dispatch(&args).unwrap();
            assert_eq!(facts["arguments"], json!({"program":"cmd","cwd":"/work"}));
            assert_eq!(facts["arguments_truncated"], true);
            assert_eq!(
                facts["args_sha256"],
                crate::util::json::fingerprint(&args).unwrap()
            );
        }
    }

    #[test]
    fn escaped_inputs_and_previews_share_one_script_allowance() {
        let budget = ReceiptBudget::new(16384, 1024);
        let args = json!({"value":"\n".repeat(320)});
        let result = ToolResultEnvelope::ok("summary", "界".repeat(1024), json!({}));
        let mut retained = 0;
        for _ in 0..crate::tool::run_js::MAX_SCRIPT_ACTIONS {
            let mut fields = json!({});
            budget.arguments(&args, &mut fields);
            budget.outcome(&result, &mut fields);
            assert_eq!(fields["model_content_truncated"], true);
            let preview = fields["model_content"].as_str().unwrap();
            if !preview.is_empty() {
                assert_eq!(preview, "界".repeat(341));
            }
            for key in ["arguments", "model_content", "summary"] {
                if let Some(value) = fields.get(key)
                    && value != ""
                    && !value.as_object().is_some_and(serde_json::Map::is_empty)
                {
                    retained += serde_json::to_vec(value).unwrap().len();
                }
            }
        }
        assert!((14000..=16384).contains(&retained), "{retained}");
    }
}
