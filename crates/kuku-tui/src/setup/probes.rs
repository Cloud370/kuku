use crate::i18n::ui;
use std::collections::HashMap;

use kuku::adapter::{
    ModelTrial, Probe, ProbeBatch, ProbeProgress, ProbeResult, ProbeRow, ReasoningCheck,
    ReasoningCheckResult, RequestCost,
};
use kuku::config::ProviderProxy;
use kuku::event::ModelStopReason;
use kuku::{Error, ProviderFailureKind};
use ratatui::Frame;
use ratatui::layout::Rect;

use crate::text::shorten_middle;
use crate::theme::{ACCENT, MUTED, SUCCESS, WARNING};

use super::models::protocol_label;
use super::ui::line;

fn check_label(probe: &Probe) -> String {
    match probe {
        Probe::Catalog(target) => format!("GET {}", display_url(&target.url)),
        Probe::ApiType { candidates, .. } if candidates.len() == 1 => {
            protocol_label(candidates[0]).into()
        }
        Probe::ApiType { .. } => ui().setup_api_type().into(),
        Probe::Quotes { .. } => ui().setup_pricing().into(),
        Probe::Thinking { check, .. } => match check {
            ReasoningCheck::Discover => ui().setup_find_efforts().into(),
            ReasoningCheck::Level(level) => ui().setup_thinking_level(level.to_string()),
        },
        Probe::Trial { check, .. } => match check {
            ModelTrial::Text {
                effort: Some(effort),
                ..
            } => ui().setup_text_test(effort.to_string()),
            ModelTrial::Text { .. } => ui().setup_reply().into(),
            ModelTrial::ImageInput { .. } => ui().action_image().into(),
            ModelTrial::Tools { .. } => ui().setup_tools_test().into(),
        },
    }
}

fn label_for(probe: &Probe) -> String {
    let check = check_label(probe);
    match probe.model() {
        Some(model) => format!("{check} · {model}"),
        None => check,
    }
}

pub(super) fn display_url(value: &str) -> String {
    url::Url::parse(value).map_or_else(
        |_| ui().setup_invalid_address().into(),
        |mut url| {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            url.set_query(None);
            url.set_fragment(None);
            url.into()
        },
    )
}

pub(super) fn render(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    heading: &str,
    proxy: &ProviderProxy,
    batch: &ProbeBatch,
    visible: std::ops::Range<usize>,
) {
    render_heading(frame, area, row, heading, proxy, &progress(batch));
    *row += 1;
    for request in batch.rows().iter().skip(visible.start).take(visible.len()) {
        let (label, mut detail, color) = probe_detail(&request.probe, &request.progress);
        if let ProbeProgress::Finished(elapsed, _) = request.progress {
            detail = format!("{:.1}s · {detail}", elapsed.as_secs_f64());
        }
        if let Some(models) = &request.cached_models {
            if !matches!(request.progress, ProbeProgress::Finished(_, Ok(_))) {
                detail = ui().setup_cached(models.len(), detail.to_string());
            }
        }
        line(
            frame,
            area,
            row,
            &format!("{label} {}", label_for(&request.probe)),
            color,
        );
        line(frame, area, row, &format!("  {detail}"), MUTED);
    }
}

fn render_heading(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    heading: &str,
    proxy: &ProviderProxy,
    progress: &str,
) {
    line(frame, area, row, &format!("{heading} · {progress}"), ACCENT);
    if let ProviderProxy::Explicit { url, .. } = proxy {
        line(
            frame,
            area,
            row,
            &ui().setup_proxy_name(display_url(url)),
            MUTED,
        );
    }
}

