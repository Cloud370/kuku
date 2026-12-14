use crate::i18n::ui;
#[cfg(windows)]
use std::ffi::OsString;
use std::path::Path;
#[cfg(windows)]
use std::path::{Component, PathBuf, Prefix};
use std::time::Duration;

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub(crate) const TAB: &str = "    ";
const TOKEN_UNITS: [(u64, &str); 3] = [(1_000_000_000, "B"), (1_000_000, "M"), (1_000, "K")];

pub(crate) fn terminal_text(text: &str) -> String {
    let mut safe = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\r' if characters.peek() == Some(&'\n') => {}
            '\n' | '\t' => safe.push(character),
            '\u{0000}'..='\u{001f}' => {
                safe.push(char::from_u32(0x2400 + u32::from(character)).expect("control picture"));
            }
            '\u{007f}' => safe.push('\u{2421}'),
            '\u{0080}'..='\u{009f}' => safe.push('\u{fffd}'),
            _ => safe.push(character),
        }
    }
    safe
}

pub(crate) fn single_line(text: &str) -> String {
    terminal_text(text).replace(['\n', '\t'], " ")
}

pub(crate) fn input_label(source: &kuku_client::InputSource, user: &str) -> String {
    input_heading(source, user).to_string()
}

pub(crate) fn input_heading(
    source: &kuku_client::InputSource,
    user: &str,
) -> ratatui::text::Line<'static> {
    use crate::theme::{ERROR, MODEL, MUTED, SUCCESS, WARNING, emphasis};
    use kuku_client::{DelegationStatus, InputSource};
    use ratatui::{
        style::Style,
        text::{Line, Span},
    };
    let t = ui();
    let (agent, kind, state, request) = match source {
        InputSource::User => return Line::raw(user.to_owned()),
        InputSource::QuestionReply { .. } => return Line::raw(t.shell_answer()),
        InputSource::QuestionDefault { .. } => return Line::raw(t.shell_assumption()),
        InputSource::Host(name) => return Line::raw(format!("Host {}", single_line(name))),
        InputSource::External(name) => return Line::raw(t.history_external(single_line(name))),
        InputSource::Job(id) => return Line::raw(format!("Job {}", single_line(id))),
        InputSource::Agent(agent) => (agent, t.history_message(), None, None),
        InputSource::Delegation { agent, request } => {
            (agent, t.history_task(), None, Some(request))
        }
        InputSource::Result {
            agent,
            request,
            status,
        } => {
            let state = match status {
                DelegationStatus::Completed => (t.history_completed_state(), SUCCESS),
                DelegationStatus::Failed => (t.history_failed_state(), ERROR),
                DelegationStatus::Cancelled => (t.history_cancelled_state(), WARNING),
                DelegationStatus::Withdrawn => (t.history_withdrawn_state(), MUTED),
            };
            (
                agent,
                t.history_delegation_result(),
                Some(state),
                Some(request),
            )
        }
    };
    let secondary = Style::new().fg(MUTED);
    let mut line = Line::from(vec![
        Span::styled(format!("Agent {}", single_line(agent)), emphasis(MODEL)),
        Span::styled(format!(" · {kind}"), secondary),
    ]);
    if let Some((state, color)) = state {
        line.push_span(Span::styled(" · ", secondary));
        line.push_span(Span::styled(state, emphasis(color)));
    }
    if let Some(id) = request {
        line.push_span(Span::styled(format!(" · {}", single_line(id)), secondary));
    }
    line
}

pub(crate) fn single_line_path(path: &Path) -> String {
    #[cfg(windows)]
    let ordinary = ordinary_windows_path(path);
    #[cfg(windows)]
    let path = ordinary.as_deref().unwrap_or(path);
    single_line(&path.to_string_lossy())
}

pub(crate) fn replace_tabs(text: &str) -> String {
    text.replace('\t', TAB)
}

pub(crate) fn cap(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes.min(text.len()))]
}

pub(crate) fn format_elapsed(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let minutes = seconds / 60;
    let hours = minutes / 60;
    let seconds = seconds % 60;
    match (hours, minutes) {
        (0, 0) => format!("{seconds}s"),
        (0, _) => format!("{minutes}m {seconds:02}s"),
        _ => format!("{hours}h {:02}m {seconds:02}s", minutes % 60),
    }
}

/// Recorded durations keep millisecond precision for short operations and round
/// longer durations to the display unit. Live clocks still count whole seconds.
pub(crate) fn format_duration_ms(ms: u64) -> String {
    match ms {
        0..=999 => format!("{ms}ms"),
        1_000..=59_949 => format!("{:.1}s", ms as f64 / 1_000.0),
        _ => format_elapsed(Duration::from_secs(
            ms / 1_000 + u64::from(ms % 1_000 >= 500),
        )),
    }
}

pub(crate) fn compact_token_count(count: u64) -> String {
    let Some((unit, suffix)) = TOKEN_UNITS.into_iter().find(|(unit, _)| *unit <= count) else {
        return count.to_string();
    };
    let whole = count / unit;
    if whole >= 100 {
        return format!("{whole}{suffix}");
    }
    let (precision, scale) = if whole < 10 { (2, 100) } else { (1, 10) };
    let fractional = count % unit / (unit / scale);
    if fractional == 0 {
        return format!("{whole}{suffix}");
    }
    let decimals = format!("{fractional:0precision$}");
    format!("{whole}.{}{suffix}", decimals.trim_end_matches('0'))
}

