use std::ops::Range;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::conversation::address::ConversationAddress;
use crate::event::{EventPayload, StoredEvent};
use crate::tool::{ToolErrorReason, ToolResultEnvelope};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ExecutorObservation {
    pub(crate) canonical_path: PathBuf,
    pub(crate) content_hash: String,
    pub(crate) range: Range<usize>,
    pub(crate) size_bytes: usize,
    pub(crate) complete: bool,
    #[serde(default)]
    pub(crate) source: ExecutorObservationSource,
}

impl ExecutorObservation {
    pub(crate) fn committed_write(result: &ToolResultEnvelope) -> Option<Self> {
        let facts = result.structured.as_ref()?;
        if result.status != "ok"
            || facts["kind"] != "file_write"
            || facts["commit_state"] != "committed"
        {
            return None;
        }
        let size_bytes = usize::try_from(facts["bytes_written"].as_u64()?).ok()?;
        Some(Self {
            canonical_path: PathBuf::from(facts["canonical_path"].as_str()?),
            content_hash: facts["content_hash_after"].as_str()?.to_owned(),
            range: 0..size_bytes,
            size_bytes,
            complete: true,
            source: ExecutorObservationSource::Write,
        })
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ExecutorObservationSource {
    #[default]
    Read,
    Write,
}

pub(crate) struct WriteSnapshot {
    pub(crate) event_id: u64,
    pub(crate) content_hash: String,
    coverage: ReadCoverage,
}

pub(crate) enum EditMatch {
    Visible(usize),
    Uncertain,
}

impl WriteSnapshot {
    pub(crate) fn edit_matches<'a>(
        &self,
        content: &'a str,
        text: &'a str,
    ) -> impl Iterator<Item = EditMatch> + 'a {
        let (visible, possible) = match &self.coverage {
            ReadCoverage::Full => (None, None),
            ReadCoverage::Ranges(spans) => {
                let visible = merged_ranges(spans.iter().filter_map(|span| match span {
                    ObservedSpan::Clipped(_) => None,
                    _ => span.bytes(content),
                }));
                // Include adjacent pages so a match straddling a cut is
                // ambiguous too. Only exact reads can select an occurrence.
                let possible = spans
                    .iter()
                    .any(|span| matches!(span, ObservedSpan::Clipped(_)))
                    .then(|| merged_ranges(spans.iter().filter_map(|span| span.bytes(content))));
                (Some(visible), possible)
            }
        };
        text_matches(content, text, true).filter_map(move |offset| {
            let contains = |ranges: &[Range<usize>]| {
                let index = ranges.partition_point(|range| range.end <= offset);
                ranges
                    .get(index)
                    .is_some_and(|range| offset >= range.start && offset + text.len() <= range.end)
            };
            if visible.as_deref().is_none_or(contains) {
                Some(EditMatch::Visible(offset))
            } else {
                possible
                    .as_deref()
                    .is_some_and(contains)
                    .then_some(EditMatch::Uncertain)
            }
        })
    }
}

enum ReadCoverage {
    Full,
    Ranges(Vec<ObservedSpan>),
}

enum ObservedSpan {
    Bytes(Range<usize>),
    Clipped(Range<usize>),
    Lines { start: usize, len: usize },
}

impl ObservedSpan {
    fn bytes(&self, content: &str) -> Option<Range<usize>> {
        match self {
            Self::Bytes(range) | Self::Clipped(range) => Some(range.clone()),
            Self::Lines { start, len } => {
                let lines = content.split_inclusive('\n');
                let prefix: usize = lines.take(start.checked_sub(1)?).map(str::len).sum();
                Some(prefix..prefix.checked_add(*len)?)
            }
        }
    }
}

pub(crate) enum WriteEvidence<'a> {
    Model {
        conversation: &'a ConversationAddress,
        events: &'a [StoredEvent],
    },
    Executor(&'a [ExecutorObservation]),
}

impl WriteEvidence<'_> {
    pub(crate) fn find(
        &self,
        path: &Path,
        require_full: bool,
        current_hash: &str,
    ) -> WriteSnapshotLookup {
        match self {
            Self::Model {
                conversation,
                events,
            } => find_write_snapshot(events, conversation, path, require_full, current_hash),
            Self::Executor(observations) => {
                find_executor_snapshot(observations, path, require_full, current_hash, true)
            }
        }
    }

    pub(crate) fn find_for_removal(&self, path: &Path, current_hash: &str) -> WriteSnapshotLookup {
        match self {
            Self::Model { .. } => self.find(path, true, current_hash),
            // A script must read the file in this execution or pin its version.
            Self::Executor(observations) => {
                find_executor_snapshot(observations, path, true, current_hash, false)
            }
        }
    }

    pub(crate) fn is_model(&self) -> bool {
        matches!(self, Self::Model { .. })
    }
}