pub(super) fn render_test_table(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    proxy: &ProviderProxy,
    batch: &ProbeBatch,
    scroll: usize,
) {
    let summary = if batch.pending() {
        activity_summary(batch)
    } else {
        progress(batch)
    };
    render_heading(frame, area, row, ui().setup_tests(), proxy, &summary);
    *row += 1;
    let rows = group_by_model(batch);
    let visible = visible_tests(&rows, scroll, area.height.saturating_sub(*row + 3));
    let check_width = 23;
    let time_width = if area.width >= 78 { 8 } else { 0 };
    let check_area = Rect::new(area.x, area.y, check_width, area.height);
    let detail_area = Rect::new(
        area.x + check_width,
        area.y,
        area.width.saturating_sub(check_width + time_width),
        area.height,
    );
    let mut previous = None;
    for (index, request) in rows
        .iter()
        .enumerate()
        .skip(visible.start)
        .take(visible.len())
    {
        let model = request.probe.model().unwrap_or(ui().setup_connection());
        if previous != Some(model) {
            line(
                frame,
                area,
                row,
                &shorten_middle(model, usize::from(area.width)),
                ACCENT,
            );
            previous = Some(model);
        }
        let (mark, detail, color) = probe_detail(&request.probe, &request.progress);
        let check = shorten_middle(&check_label(&request.probe), usize::from(check_width - 3));
        let mut check_row = *row;
        let highlighted = index == scroll && review_reason(request).is_some();
        let (marker, check_color) = if highlighted {
            ("› ", WARNING)
        } else {
            ("  ", MUTED)
        };
        line(
            frame,
            check_area,
            &mut check_row,
            &format!("{marker}{check}"),
            check_color,
        );
        if time_width > 0 {
            if let ProbeProgress::Finished(elapsed, _) = request.progress {
                let time_area =
                    Rect::new(area.right() - time_width, area.y, time_width, area.height);
                let mut time_row = *row;
                let time = format!("{:.1}s", elapsed.as_secs_f64());
                line(
                    frame,
                    time_area,
                    &mut time_row,
                    &format!("{time:>8}"),
                    MUTED,
                );
            }
        }
        let detail = shorten_middle(&format!("{mark} {detail}"), usize::from(detail_area.width));
        line(frame, detail_area, row, &detail, color);
        if let Some((expected, observed)) = image_mismatch(request) {
            for note in [
                format!("    {}", ui().setup_expected(expected.join(", "))),
                format!("    {}", ui().setup_got(observed.join(", "))),
            ] {
                line(frame, area, row, &note, MUTED);
            }
        }
    }
}

fn group_by_model(batch: &ProbeBatch) -> Vec<&ProbeRow> {
    let mut models = HashMap::new();
    let mut rows = batch.selected_rows().collect::<Vec<_>>();
    for request in &rows {
        let index = models.len();
        models.entry(request.probe.model()).or_insert(index);
    }
    rows.sort_by_key(|request| {
        let check = match &request.probe {
            Probe::ApiType { .. } => 0,
            Probe::Trial {
                check: ModelTrial::Text { .. },
                ..
            } => 1,
            Probe::Trial {
                check: ModelTrial::ImageInput { .. },
                ..
            } => 2,
            Probe::Thinking { .. } => 3,
            _ => 4,
        };
        (models[&request.probe.model()], check)
    });
    rows
}

fn image_mismatch(request: &ProbeRow) -> Option<(&[String; 4], &[String])> {
    let ProbeProgress::Finished(_, Ok(ProbeResult::Trial(trial))) = &request.progress else {
        return None;
    };
    let expected = trial
        .expected_colors
        .as_ref()
        .filter(|_| trial.image_match == Some(false) && !trial.observed_colors.is_empty())?;
    Some((expected, &trial.observed_colors))
}

fn visible_tests(rows: &[&ProbeRow], scroll: usize, lines: u16) -> std::ops::Range<usize> {
    let height = |request: &ProbeRow| 1 + 2 * u16::from(image_mismatch(request).is_some());
    let mut start = scroll.min(rows.len().saturating_sub(1));
    let mut end = start;
    let mut used = 0;
    while let Some(request) = rows.get(end) {
        let heading = end == start || rows[end - 1].probe.model() != request.probe.model();
        let required = height(request) + u16::from(heading);
        if used + required > lines {
            break;
        }
        end += 1;
        used += required;
    }
    while end == rows.len() && start > 0 {
        let previous = rows[start - 1];
        let heading = rows[start].probe.model() != previous.probe.model();
        let required = height(previous) + u16::from(heading);
        if used + required > lines {
            break;
        }
        start -= 1;
        used += required;
    }
    start..end
}

