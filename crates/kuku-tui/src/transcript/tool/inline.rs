//! A disclosure belongs to the call line. Show the outcome before its source,
//! using the same code surface as the surrounding Markdown.
use super::{MAX_DETAIL_BYTES, MAX_INSPECTION_ROWS, Row, Tool, script};
use crate::i18n::ui;
use crate::markup::{file_source, render_literal, wrap_bounded, wrap_numbered};
use crate::text::cap;
use crate::theme::{CardFrame, MUTED, SURFACE_TEXT, WARNING};
use crate::transcript::MAX_VISUAL_ROWS;
use ratatui::style::{Color, Style};
use serde_json::Value;

impl Tool {
    pub(in crate::transcript) fn inline_rows(
        &self,
        width: usize,
        technical: bool,
        open_action: Option<usize>,
    ) -> Vec<Row> {
        let mut rows = Vec::new();
        let outcome = self.state.outcome();
        let script = outcome.and_then(|o| o.script.as_deref());
        let command = outcome.and_then(|o| o.command_preview.as_deref());

        if let (Some(script), Some(outcome)) = (script, outcome) {
            for note in script.notes(&outcome.status) {
                text(&mut rows, &note, width, WARNING);
            }
            if self.activity_needs_attention() {
                text(&mut rows, self.activity_diagnostic(), width, SURFACE_TEXT);
            }
            let value = &script.facts.value;
            if !value.is_null() {
                let result = match value {
                    Value::String(s) => s.clone(),
                    _ if technical => script.pretty_value().unwrap_or_default(),
                    _ => value.to_string(),
                };
                text(&mut rows, &result, width, SURFACE_TEXT);
            }
            // Preserve interactive command and file previews without repeating
            // every successful read in front of the script that made it.
            let mut changes = script.facts.actions.iter().enumerate().filter(|(_, a)| {
                a.result["kind"] == "command_result" || script::recorded_change(a)
            });
            for (index, action) in changes.by_ref().take(MAX_INSPECTION_ROWS) {
                rows.extend(script::action_rows(
                    index,
                    action,
                    width,
                    open_action == Some(index),
                    None,
                ));
            }
            let overflow = changes.count();
            if overflow > 0 {
                text(&mut rows, &format!("… +{overflow}"), width, MUTED);
            }
            if rows.is_empty() {
                text(&mut rows, &script.summary(), width, MUTED);
            }
        } else if let Some(change) = self.file_change() {
            rows.extend(change.expanded_rows(width));
        } else if let Some(command) = command {
            text(&mut rows, command.body(), width, SURFACE_TEXT);
            text(&mut rows, &command.summary(), width, MUTED);
            text(&mut rows, &command.notes(), width, MUTED);
        } else {
            let result = self.result();
            let body = if result.is_empty() {
                self.summary()
            } else {
                result
            };
            if body != self.activity_target() {
                text(&mut rows, body, width, SURFACE_TEXT);
            }
        }
        if let Some(id) = outcome.and_then(|o| o.output_id.as_deref()) {
            text(&mut rows, id, width, MUTED);
        }
        if rows.is_empty() && !self.activity_running() {
            text(&mut rows, ui().tool_no_lines(), width, MUTED);
        }

        if !self.script_source.is_empty() {
            let frame = CardFrame::open_code(width);
            let lines = file_source(&self.script_source, "javascript");
            rows.push(Row::plain(
                frame.code_title(Some("javascript"), self.script_source_lines),
            ));
            let body = if technical {
                wrap_numbered(lines, frame.content_width(), MAX_VISUAL_ROWS, 1, 0)
            } else {
                wrap_bounded(lines, frame.content_width(), MAX_VISUAL_ROWS)
            };
            rows.extend(body.into_iter().map(|line| Row::plain(frame.line(line))));
        } else if let Some(command) = command {
            let invocation = self
                .program_preview()
                .unwrap_or_else(|| command.invocation());
            if invocation != self.command_activity_title() || technical {
                text(&mut rows, &format!("$ {invocation}"), width, MUTED);
            }
        } else if !self.arguments.is_empty() && (technical || super::is_session_read(self.name())) {
            text(
                &mut rows,
                &format!("{}  {}", self.name(), self.arguments),
                width,
                MUTED,
            );
        }
        rows
    }
}

fn text(rows: &mut Vec<Row>, value: &str, width: usize, color: Color) {
    if !value.is_empty() {
        let lines = render_literal(cap(value, MAX_DETAIL_BYTES), Style::new().fg(color));
        rows.extend(
            wrap_bounded(lines, width, MAX_VISUAL_ROWS)
                .into_iter()
                .map(Row::plain),
        );
    }
}
