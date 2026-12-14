use crate::i18n::ui;
use crate::theme::CardFrame;

use super::{Record, Row, Tool};

pub(super) fn preview(records: &[Record], frame: &CardFrame) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for row in records
        .iter()
        .rev()
        .filter_map(Record::tool)
        .filter_map(|tool| tool.inspection_preview(frame.content_width()))
    {
        if rows.iter().all(|previous| previous.line != row.line) {
            rows.push(row);
            if rows.len() == 2 {
                break;
            }
        }
    }
    rows.into_iter()
        .rev()
        .map(|row| row.framed(frame))
        .collect()
}

pub(super) fn inspections() -> [(&'static str, &'static str, &'static str); 9] {
    [
        ("read_file", ui().details_read(), ui().details_reads()),
        ("find_files", ui().details_find(), ui().details_finds()),
        (
            "search_text",
            ui().details_search(),
            ui().details_searches(),
        ),
        (
            "list_agents",
            ui().details_agents(),
            ui().details_agents_many(),
        ),
        (
            "query_session",
            ui().details_query(),
            ui().details_queries(),
        ),
        ("stat_file", ui().details_stat(), ui().details_stats()),
        (
            "read_output",
            ui().details_output_read(),
            ui().details_output_reads(),
        ),
        (
            "search_output",
            ui().details_output_search(),
            ui().details_output_searches(),
        ),
        ("list_values", ui().details_list(), ui().details_lists()),
    ]
}

pub(in crate::transcript) fn inspection_composition<'a>(
    tools: impl IntoIterator<Item = &'a Tool>,
    hide_agent_listing: bool,
) -> String {
    let inspections = inspections();
    let mut totals = [0u64; 9];
    for tool in tools {
        for (total, (name, _, _)) in totals.iter_mut().zip(inspections) {
            *total = total.saturating_add(tool.inspection_count(name));
        }
    }
    totals
        .into_iter()
        .zip(inspections)
        .filter(|(count, (name, _, _))| {
            *count != 0 && !(hide_agent_listing && *name == "list_agents")
        })
        .map(|(count, (_, one, many))| format!("{count} {}", if count == 1 { one } else { many }))
        .collect::<Vec<_>>()
        .join(" · ")
}
