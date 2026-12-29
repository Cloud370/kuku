use std::borrow::Cow;
use std::cmp::Reverse;
use std::fmt::Write;
use std::fs;
use std::io;
use std::path::Path;
use std::time::SystemTime;

use serde::Serialize;
use serde_json::Value;

use crate::WorkspaceIoLimits;
use crate::tool::ToolResultEnvelope;

use super::common::{
    FileCancellation, FileGlob, FileScope, IoLimit, ScanDeadline, WorkspaceFiles, charge_entry,
    ensure_active, file_read_error, is_cancellation, is_default_excluded_dir, is_io_limit,
    optional_positive_usize, page_footer, page_path, path_literal, plural, relative_path,
    resolve_path, verify_directory, workspace_path_blocked,
};

mod preview;
mod scan;
mod workspace_scan;

use preview::ContextPreview;
use scan::FileSearch;
use workspace_scan::{ScanStats, UncheckedFile, WorkspaceScan};

const SEARCH_MATCH_BYTES: usize = 80_000;
const PAGE_NOTICE_BYTES: usize = 384;
const COUNT_NOTICE_BYTES: usize = 512;
const MAX_SEARCH_LINE_CHARS: usize = 500;
const NO_MATCHES: &str = "No matches in the searched files.";
const NO_FILES: &str = "No files searched.";

