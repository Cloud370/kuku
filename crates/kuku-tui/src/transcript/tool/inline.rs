//! Tool evidence precedes the source in the conversation. The page owns
//! the header and uses the same code renderer as Markdown.
use super::{MAX_DETAIL_BYTES, MAX_INSPECTION_ROWS, Row, Tool, script};
use crate::i18n::ui;
use crate::markup::{render_literal, wrap_bounded};
use crate::text::cap;
use crate::theme::{MUTED, SURFACE_TEXT, WARNING};
use crate::transcript::MAX_VISUAL_ROWS;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use serde_json::Value;

impl Tool {
    pub(in crate::transcript) fn inline_target(&self) -> &str {
        match self.name() {
            "run_command" => self.command_activity_title(),
            "run_js" if !self.request_title.is_empty() => &self.request_title,
            _ if self.activity_target().is_empty() => self.summary(),
            _ => self.activity_target(),
        }
    }

    pub(in crate::transcript) fn inline_rows(
        &self,
        width: usize,
        technical: bool,
        all_actions: bool,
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
            let diagnostic = self
                .activity_needs_attention()
                .then(|| self.activity_diagnostic());
            if let Some(reason) = diagnostic {
                text(&mut rows, reason, width, SURFACE_TEXT);
            }
            let value = &script.facts.value;
            if !value.is_null() {
                let result = match value {
                    Value::String(s) => s.clone(),
                    _ if technical => script.pretty_value().unwrap_or_default(),
                    _ => {
                        let formatted = script.pretty_value().unwrap_or_default();
                        formatted
                            .lines()
                            .map(str::trim)
                            .collect::<Vec<_>>()
                            .join(" ")
                    }
                };
                text(&mut rows, &result, width, SURFACE_TEXT);
            }
            let mut actions = script.facts.actions.iter().enumerate().filter(|(_, a)| {
                all_actions || a.result["kind"] == "command_result" || script::recorded_change(a)
            });
            if all_actions && !rows.is_empty() && !script.facts.actions.is_empty() {
                rows.push(Row::plain(Line::default()));
            }
            for (index, action) in actions.by_ref().take(MAX_INSPECTION_ROWS) {
                // A failed operation may have only the diagnostic already shown above.
                if action.result.is_null() && diagnostic == Some(action.summary.as_str()) {
                    text(
                        &mut rows,
                        &format!(
                            "{}  ·  {}",
                            super::tool_title(action.tool.name()),
                            script::status_label(action.status)
                        ),
                        width,
                        MUTED,
                    );
                    continue;
                }
                rows.extend(script::action_rows(
                    index,
                    action,
                    width,
                    open_action == Some(index),
                    None,
                ));
            }
            let overflow = actions.count();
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

        if let Some(command) = command {
            let invocation = self
                .program_preview()
                .unwrap_or_else(|| command.invocation());
            if invocation != self.command_activity_title() || technical {
                if !technical && !rows.is_empty() {
                    rows.push(Row::plain(Line::default()));
                }
                text(&mut rows, &format!("$ {invocation}"), width, MUTED);
            }
        } else if self.script_source.is_empty()
            && !self.arguments.is_empty()
            && (technical || super::is_session_read(self.name()))
        {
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
