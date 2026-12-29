use crate::i18n::ui;
use kuku_client::Receipt;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use serde_json::{Map, Value};

use crate::text::cap;
use crate::theme::{ACCENT, ERROR, MUTED, SUCCESS, TranscriptTone, WARNING};

use super::command::{BackgroundStart, CommandPreview};
use super::file_change::FileChange;
use super::script::ScriptPreview;
use super::session::Observation;
use super::{MAX_DETAIL_BYTES, MAX_LABEL_BYTES, Row, capped};

#[derive(Debug, Clone, Default)]
pub(super) enum State {
    #[default]
    Requested,
    Running,
    Reported(Outcome),
    Recorded(Outcome),
}

impl State {
    pub(super) fn outcome(&self) -> Option<&Outcome> {
        match self {
            Self::Requested | Self::Running => None,
            Self::Reported(outcome) | Self::Recorded(outcome) => Some(outcome),
        }
    }

    pub(super) fn label(&self) -> (&str, Color) {
        match self {
            Self::Requested => (ui().tool_request(), MUTED),
            Self::Running => (ui().tool_working(), ACCENT),
            Self::Reported(outcome) | Self::Recorded(outcome) => outcome.label(),
        }
    }
}

impl Outcome {
    fn label(&self) -> (&str, Color) {
        if self.background_job.is_some() {
            return (ui().tool_started(), ACCENT);
        }
        if let Some(command) = &self.command_preview {
            return command.label();
        }
        if let Some(label) = self
            .script
            .as_ref()
            .and_then(|script| script.label(&self.status))
        {
            return label;
        }
        match self.status.as_str() {
            "ok" if self.exit_code.is_some_and(|code| code != 0) => {
                (ui().tool_failed_state(), ERROR)
            }
            "ok" if self.attention => (ui().tool_warning(), WARNING),
            "ok" => (ui().tool_success(), SUCCESS),
            "error" => (ui().tool_error_state(), ERROR),
            "blocked" => (ui().tool_blocked(), WARNING),
            "cancelled" => (ui().tool_cancelled(), WARNING),
            "" => (ui().tool_finished(), MUTED),
            status => (status, MUTED),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Outcome {
    pub(super) stop_source: Option<kuku_client::StopSource>,
    pub(super) status: String,
    pub(super) summary: String,
    pub(super) invocation: String,
    pub(super) content: String,
    pub(super) diff: String,
    pub(super) exit_code: Option<i64>,
    pub(super) output_id: Option<String>,
    pub(super) inline_output_complete: bool,
    pub(super) command_preview: Option<Box<CommandPreview>>,
    pub(super) script: Option<Box<ScriptPreview>>,
    pub(super) file_read: Option<FileRead>,
    pub(super) receipt: Option<Receipt>,
    pub(super) agent_model: Option<Box<super::super::agent::AgentModel>>,
    pub(super) observation: Option<Observation>,
    pub(super) change: Option<FileChange>,
    pub(super) attention: bool,
    pub(super) background_job: Option<BackgroundStart>,
}

impl Outcome {
    pub(super) fn from_fields(fields: &Map<String, Value>, fallback_summary: Option<&str>) -> Self {
        let get = |key| fields.get(key).and_then(Value::as_str);
        let structured = fields
            .get("structured")
            .or_else(|| fields.get("result"))
            .unwrap_or(&Value::Null);
        let content = get("model_content");
        let summary = get("summary").or(fallback_summary);
        let succeeded = get("status") == Some("ok");
        let background_job = BackgroundStart::from_result(structured);
        let output_id = if background_job.is_some() {
            None
        } else {
            get("output_id")
                .or_else(|| structured["output_id"].as_str())
                .or_else(|| structured["output_ref"]["id"].as_str())
        };
        let truncated = fields
            .get("truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let diff = structured["diff"].as_str().or_else(|| get("diff"));
        let inline_output_complete = !truncated
            && structured["capture_complete"].as_bool() != Some(false)
            && structured["quota_truncated"].as_bool() != Some(true)
            && structured["output_preview_truncated"].as_bool() != Some(true)
            && structured["change"]["preview_truncated"].as_bool() != Some(true)
            && structured["timed_out"].as_bool() != Some(true)
            && structured["cancelled"].as_bool() != Some(true)
            && !content.is_some_and(|text| cap(text, MAX_DETAIL_BYTES).len() < text.len())
            && !diff.is_some_and(|text| cap(text, MAX_DETAIL_BYTES).len() < text.len());
        let command_preview = CommandPreview::from_result(structured);
        let attention = [
            "cleanup_incomplete",
            "quota_truncated",
            "output_persistence_failed",
            "timed_out",
            "cancelled",
        ]
        .into_iter()
        .any(|key| structured[key].as_bool() == Some(true))
            || structured["capture_complete"].as_bool() == Some(false)
            || structured["stderr_lines"]
                .as_u64()
                .is_some_and(|lines| lines > 0);
        let change = FileChange::from_result(structured, truncated)
            .filter(|change| succeeded || change.unconfirmed());
        Self {
            stop_source: structured
                .get("stop_source")
                .or_else(|| structured["result"].get("stop_source"))
                .and_then(|value| serde::Deserialize::deserialize(value).ok()),
            status: capped(get("status"), MAX_LABEL_BYTES),
            summary: capped(summary, MAX_DETAIL_BYTES),
            invocation: command_preview.as_ref().map_or_else(
                || capped(structured["path"].as_str(), MAX_DETAIL_BYTES),
                |command| command.invocation(),
            ),
            content: capped(content, MAX_DETAIL_BYTES),
            diff: capped(diff, MAX_DETAIL_BYTES),
            exit_code: command_preview
                .as_ref()
                .and_then(|command| command.exit_code())
                .or_else(|| structured["exit_code"].as_i64()),
            output_id: output_id.map(str::to_owned),
            inline_output_complete,
            command_preview,
            script: ScriptPreview::from_result(structured),
            file_read: FileRead::from_result(structured, truncated),
            receipt: succeeded.then(|| agent_receipt(structured)).flatten(),
            agent_model: succeeded
                .then(|| serde_json::from_value(structured["model_selection"].clone()).ok())
                .flatten(),
            observation: succeeded
                .then(|| Observation::from_result(structured, truncated))
                .flatten(),
            change,
            attention,
            background_job,
        }
    }

    pub(super) fn evidence(&self) -> String {
        if let Some(background) = &self.background_job {
            return background.evidence();
        }
        if let Some(script) = &self.script {
            return script.evidence(&self.status);
        }
        self.command_preview
            .as_ref()
            .map_or_else(String::new, |command| command.evidence())
    }
}

fn agent_receipt(structured: &Value) -> Option<Receipt> {
    let agent = structured["agent"].as_str()?;
    let command_id = if structured["result_delivery"] == "automatic" {
        structured["request"].as_str()?
    } else {
        structured["command_id"].as_str()?
    };
    let event_id = structured["event_id"].as_u64()?;
    if agent.is_empty() || command_id.is_empty() || event_id == 0 {
        return None;
    }
    Some(Receipt {
        agent: agent.to_owned(),
        command_id: command_id.to_owned(),
        event_id,
    })
}

#[derive(Debug, Clone)]
pub(super) struct FileRead {
    start: u64,
    count: u64,
    total: u64,
    cached: bool,
    truncated: bool,
}

impl FileRead {
    pub(super) fn group_caption(&self) -> Line<'static> {
        if self.total > 0
            && self.start == 1
            && self.count == self.total
            && !self.truncated
            && !self.cached
        {
            Line::default()
        } else {
            self.caption_line()
        }
    }

    pub(super) fn from_result(structured: &Value, truncated: bool) -> Option<Self> {
        if structured["kind"].as_str() != Some("file_content") {
            return None;
        }
        Some(Self {
            start: structured["start_line"].as_u64()?,
            count: structured["line_count"].as_u64()?,
            total: structured["total_lines"].as_u64()?,
            cached: structured["cached"].as_bool().unwrap_or(false),
            truncated,
        })
    }

    pub(super) fn caption(&self) -> String {
        self.caption_line().to_string()
    }

    pub(super) fn caption_line(&self) -> Line<'static> {
        let Self {
            start,
            count,
            total,
            cached,
            truncated,
        } = *self;
        let muted = Style::new().fg(MUTED);
        let mut caption = if total == 0 {
            Line::from(Span::styled(ui().tool_empty(), muted))
        } else {
            let (label, position) = match count {
                0 => (ui().tool_no_lines(), start.to_string()),
                1 => (ui().shell_line(), start.to_string()),
                _ => {
                    let end = start.saturating_add(count - 1);
                    (ui().shell_lines(), format!("{start}–{end}"))
                }
            };
            let mut line = Row::metric(
                format!("{label} "),
                position,
                format!(" {} ", ui().tool_of()),
                TranscriptTone::Label,
            );
            line.extend(Row::metric("", total.to_string(), "", TranscriptTone::Label).spans);
            line
        };
        if cached {
            caption.push_span(Span::styled(format!(" · {}", ui().tool_cached()), muted));
        }
        if truncated {
            caption.push_span(Span::styled(" · ", muted));
            caption.push_span(Span::styled(ui().tool_cropped(), Style::new().fg(WARNING)));
        }
        caption
    }
}
