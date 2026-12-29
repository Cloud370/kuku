//! Measurements from the selected Agent's snapshot, independent of scroll position.
use kuku_client::UsageTotals;
use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Color, Style},
};
use unicode_width::UnicodeWidthStr;

use crate::{
    app::App,
    i18n::ui,
    statusline::{compact_cost, rate_value},
    text::compact_token_count,
    theme::{ACCENT, MUTED, SURFACE_TEXT, TURN_RULE, USAGE, WARNING, emphasis},
};

pub(super) fn render(frame: &mut Frame<'_>, app: &App, area: Rect) {
    let usage = app.pane().snapshot.as_ref().map(|s| &s.agent.usage);
    draw(frame.buffer_mut(), area, usage);
}

fn draw(buffer: &mut Buffer, area: Rect, usage: Option<&UsageTotals>) {
    let area = area.intersection(buffer.area);
    let mut rows = area.rows();
    let Some(first) = rows.next() else { return };
    let context = usage.and_then(|u| u.latest_context.as_ref());
    let percent = context.and_then(|sample| sample.percent());
    let color = if percent.is_some_and(|p| p >= 100.0) {
        WARNING
    } else {
        ACCENT
    };
    let counts = context.map(|sample| {
        let limit = sample.input_limit_tokens.filter(|n| *n > 0).map(u64::from);
        (sample.input_tokens, limit)
    });
    metric(
        buffer,
        first,
        ui().shell_context(),
        counts,
        percent.map(percentage),
        color,
    );

    if area.height >= 3
        && let Some(bar) = rows.next()
    {
        let filled = (percent.unwrap_or_default().clamp(0.0, 100.0) * f64::from(bar.width) / 100.0)
            .round() as u16;
        let track = if percent.is_some() { "─" } else { "┄" };
        for x in bar.x..bar.right() {
            let (glyph, fg) = if x - bar.x < filled {
                ("━", color)
            } else {
                (track, TURN_RULE)
            };
            buffer[(x, bar.y)].set_symbol(glyph).set_fg(fg);
        }
    }
    if let Some(row) = rows.next() {
        let hit = usage.and_then(UsageTotals::cache_hit_percent);
        metric(
            buffer,
            row,
            ui().shell_cache_rate(),
            None,
            hit.map(percentage),
            SURFACE_TEXT,
        );
    }
    if let Some(row) = rows.next() {
        let speed = usage
            .and_then(UsageTotals::average_output_tokens_per_second)
            .map(rate_value);
        metric(buffer, row, ui().shell_rate(), None, speed, USAGE);
    }
    if let Some(row) = rows.next() {
        let t = ui();
        let (wait, color) = if let Some(wait) = usage.and_then(UsageTotals::average_ttft) {
            (first_output_wait(wait), USAGE)
        } else if usage.is_some_and(|u| {
            u.latest_request.is_some() || u.latest_context.is_some() || u.measured_elapsed_us > 0
        }) {
            (t.sidebar_ttft_unrecorded().to_owned(), MUTED)
        } else {
            (t.sidebar_ttft_pending().to_owned(), MUTED)
        };
        metric(buffer, row, t.sidebar_usage_ttft(), None, Some(wait), color);
    }
    if let Some(row) = rows.next() {
        let cost = usage
            .filter(|u| u.costs.reported_requests > 0)
            .and_then(|u| {
                // Only provider reports count here. Estimates also leave the total incomplete.
                let missing = u.model_requests.saturating_sub(u.costs.reported_requests);
                compact_cost(u.costs.reported_nanodollars, 0, missing)
            });
        metric(buffer, row, ui().sidebar_usage_cost(), None, cost, USAGE);
    }
}

fn percentage(percent: f64) -> String {
    format!("{percent:.0}%")
}

fn first_output_wait(wait: std::time::Duration) -> String {
    match wait.as_millis() {
        0 => "<1 ms".into(),
        1..=999 => format!("{:.0} ms", wait.as_secs_f64() * 1000.0),
        _ => format!("{:.2} s", wait.as_secs_f64()),
    }
}