pub(crate) enum WriteSnapshotLookup {
    Found(WriteSnapshot),
    Rejected(ToolErrorReason),
}

pub(crate) fn expected_version(args: &Value) -> Result<Option<&str>, ToolResultEnvelope> {
    let Some(value) = args.get("expected_version") else {
        return Ok(None);
    };
    value.as_str().map(Some).ok_or_else(|| {
        ToolResultEnvelope::error(
            "failed: expected_version must be a string",
            "expected_version must be a content_hash string",
        )
    })
}

pub(crate) fn require_version(
    relative: &str,
    expected: Option<&str>,
    current: Option<&str>,
) -> Result<(), ToolResultEnvelope> {
    if let Some(expected) = expected {
        let matches = current.is_some_and(|current| version_matches(current, expected));
        if !matches {
            return Err(ToolResultEnvelope::error_with_reason(
                format!("failed: expected_version does not match {relative}"),
                format!(
                    "expected_version does not match the current file. Before modifying it, read {relative} again."
                ),
                ToolErrorReason::SnapshotStale,
            ));
        }
    }
    Ok(())
}

pub(super) fn version_matches(current: &str, expected: &str) -> bool {
    current == expected
        || current.strip_prefix("sha256:").is_some_and(|digest| {
            digest.len() == 64
                && digest.eq_ignore_ascii_case(expected.strip_prefix("sha256:").unwrap_or(expected))
        })
}

pub(crate) fn snapshot_stale_error(relative: &str, event_id: u64) -> ToolResultEnvelope {
    let summary = if event_id == 0 {
        format!("failed: {relative} changed since it was read")
    } else {
        format!("failed: {relative} changed since event {event_id}")
    };
    ToolResultEnvelope::error_with_reason(
        summary,
        format!("file changed since it was read; read {relative} again before modifying"),
        ToolErrorReason::SnapshotStale,
    )
}

pub(crate) fn find_covering_read(
    events: &[StoredEvent],
    conversation: &ConversationAddress,
    canonical_path: &Path,
    content_hash: &str,
    start_line: usize,
    line_count: usize,
    rendered: &str,
) -> Option<u64> {
    let canonical_path = canonical_path.to_str()?;
    crate::context::replay::effective_snapshot_events(events, conversation)
        .into_iter()
        .rev()
        .find_map(|event| {
            let EventPayload::ToolResult {
                model_content,
                structured: Some(structured),
                ..
            } = &event.payload
            else {
                return None;
            };
            // Only Context can attest that this exact result is still in the
            // Agent's request. A stored read alone is never proof of visibility.
            (structured["kind"] == "file_content"
                && structured["read_by"] == "model"
                && structured["context_visible"] == true
                && structured["canonical_path"] == canonical_path
                && structured["content_hash"] == content_hash
                && structured["start_line"] == start_line
                && structured["line_count"] == line_count
                && model_content == rendered)
                .then_some(event.id)
        })
}

