use crate::i18n::ui;
use std::collections::HashMap;

use ratatui::style::Style;
use ratatui::text::Line;

use crate::markup::render_literal;
use crate::text::shorten;
use crate::theme::{CardFrame, MUTED, SURFACE_TEXT, TranscriptTone, emphasis};

use super::{
    GROUP_DETAIL_ROWS, GroupHeading, GroupKind, GroupSummary, Record, Row, inspection_composition,
    render_rows,
};

const ATTENTION_PREVIEW_LIMIT: usize = 3;
const OTHER_PREVIEW_LIMIT: usize = 2;

pub(super) fn summary(records: &[Record]) -> GroupSummary {
    let tools = || records.iter().filter_map(Record::tool);
    let mut preview = vec![0; records.len()];
    let mut repeated = HashMap::new();
    let mut changes = 0;
    let mut commands = 0;
    let mut attention = 0;
    let mut pending = 0;
    let mut other = 0;
    let mut shown_attention = 0;
    let mut shown_other = 0;
    let mut remaining = 0;
    for (index, tool) in tools().enumerate() {
        changes += tool.activity_changes();
        if tool.group_name().is_some() {
            continue;
        }
        let show_changes = tool.activity_has_changes();
        if tool.compact_file_change() {
            preview[index] = 1;
            continue;
        }
        let needs_attention = tool.activity_needs_attention();
        if needs_attention {
            attention += 1;
        } else if tool.activity_result_missing() {
            pending += 1;
        } else if tool.name() == "run_command" {
            commands += 1;
        } else {
            other += 1;
        }
        if show_changes {
            preview[index] = 1;
            continue;
        }
        let first = tool
            .activity_repeat_key()
            .map_or(index, |key| *repeated.entry(key).or_insert(index));
        if first != index {
            if preview[first] > 0 {
                preview[first] += 1;
            } else {
                remaining += 1;
            }
            continue;
        }
        let show = if needs_attention {
            shown_attention += 1;
            shown_attention <= ATTENTION_PREVIEW_LIMIT
        } else if tool.activity_running() {
            true
        } else {
            shown_other += 1;
            shown_other <= OTHER_PREVIEW_LIMIT
        };
        preview[index] = usize::from(show);
        remaining += usize::from(!show);
    }
    let inspection = inspection_composition(tools(), false);
    let mut inspections = inspection.split(" · ").filter(|part| !part.is_empty());
    let categories = [
        inspections.next().unwrap_or_default().to_owned(),
        count_label(changes, ui().details_change(), ui().details_changes()),
        count_label(
            attention,
            ui().details_attention(),
            ui().details_attentions(),
        ),
        count_label(commands, ui().tool_command_one(), ui().tool_command_many()),
        count_label(pending, ui().details_pending(), ui().details_pending_many()),
        count_label(other, ui().details_other(), ui().details_others()),
    ];
    let mut labels = categories
        .iter()
        .map(String::as_str)
        .filter(|part| !part.is_empty())
        .chain(inspections);
    let title = labels.by_ref().take(3).collect::<Vec<_>>().join(" · ");
    let composition = labels.collect::<Vec<_>>().join(" · ");
    GroupSummary {
        title,
        composition,
        listing: String::new(),
        preview: None,
        kind: GroupKind::WorkspaceActivity { preview, remaining },
    }
}

fn count_label(count: usize, singular: &str, plural: &str) -> String {
    match count {
        0 => String::new(),
        1 => format!("1 {singular}"),
        _ => format!("{count} {plural}"),
    }
}

pub(in crate::transcript) fn footer(frame: &CardFrame, remaining: usize) -> Vec<Row> {
    if remaining == 0 {
        return vec![Row::plain(Line::default())];
    }
    let label = Row::plain(Row::fit(
        Row::metric(
            "",
            remaining.to_string(),
            if remaining == 1 {
                format!(" {}", ui().tool_call_more())
            } else {
                format!(" {}", ui().tool_calls_more())
            },
            TranscriptTone::Label,
        ),
        frame.content_width(),
    ));
    vec![label.framed(frame), Row::plain(Line::default())]
}

pub(super) fn heading(
    summary: GroupSummary,
    open: bool,
    records: &[Record],
    frame: &CardFrame,
) -> GroupHeading {
    let workspace = matches!(summary.kind, GroupKind::WorkspaceActivity { .. });
    let label = if workspace || summary.composition.is_empty() || !summary.listing.is_empty() {
        &summary.title
    } else {
        &summary.composition
    };
    let mut rows = vec![
        Row::plain(Line::styled(
            shorten(label, frame.content_width()),
            emphasis(SURFACE_TEXT),
        ))
        .framed_title(frame),
    ];
    if workspace && open && !summary.composition.is_empty() {
        let counts = Row::caption(&summary.composition, "", MUTED, frame.content_width());
        rows.push(counts.framed(frame));
    }
    if !open {
        for detail in [summary.preview.as_deref().unwrap_or(""), &summary.listing] {
            if !detail.is_empty() {
                rows.extend(
                    render_rows(
                        render_literal(detail, Style::default()),
                        frame.content_width(),
                        GROUP_DETAIL_ROWS,
                        0,
                    )
                    .map(|row| row.framed(frame)),
                );
            }
        }
        if !workspace && rows.len() == 1 {
            rows.extend(super::inspection::preview(records, frame));
        }
    }
    GroupHeading {
        agent_link: None,
        summary,
        open,
        rows,
    }
}