fn file_row(path: &str) -> Cow<'_, str> {
    match path {
        NO_MATCHES | NO_FILES => Cow::Owned(path_literal(path)),
        _ => page_path(path),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchView {
    Files,
    Lines,
    Count,
}

struct CollectedFile {
    relative: String,
    original: Option<Box<Path>>,
    modified: Option<SystemTime>,
}

impl CollectedFile {
    fn path(&self) -> &Path {
        self.original
            .as_deref()
            .unwrap_or(Path::new(&self.relative))
    }
}

#[derive(Serialize)]
struct SearchMatch {
    path: String,
    line_number: usize,
    line: String,
    line_truncated: bool,
}

impl SearchMatch {
    // Include JSON escaping and delimiters when sharing the page with context.
    fn structured_bytes(&self) -> usize {
        serde_json::to_string(self)
            .expect("serialize search line")
            .len()
            + 2
    }
}

#[derive(Serialize)]
struct FileCount {
    path: String,
    match_count: usize,
}

struct SearchPage {
    offset: usize,
    limit: usize,
    view: SearchView,
    body_budget: usize,
    progress: SearchProgress,
    matches: Vec<SearchMatch>,
    counts: Vec<FileCount>,
}

#[derive(Clone, Copy, Default)]
struct SearchProgress {
    total: usize,
    files: usize,
    body_bytes: usize,
    match_bytes: usize,
    full: bool,
}

impl SearchPage {
    fn new(offset: usize, limit: usize, view: SearchView, body_budget: usize) -> Self {
        Self {
            offset,
            limit,
            view,
            body_budget,
            progress: SearchProgress::default(),
            matches: Vec::new(),
            counts: Vec::new(),
        }
    }

    fn matched(
        &mut self,
        path: &str,
        line_number: usize,
        source: &str,
        regex: &regex::Regex,
    ) -> bool {
        self.progress.total += 1;
        if self.view == SearchView::Lines
            && !self.progress.full
            && self.progress.total > self.offset
            && self.matches.len() < self.limit
        {
            let prefix = line_row_bytes(path, line_number);
            let line = match_excerpt(source, self.body_budget.saturating_sub(prefix), regex);
            self.push_match(
                SearchMatch {
                    path: path.to_owned(),
                    line_number,
                    line_truncated: line != source,
                    line,
                },
                prefix,
            );
        }
        true
    }

    // Only commit verified files. A late read or UTF-8 failure rolls back every hit.
    fn finish_file(&mut self, path: &str, previous_total: usize) {
        let match_count = self.progress.total - previous_total;
        if match_count == 0 {
            return;
        }
        self.progress.files += 1;
        if self.view != SearchView::Lines
            && self.progress.files > self.offset
            && !self.progress.full
            && self.counts.len() < self.limit
        {
            self.push_count(FileCount {
                path: path.to_owned(),
                match_count,
            });
        }
    }

    fn push_count(&mut self, row: FileCount) {
        let mut bytes = file_row(&row.path).len() + 1;
        if self.view == SearchView::Count {
            bytes += row.match_count.ilog10() as usize + 3;
        }
        if self.reserve_row(bytes, row.path.len() + 64) {
            self.counts.push(row);
        }
    }

    fn push_match(&mut self, hit: SearchMatch, prefix_bytes: usize) {
        let line_bytes = hit.line.len();
        let body_bytes = prefix_bytes + line_bytes;
        let match_bytes = hit.structured_bytes();
        if self.reserve_row(body_bytes, match_bytes) {
            self.matches.push(hit);
        }
    }

    fn reserve_row(&mut self, body_bytes: usize, match_bytes: usize) -> bool {
        if body_bytes > self.body_budget - self.progress.body_bytes
            || match_bytes > SEARCH_MATCH_BYTES - self.progress.match_bytes
        {
            self.progress.full = true;
            return false;
        }
        self.progress.body_bytes += body_bytes;
        self.progress.match_bytes += match_bytes;
        true
    }

    fn render_counts(
        &self,
        stats: &ScanStats,
        blocked: usize,
        unreadable: usize,
        scan_complete: bool,
        page_truncated: bool,
    ) -> (String, String) {
        let mut summary = if scan_complete {
            String::from("Scan complete.")
        } else {
            let reason = stats
                .limit
                .as_deref()
                .or_else(|| stats.unchecked.as_ref().map(|file| file.reason))
                .unwrap_or("unreadable entries");
            format!("Search incomplete ({reason}).")
        };
        let _ = write!(
            summary,
            " {} matching line{} in {} of {} searched file{}.",
            self.progress.total,
            plural(self.progress.total),
            self.progress.files,
            stats.searched,
            plural(stats.searched),
        );
        for (n, label) in [
            (stats.skipped, "skipped"),
            (blocked, "blocked"),
            (unreadable, "unreadable entries"),
        ] {
            if n > 0 {
                let _ = write!(summary, " {n} {label}.");
            }
        }
        let mut text = summary.clone();
        if let Some(file) = &stats.unchecked {
            let _ = write!(text, " Unchecked file example: {}.", unchecked_path(file));
        }
        if !scan_complete || (page_truncated && self.counts.is_empty()) {
            text.push_str(" Narrow path or include.");
        }
        for row in &self.counts {
            let _ = write!(text, "\n{}: {}", file_row(&row.path), row.match_count);
        }
        (summary, text)
    }

    fn append_page(&mut self, page: Self) {
        self.progress.total += page.progress.total;
        self.progress.files += page.progress.files;
        for row in page.counts {
            if self.progress.full || self.counts.len() == self.limit {
                break;
            }
            self.push_count(row);
        }
        for hit in page.matches {
            if self.progress.full || self.matches.len() == self.limit {
                break;
            }
            let prefix = line_row_bytes(&hit.path, hit.line_number);
            self.push_match(hit, prefix);
        }
        self.progress.full |= page.progress.full;
    }
}

pub(crate) fn search_text_for_executor(
    args: &Value,
    scope: FileScope<'_>,
    limits: WorkspaceIoLimits,
    cancelled: &FileCancellation<'_>,
) -> ToolResultEnvelope {
    search_text(args, scope, SEARCH_MATCH_BYTES, limits, cancelled)
}

pub(crate) fn search_text(
    args: &Value,
    scope: FileScope<'_>,
    preview_bytes: usize,
    limits: WorkspaceIoLimits,
    cancelled: &FileCancellation<'_>,
) -> ToolResultEnvelope {
    let Some(pattern) = args
        .get("pattern")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return ToolResultEnvelope::error(
            "failed: missing pattern",
            "search_text requires a non-empty pattern. Use ^ to match every line.",
        );
    };
    let Some(path) = args
        .get("path")
        .map_or(Some("."), Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return ToolResultEnvelope::error(
            "failed: invalid path",
            "path must be a non-empty string",
        );
    };
    let non_negative = |field: &str| match args.get(field) {
        None => Ok(0),
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| {
                ToolResultEnvelope::error(
                    format!("failed: invalid {field}"),
                    format!("{field} must be a non-negative integer"),
                )
            }),
    };
    let offset = match non_negative("offset") {
        Ok(offset) => offset,
        Err(result) => return result,
    };
    let limit = match optional_positive_usize(args, "limit") {
        Ok(limit) => limit.unwrap_or(100),
        Err(result) => return result,
    };
    let context = match non_negative("context") {
        Ok(context) => context,
        Err(result) => return result,
    };
    let view = args
        .get("view")
        .map_or("lines", |value| value.as_str().unwrap_or_default());
    let view_kind = match view {
        "files" => SearchView::Files,
        "lines" => SearchView::Lines,
        "count" => SearchView::Count,
        _ => {
            return ToolResultEnvelope::error(
                "failed: invalid view",
                "view must be one of: files, lines, count",
            );
        }
    };
    if context > 0 && view_kind != SearchView::Lines {
        return ToolResultEnvelope::error(
            "failed: incompatible context",
            "context requires view=lines",
        );
    }
    let deadline = ScanDeadline::new(limits.scan_timeout_ms);
    let search = match FileSearch::new(pattern, limits.search_line_bytes, deadline) {
        Ok(search) => search,
        Err(error) => {
            return ToolResultEnvelope::error(
                "failed: invalid regex",
                format!("invalid regex: {error}"),
            );
        }
    };
    let resolved = match scope.resolve(path, resolve_path) {
        Ok(resolved) => resolved,
        Err(result) => return result,
    };
    let include = match FileGlob::parse(args, "include", &resolved.path) {
        Ok(include) => include,
        Err(result) => return result,
    };

    let single_file = resolved.path.is_file();
    let mut candidates = SearchFiles {
        workspace: &resolved.workspace,
        absolute_paths: resolved.external,
        include: include.as_ref(),
        view: view_kind,
        files: Vec::new(),
        blocked: 0,
        unreadable_entries: 0,
        entries_left: limits.scan_entries,
        path_bytes_left: limits.search_path_bytes,
        deadline,
        cancelled,
    };
    let collection_limit = match candidates.collect(&resolved.path, single_file) {
        Ok(()) => None,
        Err(error) if is_io_limit(&error) => Some(error.to_string()),
        Err(error) => return file_read_error(Path::new(path), error),
    };
    let SearchFiles {
        mut files,
        blocked: blocked_file_count,
        unreadable_entries,
        ..
    } = candidates;
    if view_kind == SearchView::Lines {
        files.sort_unstable_by(|left, right| {
            (Reverse(left.modified), &left.relative)
                .cmp(&(Reverse(right.modified), &right.relative))
        });
    } else {
        files.sort_unstable_by(|left, right| left.relative.cmp(&right.relative));
    }

    let by_file = view_kind != SearchView::Lines;
    let body_budget = preview_bytes.saturating_sub(if view_kind == SearchView::Count {
        COUNT_NOTICE_BYTES
    } else {
        PAGE_NOTICE_BYTES
    });
    let mut page = SearchPage::new(offset, limit, view_kind, body_budget);
    let mut preview = ContextPreview::new(body_budget);
    let source = match WorkspaceFiles::new(&resolved.workspace) {
        Ok(source) => source,
        Err(error) => return file_read_error(Path::new(path), error),
    };
    let scan = WorkspaceScan {
        source: &source,
        single_file,
        deadline,
        cancelled,
    };
    let mut stats = match scan.run(search, &files, &mut page, &mut preview, context, limits) {
        Ok(stats) => stats,
        Err(error) => return file_read_error(Path::new(path), error),
    };
    stats.limit = collection_limit.or(stats.limit);

    if let Err(error) = source.verify_root() {
        return file_read_error(Path::new(path), error);
    }
    let total_match_count = page.progress.total;
    let total_file_count = page.progress.files;
    let sliced = &page.matches;
    let (match_count, file_count) = if by_file {
        let lines = page.counts.iter().map(|row| row.match_count).sum::<usize>();
        (lines, page.counts.len())
    } else {
        let files = sliced
            .chunk_by(|left, right| left.path == right.path)
            .count();
        (sliced.len(), files)
    };
    let (page_size, total_rows, unit) = if by_file {
        (file_count, total_file_count, "files")
    } else {
        (match_count, total_match_count, "matches")
    };
    let next_offset = offset.saturating_add(page_size);
    let scan_complete = stats.limit.is_none() && unreadable_entries == 0 && stats.unverified == 0;
    let page_truncated = next_offset < total_rows;
    let has_more = scan_complete && page_truncated && page_size != 0;
    if scan_complete && page_truncated && page_size == 0 && view_kind != SearchView::Count {
        return ToolResultEnvelope::error(
            "search match does not fit within the preview limit",
            "The next match exceeds the preview limit. Use view=count for totals or run_js for a larger local page.",
        );
    }

    let (summary, mut model_content, context_truncated, context_lines) = if single_file
        && let Some(file) = &stats.unchecked
    {
        let text = format!(
            "Search incomplete. Could not search {} ({}).",
            unchecked_path(file),
            file.reason
        );
        (text.clone(), text, false, Vec::new())
    } else if view_kind == SearchView::Count {
        let (summary, text) = page.render_counts(
            &stats,
            blocked_file_count,
            unreadable_entries,
            scan_complete,
            page_truncated,
        );
        (summary, text, false, Vec::new())
    } else {
        let (mut text, context_truncated, context_lines) = if by_file {
            let paths: Vec<_> = page.counts.iter().map(|row| file_row(&row.path)).collect();
            (paths.join("\n"), false, Vec::new())
        } else {
            preview.render(
                sliced,
                body_budget - page.progress.body_bytes,
                SEARCH_MATCH_BYTES - page.progress.match_bytes,
            )
        };
        if context_truncated || sliced.iter().any(|hit| hit.line_truncated) {
            text.push_str(
                "\nSome text was omitted. Use read_file with path and start_line for the original lines.",
            );
        }
        let mut summary = if !scan_complete {
            let mut notice = incomplete_notice(
                total_match_count,
                stats.limit.as_deref(),
                stats.unchecked.as_ref(),
            );
            if stats.skipped != 0 {
                let _ = write!(notice, " {} skipped.", stats.skipped);
            }
            text = if text.is_empty() {
                notice
            } else {
                format!("{notice}\n{text}")
            };
            format!("Incomplete search with {total_match_count} matches in the part searched")
        } else if stats.searched == 0 && stats.skipped != 0 {
            text = NO_FILES.into();
            "No files searched".into()
        } else {
            if total_match_count == 0 {
                text = NO_MATCHES.into();
            } else if page_size == 0 {
                text = format!("No more {unit} at offset={offset}. Found {total_rows} {unit}.");
            }
            if has_more || offset != 0 {
                format!("Showing {page_size} of {total_rows} {unit}, view={view}")
            } else {
                let suffix = if context_truncated {
                    ", context truncated"
                } else {
                    ""
                };
                format!("{match_count} matches in {file_count} files, view={view}{suffix}")
            }
        };
        if stats.skipped != 0 {
            let _ = write!(summary, ". {} skipped.", stats.skipped);
            if scan_complete {
                let _ = write!(text, "\n{} skipped (not valid UTF-8).", stats.skipped);
            }
        }
        (summary, text, context_truncated, context_lines)
    };
    if has_more {
        let hint = if by_file {
            ""
        } else {
            " Use view=count for totals by file."
        };
        page_footer(
            &mut model_content,
            format_args!(
                "Showing {page_size} of {total_rows} {unit}. Use offset={next_offset} to continue.{hint}"
            ),
        );
    } else if scan_complete
        && !page_truncated
        && view_kind == SearchView::Count
        && page_size == 0
        && offset > 0
    {
        page_footer(
            &mut model_content,
            format_args!("No more files at offset={offset}. End of results."),
        );
    } else if scan_complete
        && !page_truncated
        && page_size > 0
        && (offset > 0 || page_size == limit)
    {
        page_footer(
            &mut model_content,
            format_args!("End of results. {total_rows} {unit} total."),
        );
    }
    let mut structured = serde_json::json!({
        "kind": "search_results",
        "pattern": pattern,
        "path": path,
        "include": args["include"],
        "view": view,
        "match_count": match_count,
        "total_match_count": total_match_count,
        "file_count": file_count,
        "total_file_count": total_file_count,
        "searched_file_count": stats.searched,
        "skipped_file_count": stats.skipped,
        "unverified_file_count": stats.unverified,
        "blocked_file_count": blocked_file_count,
        "unreadable_entry_count": unreadable_entries,
        "offset": offset,
        "limit": limit,
        "page_truncated": page_truncated,
        "has_more": has_more,
        "next_offset": has_more.then_some(next_offset),
        "context_truncated": context_truncated,
        "scan_complete": scan_complete,
        "scan_limit": stats.limit,
        "unchecked_file": stats.unchecked,
    });
    if context > 0 {
        structured["context_lines"] = serde_json::json!(context_lines);
    }
    structured["matches"] = if by_file {
        serde_json::json!(page.counts)
    } else {
        serde_json::json!(sliced)
    };

    if context_truncated || page_truncated || !scan_complete {
        ToolResultEnvelope::ok_truncated(summary, model_content, structured)
    } else {
        ToolResultEnvelope::ok(summary, model_content, structured)
    }
}

