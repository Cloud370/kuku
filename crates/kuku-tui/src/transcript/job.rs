use crate::i18n::ui;
use kuku_client::{HistoryEntry, JobStatus};
use ratatui::style::Color;
use serde::Deserialize;
use serde_json::Value;

use crate::text::format_duration_ms;
use crate::theme::{ERROR, MUTED, SUCCESS, WARNING};

use super::{MAX_BODY_BYTES, ToolView, capped};

#[derive(Debug, Clone)]
pub(super) struct JobNotice {
    id: String,
    status: Option<JobStatus>,
    source: Option<kuku_client::StopSource>,
    cleanup_incomplete: bool,
    outcome: Option<CommandOutcome>,
    pub(super) color: Color,
    output_id: Option<String>,
    raw_summary: String,
    elapsed_ms: Option<u64>,
    command_duration_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
enum CommandOutcome {
    Exit(i64),
    Signal(i64),
    Timeout,
    Missing,
    StartFailed,
    Other,
}

impl JobNotice {
    pub(super) fn from_entry(entry: &HistoryEntry) -> Self {
        let id = entry
            .details
            .get("job_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let summary = entry.details.get("summary").and_then(Value::as_str);
        let status = entry
            .details
            .get("status")
            .and_then(|value| JobStatus::deserialize(value).ok());
        let color = match status {
            Some(JobStatus::Completed) => SUCCESS,
            Some(JobStatus::Failed) => ERROR,
            Some(JobStatus::TimedOut | JobStatus::Cancelled | JobStatus::Interrupted) => WARNING,
            _ => MUTED,
        };
        let command = entry.details.get("command");
        let elapsed_ms = entry.details.get("elapsed_ms").and_then(Value::as_u64);
        let command_duration_ms = command.and_then(|value| value["duration_ms"].as_u64());
        let raw_summary = summary.or(entry.text.as_deref()).unwrap_or_default();
        let outcome = command.map(|c| match c["termination"].as_str() {
            _ if c["exit_code"].is_i64() || c["signal"].is_i64() => c["exit_code"]
                .as_i64()
                .map(CommandOutcome::Exit)
                .or_else(|| c["signal"].as_i64().map(CommandOutcome::Signal))
                .unwrap_or(CommandOutcome::Other),
            Some("timed_out") => CommandOutcome::Timeout,
            Some("program_missing") => CommandOutcome::Missing,
            Some("start_failed") => CommandOutcome::StartFailed,
            _ => CommandOutcome::Other,
        });
        let output_id = entry
            .details
            .get("output_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        Self {
            id: id.into(),
            status,
            source: entry
                .details
                .get("stop_source")
                .and_then(|v| kuku_client::StopSource::deserialize(v).ok()),
            cleanup_incomplete: entry.details.get("cleanup_incomplete") == Some(&Value::Bool(true)),
            outcome,
            color,
            output_id,
            raw_summary: capped(Some(raw_summary), MAX_BODY_BYTES),
            elapsed_ms,
            command_duration_ms,
        }
    }

    pub(super) fn text(&self) -> String {
        let t = ui();
        let status = self
            .status
            .map_or(t.history_finished(), |s| crate::ui::background::status(s).0);
        let outcome = match self.outcome {
            Some(CommandOutcome::Exit(code)) => t.history_exit(code),
            Some(CommandOutcome::Signal(signal)) => t.history_signal(signal),
            Some(CommandOutcome::Timeout) if self.status != Some(JobStatus::TimedOut) => {
                t.history_timeout().into()
            }
            Some(CommandOutcome::Timeout) => String::new(),
            Some(CommandOutcome::Missing) => t.history_missing().into(),
            Some(CommandOutcome::StartFailed) => t.history_start_failed().into(),
            Some(CommandOutcome::Other) => String::new(),
            None if self.source.is_some() => String::new(),
            None => self.raw_summary.clone(),
        };
        let elapsed = self
            .command_duration_ms
            .or(self.elapsed_ms)
            .map(|ms| t.history_job_total(format_duration_ms(ms)))
            .unwrap_or_default();
        let source = self
            .source
            .filter(|s| {
                *s != kuku_client::StopSource::Timeout || self.status != Some(JobStatus::TimedOut)
            })
            .map(|s| t.stop_source(s))
            .unwrap_or_default();
        let cleanup = if self.cleanup_incomplete {
            t.stop_cleanup()
        } else {
            ""
        };
        [
            self.id.as_str(),
            status,
            source,
            &outcome,
            cleanup,
            &elapsed,
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
    }

    pub(super) fn label(&self) -> String {
        let label = ui().history_job();
        if self.id.is_empty() {
            label.into()
        } else {
            format!("{label} · {}", self.id)
        }
    }

    pub(super) fn evidence(&self) -> String {
        [
            Some(self.raw_summary.clone()),
            self.command_duration_ms.map(|ms| ui().history_command(ms)),
            self.elapsed_ms.map(|ms| ui().history_elapsed(ms)),
        ]
        .into_iter()
        .flatten()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
    }

    pub(super) fn output(&self) -> Option<ToolView> {
        Some(ToolView {
            name: self.id.clone(),
            summary: self.text(),
            evidence: self.evidence(),
            output_id: Some(self.output_id.clone()?),
            ..ToolView::default()
        })
    }
}
