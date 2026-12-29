use crate::i18n::ui;
use std::time::Duration;

use kuku_client::TurnSummary;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::text::{compact_token_count, format_elapsed};
use crate::theme::{ACCENT, CardFrame, MUTED, TranscriptTone, USAGE, emphasis};

use super::{Body, Record, Transcript, TurnEdge};
use crate::text::shorten;

impl Transcript {
    #[cfg(test)]
    pub(crate) fn turn_dock(&self, width: usize) -> Option<Line<'static>> {
        let record = if let Some(reading) = &self.reading {
            reading
                .window
                .records
                .iter()
                .find(|record| record.key == reading.anchor.key)?
        } else {
            self.recent
                .records
                .iter()
                .rev()
                .find(|record| record.turn.is_some())?
        };
        let edge = TurnEdge::new(record.turn?, record.position.unwrap_or(u64::MAX), true);
        Some(self.turn_label(edge, width, true))
    }

    pub(crate) fn turn_label(&self, edge: TurnEdge, width: usize, metrics: bool) -> Line<'static> {
        let t = ui();
        use super::TurnAction;
        let (arrow, action, short) = match (edge.bottom, edge.action) {
            (false, TurnAction::Boundary) => ("↑ ", t.history_turn_start(), t.history_start()),
            (true, TurnAction::Boundary) => ("↓ ", t.history_turn_end(), t.history_end()),
            (false, TurnAction::Adjacent) => {
                ("↑ ", t.history_turn_previous(), t.history_previous_short())
            }
            (true, TurnAction::Adjacent) => ("↓ ", t.history_turn_next(), t.history_next_short()),
            (false, TurnAction::Limit) => ("↑ ", t.history_first(), t.history_first()),
            (true, TurnAction::Limit) => ("↓ ", t.history_last(), t.history_last()),
        };
        let window = self
            .reading
            .as_ref()
            .map_or(&self.recent, |reading| &reading.window);
        let records = window
            .records
            .iter()
            .rev()
            .chain(self.recent.records.iter().rev())
            .filter(|record| record.turn == Some(edge.turn));
        let number = records.clone().find_map(|record| record.turn_number);
        let title = number.map_or_else(|| t.history_turn().into(), |n| t.shell_turn(n));
        let title = format!("{arrow}{title}");
        let title = if title.width() > width
            && let Some(n) = number
        {
            format!("{}{n}", arrow.trim())
        } else {
            title
        };
        let mut line = Line::from(Span::styled(shorten(&title, width), emphasis(USAGE)));
        let room = width.saturating_sub(line.width() + 2);
        if room < short.width() {
            return line;
        }
        // Expand the click hint only if it will not push a measured value off screen.
        let stats = if metrics {
            records
                .filter_map(|record| record.turn_summary.as_ref())
                .next()
                .map(|summary| render_metrics(summary, room.saturating_sub(short.width() + 3)))
                .unwrap_or_default()
        } else {
            Line::default()
        };
        let needed = if stats.width() == 0 {
            0
        } else {
            stats.width() + 3
        };
        let hint = if action.width() + needed <= room {
            action
        } else {
            short
        };
        line.push_span("  ");
        line.push_span(Span::styled(
            hint,
            Style::new().fg(if edge.clickable() { ACCENT } else { MUTED }),
        ));
        if needed > 0 {
            line.push_span("   ");
            line.extend(stats.spans);
        }
        line
    }
}

pub(super) fn records_in_display_order(records: &mut [Record]) -> Vec<(usize, u64, &mut Record)> {
    let mut output = Vec::with_capacity(records.len());
    let mut summaries = Vec::new();
    let mut records = records
        .iter_mut()
        .enumerate()
        .filter(|(_, record)| {
            record.visible() && record.tool().is_none_or(super::Tool::show_in_timeline)
        })
        .peekable();
    let mut turn = None;
    while let Some((index, record)) = records.next() {
        turn = record.turn.or(turn);
        let position = record.before_event.or(record.position).unwrap_or(u64::MAX);
        if matches!(record.body, Body::TurnSummary) && record.turn.is_some() {
            summaries.push((index, position, record));
        } else {
            output.push((index, position, record));
        }
        if records
            .peek()
            .is_none_or(|(_, next)| next.turn.is_some() && next.turn != turn)
        {
            output.extend(
                summaries
                    .drain(..)
                    .map(|(index, settled, summary)| (index, position.max(settled), summary)),
            );
        }
    }
    output
}

pub(super) fn inline(summary: &TurnSummary, number: Option<u64>, width: usize) -> super::Row {
    let label = number.map_or_else(
        || ui().history_turn().to_owned(),
        |number| ui().shell_turn(number),
    );
    let mut line = Line::styled(shorten(&label, width), Style::new().fg(MUTED));
    let metrics = render_metrics(summary, width.saturating_sub(line.width() + 3));
    if metrics.width() > 0 {
        line.push_span("   ");
        line.extend(metrics.spans);
    }
    let mut row = super::Row::plain(line);
    row.turn_summary = width > 0;
    row
}