pub(super) fn progress(batch: &ProbeBatch) -> String {
    let completed = batch
        .selected_rows()
        .filter(|row| finished(&row.progress))
        .count();
    ui().setup_finished(completed.to_string(), batch.selected_rows().count())
}

fn activity_counts(batch: &ProbeBatch) -> [usize; 4] {
    let mut counts = [0; 4];
    for row in batch.selected_rows() {
        let stage = match row.progress {
            ProbeProgress::Finished(..) => 0,
            ProbeProgress::Canceled { .. } => continue,
            ProbeProgress::Waiting(_) => 1,
            ProbeProgress::Queued => 2,
            ProbeProgress::RetryWaiting { .. } => 3,
        };
        counts[stage] += 1;
    }
    counts
}

fn activity_summary(batch: &ProbeBatch) -> String {
    let [done, running, queued, waiting] = activity_counts(batch);
    ui().setup_queue(
        format!("{done:>2}"),
        format!("{running:>2}"),
        format!("{queued:>2}"),
        format!("{waiting:>2}"),
    )
}

pub(super) fn review_status(batch: &ProbeBatch) -> String {
    if batch.pending() {
        let [done, running, queued, waiting] = activity_counts(batch);
        [
            (done, "done"),
            (running, "running"),
            (queued, "queued"),
            (waiting, "waiting"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!("{count} {label}"))
        .collect::<Vec<_>>()
        .join(" · ")
    } else {
        progress(batch)
    }
}

pub(super) fn review_detail_hint(batch: &ProbeBatch) -> Option<&'static str> {
    let mut reasons = batch.selected_rows().filter_map(review_reason);
    let reason = reasons.next()?;
    if reasons.next().is_none() {
        Some(reason)
    } else {
        Some(ui().setup_details())
    }
}

pub(super) fn first_check_to_review(batch: &ProbeBatch) -> Option<usize> {
    group_by_model(batch)
        .iter()
        .position(|request| review_reason(request).is_some())
}

pub(super) fn finished(progress: &ProbeProgress) -> bool {
    matches!(
        progress,
        ProbeProgress::Finished(..) | ProbeProgress::Canceled { .. }
    )
}

pub(super) fn timed_out(progress: &ProbeProgress) -> bool {
    matches!(
        progress,
        ProbeProgress::Finished(
            _,
            Err(Error::Provider {
                kind: ProviderFailureKind::Timeout,
                ..
            })
        )
    )
}

fn review_reason(row: &ProbeRow) -> Option<&'static str> {
    match &row.progress {
        progress if timed_out(progress) => Some(ui().setup_timeout()),
        ProbeProgress::Finished(_, Ok(ProbeResult::Trial(trial)))
            if trial.image_match == Some(false) =>
        {
            Some(ui().setup_image_unverified())
        }
        ProbeProgress::Finished(_, Ok(ProbeResult::Trial(trial))) if !trial.text_returned => {
            Some(ui().setup_no_text())
        }
        ProbeProgress::Finished(_, Ok(ProbeResult::ApiType(evidence)))
            if !evidence.trial.text_returned =>
        {
            Some(ui().setup_no_text())
        }
        ProbeProgress::Finished(_, Err(_)) => Some(ui().setup_request_failed()),
        _ => None,
    }
}