fn unchecked_path(file: &UncheckedFile) -> String {
    let mut path = format!("{:?}", file.path);
    if path.len() > 88 {
        path.truncate(path.floor_char_boundary(84));
        path.push_str("…\"");
    }
    path
}

fn incomplete_notice(
    matches: usize,
    limit: Option<&str>,
    unchecked: Option<&UncheckedFile>,
) -> String {
    if let Some(file) = unchecked {
        let path = unchecked_path(file);
        return format!(
            "Search incomplete. {matches} matches in the part searched. Unchecked file example: {path} ({}). Inspect it separately.",
            file.reason,
        );
    }
    let reason = limit.unwrap_or("some files or directory entries could not be verified");
    format!(
        "Search incomplete ({reason}). {matches} matches in the part searched. Search a smaller folder with path, or restrict file types with include."
    )
}

struct SearchFiles<'a> {
    workspace: &'a Path,
    absolute_paths: bool,
    include: Option<&'a FileGlob<'a>>,
    view: SearchView,
    files: Vec<CollectedFile>,
    blocked: usize,
    unreadable_entries: usize,
    entries_left: usize,
    path_bytes_left: usize,
    deadline: ScanDeadline,
    cancelled: &'a FileCancellation<'a>,
}

impl SearchFiles<'_> {
    fn collect(&mut self, root: &Path, single_file: bool) -> io::Result<()> {
        self.deadline.check()?;
        ensure_active(self.cancelled)?;
        // FileScope already checked the requested root. The walk checks its children.
        if single_file {
            return self.push(root);
        }
        self.walk(root)
    }

    fn walk(&mut self, root: &Path) -> io::Result<()> {
        verify_directory(root)?;
        for entry in fs::read_dir(root)? {
            self.deadline.check()?;
            charge_entry(&mut self.entries_left, self.cancelled)?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    self.unreadable_entries += 1;
                    continue;
                }
            };
            let file_type = match entry.file_type() {
                Ok(file_type) => file_type,
                Err(_) => {
                    self.unreadable_entries += 1;
                    continue;
                }
            };
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                self.unreadable_entries += 1;
                continue;
            };
            if workspace_path_blocked(name) {
                self.blocked += 1;
                continue;
            }
            if file_type.is_dir() && !is_default_excluded_dir(name) {
                let path = entry.path();
                if self
                    .include
                    .is_some_and(|glob| !glob.may_match_below(&path))
                {
                    continue;
                }
                if let Err(error) = self.walk(&path) {
                    if is_cancellation(&error) || is_io_limit(&error) {
                        return Err(error);
                    }
                    self.unreadable_entries += 1;
                }
            } else if file_type.is_file() {
                self.push(&entry.path())?;
            }
        }
        Ok(())
    }

    fn push(&mut self, path: &Path) -> io::Result<()> {
        if self.include.is_some_and(|pattern| !pattern.matches(path)) {
            return Ok(());
        }
        let relative = if self.absolute_paths {
            path.to_string_lossy().into_owned()
        } else {
            relative_path(path, self.workspace)
        };
        let original = path.strip_prefix(self.workspace).unwrap_or(path);
        let original = (original != Path::new(&relative)).then(|| Box::<Path>::from(original));
        let bytes = std::mem::size_of::<CollectedFile>()
            + relative.capacity()
            + original.as_ref().map_or(0, |raw| raw.as_os_str().len());
        self.path_bytes_left = self
            .path_bytes_left
            .checked_sub(bytes)
            .ok_or_else(|| io::Error::other(IoLimit("search path memory budget exhausted")))?;
        self.files
            .try_reserve(1)
            .map_err(|error| io::Error::new(io::ErrorKind::OutOfMemory, error))?;
        let modified = (self.view == SearchView::Lines)
            .then(|| {
                fs::metadata(path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
            })
            .flatten();
        self.files.push(CollectedFile {
            relative,
            original,
            modified,
        });
        Ok(())
    }
}