pub(crate) fn shorten(text: &str, cells: usize) -> String {
    if text.width() <= cells {
        return text.to_owned();
    }
    if cells == 0 {
        return String::new();
    }
    let mut shortened = String::new();
    let mut used = 0;
    for grapheme in text.graphemes(true) {
        used += grapheme.width();
        if used >= cells {
            break;
        }
        shortened.push_str(grapheme);
    }
    shortened.push('…');
    shortened
}

pub(crate) fn shorten_middle(text: &str, width: usize) -> String {
    if text.width() <= width || width < 8 {
        return shorten(text, width);
    }
    let (tail, used) = tail_start(text, width / 2);
    format!("{}{}", shorten(&text[..tail], width - used), &text[tail..])
}

pub(crate) fn with_suffix(text: &str, suffix: &str, width: usize) -> String {
    let separator = " · ";
    let suffix_width = suffix.width();
    if width <= suffix_width + separator.width() {
        return shorten(suffix, width);
    }
    let text = shorten_middle(text, width - suffix_width - separator.width());
    format!("{text}{separator}{suffix}")
}

pub(crate) fn effort_label(effort: Option<&str>) -> String {
    let default = kuku::config::ThinkLevel::ProviderDefault.as_str();
    let Some(effort) = effort.filter(|effort| *effort != default) else {
        return ui().models_default().into();
    };
    let effort = single_line(effort);
    let mut chars = effort.chars();
    chars.next().map_or(effort.clone(), |first| {
        format!("{}{}", first.to_uppercase(), chars.as_str())
    })
}

pub(crate) fn service_tier_label(value: Option<&str>) -> String {
    match value {
        Some("priority" | "fast") => "Fast".into(),
        Some("ultrafast") => "Ultra Fast".into(),
        Some("default" | "standard") => ui().shell_standard().into(),
        None => ui().models_default().into(),
        Some(value) => effort_label(Some(value)),
    }
}

pub(crate) fn tail_start(text: &str, width: usize) -> (usize, usize) {
    let mut used = 0;
    let mut tail = text.len();
    for (offset, grapheme) in text.grapheme_indices(true).rev() {
        let cells = grapheme.width();
        if used + cells > width {
            break;
        }
        used += cells;
        tail = offset;
    }
    (tail, used)
}

#[cfg(windows)]
fn ordinary_windows_path(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    let Component::Prefix(prefix) = components.next()? else {
        return None;
    };
    let mut ordinary = match prefix.kind() {
        Prefix::VerbatimDisk(drive) => PathBuf::from(format!("{}:", char::from(drive))),
        Prefix::VerbatimUNC(server, share) => {
            let mut unc = OsString::from(r"\\");
            unc.push(server);
            unc.push(r"\");
            unc.push(share);
            PathBuf::from(unc)
        }
        Prefix::Disk(_) | Prefix::UNC(_, _) | Prefix::DeviceNS(_) | Prefix::Verbatim(_) => {
            return None;
        }
    };
    ordinary.extend(components);
    Some(ordinary)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::Duration;

    use super::{format_duration_ms, format_elapsed, single_line_path};

    #[test]
    fn agent_history_labels_use_the_current_language_without_changing_ids() {
        use kuku_client::{DelegationStatus, InputSource};
        let result = InputSource::Result {
            agent: "review".into(),
            request: "task-1".into(),
            status: DelegationStatus::Failed,
        };
        crate::i18n::Locale::Zh.using(|| {
            assert_eq!(
                super::input_label(&result, ""),
                "Agent review · 结果 · 失败 · task-1"
            );
        });
        assert_eq!(
            super::input_label(&result, ""),
            "Agent review · Result · failed · task-1"
        );
    }

    #[test]
    fn recorded_durations_round_to_readable_units() {
        for (ms, expected) in [
            (180, "180ms"),
            (5_900, "5.9s"),
            (59_999, "1m 00s"),
            (161_877, "2m 42s"),
            (3_599_900, "1h 00m 00s"),
        ] {
            assert_eq!(expected, format_duration_ms(ms));
        }
    }

    #[test]
    fn elapsed_keeps_whole_seconds_and_pads_groups() {
        for (ms, expected) in [
            (999, "0s"),
            (8_999, "8s"),
            (65_000, "1m 05s"),
            (3_954_999, "1h 05m 54s"),
        ] {
            assert_eq!(expected, format_elapsed(Duration::from_millis(ms)));
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_display_simplifies_only_verbatim_disks_and_unc() {
        let cases = [
            (r"\\?\C:\my workspace", r"C:\my workspace"),
            (r"\\?\UNC\server\share\project", r"\\server\share\project"),
            (r"\\.\pipe\kuku", r"\\.\pipe\kuku"),
            (r"\\?\Volume{volume}\project", r"\\?\Volume{volume}\project"),
        ];
        for (original, expected) in cases {
            assert_eq!(expected, single_line_path(Path::new(original)));
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_path_display_keeps_literal_backslashes() {
        let path = r"/workspace/\\?\C:\real-name";
        assert_eq!(path, single_line_path(Path::new(path)));
    }
}