pub(super) fn cost_summary(batch: &ProbeBatch) -> Option<String> {
    let (mut reported, mut estimated, mut unknown) = (None, None, 0);
    for row in batch.rows() {
        if !matches!(
            row.probe,
            Probe::Trial { .. } | Probe::ApiType { .. } | Probe::Thinking { .. }
        ) {
            continue;
        }
        let trial = match &row.progress {
            ProbeProgress::Finished(_, Ok(ProbeResult::Trial(trial))) => trial.as_ref(),
            ProbeProgress::Finished(_, Ok(ProbeResult::ApiType(evidence))) => &evidence.trial,
            ProbeProgress::Finished(
                _,
                Ok(ProbeResult::Thinking(
                    ReasoningCheckResult::Accepted(trial)
                    | ReasoningCheckResult::Candidates {
                        trial: Some(trial), ..
                    },
                )),
            ) => trial.as_ref(),
            ProbeProgress::Finished(_, Err(_)) | ProbeProgress::Canceled { sent: true } => {
                unknown += 1;
                continue;
            }
            _ => continue,
        };
        for cost in std::iter::once(&trial.cost).chain(trial.continuation_cost.as_ref()) {
            match cost {
                RequestCost::Reported { .. } => {
                    *reported.get_or_insert(0.0) += cost.usd().unwrap_or_default()
                }
                RequestCost::Estimated { .. } => {
                    *estimated.get_or_insert(0.0) += cost.usd().unwrap_or_default()
                }
                RequestCost::Unknown => unknown += 1,
            }
        }
    }
    let mut parts = Vec::new();
    if let Some(amount) = reported {
        parts.push(ui().setup_reported_price(format!("{amount:.7}")));
    }
    if let Some(amount) = estimated {
        parts.push(ui().setup_estimated_price(format!("{amount:.7}")));
    }
    if unknown > 0 {
        parts.push(if parts.is_empty() {
            ui().setup_unknown().into()
        } else {
            ui().setup_unknown_count(unknown.to_string())
        });
    }
    (!parts.is_empty()).then(|| ui().setup_cost(parts.join(" · ")))
}

pub(super) fn seconds_until(until: std::time::Instant) -> u64 {
    until
        .saturating_duration_since(std::time::Instant::now())
        .as_secs_f64()
        .ceil() as u64
}

