//! A disclosure belongs to the existing call line. The line already owns the
//! title, status and target. Only render the evidence requested underneath.
use super::{MAX_DETAIL_BYTES, MAX_INSPECTION_ROWS, Row, ScriptDetail, Tool, script};
use crate::i18n::ui;
use crate::markup::{file_source, render_literal, wrap_bounded, wrap_numbered, wrap_with_indent};
use crate::text::{cap, single_line};
use crate::theme::{CODE_BACKGROUND, ERROR, MUTED, SURFACE_TEXT, WARNING};
use crate::transcript::MAX_VISUAL_ROWS;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

impl Tool {
    pub(in crate::transcript) fn initial_part(&self) -> ScriptDetail {
        if self.script_source.is_empty() {
            ScriptDetail::Return
        } else {
            ScriptDetail::Source
        }
    }

    pub(in crate::transcript) fn inline_rows(
        &self,
        width: usize,
        part: ScriptDetail,
        technical: bool,
        shortcut: &str,
    ) -> Vec<Row> {
        let mut rows = Vec::new();
        let scripted = self.name() == "run_js";
        let source = if scripted {
            &self.script_source
        } else {
            &self.arguments
        };
        let outcome = self.state.outcome();
        let script = outcome.and_then(|o| o.script.as_deref());
        if part != ScriptDetail::Return && !source.is_empty() {
            if let (Some(script), Some(outcome)) = (script, outcome) {
                for note in script.notes(&outcome.status) {
                    text(&mut rows, &note, width, WARNING);
                }
                if self.activity_needs_attention() && script.first_failed_action().is_none() {
                    text(&mut rows, self.activity_diagnostic(), width, SURFACE_TEXT);
                }
                script_actions(&mut rows, script, width, part.action());
            } else if scripted && self.activity_needs_attention() {
                text(&mut rows, self.activity_diagnostic(), width, SURFACE_TEXT);
            }
            let (language, label) = if scripted {
                ("javascript", "JavaScript")
            } else {
                ("json", ui().tool_args())
            };
            rows.push(switch(label, ScriptDetail::Return, width, true, shortcut));
            code(&mut rows, source, language, width);
            return rows;
        }
        let returned = script.and_then(|s| s.pretty_value());
        if let Some(value) = returned.as_deref() {
            code(&mut rows, value, "json", width);
        } else if let Some(change) = self.file_change() {
            rows.extend(change.expanded_rows(width));
        } else if let Some(command) = outcome.and_then(|o| o.command_preview.as_deref()) {
            let program = self.program_preview();
            if !(technical && program.is_some()) {
                let invocation = program.unwrap_or_else(|| command.invocation());
                if invocation != self.command_activity_title() {
                    text(&mut rows, &format!("$ {invocation}"), width, MUTED);
                }
            }
            text(&mut rows, command.body(), width, SURFACE_TEXT);
            text(&mut rows, &command.summary(), width, MUTED);
            text(&mut rows, &command.notes(), width, MUTED);
        } else {
            let value = self.result();
            let body = if value.is_empty() {
                self.summary()
            } else {
                value
            };
            if !body.is_empty() && body != self.activity_target() {
                text(&mut rows, body, width, SURFACE_TEXT);
            }
        }
        if let Some(id) = outcome.and_then(|o| o.output_id.as_deref()) {
            text(&mut rows, id, width, MUTED);
        }
        if rows.is_empty() {
            let empty = if self.activity_running() {
                ui().lab_working()
            } else {
                ui().tool_no_lines()
            };
            text(&mut rows, empty, width, MUTED);
        }
        if !source.is_empty() {
            let label = if !technical
                && !scripted
                && !self.name().is_empty()
                && self.name() != super::tool_title(self.name())
            {
                format!("{}  ·  {}", self.name(), ui().setup_output())
            } else {
                ui().setup_output().to_owned()
            };
            rows.insert(
                0,
                switch(
                    &label,
                    ScriptDetail::Source,
                    width,
                    returned.is_some(),
                    shortcut,
                ),
            );
        }
        rows
    }
}

fn script_actions(
    rows: &mut Vec<Row>,
    script: &script::ScriptPreview,
    width: usize,
    open: Option<usize>,
) {
    let actions = &script.facts.actions;
    // Keep the first failure visible even after a long sequence of successful reads.
    let failed = actions.iter().position(|a| !script::completed(a));
    let tail = failed.filter(|&i| i >= MAX_INSPECTION_ROWS);
    let count = MAX_INSPECTION_ROWS - usize::from(tail.is_some());
    for index in (0..count.min(actions.len())).chain(tail) {
        let action = &actions[index];
        if action.result["kind"] == "command_result" || script::recorded_change(action) {
            rows.extend(script::action_rows(
                index,
                action,
                width,
                open == Some(index),
                None,
            ));
            continue;
        }
        let ok = script::completed(action);
        let summary = single_line(cap(
            action.result["start_error"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(&action.summary),
            512,
        ));
        let name = action.tool.name();
        let mut line = Line::from(Span::styled(
            if ok { "·  " } else { "×  " },
            Style::new().fg(if ok { MUTED } else { ERROR }),
        ));
        if !summary.starts_with(name) {
            line.push_span(Span::styled(format!("{name}  "), Style::new().fg(MUTED)));
        }
        line.push_span(Span::styled(
            summary,
            Style::new().fg(if ok { MUTED } else { SURFACE_TEXT }),
        ));
        rows.extend(
            wrap_with_indent(vec![line], width, 3, "   ")
                .into_iter()
                .map(Row::plain),
        );
    }
    if actions.len() > MAX_INSPECTION_ROWS {
        text(
            rows,
            &format!("… +{}", actions.len() - MAX_INSPECTION_ROWS),
            width,
            MUTED,
        );
    }
}

fn text(rows: &mut Vec<Row>, value: &str, width: usize, color: Color) {
    if !value.is_empty() {
        rows.extend(
            wrap_bounded(
                render_literal(value, Style::new().fg(color)),
                width,
                MAX_VISUAL_ROWS,
            )
            .into_iter()
            .map(Row::plain),
        );
    }
}

fn switch(label: &str, next: ScriptDetail, width: usize, code: bool, shortcut: &str) -> Row {
    let style = Style::new().fg(MUTED);
    let mut line = Line::styled(label.to_owned(), style);
    let target = if next == ScriptDetail::Return {
        ui().lab_show_output()
    } else {
        ui().lab_show_input()
    };
    let hint = format!(" {target}");
    if line.width() + Line::raw(&hint).width() + shortcut.len() + 5 <= width {
        line.push_span(Span::styled(
            format!("    {shortcut}"),
            Style::new().fg(SURFACE_TEXT),
        ));
        line.push_span(Span::styled(hint, style));
    }
    let mut row = if code {
        code_row(line)
    } else {
        Row::plain(line)
    };
    row.script_detail = Some(next);
    row
}

fn code_row(mut line: Line<'static>) -> Row {
    line.spans.insert(0, Span::raw(" "));
    line.style = line.style.bg(CODE_BACKGROUND);
    Row::plain(line)
}

fn code(rows: &mut Vec<Row>, source: &str, lang: &str, width: usize) {
    let lines = file_source(cap(source, MAX_DETAIL_BYTES), lang);
    rows.extend(
        wrap_numbered(lines, width.saturating_sub(2).max(1), MAX_VISUAL_ROWS, 1, 0)
            .into_iter()
            .map(code_row),
    );
}