pub(super) fn footer(
    summary: &TurnSummary,
    number: Option<u64>,
    frame: &CardFrame,
) -> Vec<super::Row> {
    vec![
        inline(summary, number, frame.content_width()).framed_footer(frame),
        super::Row::plain(Line::default()),
    ]
}

fn render_metrics(summary: &TurnSummary, width: usize) -> Line<'static> {
    use super::Row;
    let t = ui();
    let tools = format!(
        " {}",
        if summary.tool_calls == 1 {
            t.history_one_tool()
        } else {
            t.history_tools()
        }
    );
    let mut metrics = [
        summary.elapsed_ms.map(|millis| {
            Row::metric(
                "",
                format_elapsed(Duration::from_millis(millis)),
                "",
                TranscriptTone::Value,
            )
        }),
        summary.input_tokens.map(|count| {
            Row::metric(
                "",
                compact_token_count(count),
                format!(" {}", t.history_in()),
                TranscriptTone::Value,
            )
        }),
        summary.output_tokens.map(|count| {
            Row::metric(
                "",
                compact_token_count(count),
                format!(" {}", t.history_out()),
                TranscriptTone::Value,
            )
        }),
        summary
            .cache_hit_percent
            .filter(|rate| (0.0..=100.0).contains(rate))
            .map(|rate| {
                Row::metric(
                    format!("{} ", t.shell_cache()),
                    cache_hit(rate),
                    "",
                    if summary.low_cache_hit {
                        TranscriptTone::Warning
                    } else {
                        TranscriptTone::Value
                    },
                )
            }),
        Some(Row::metric(
            "",
            summary.tool_calls.to_string(),
            tools,
            TranscriptTone::Value,
        )),
    ];
    // Keep the tool count when there is only space for a few metrics.
    if summary.tool_calls != 0
        && metrics
            .iter()
            .flatten()
            .map(|m| m.width() + 3)
            .sum::<usize>()
            > width + 3
    {
        metrics[1..].rotate_right(1);
    }
    let muted = Style::new().fg(MUTED);
    let mut line = Line::default();
    for metric in metrics.into_iter().flatten() {
        let separator = if line.spans.is_empty() { "" } else { " · " };
        if line.width() + separator.width() + metric.width() <= width {
            line.push_span(Span::styled(separator, muted));
            line.extend(metric.spans);
        }
    }
    line
}

fn cache_hit(rate: f64) -> String {
    let rate = format!("{rate:.1}");
    format!("{}%", rate.strip_suffix(".0").unwrap_or(&rate))
}

#[cfg(test)]
mod tests {
    use kuku_client::{HistoryEntry, HistoryPage};
    use serde_json::{Value, json};

    use super::super::{HistoryRequest, Transcript};

    fn entry(id: u64, turn: u64, mut value: Value) -> HistoryEntry {
        value["id"] = json!(id);
        value["turn"] = json!(turn);
        value["turn_number"] = json!(turn);
        value["agent"] = json!("main");
        serde_json::from_value(value).unwrap()
    }