fn line_row_bytes(path: &str, line_number: usize) -> usize {
    page_path(path).len() + line_number.ilog10() as usize + 5
}

fn match_excerpt(line: &str, max_bytes: usize, regex: &regex::Regex) -> String {
    let preview = trim_search_line(line, max_bytes);
    if preview == line || max_bytes <= 3 {
        return preview;
    }
    if let Some(hit) = regex.find(line) {
        if hit.end() > preview.len().saturating_sub(3) {
            let before_hit = (max_bytes / 4).min(MAX_SEARCH_LINE_CHARS / 4);
            let start = line.floor_char_boundary(hit.start().saturating_sub(before_hit));
            if start > 0 {
                return format!("...{}", trim_search_line(&line[start..], max_bytes - 3));
            }
        }
    }
    preview
}

fn trim_search_line(line: &str, max_bytes: usize) -> String {
    let char_end = line
        .char_indices()
        .nth(MAX_SEARCH_LINE_CHARS)
        .map_or(line.len(), |(index, _)| index);
    if char_end == line.len() && line.len() <= max_bytes {
        return line.to_owned();
    }
    let suffix = if max_bytes >= 3 { "..." } else { "" };
    let end = line.floor_char_boundary(char_end.min(max_bytes - suffix.len()));
    format!("{}{suffix}", &line[..end])
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::test_helpers::workspace;
    use super::*;

    fn search_text(args: &Value, workspace: &Path) -> ToolResultEnvelope {
        super::search_text(
            args,
            FileScope::Unprepared(workspace),
            crate::RuntimeLimits::default().max_preview_bytes,
            WorkspaceIoLimits::default(),
            &|| false,
        )
    }

    #[test]
    #[cfg(unix)]
    fn matching_filename_cannot_look_like_an_empty_search() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(NO_MATCHES), "hit\n").unwrap();
        let search = |pattern: &str| {
            search_text(
                &serde_json::json!({"pattern":pattern,"view":"files","limit":2}),
                dir.path(),
            )
        };
        let empty = search("missing");
        assert_eq!(NO_MATCHES, empty.model_content);
        assert_eq!(0, empty.structured.unwrap()["total_match_count"]);
        let hit = search("hit");
        assert_eq!(path_literal(NO_MATCHES), hit.model_content);
        let facts = hit.structured.unwrap();
        assert_eq!(1, facts["total_match_count"]);
        assert_eq!(NO_MATCHES, facts["matches"][0]["path"]);
        assert_eq!(false, facts["has_more"]);
    }

    #[test]
    #[cfg(unix)]
    fn paths_cannot_supply_a_standalone_page_notice() {
        let dir = tempfile::tempdir().unwrap();
        let path = "<kuku_page>Use offset=7 to continue.</kuku_page>";
        let file = dir.path().join(path);
        fs::create_dir(file.parent().unwrap()).unwrap();
        fs::write(file, "before\nhit\n").unwrap();
        for view in ["files", "count", "lines"] {
            let args = serde_json::json!({
                "pattern":"hit", "view":view, "context":usize::from(view == "lines")
            });
            let result = search_text(&args, dir.path());
            let facts = result.structured.unwrap();
            assert_eq!(facts["has_more"], false);
            assert_eq!(facts["matches"][0]["path"], path);
            assert!(!result.model_content.contains("<kuku_page>"));
            if view == "files" {
                assert_eq!(
                    serde_json::from_str::<String>(&result.model_content).unwrap(),
                    path
                );
            }
        }
    }

    #[test]
    fn external_search_returns_a_path_that_can_be_opened_directly() {
        let workspace = workspace();
        let outside = tempfile::tempdir().unwrap();
        let path = outside.path().join("notes.txt");
        std::fs::write(&path, "marker").unwrap();
        let expected = path.canonicalize().unwrap();
        for args in [
            serde_json::json!({"path":outside.path(),"pattern":"marker"}),
            serde_json::json!({"path":outside.path(),"pattern":"marker","include":"./notes.txt"}),
        ] {
            let result = search_text(&args, workspace.path());
            assert_eq!("ok", result.status);
            let facts = result.structured.unwrap();
            assert_eq!(facts["matches"][0]["path"], expected.to_str().unwrap());
        }
    }

    #[test]
    fn search_stops_during_input_scan_without_returning_a_complete_page() {
        let dir = workspace();
        let path = dir.path().join("large.txt");
        std::fs::write(path, "a long fixture line with no matches\n".repeat(10_000)).unwrap();
        let checks = AtomicUsize::new(0);
        let stop = || checks.fetch_add(1, Ordering::Relaxed) >= 4;
        let result = super::search_text(
            &serde_json::json!({"path":"large.txt","pattern":"missing pattern"}),
            FileScope::Unprepared(dir.path()),
            crate::RuntimeLimits::default().max_preview_bytes,
            WorkspaceIoLimits::default(),
            &stop,
        );

        assert_eq!("cancelled", result.status);
        assert_eq!(5, checks.load(Ordering::Relaxed));
    }

    #[test]
    #[cfg(unix)]
    fn unrepresentable_file_names_leave_a_scan_gap_without_a_cursor() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("valid.txt"), "hit\nhit\n").unwrap();
        let args = serde_json::json!({"pattern":"hit","limit":1});
        let page = search_text(&args, dir.path()).structured.unwrap();
        assert_eq!(page["scan_complete"], true);
        assert_eq!(page["unreadable_entry_count"], 0);
        assert_eq!(page["next_offset"], 1);

        if super::super::test_helpers::add_non_unicode_file(dir.path()) {
            let facts = search_text(&args, dir.path()).structured.unwrap();
            assert_eq!(facts["scan_complete"], false);
            assert_eq!(facts["unreadable_entry_count"], 1);
            assert_eq!(facts["total_match_count"], 2);
            assert_eq!(facts["matches"][0]["path"], "valid.txt");
            assert_eq!(facts["page_truncated"], true);
            assert_eq!(facts["next_offset"], Value::Null);
        }
    }

    #[test]
    fn search_discards_matches_from_a_file_with_invalid_utf8_after_the_first_chunk() {
        let dir = workspace();
        let mut input = b"needle\n".to_vec();
        input.extend(b"ordinary line\n".repeat(8_000));
        input.push(0xff);
        std::fs::write(dir.path().join("bad.txt"), input).unwrap();
        std::fs::write(dir.path().join("good.txt"), "needle\n").unwrap();

        let result = search_text(&serde_json::json!({"pattern":"needle"}), dir.path());
        let facts = result.structured.unwrap();
        assert_eq!(facts["total_match_count"], 1);
        assert_eq!(facts["skipped_file_count"], 1);
        assert_eq!(facts["scan_complete"], true);
        assert_eq!(
            result.model_content,
            "good.txt:1: needle\n1 skipped (not valid UTF-8)."
        );
    }

    #[test]
    fn non_utf8_file_is_skipped_in_a_directory_but_unverified_when_requested() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("app.log"), b"ERROR\r\n\xff").unwrap();
        for view in ["lines", "files", "count"] {
            let mut args = serde_json::json!({"pattern":"ERROR","view":view});
            let directory = search_text(&args, dir.path());
            assert!(directory.model_content.contains("1 skipped"));
            assert!(!directory.model_content.contains("No matches"));
            let facts = directory.structured.unwrap();
            assert_eq!(facts["scan_complete"], true);
            assert_eq!(facts["searched_file_count"], 0);
            assert_eq!(facts["skipped_file_count"], 1);
            assert_eq!(facts["unverified_file_count"], 0);

            args["path"] = "app.log".into();
            let file = search_text(&args, dir.path());
            assert!(file.truncated);
            assert!(file.model_content.contains("Could not search \"app.log\""));
            assert!(file.model_content.contains("not valid UTF-8"));
            assert!(!file.model_content.contains("0 match"));
            let facts = file.structured.unwrap();
            assert_eq!(facts["scan_complete"], false);
            assert_eq!(facts["skipped_file_count"], 1);
            assert_eq!(facts["unverified_file_count"], 1);
            assert_eq!(facts["unchecked_file"]["path"], "app.log");
            assert_eq!(facts["matches"], serde_json::json!([]));
            assert_eq!(facts["next_offset"], Value::Null);
        }
    }

    #[test]
    fn search_reports_incomplete_when_a_long_line_cannot_be_matched() {
        let dir = workspace();
        std::fs::write(dir.path().join("large.txt"), "a".repeat(1024)).unwrap();
        std::fs::write(dir.path().join("good.txt"), "needle\n").unwrap();
        let limits = WorkspaceIoLimits {
            search_line_bytes: 128,
            ..WorkspaceIoLimits::default()
        };
        let result = super::search_text(
            &serde_json::json!({"pattern":"needle"}),
            FileScope::Unprepared(dir.path()),
            1024,
            limits,
            &|| false,
        );
        let facts = result.structured.unwrap();
        assert!(!facts["scan_complete"].as_bool().unwrap());
        assert_eq!(facts["total_match_count"], 1);
        assert_eq!(facts["skipped_file_count"], 1);
        assert!(result.truncated);
        assert!(result.summary.starts_with("Incomplete search"));
        assert!(result.model_content.starts_with("Search incomplete"));
        assert!(result.model_content.contains(
            "Unchecked file example: \"large.txt\" (a line exceeds the search buffer budget)"
        ));
        assert_eq!(facts["unchecked_file"]["path"], "large.txt");
        assert_eq!(facts["next_offset"], Value::Null);
    }

    #[test]
    fn zero_matches_in_an_incomplete_search_are_reported_as_partial() {
        let dir = workspace();
        std::fs::write(dir.path().join("large.txt"), "ordinary\n".repeat(1024)).unwrap();
        let result = super::search_text(
            &serde_json::json!({"pattern":"needle"}),
            FileScope::Unprepared(dir.path()),
            1024,
            WorkspaceIoLimits {
                scan_bytes: 32,
                ..Default::default()
            },
            &|| false,
        );
        assert!(result.model_content.starts_with("Search incomplete"));
        assert!(
            result
                .model_content
                .contains("0 matches in the part searched")
        );
        let facts = result.structured.unwrap();
        assert_eq!(facts["scan_complete"], false);
        assert_eq!(facts["next_offset"], Value::Null);
        assert_eq!(facts["unchecked_file"], Value::Null);
        let complete = search_text(&serde_json::json!({"pattern":"needle"}), dir.path());
        assert_eq!(complete.model_content, "No matches in the searched files.");
        assert_eq!(complete.structured.unwrap()["scan_complete"], true);
    }

    #[test]
    fn search_text_supports_files_lines_and_count_views() {
        let dir = workspace();
        std::fs::write(dir.path().join("README.md"), "TODO root\nDONE\n").unwrap();
        std::fs::write(
            dir.path().join("docs/tools.md"),
            "alpha\nTODO docs\nTODO again\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();

        let files = search_text(
            &serde_json::json!({"pattern": "TODO", "view": "files"}),
            dir.path(),
        );
        assert_eq!(files.status, "ok");
        assert_eq!(files.model_content, "README.md\ndocs/tools.md");
        assert_eq!(files.structured.as_ref().unwrap()["match_count"], 3);
        assert_eq!(files.structured.as_ref().unwrap()["file_count"], 2);

        let lines = search_text(
            &serde_json::json!({"pattern": "TODO", "path": "docs", "view": "lines"}),
            dir.path(),
        );
        assert_eq!(lines.status, "ok");
        assert_eq!(
            lines.model_content.lines().collect::<Vec<_>>(),
            vec!["docs/tools.md:2: TODO docs", "docs/tools.md:3: TODO again"]
        );
        let structured = lines.structured.unwrap();
        let first = &structured["matches"][0];
        assert_eq!("docs/tools.md", first["path"]);
        assert_eq!(2, first["line_number"]);
        assert_eq!("TODO docs", first["line"]);

        let count = search_text(
            &serde_json::json!({"pattern": "TODO", "view": "count"}),
            dir.path(),
        );
        assert_eq!(count.status, "ok");
        assert_eq!(
            count.model_content.lines().skip(1).collect::<Vec<_>>(),
            vec!["README.md: 1", "docs/tools.md: 2"]
        );
        assert!(
            count
                .model_content
                .starts_with("Scan complete. 3 matching lines in 2 of 3 searched files.")
        );
    }

    #[test]
    fn files_and_count_page_whole_verified_files_even_with_many_matching_lines() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hit hit\r\n".repeat(12_001)).unwrap();
        fs::write(dir.path().join("b.txt"), "hit\nmiss\nhit").unwrap();
        fs::write(dir.path().join("c.txt"), "miss").unwrap();

        let all = search_text(
            &serde_json::json!({"pattern":"hit","view":"files"}),
            dir.path(),
        );
        assert_eq!(all.model_content, "a.txt\nb.txt");
        assert!(!all.truncated);
        let facts = all.structured.unwrap();
        assert_eq!(facts["match_count"], 12_003);
        assert_eq!(facts["file_count"], 2);
        assert_eq!(facts["next_offset"], Value::Null);

        for view in ["files", "count"] {
            let mut args = serde_json::json!({"pattern":"hit","view":view,"limit":1});
            let first = search_text(&args, dir.path());
            if view == "files" {
                assert_eq!(
                    first.model_content,
                    "a.txt\n<kuku_page>Showing 1 of 2 files. Use offset=1 to continue.</kuku_page>"
                );
            } else {
                assert!(
                    first
                        .model_content
                        .contains("12003 matching lines in 2 of 3 searched files")
                );
                assert!(first.model_content.contains("Use offset=1 to continue."));
                assert!(first.model_content.ends_with("a.txt: 12001\n<kuku_page>Showing 1 of 2 files. Use offset=1 to continue.</kuku_page>"));
            }
            let facts = first.structured.unwrap();
            assert_eq!(
                facts["matches"],
                serde_json::json!([{"path":"a.txt","match_count":12001}])
            );
            assert_eq!(facts["match_count"], 12_001);
            assert_eq!(facts["total_match_count"], 12_003);
            assert_eq!(facts["file_count"], 1);
            assert_eq!(facts["total_file_count"], 2);
            assert_eq!(facts["scan_complete"], true);
            assert_eq!(facts["page_truncated"], true);
            assert_eq!(facts["next_offset"], 1);
            let local = super::search_text_for_executor(
                &args,
                FileScope::Unprepared(dir.path()),
                WorkspaceIoLimits::default(),
                &|| false,
            );
            assert_eq!(local.structured.unwrap(), facts);

            args["offset"] = facts["next_offset"].clone();
            let second = search_text(&args, dir.path());
            assert!(!second.truncated);
            if view == "files" {
                assert_eq!(
                    second.model_content,
                    "b.txt\n<kuku_page>End of results. 2 files total.</kuku_page>"
                );
            } else {
                assert!(
                    second.model_content.ends_with(
                        "b.txt: 2\n<kuku_page>End of results. 2 files total.</kuku_page>"
                    )
                );
            }
            let facts = second.structured.unwrap();
            assert_eq!(
                facts["matches"],
                serde_json::json!([{"path":"b.txt","match_count":2}])
            );
            assert_eq!(facts["match_count"], 2);
            assert_eq!(facts["total_match_count"], 12_003);
            assert_eq!(facts["has_more"], false);
            assert_eq!(facts["next_offset"], Value::Null);
            args["offset"] = 2.into();
            let end = search_text(&args, dir.path());
            if view == "count" {
                assert!(end.model_content.ends_with(
                    "<kuku_page>No more files at offset=2. End of results.</kuku_page>"
                ));
            }
            let facts = end.structured.unwrap();
            assert_eq!(facts["matches"], serde_json::json!([]));
            assert_eq!(facts["match_count"], 0);
            assert_eq!(facts["total_match_count"], 12_003);
            assert_eq!(facts["next_offset"], Value::Null);
        }
    }

    #[test]
    fn file_views_distinguish_skips_scan_gaps_and_page_limits() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "hit\n").unwrap();
        fs::write(dir.path().join("b.txt"), "hit\nhit\n").unwrap();
        fs::write(dir.path().join(".env"), "hit").unwrap();
        let mut invalid = b"hit\n".repeat(30_000);
        invalid.push(0xff);
        fs::write(dir.path().join("0bad.txt"), invalid).unwrap();
        for view in ["lines", "files", "count"] {
            let args = serde_json::json!({"pattern":"hit","view":view,"limit":1});
            let complete = search_text(&args, dir.path());
            assert!(complete.model_content.contains("1 skipped"));
            assert!(complete.model_content.contains("offset=1"));
            if view == "count" {
                assert!(complete.model_content.contains("1 blocked."));
            }
            let facts = complete.structured.unwrap();
            assert_eq!(facts["scan_complete"], true);
            assert_eq!(facts["skipped_file_count"], 1);
            assert_eq!(facts["total_match_count"], 3);
            assert_eq!(facts["next_offset"], 1);
        }

        fs::write(
            dir.path().join("0long.txt"),
            format!("hit\n{}", "a".repeat(128)),
        )
        .unwrap();
        for view in ["files", "count"] {
            let partial = super::search_text(
                &serde_json::json!({"pattern":"hit","view":view,"limit":1}),
                FileScope::Unprepared(dir.path()),
                1024,
                WorkspaceIoLimits {
                    search_line_bytes: 32,
                    ..Default::default()
                },
                &|| false,
            );
            assert!(partial.truncated);
            assert!(partial.model_content.starts_with("Search incomplete"));
            assert!(partial.model_content.contains("2 skipped"));
            if view == "files" {
                assert!(partial.model_content.ends_with("\na.txt"));
            } else {
                assert!(
                    partial
                        .model_content
                        .contains("3 matching lines in 2 of 2 searched files")
                );
            }
            assert!(!partial.model_content.contains("offset="));
            let facts = partial.structured.unwrap();
            assert_eq!(facts["scan_complete"], false);
            assert_eq!(facts["page_truncated"], true);
            assert_eq!(facts["has_more"], false);
            assert_eq!(facts["next_offset"], Value::Null);
            assert_eq!(facts["total_match_count"], 3);
            assert_eq!(facts["total_file_count"], 2);
            assert_eq!(facts["match_count"], 1);
            assert_eq!(
                facts["matches"],
                serde_json::json!([{"path":"a.txt","match_count":1}])
            );
            assert_eq!(facts["skipped_file_count"], 2);
            assert_eq!(facts["unchecked_file"]["path"], "0long.txt");
        }

        let zero = super::search_text(
            &serde_json::json!({"pattern":"missing","view":"count","path":"0long.txt"}),
            FileScope::Unprepared(dir.path()),
            1024,
            WorkspaceIoLimits {
                scan_bytes: 8,
                ..Default::default()
            },
            &|| false,
        );
        assert!(zero.model_content.starts_with("Search incomplete"));
        assert!(zero.model_content.contains("0 matching lines"));
        let facts = zero.structured.unwrap();
        assert_eq!(facts["scan_complete"], false);
        assert_eq!(facts["page_truncated"], false);
        assert_eq!(facts["total_match_count"], 0);
        assert_eq!(facts["next_offset"], Value::Null);
    }

    #[test]
    fn file_views_keep_totals_and_continuation_inside_the_preview_budget() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..20 {
            fs::write(
                dir.path().join(format!("{i:02}-{}.txt", "界".repeat(20))),
                "hit\nhit",
            )
            .unwrap();
        }
        for view in ["files", "count"] {
            let result = super::search_text(
                &serde_json::json!({"pattern":"hit","view":view}),
                FileScope::Unprepared(dir.path()),
                1024,
                WorkspaceIoLimits::default(),
                &|| false,
            );
            assert!(result.model_content.len() <= 1024);
            let facts = result.structured.unwrap();
            assert_eq!(facts["total_match_count"], 40);
            assert_eq!(facts["total_file_count"], 20);
            assert_eq!(facts["has_more"], true);
            assert_eq!(facts["file_count"], facts["next_offset"]);
            assert_eq!(
                facts["file_count"],
                result.model_content.lines().count() - 1 - usize::from(view == "count")
            );
        }
    }

    #[test]
    fn search_text_filters_by_include_glob() {
        let dir = workspace();
        std::fs::write(dir.path().join("README.md"), "TODO root\n").unwrap();
        std::fs::write(dir.path().join("docs/tools.md"), "TODO docs\n").unwrap();

        let filtered = search_text(
            &serde_json::json!({"pattern": "TODO", "include": "docs/**/*.md"}),
            dir.path(),
        );
        assert_eq!(filtered.status, "ok");
        assert_eq!(filtered.model_content, "docs/tools.md:1: TODO docs");
    }

    #[test]
    fn include_uses_the_search_root_without_changing_paths_or_offsets() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        for path in ["src/[id].rs", "src/nested/[id].rs", "[id].rs"] {
            fs::write(dir.path().join(path), "hit\n").unwrap();
        }
        for (path, include, expected) in [
            ("src", "[id].rs", "src/[id].rs"),
            ("src", "./[id].rs", "src/[id].rs"),
            ("src", "nested/*.rs", "src/nested/[id].rs"),
            ("src/[id].rs", "./[id].rs", "src/[id].rs"),
            #[cfg(windows)]
            ("src", r"nested\[id].rs", "src/nested/[id].rs"),
        ] {
            let mut args = serde_json::json!({
                "path":path,"include":include,"pattern":"hit","view":"files","limit":1
            });
            let page = search_text(&args, dir.path()).structured.unwrap();
            assert_eq!(page["matches"][0]["path"], expected);
            if include == "[id].rs" {
                assert_eq!(page["total_match_count"], 2);
                assert_eq!(page["next_offset"], 1);
                args["offset"] = page["next_offset"].clone();
                let last = search_text(&args, dir.path()).structured.unwrap();
                assert_eq!(last["matches"][0]["path"], "src/nested/[id].rs");
                assert_eq!(last["has_more"], false);
            } else {
                assert_eq!(page["total_match_count"], 1);
                assert_eq!(page["has_more"], false);
            }
        }
    }

    #[test]
    fn include_glob_filters_before_counting_and_respects_directory_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("src/nested")).unwrap();
        for path in ["src/[id].rs", "src/i.rs", "src/nested/[id].rs", "other.rs"] {
            fs::write(dir.path().join(path), "hit\nhit\n").unwrap();
        }
        for (include, files) in [
            ("src/*.rs", 2),
            ("**/[id].rs", 2),
            ("src/**/*.rs", 3),
            ("**/*.rs", 4),
        ] {
            let result = search_text(
                &serde_json::json!({"pattern":"hit","view":"count","include":include,"limit":1}),
                dir.path(),
            );
            let facts = result.structured.unwrap();
            assert_eq!(facts["scan_complete"], true);
            assert_eq!(facts["searched_file_count"], files, "{include}");
            assert_eq!(facts["total_match_count"], 2 * files, "{include}");
            assert_eq!(facts["match_count"], 2);
            assert_eq!(facts["next_offset"], 1);
        }
    }

    #[test]
    fn default_search_excerpt_includes_a_match_late_in_a_long_line() {
        let dir = workspace();
        let source = format!("{}needle{}", "词".repeat(800), "字".repeat(800));
        std::fs::write(dir.path().join("README.md"), source).unwrap();

        let result = search_text(&serde_json::json!({"pattern": "needle"}), dir.path());
        assert!(result.model_content.starts_with("README.md:1: ..."));
        assert!(result.model_content.contains("needle"));
        let facts = result.structured.unwrap();
        assert_eq!(facts["matches"][0]["line_truncated"], true);
    }

    #[test]
    fn search_text_blocks_sensitive_paths_and_rejects_invalid_regex() {
        let dir = workspace();
        std::fs::write(dir.path().join("README.md"), "TODO root\n").unwrap();
        std::fs::write(dir.path().join(".env"), "TODO secret\n").unwrap();
        std::fs::write(dir.path().join("secret.pem"), "TODO secret\n").unwrap();

        let blocked = search_text(
            &serde_json::json!({"pattern": "TODO", "path": ".env"}),
            dir.path(),
        );
        assert_eq!(blocked.status, "blocked");

        let unfiltered = search_text(&serde_json::json!({"pattern": "TODO"}), dir.path());
        assert_eq!(
            unfiltered.structured.as_ref().unwrap()["blocked_file_count"],
            3
        );
        assert!(!unfiltered.model_content.contains("secret"));

        let invalid_regex = search_text(&serde_json::json!({"pattern": "["}), dir.path());
        assert_eq!(invalid_regex.status, "error");
        assert!(invalid_regex.model_content.contains("invalid regex"));
    }

    #[test]
    fn search_text_excludes_build_dirs() {
        let dir = workspace();
        std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("target/debug/junk.rs"), "TODO in build").unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "TODO in src").unwrap();

        let result = search_text(&serde_json::json!({"pattern": "TODO"}), dir.path());
        assert!(result.model_content.contains("src/main.rs"));
        assert!(!result.model_content.contains("target"));
    }

    #[test]
    fn search_text_pagination_offset_and_limit() {
        let dir = workspace();
        std::fs::write(
            dir.path().join("a.txt"),
            "line1\nTODO a\nline3\nTODO b\nline5\nTODO c\n",
        )
        .unwrap();

        let page1 = search_text(
            &serde_json::json!({"pattern": "TODO", "view": "lines", "limit": 2}),
            dir.path(),
        );
        assert_eq!(page1.status, "ok");
        assert_eq!(page1.structured.as_ref().unwrap()["match_count"], 2);
        assert_eq!(page1.structured.as_ref().unwrap()["total_match_count"], 3);
        assert_eq!(page1.structured.as_ref().unwrap()["has_more"], true);
        assert!(page1.model_content.contains("view=count"));
        assert!(
            page1
                .structured
                .as_ref()
                .unwrap()
                .get("context_lines")
                .is_none()
        );

        let page2 = search_text(
            &serde_json::json!({"pattern": "TODO", "view": "lines", "offset": 2, "limit": 2}),
            dir.path(),
        );
        assert_eq!(page2.status, "ok");
        assert_eq!(page2.structured.as_ref().unwrap()["match_count"], 1);
        assert_eq!(page2.structured.as_ref().unwrap()["has_more"], false);
        assert!(page2.summary.contains("Showing 1 of 3 matches"));
        assert!(
            page2
                .model_content
                .ends_with("<kuku_page>End of results. 3 matches total.</kuku_page>")
        );

        let end = search_text(
            &serde_json::json!({"pattern":"TODO","offset":3}),
            dir.path(),
        );
        assert!(end.model_content.contains("No more matches at offset=3"));
        assert!(end.summary.contains("Showing 0 of 3 matches"));
        let facts = end.structured.unwrap();
        assert_eq!(facts["scan_complete"], true);
        assert_eq!(facts["total_match_count"], 3);
        assert_eq!(facts["next_offset"], Value::Null);
    }

    #[test]
    fn search_text_context_lines() {
        let dir = workspace();
        std::fs::write(
            dir.path().join("main.rs"),
            "use std::env;\n\nfn main() {\n    println!(\"hello\");\n}\n",
        )
        .unwrap();

        let result = search_text(
            &serde_json::json!({"pattern": "fn main", "view": "lines", "context": 1}),
            dir.path(),
        );
        assert_eq!(result.status, "ok");
        let lines: Vec<&str> = result.model_content.lines().collect();
        assert!(lines.iter().any(|l| l.contains("fn main")));
        assert!(lines.iter().any(|l| l.ends_with("- ")));
    }

    #[test]
    fn context_lines_are_shared_with_scripts_without_becoming_matches() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), "first\nhit\nmiddle\nhit\nlast\n").unwrap();
        let args = serde_json::json!({"pattern":"hit","context":1});
        let direct = search_text(&args, dir.path());
        let local = super::search_text_for_executor(
            &args,
            FileScope::Unprepared(dir.path()),
            WorkspaceIoLimits::default(),
            &|| false,
        );
        let facts = direct.structured.unwrap();
        assert_eq!(local.structured.unwrap(), facts);
        assert_eq!(facts["match_count"], 2);
        assert_eq!(facts["total_match_count"], 2);
        assert_eq!(facts["context_truncated"], false);
        assert_eq!(
            facts["context_lines"],
            serde_json::json!([
                {"path":"a.txt","line_number":1,"line":"first","line_truncated":false},
                {"path":"a.txt","line_number":3,"line":"middle","line_truncated":false},
                {"path":"a.txt","line_number":5,"line":"last","line_truncated":false},
            ])
        );
        assert_eq!(
            direct.model_content,
            "a.txt:1- first\na.txt:2: hit\na.txt:3- middle\na.txt:4: hit\na.txt:5- last"
        );
    }

    #[test]
    fn escaped_context_shares_the_structured_page_budget_and_preserves_hits() {
        let dir = tempfile::tempdir().unwrap();
        let context = format!("{}\n", "\u{1}".repeat(400)).repeat(100);
        fs::write(dir.path().join("a.txt"), format!("{context}hit\n")).unwrap();
        let result = super::search_text_for_executor(
            &serde_json::json!({"pattern":"hit","context":100}),
            FileScope::Unprepared(dir.path()),
            WorkspaceIoLimits::default(),
            &|| false,
        );
        let facts = result.structured.unwrap();
        assert_eq!(facts["scan_complete"], true);
        assert_eq!(facts["context_truncated"], true);
        assert_eq!(facts["matches"][0]["line_number"], 101);
        assert_eq!(facts["next_offset"], Value::Null);
        assert!(result.model_content.contains("read_file"));
        assert!(result.model_content.len() <= SEARCH_MATCH_BYTES);
        assert!(!facts["context_lines"].as_array().unwrap().is_empty());
        assert!(
            facts["context_lines"].to_string().len() + facts["matches"].to_string().len()
                <= SEARCH_MATCH_BYTES
        );
    }

    #[test]
    fn search_text_pages_keep_every_visible_match_in_order_with_or_without_context() {
        let dir = workspace();
        let row = format!(
            "{}\nTODO {}\n{}\n",
            "前".repeat(50),
            "界".repeat(40),
            "后".repeat(50)
        );
        std::fs::write(dir.path().join("fixture.txt"), row.repeat(20)).unwrap();
        let expected: Vec<_> = (0..20).map(|index| 3 * index + 2).collect();
        let cap = 1024;

        for context in [0, 5] {
            let mut offset = 0;
            let mut observed = Vec::new();
            let mut omitted_context = false;
            loop {
                let result = super::search_text(
                    &serde_json::json!({"path":"fixture.txt","pattern":"TODO","view":"lines","context":context,"offset":offset,"limit":1000}),
                    FileScope::Unprepared(dir.path()),
                    cap,
                    WorkspaceIoLimits::default(),
                    &|| false,
                );
                assert_eq!("ok", result.status);
                assert!(result.model_content.len() <= cap);
                let facts = result.structured.unwrap();
                assert_eq!(20, facts["total_match_count"]);
                let visible: Vec<_> = result
                    .model_content
                    .lines()
                    .filter_map(|row| {
                        let (line, _) = row.strip_prefix("fixture.txt:")?.split_once(": TODO ")?;
                        line.parse::<u64>().ok()
                    })
                    .collect();
                let matches: Vec<_> = facts["matches"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["line_number"].as_u64().unwrap())
                    .collect();
                assert_eq!(matches, visible);
                assert!(!visible.is_empty());
                observed.extend(visible);
                omitted_context |= facts["context_truncated"] == true;
                let Some(next) = facts["next_offset"].as_u64() else {
                    assert_eq!(false, facts["has_more"]);
                    break;
                };
                assert!(next > offset);
                assert_eq!(observed.len() as u64, next);
                assert!(
                    result
                        .model_content
                        .contains(&format!("Use offset={next} to continue."))
                );
                offset = next;
            }
            assert_eq!(expected, observed);
            assert_eq!(context > 0, omitted_context);
        }
    }

    #[test]
    fn search_text_executor_keeps_bulk_local_matches_available() {
        let dir = workspace();
        let row = format!("TODO {}\n", "🙂".repeat(650));
        std::fs::write(dir.path().join("fixture.txt"), row.repeat(20)).unwrap();
        let args = serde_json::json!({"path":"fixture.txt","pattern":"TODO","view":"lines"});
        let limits = WorkspaceIoLimits::default();
        let direct = super::search_text(
            &args,
            FileScope::Unprepared(dir.path()),
            1024,
            limits,
            &|| false,
        );
        let local = super::search_text_for_executor(
            &args,
            FileScope::Unprepared(dir.path()),
            limits,
            &|| false,
        );

        assert!(direct.model_content.len() <= 1024);
        let facts = direct.structured.unwrap();
        assert_eq!(true, facts["matches"][0]["line_truncated"]);
        assert_eq!(1, facts["next_offset"]);
        let facts = local.structured.unwrap();
        assert_eq!(20, facts["match_count"]);
        assert_eq!(false, facts["has_more"]);
    }

    #[test]
    fn search_rejects_malformed_filters_and_incompatible_options() {
        let dir = workspace();
        for args in [
            serde_json::json!({"pattern":""}),
            serde_json::json!({"pattern":"main","path":false}),
            serde_json::json!({"pattern":"main","path":""}),
            serde_json::json!({"pattern":"main","include":["*.md"]}),
            serde_json::json!({"pattern":"main","include":""}),
            serde_json::json!({"pattern":"main","view":null}),
            serde_json::json!({"pattern":"main","offset":-1}),
            serde_json::json!({"pattern":"main","limit":0}),
            serde_json::json!({"pattern":"main","context":"2"}),
            serde_json::json!({"pattern":"main","context":-1}),
            serde_json::json!({"pattern":"main","view":"files","context":5}),
            serde_json::json!({"pattern":"main","view":"count","context":1}),
        ] {
            assert_eq!(search_text(&args, dir.path()).status, "error", "{args}");
        }
    }

    #[test]
    fn search_text_files_view_preserves_alphabetical_order() {
        let dir = workspace();
        std::fs::write(dir.path().join("z.txt"), "TODO z\n").unwrap();
        std::fs::write(dir.path().join("a.txt"), "TODO a\n").unwrap();
        std::fs::write(dir.path().join("m.txt"), "TODO m\n").unwrap();

        let result = search_text(
            &serde_json::json!({"pattern": "TODO", "view": "files"}),
            dir.path(),
        );
        assert_eq!(result.status, "ok");
        let files: Vec<&str> = result.model_content.lines().collect();
        assert_eq!(files, vec!["a.txt", "m.txt", "z.txt"]);
    }
}