fn probe_detail(
    probe: &Probe,
    progress: &ProbeProgress,
) -> (&'static str, String, ratatui::style::Color) {
    match progress {
        progress if timed_out(progress) => ("!", ui().setup_timeout().into(), WARNING),
        ProbeProgress::Queued => ("·", ui().setup_queued().into(), MUTED),
        ProbeProgress::Waiting(started) => (
            "…",
            ui().setup_testing_time_detail(format!("{:.1}", started.elapsed().as_secs_f64())),
            ACCENT,
        ),
        ProbeProgress::RetryWaiting { until, sent } => {
            let verb = if *sent {
                ui().setup_retry()
            } else {
                ui().setup_start()
            };
            (
                "…",
                ui().setup_start_in(verb.to_string(), seconds_until(*until)),
                WARNING,
            )
        }
        ProbeProgress::Canceled { sent } => (
            "–",
            if *sent {
                ui().setup_stopped_probe()
            } else {
                ui().setup_cancelled()
            }
            .into(),
            MUTED,
        ),
        ProbeProgress::Finished(_, result) => match result {
            Ok(ProbeResult::Catalog(models)) if models.is_empty() => {
                ("!", ui().setup_no_models().into(), WARNING)
            }
            Ok(ProbeResult::Catalog(models)) => {
                ("✓", ui().setup_found_models(models.len()), SUCCESS)
            }
            Ok(ProbeResult::ApiType(evidence)) => {
                let api = protocol_label(evidence.format);
                if evidence.trial.text_returned {
                    ("✓", api.into(), SUCCESS)
                } else {
                    let status = if evidence.trial.observed_reasoning {
                        ui().setup_thinking_only()
                    } else {
                        ui().setup_empty_reply()
                    };
                    ("!", format!("{api} · {status}"), WARNING)
                }
            }
            Ok(ProbeResult::Thinking(result)) => match result {
                ReasoningCheckResult::Candidates {
                    values, declared, ..
                } => {
                    let count = values.len();
                    let detail = if *declared {
                        ui().setup_api_count(count)
                    } else {
                        ui().setup_common_count(count)
                    };
                    ("✓", detail, SUCCESS)
                }
                ReasoningCheckResult::Accepted(trial) => {
                    let detail = if let Some(reported) = &trial.reported_effort {
                        ui().setup_reported(crate::text::single_line(reported))
                    } else if trial.observed_reasoning {
                        ui().setup_reasoned().into()
                    } else {
                        ui().setup_usable().into()
                    };
                    ("✓", detail, SUCCESS)
                }
                ReasoningCheckResult::Rejected(_) => ("–", ui().probe_rejected().into(), WARNING),
            },
            Ok(ProbeResult::Quotes(quotes)) => {
                let example = match probe {
                    Probe::Quotes {
                        connection,
                        service_tier,
                        ..
                    } => kuku::adapter::route_quote_for_display(
                        quotes,
                        connection.options.routing.as_ref(),
                        service_tier.as_deref(),
                    ),
                    _ => None,
                };
                match example {
                    Some(quote) => {
                        let pricing = quote.rates.input.zip(quote.rates.output).map_or_else(
                            || ui().setup_no_rate().into(),
                            |(input, output)| {
                                ui().setup_per_million(input.to_string(), output.to_string())
                            },
                        );
                        (
                            "✓",
                            ui().setup_routes_price(
                                quote.tag.as_str(),
                                pricing.as_str(),
                                quotes.len(),
                            ),
                            SUCCESS,
                        )
                    }
                    None => ("✓", ui().setup_routes(quotes.len()), SUCCESS),
                }
            }
            Ok(ProbeResult::Trial(trial)) => {
                if let Some(verified) = trial.tool_round_trip {
                    return if verified {
                        ("✓", ui().setup_verified_tool().into(), SUCCESS)
                    } else {
                        ("!", ui().setup_unverified_tool().into(), WARNING)
                    };
                }
                let detail = match trial.image_match {
                    Some(true) => ui().setup_verified().into(),
                    Some(false) => {
                        let reason = if trial.stop_reason == Some(ModelStopReason::Length) {
                            ui().setup_limit()
                        } else if !trial.text_returned && trial.observed_reasoning {
                            ui().setup_thinking_only()
                        } else if !trial.text_returned {
                            ui().setup_empty()
                        } else if trial.observed_colors.is_empty() {
                            ui().setup_no_colors()
                        } else {
                            ui().setup_colors()
                        };
                        ui().setup_not_verified(reason)
                    }
                    None if !trial.text_returned
                        && trial.stop_reason == Some(ModelStopReason::Length) =>
                    {
                        ui().setup_hit_limit().into()
                    }
                    None if !trial.text_returned && trial.observed_reasoning => {
                        ui().setup_thought_only().into()
                    }
                    None if !trial.text_returned => ui().setup_no_answer().into(),
                    None => match &trial.reported_effort {
                        Some(effort) => ui().setup_level(effort),
                        None if trial.observed_reasoning => ui().setup_no_level().into(),
                        None => ui().setup_received().into(),
                    },
                };
                let detail = match probe {
                    Probe::Trial {
                        connection,
                        check: ModelTrial::Text { service_tier, .. },
                        ..
                    } if connection.options.subscription.is_some()
                        && matches!(
                            service_tier.as_deref(),
                            Some("fast" | "priority" | "ultrafast")
                        ) =>
                    {
                        let speed = trial
                            .provider_report
                            .as_ref()
                            .and_then(|report| report.service_tier.as_deref())
                            .map_or_else(
                                || ui().setup_no_speed().into(),
                                |tier| ui().setup_time(crate::text::service_tier_label(Some(tier))),
                            );
                        format!("{speed} · {detail}")
                    }
                    _ => detail,
                };
                if trial.image_match == Some(false) || !trial.text_returned {
                    ("!", detail, WARNING)
                } else {
                    ("✓", detail, SUCCESS)
                }
            }
            Err(error) if matches!(probe, Probe::Thinking { .. }) => (
                "!",
                ui().setup_no_data(crate::text::shorten_middle(
                    &crate::text::single_line(&error.to_string()),
                    18,
                )),
                WARNING,
            ),
            Err(error) => ("!", crate::text::single_line(&error.to_string()), WARNING),
        },
    }
}