    fn rows(transcript: &mut Transcript, width: usize) -> Vec<String> {
        transcript
            .project(width, 25)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn settled_metrics_close_the_turn_after_late_answers_and_compactions() {
        for width in [48, 128] {
            let mut transcript = Transcript::default();
            let events = [
                entry(2, 1, json!({"type":"question","text":"Confirm the release?"})),
                entry(3, 1, json!({"type":"turn_summary","turn_summary":{"tool_calls":1}})),
                serde_json::from_value(json!({"id":4,"agent":"main","type":"question_reply","text":"Release confirmed."})).unwrap(),
                entry(5, 2, json!({"type":"user","source":{"kind":"user"},"text":"Prepare the release."})),
                entry(6, 2, json!({"type":"assistant","text":"Ready for review."})),
                entry(7, 2, json!({"type":"turn_summary","turn_summary":{"tool_calls":3}})),
                entry(8, 2, json!({"type":"compaction","request_id":"summary","status":"completed","ts":"2026-11-23T01:02:00Z"})),
                entry(9, 3, json!({"type":"user","source":{"kind":"user"},"text":"Next task."})),
            ];
            for event in events {
                transcript.apply(event, None);
            }
            let lines = transcript
                .project(width, 50)
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>();
            let row = |marker| lines.iter().position(|line| line.contains(marker)).unwrap();
            assert!(row("Release confirmed.") < row("1 tool"));
            assert!(row("1 tool") < row("Prepare the release."));
            assert!(row("Ready for review.") < row("Context compacted"));
            assert!(row("Context compacted") < row("3 tools"));
            assert!(row("3 tools") < row("Next task."));
            assert_eq!(
                1,
                lines.iter().filter(|line| line.contains("3 tools")).count()
            );
        }
    }

    #[test]
    fn only_the_cache_measurement_turns_yellow() {
        let summary = serde_json::from_value(json!({"elapsed_ms":1337, "input_tokens":1000,
            "cache_hit_percent":37.0,"low_cache_hit":true,"tool_calls":0}))
        .unwrap();
        let line = super::render_metrics(&summary, 80);
        let yellow: Vec<_> = line
            .spans
            .iter()
            .filter(|span| span.style.fg == Some(super::TranscriptTone::Warning.color()))
            .map(|span| span.content.as_ref())
            .collect();
        assert_eq!(yellow, ["37%"]);
    }

    #[test]
    fn settled_metrics_follow_the_reply_and_stay_out_of_copy() {
        let source = "## Final reply\n\nThe work is complete.";
        let mut transcript = Transcript::default();
        transcript.apply(entry(4, 1, json!({"type":"assistant","text":source})), None);
        assert_eq!(
            "↓ Turn 1  Click to go to end",
            transcript.turn_dock(65).unwrap().to_string()
        );
        transcript.apply(entry(5, 1, json!({"type":"turn_summary","turn_summary":{
            "elapsed_ms":65400,"input_tokens":12500,"output_tokens":800,"cache_hit_percent":75.5,"tool_calls":2
        }})), None);
        assert!(rows(&mut transcript, 90).join("\n").contains("2 tools"));
        assert_eq!(
            "↓ Turn 1  Click to go to end   1m 05s · 12.5K in · 800 out · Cache 75.5% · 2 tools",
            transcript.turn_dock(90).unwrap().to_string()
        );
        let narrow = transcript.turn_dock(23).unwrap();
        assert!(narrow.width() <= 23 && narrow.to_string().contains("End   1m 05s"));
    }

    #[test]
    fn interrupted_output_keeps_its_role_and_only_shows_known_counts() {
        let previous = "Previous settled reply";
        let mut transcript = Transcript::default();
        transcript.apply(
            entry(4, 1, json!({"type":"assistant","text":previous})),
            None,
        );
        transcript.apply(entry(8, 2, json!({"type":"status", "status":"interrupted", "execution_id":7,"text":"## Partial result", "turn_summary":{"tool_calls":1}})), Some(7));
        let rendered = rows(&mut transcript, 64);
        let header = rendered
            .iter()
            .position(|line| crate::transcript::tests::card_text(line) == "Interrupted")
            .unwrap();
        let body = rendered
            .iter()
            .position(|line| crate::transcript::tests::card_text(line) == "Partial result")
            .unwrap();
        assert!(header < body);
        assert_eq!(
            "↓ Turn 2  Click to go to end   1 tool",
            transcript.turn_dock(64).unwrap().to_string()
        );
        assert!(transcript.toggle_source());
        let raw = rows(&mut transcript, 64);
        assert!(
            raw.iter()
                .any(|line| crate::transcript::tests::card_text(line) == "## Partial result")
        );
        assert_eq!(
            "↓ Turn 2  Click to go to end   1 tool",
            transcript.turn_dock(64).unwrap().to_string()
        );
    }

    #[test]
    fn older_pages_add_turn_summaries_without_rebasing_the_reader() {
        let mut transcript = Transcript::default();
        transcript.replace_recent(HistoryPage {
            entries: vec![
                entry(8, 2, json!({"type":"assistant","text":"Second reply"})),
                entry(9, 2, json!({"type":"turn_summary","turn_summary":{"elapsed_ms":8000,"tool_calls":3}})),
            ],
            rewind_groups: Vec::new(), next_before: Some(8),
        });
        assert_eq!(
            Some(HistoryRequest::Older(8)),
            transcript.scroll(-30, 60, 8)
        );
        let before = rows(&mut transcript, 60);
        transcript.apply_page(
            HistoryRequest::Older(8),
            HistoryPage {
                entries: vec![
                    entry(2, 1, json!({"type":"assistant","text":"First reply"})),
                    entry(
                        3,
                        1,
                        json!({"type":"turn_summary","turn_summary":{"tool_calls":0}}),
                    ),
                ],
                rewind_groups: Vec::new(),
                next_before: None,
            },
        );
        assert_eq!(before, rows(&mut transcript, 60));
        transcript.scroll(-20, 60, 8);
        assert_eq!(
            "↓ Turn 1  Click to go to end   0 tools",
            transcript.turn_dock(60).unwrap().to_string()
        );
        transcript.show_latest();
        assert_eq!(
            "↓ Turn 2  Click to go to end   8s · 3 tools",
            transcript.turn_dock(60).unwrap().to_string()
        );
    }
}