fn find_write_snapshot(
    events: &[StoredEvent],
    conversation: &ConversationAddress,
    canonical_path: &Path,
    require_full_file: bool,
    current_hash: &str,
) -> WriteSnapshotLookup {
    let canonical_path = canonical_path.to_string_lossy();
    let mut saw_path_snapshot = false;
    let mut stale_snapshot = None;
    let mut current_snapshot: Option<WriteSnapshot> = None;
    let mut current_pages = Vec::new();
    for event in crate::context::replay::effective_snapshot_events(events, conversation)
        .into_iter()
        .rev()
    {
        let EventPayload::ToolResult {
            structured: Some(structured),
            ..
        } = &event.payload
        else {
            continue;
        };
        if structured["read_by"] == "executor"
            || structured["canonical_path"].as_str() != Some(canonical_path.as_ref())
        {
            continue;
        }
        // A native read in the current batch can locate an exact edit. Until
        // Context confirms visibility it cannot supply a whole file, even by
        // filling the final gap between previously admitted pages.
        let locate_edit = !require_full_file && structured["kind"] == "file_content";
        if !locate_edit && structured["context_visible"] != true {
            continue;
        }
        let (content_hash, coverage, event_id) =
            if let Some((_, hash)) = crate::context::replay::supplied_file_version(structured) {
                (hash, ReadCoverage::Full, event.id)
            } else {
                let Some(hash) = structured["content_hash"].as_str() else {
                    continue;
                };
                saw_path_snapshot = true;
                if require_full_file && current_hash == hash {
                    if let Some((range, size)) = model_page_bytes(structured) {
                        current_pages.push((range, size, event.id));
                    }
                }
                let Some(coverage) = model_coverage(structured, require_full_file) else {
                    continue;
                };
                (
                    hash,
                    coverage,
                    structured["read_event_id"].as_u64().unwrap_or(event.id),
                )
            };
        let snapshot = WriteSnapshot {
            event_id,
            content_hash: content_hash.to_owned(),
            coverage,
        };
        if current_hash != content_hash {
            stale_snapshot.get_or_insert(snapshot);
            continue;
        }
        if matches!(snapshot.coverage, ReadCoverage::Full) {
            return WriteSnapshotLookup::Found(snapshot);
        }
        let Some(current) = &mut current_snapshot else {
            current_snapshot = Some(snapshot);
            continue;
        };
        if let (ReadCoverage::Ranges(current), ReadCoverage::Ranges(new)) =
            (&mut current.coverage, snapshot.coverage)
        {
            current.extend(new);
        }
    }
    if let Some(&(_, size, event_id)) = current_pages.first() {
        let ranges = merged_ranges(
            current_pages
                .into_iter()
                .filter_map(|(range, bytes, _)| (bytes == size).then_some(range)),
        );
        if covers_entire_file(&ranges, size) {
            return WriteSnapshotLookup::Found(WriteSnapshot {
                event_id,
                content_hash: current_hash.to_owned(),
                coverage: ReadCoverage::Full,
            });
        }
    }
    if let Some(snapshot) = current_snapshot.or(stale_snapshot) {
        return WriteSnapshotLookup::Found(snapshot);
    }
    let reason = if require_full_file {
        ToolErrorReason::FullSnapshotRequired
    } else if saw_path_snapshot {
        ToolErrorReason::OldTextNotVisible
    } else {
        ToolErrorReason::SnapshotRequired
    };
    WriteSnapshotLookup::Rejected(reason)
}

fn model_page_bytes(structured: &Value) -> Option<(Range<usize>, usize)> {
    if structured["kind"] != "file_content" || structured["read_by"] != "model" {
        return None;
    }
    let raw = visible_snapshot_raw_text(structured)?;
    let start = usize::try_from(structured["start_byte"].as_u64()?).ok()?;
    let end = usize::try_from(structured["end_byte"].as_u64()?).ok()?;
    let size = usize::try_from(structured["size_bytes"].as_u64()?).ok()?;
    (start != end && start.checked_add(raw.len())? == end && end <= size)
        .then_some((start..end, size))
}

fn model_coverage(structured: &Value, require_full: bool) -> Option<ReadCoverage> {
    let prefix = structured["prefix_end_byte"].as_u64();
    let clipped = structured["context_visible"] == false || prefix.is_some();
    if !clipped && structured["is_full_file_snapshot"] == true {
        return Some(ReadCoverage::Full);
    }
    if require_full {
        return None;
    }
    // A match may cross page boundaries. Collect every visible span of the
    // current version before checking occurrences against the merged ranges.
    let span = if clipped {
        let start = usize::try_from(structured["start_byte"].as_u64()?).ok()?;
        let end = usize::try_from(prefix.or_else(|| structured["end_byte"].as_u64())?).ok()?;
        ObservedSpan::Clipped(start..end)
    } else {
        let raw = visible_snapshot_raw_text(structured)?;
        match structured["start_byte"].as_u64() {
            Some(start) => {
                let start = usize::try_from(start).ok()?;
                ObservedSpan::Bytes(start..start.checked_add(raw.len())?)
            }
            None => ObservedSpan::Lines {
                start: usize::try_from(structured["start_line"].as_u64()?).ok()?,
                len: raw.len(),
            },
        }
    };
    let mut spans = vec![span];
    // These ranges can disprove uniqueness, never select a replacement.
    for key in ["end_sample_bytes", "context_evicted"] {
        let Some(range) = structured[key].as_array() else {
            continue;
        };
        let start = usize::try_from(range.first()?.as_u64()?).ok()?;
        let end = usize::try_from(range.get(1)?.as_u64()?).unwrap_or(usize::MAX);
        spans.push(ObservedSpan::Clipped(start..end));
    }
    Some(ReadCoverage::Ranges(spans))
}