fn metric(
    buffer: &mut Buffer,
    row: Rect,
    label: &str,
    counts: Option<(u64, Option<u64>)>,
    value: Option<String>,
    color: Color,
) {
    let muted = Style::new().fg(MUTED);
    let style = if value.is_some() {
        emphasis(color)
    } else {
        muted
    };
    let value = value.as_deref().unwrap_or("—");
    let width = usize::from(row.width);
    let left = width.saturating_sub(value.width());
    buffer.set_stringn(row.x + left as u16, row.y, value, width, style);
    buffer.set_stringn(row.x, row.y, label, left.saturating_sub(1), muted);

    let Some((used, limit)) = counts else { return };
    let room = left.saturating_sub(label.width() + 2);
    let mut detail = compact_token_count(used);
    if let Some(limit) = limit {
        let limit = compact_token_count(limit);
        let gap = if detail.width() + limit.width() + 3 <= room {
            " / "
        } else {
            "/"
        };
        detail.push_str(gap);
        detail.push_str(&limit);
    }
    if detail.width() <= room {
        let gap = if detail.width() < room { 2 } else { 1 };
        let x = row.x + (left - detail.width() - gap) as u16;
        buffer.set_string(x, row.y, detail, Style::new().fg(USAGE));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Locale;

    fn measured() -> UsageTotals {
        UsageTotals {
            latest_context: Some(kuku::ContextUsage {
                input_tokens: 12_000,
                input_limit_tokens: Some(128_000),
            }),
            model_requests: 3,
            input_tokens: Some(80_000),
            cache_measured_read_tokens: 30_000,
            cache_measured_input_tokens: 40_000,
            measured_output_tokens: 369,
            measured_elapsed_us: 3_000_000,
            ttft_total_us: 1_234_000,
            ttft_requests: 2,
            ..UsageTotals::default()
        }
    }

    fn row(buffer: &Buffer, y: u16) -> String {
        (0..buffer.area.width)
            .map(|x| buffer[(x, y)].symbol())
            .collect()
    }

    #[test]
    fn two_rows_keep_context_and_paired_cache_samples_in_both_locales() {
        for locale in [Locale::En, Locale::Zh] {
            locale.using(|| {
                let area = Rect::new(2, 1, 24, 2);
                let mut buffer = Buffer::empty(Rect::new(0, 0, 28, 4));
                draw(&mut buffer, area, Some(&measured()));
                assert!(row(&buffer, 1).ends_with("12K / 128K  9%  "));
                assert!(row(&buffer, 2).ends_with(" 75%  "));
                assert!(!row(&buffer, 2).contains('/'));
                assert_eq!(
                    buffer[(2, 1)].symbol(),
                    if locale == Locale::En { "C" } else { "上" }
                );
                assert_eq!(
                    buffer[(2, 2)].symbol(),
                    if locale == Locale::En { "C" } else { "缓" }
                );
                assert!(row(&buffer, 0).trim().is_empty());
                assert!(row(&buffer, 3).trim().is_empty());
            });
        }
    }

    #[test]
    fn missing_and_over_limit_samples_are_distinct_from_zero() {
        let area = Rect::new(0, 0, 24, 3);
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, None);
        assert!(row(&buffer, 0).ends_with('—'));
        assert_eq!(row(&buffer, 1), "┄".repeat(24));
        assert!(row(&buffer, 2).ends_with('—'));

        let mut usage = measured();
        usage.latest_context.as_mut().unwrap().input_limit_tokens = Some(10_000);
        usage.cache_measured_read_tokens = 0;
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, Some(&usage));
        assert!(row(&buffer, 0).ends_with("120%"));
        assert_eq!(row(&buffer, 1), "━".repeat(24));
        assert_eq!(buffer[(23, 1)].fg, WARNING);
        assert!(row(&buffer, 2).ends_with(" 0%"));
    }

    #[test]
    fn narrow_panel_tightens_counts_and_does_not_infer_missing_measurements() {
        let area = Rect::new(0, 0, 24, 5);
        let mut usage = measured();
        usage.latest_context = Some(kuku::ContextUsage {
            input_tokens: 98_765,
            input_limit_tokens: Some(99_999),
        });
        usage.cache_measured_input_tokens = 0;
        usage.cache_measured_read_tokens = 0;
        usage.cache_read_input_tokens = Some(40_000);
        usage.measured_elapsed_us = 0;
        usage.ttft_requests = 0;
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, Some(&usage));
        assert!(row(&buffer, 0).ends_with("98.7K/99.9K  99%"));
        assert!(row(&buffer, 2).ends_with('—'));
        assert!(row(&buffer, 3).ends_with('—'));
        assert!(row(&buffer, 4).ends_with("Not recorded"));
    }

    #[test]
    fn first_output_wait_distinguishes_pending_unrecorded_and_measured_history() {
        for locale in [Locale::En, Locale::Zh] {
            locale.using(|| {
                let area = Rect::new(0, 0, 24, 5);
                let display = |usage: &UsageTotals| {
                    let mut buffer = Buffer::empty(area);
                    draw(&mut buffer, area, Some(usage));
                    row(&buffer, 4).replace(' ', "")
                };
                let mut usage = UsageTotals {
                    model_requests: 1,
                    ..UsageTotals::default()
                };
                let (pending, unrecorded) = if locale == Locale::Zh {
                    ("待测", "未记录")
                } else {
                    ("Pending", "Notrecorded")
                };
                assert!(display(&usage).ends_with(pending));
                usage.measured_elapsed_us = 9_966_906;
                assert!(display(&usage).ends_with(unrecorded));
                usage.model_requests += 1;
                usage.ttft_requests = 1;
                usage.ttft_total_us = 355_000;
                assert!(display(&usage).ends_with("355ms"));
            });
        }
    }

    #[test]
    fn tall_panel_shows_effective_speed_mean_wait_and_only_reported_agent_cost() {
        let area = Rect::new(0, 0, 32, 6);
        let mut usage = measured();
        usage.costs.estimated_requests = 2;
        usage.costs.estimated_nanodollars = 5_000_000;
        let mut buffer = Buffer::empty(area);
        draw(&mut buffer, area, Some(&usage));
        assert_eq!(row(&buffer, 1), format!("━━━{}", "─".repeat(29)));
        assert!(row(&buffer, 3).contains("TPS"));
        assert!(row(&buffer, 3).ends_with("123.0"));
        assert!(row(&buffer, 4).contains("TTFT"));
        assert!(row(&buffer, 4).ends_with("617 ms"));
        assert!(row(&buffer, 5).ends_with('—'));

        usage.costs.reported_requests = 1;
        usage.costs.reported_nanodollars = 12_000_000;
        draw(&mut buffer, area, Some(&usage));
        assert!(row(&buffer, 5).ends_with("≥$0.012"));
        assert_eq!(
            "<1 ms",
            first_output_wait(std::time::Duration::from_micros(23))
        );
        assert_eq!(
            "1.23 s",
            first_output_wait(std::time::Duration::from_millis(1234))
        );
    }
}