fn find_executor_snapshot(
    observations: &[ExecutorObservation],
    canonical_path: &Path,
    require_full: bool,
    current_hash: &str,
    allow_written: bool,
) -> WriteSnapshotLookup {
    let mut reads = observations.iter().filter(|read| {
        read.canonical_path == canonical_path
            && (allow_written || read.source == ExecutorObservationSource::Read)
    });
    let Some(latest) = reads.next_back() else {
        return WriteSnapshotLookup::Rejected(ToolErrorReason::SnapshotRequired);
    };
    let mut current = std::iter::once(latest)
        .chain(reads)
        .filter(|read| read.content_hash == current_hash);
    let Some(head) = current.next() else {
        return WriteSnapshotLookup::Found(WriteSnapshot {
            event_id: 0,
            content_hash: latest.content_hash.clone(),
            coverage: ReadCoverage::Ranges(Vec::new()),
        });
    };
    let mut full = head.complete;
    let ranges = merged_ranges(std::iter::once(head).chain(current).map(|read| {
        full |= read.complete;
        read.range.clone()
    }));
    full |= covers_entire_file(&ranges, head.size_bytes);
    if require_full && !full {
        return WriteSnapshotLookup::Rejected(ToolErrorReason::FullSnapshotRequired);
    }
    WriteSnapshotLookup::Found(WriteSnapshot {
        event_id: 0,
        content_hash: current_hash.to_owned(),
        coverage: if full {
            ReadCoverage::Full
        } else {
            ReadCoverage::Ranges(ranges.into_iter().map(ObservedSpan::Bytes).collect())
        },
    })
}

fn covers_entire_file(ranges: &[Range<usize>], size: usize) -> bool {
    ranges
        .first()
        .is_some_and(|range| range.start == 0 && range.end == size && size != 0)
}

fn merged_ranges(ranges: impl Iterator<Item = Range<usize>>) -> Vec<Range<usize>> {
    let mut ranges = ranges.filter(|range| !range.is_empty()).collect::<Vec<_>>();
    ranges.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for next in ranges {
        match merged.last_mut() {
            Some(previous) if previous.end >= next.start => {
                previous.end = previous.end.max(next.end)
            }
            _ => merged.push(next),
        }
    }
    merged
}

pub(crate) fn text_matches<'a>(
    content: &'a str,
    text: &'a str,
    overlapping: bool,
) -> impl Iterator<Item = usize> + 'a {
    let prefixes = (overlapping && (2..=content.len()).contains(&text.len()))
        .then(|| matching_prefix_lengths(text.as_bytes()))
        .filter(|prefixes| prefixes.last() != Some(&0));
    let mut bytes = content.bytes().enumerate();
    let mut disjoint = content.match_indices(text);
    let mut matched = 0;
    std::iter::from_fn(move || {
        let Some(prefixes) = &prefixes else {
            return disjoint.next().map(|(offset, _)| offset);
        };
        for (index, byte) in bytes.by_ref() {
            matched = extend_match(text.as_bytes(), prefixes, matched, byte);
            if matched == text.len() {
                let offset = index + 1 - matched;
                matched = prefixes[matched - 1];
                return Some(offset);
            }
        }
        None
    })
    .filter(move |&offset| {
        !text.starts_with('\n') || offset == 0 || content.as_bytes()[offset - 1] != b'\r'
    })
}

fn matching_prefix_lengths(text: &[u8]) -> Vec<usize> {
    let mut prefixes = vec![0; text.len()];
    let mut matched = 0;
    for (index, &byte) in text.iter().enumerate().skip(1) {
        matched = extend_match(text, &prefixes, matched, byte);
        prefixes[index] = matched;
    }
    prefixes
}

fn extend_match(text: &[u8], prefixes: &[usize], mut matched: usize, byte: u8) -> usize {
    while matched != 0 && byte != text[matched] {
        matched = prefixes[matched - 1];
    }
    matched + usize::from(byte == text[matched])
}

fn visible_snapshot_raw_text(structured: &Value) -> Option<&str> {
    let raw_text = structured["raw_text"].as_str()?;
    let line_count = structured["line_count"].as_u64()? as usize;
    let visible_len = raw_text
        .split_inclusive('\n')
        .take(line_count)
        .map(str::len)
        .sum();
    raw_text.get(..visible_len)
}
