use std::collections::BinaryHeap;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::WorkspaceIoLimits;
use crate::tool::ToolResultEnvelope;

use super::common::{
    FileCancellation, FileGlob, FileScope, ReadBy, ScanDeadline, bounded_lines, charge_entry,
    ensure_active, file_read_error, is_default_excluded_dir, is_io_limit, optional_positive_usize,
    page_footer, page_path, path_literal, plural, relative_path, resolve_path, verify_directory,
    workspace_path_blocked,
};

const FIND_FILES_MAX_BYTES: usize = 8_000;
const LISTING_NOTICE_BYTES: usize = 384;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum EntryKind {
    Directory,
    File,
}

fn entry_key(kind: EntryKind, path: &str) -> (EntryKind, usize, &str) {
    (
        kind,
        path.bytes().filter(|byte| *byte == b'/').count(),
        path,
    )
}

#[derive(Default)]
struct Listing<'a> {
    after: Option<(EntryKind, usize, &'a str)>,
    limit: usize,
    count: usize,
    directories: usize,
    remaining: usize,
    entries_left: usize,
    absolute_paths: bool,
    deadline: ScanDeadline,
    first_bytes: usize,
    first: BinaryHeap<(EntryKind, usize, String)>,
}

impl Listing<'_> {
    fn push(&mut self, path: String, kind: EntryKind) {
        self.count += 1;
        self.directories += usize::from(kind == EntryKind::Directory);
        // Apply the same ordering as the heap without retaining earlier pages.
        let key = entry_key(kind, &path);
        if self.after.is_some_and(|after| key <= after) {
            return;
        }
        self.remaining += 1;
        if (self.first.len() == self.limit || self.first_bytes > FIND_FILES_MAX_BYTES)
            && self
                .first
                .peek()
                .is_some_and(|(tail_kind, tail_depth, tail_path)| {
                    key >= (*tail_kind, *tail_depth, tail_path.as_str())
                })
        {
            return;
        }
        self.first_bytes += path.len() + 1;
        self.first.push((kind, key.1, path));
        while let Some((_, _, last)) = self.first.peek() {
            let shorter = self.first_bytes - last.len() - 1;
            if self.first.len() <= self.limit && shorter <= FIND_FILES_MAX_BYTES {
                break;
            }
            self.first_bytes = shorter;
            self.first.pop();
        }
    }
}

pub(crate) fn find_files(
    args: &Value,
    scope: FileScope<'_>,
    read_by: ReadBy,
    limits: WorkspaceIoLimits,
    cancelled: &FileCancellation<'_>,
) -> ToolResultEnvelope {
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
    let limit = match optional_positive_usize(args, "limit") {
        Ok(limit) => limit.unwrap_or(100),
        Err(result) => return result,
    };
    let after = match args.get("after") {
        None => None,
        Some(Value::String(path)) if !path.is_empty() => {
            let kind = if path.ends_with('/') || path.ends_with(std::path::MAIN_SEPARATOR) {
                EntryKind::Directory
            } else {
                EntryKind::File
            };
            Some(entry_key(kind, path))
        }
        Some(_) => {
            return ToolResultEnvelope::error(
                "failed: invalid after",
                "after must be a non-empty path from the listing",
            );
        }
    };
    let root = match scope.resolve(path, resolve_path) {
        Ok(root) => root,
        Err(result) => return result,
    };
    let pattern = match FileGlob::parse(args, "pattern", &root.path) {
        Ok(pattern) => pattern,
        Err(result) => return result,
    };
    let max_depth = match args.get("max_depth") {
        None if pattern.is_none() => 0,
        None => u32::MAX,
        Some(value) => match value.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(depth) => depth,
            None => {
                return ToolResultEnvelope::error(
                    "failed: invalid max_depth",
                    format!("max_depth must be an integer between 0 and {}", u32::MAX),
                );
            }
        },
    };
    let mut listing = Listing {
        after,
        limit,
        entries_left: limits.scan_entries,
        absolute_paths: root.external,
        deadline: ScanDeadline::new(limits.scan_timeout_ms),
        ..Listing::default()
    };
    let budget_reason = match collect_entries(
        &root.path,
        &root.workspace,
        pattern.as_ref(),
        max_depth,
        0,
        &mut listing,
        cancelled,
    ) {
        Ok(()) => None,
        Err(error) if is_io_limit(&error) => Some(error.to_string()),
        Err(error) => return file_read_error(Path::new(path), error),
    };
    render_listing(listing, path, &args["pattern"], budget_reason, read_by)
}

fn render_listing(
    listing: Listing<'_>,
    path: &str,
    pattern: &Value,
    budget_reason: Option<String>,
    read_by: ReadBy,
) -> ToolResultEnvelope {
    let scan_complete = budget_reason.is_none();
    let limit = listing.limit;
    let entry_count = listing.count;
    let paths: Vec<_> = listing
        .first
        .into_sorted_vec()
        .into_iter()
        .map(|(_, _, path)| path)
        .collect();
    let directory_count = listing.directories;
    let file_count = entry_count - directory_count;
    let rows = match read_by {
        ReadBy::Model => paths.iter().map(|path| page_path(path)).collect::<Vec<_>>(),
        ReadBy::Executor => Vec::new(),
    };
    let overview = !scan_complete
        || listing.after.is_some()
        || paths.len() == limit
        || entry_count == 0
        || paths.len() < entry_count
        || bounded_lines(&rows, FIND_FILES_MAX_BYTES).len() < rows.len();
    let page_count = match read_by {
        ReadBy::Model if overview => {
            bounded_lines(&rows, FIND_FILES_MAX_BYTES - LISTING_NOTICE_BYTES).len()
        }
        ReadBy::Model => rows.len(),
        ReadBy::Executor => {
            // A single Windows path can exceed the entire preview. Keep the
            // cursor usable and let the script bridge enforce its own byte cap.
            match bounded_lines(&paths, FIND_FILES_MAX_BYTES) {
                [] if !paths.is_empty() => 1,
                page => page.len(),
            }
        }
    };
    let visible = &paths[..page_count];
    let page_truncated = page_count < listing.remaining;
    let next_after = visible.last().filter(|_| scan_complete && page_truncated);
    let noun = if entry_count == 1 { "entry" } else { "entries" };
    let totals = format!(
        "{entry_count} {noun} ({directory_count} folder{}, {file_count} file{})",
        plural(directory_count),
        plural(file_count),
    );
    let summary = match budget_reason.as_deref() {
        Some(reason) => format!("Directory scan incomplete ({reason}). Found {totals} so far."),
        None => format!("Found {totals}."),
    };
    let model_content = if matches!(read_by, ReadBy::Executor) {
        summary.clone()
    } else if !scan_complete {
        let mut text = format!("{summary} Showing {page_count}. List a smaller folder with path.");
        for path in &rows[..page_count] {
            text.push('\n');
            text.push_str(path);
        }
        text
    } else if overview {
        let hint = if let Some(last) = next_after {
            // The cursor is a copyable JSON string inside an XML notice.
            let cursor = path_literal(last);
            if cursor.len() <= 128 {
                format!(" Use after={cursor} to continue, or narrow path or pattern.")
            } else {
                " Pass the last listed path as after to continue, or narrow path or pattern."
                    .to_owned()
            }
        } else if page_truncated {
            " Next path exceeds the preview limit. Narrow path or pattern.".to_owned()
        } else {
            " End of results.".to_owned()
        };
        let mut text = rows[..page_count].join("\n");
        page_footer(
            &mut text,
            format_args!("{summary} Showing {page_count}.{hint}"),
        );
        text
    } else {
        rows.join("\n")
    };
    let structured = serde_json::json!({
        "kind": "file_list",
        "path": path,
        "pattern": pattern,
        "entry_count": entry_count,
        "directory_count": directory_count,
        "file_count": file_count,
        "page_count": page_count,
        "limit": limit,
        "page_truncated": page_truncated,
        "has_more": next_after.is_some(),
        "next_after": next_after,
        "scan_complete": scan_complete,
        "scan_limit": budget_reason,
        "paths": visible,
    });

    if !scan_complete || page_truncated {
        ToolResultEnvelope::ok_truncated(summary, model_content, structured)
    } else {
        ToolResultEnvelope::ok(summary, model_content, structured)
    }
}

fn collect_entries(
    root: &Path,
    workspace: &Path,
    pattern: Option<&FileGlob<'_>>,
    max_depth: u32,
    depth: u32,
    listing: &mut Listing<'_>,
    cancelled: &FileCancellation<'_>,
) -> std::io::Result<()> {
    ensure_active(cancelled)?;
    if root.is_file() {
        push_file(root, relative_path(root, workspace), pattern, listing);
        return Ok(());
    }
    if depth > max_depth {
        return Ok(());
    }
    verify_directory(root)?;
    for entry in fs::read_dir(root)? {
        listing.deadline.check()?;
        charge_entry(&mut listing.entries_left, cancelled)?;
        let entry = entry?;
        let file_type = entry.file_type()?;
        let file_name = entry.file_name();
        // Lossy conversion can give different files the same pagination key.
        let file_name_str = file_name
            .to_str()
            .ok_or_else(|| std::io::Error::other("cannot list a path with a non-Unicode name"))?;
        let path = entry.path();
        let relative = relative_path(&path, workspace);
        if workspace_path_blocked(&relative) {
            continue;
        }

        if file_type.is_dir() {
            if is_default_excluded_dir(file_name_str) {
                continue;
            }
            if pattern.is_none() {
                let directory = if listing.absolute_paths {
                    format!("{}{}", path.display(), std::path::MAIN_SEPARATOR_STR)
                } else {
                    format!("{relative}/")
                };
                listing.push(directory, EntryKind::Directory);
            }
            if depth < max_depth && pattern.is_none_or(|glob| glob.may_match_below(&path)) {
                collect_entries(
                    &path,
                    workspace,
                    pattern,
                    max_depth,
                    depth + 1,
                    listing,
                    cancelled,
                )?;
            }
        } else if file_type.is_file() {
            push_file(&path, relative, pattern, listing);
        }
    }
    Ok(())
}

fn push_file(
    path: &Path,
    relative: String,
    pattern: Option<&FileGlob<'_>>,
    listing: &mut Listing<'_>,
) {
    if pattern.is_some_and(|glob| !glob.matches(path)) {
        return;
    }
    let display = if listing.absolute_paths {
        path.to_string_lossy().into_owned()
    } else {
        relative
    };
    listing.push(display, EntryKind::File);
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::test_helpers::workspace;
    use super::*;

    fn find_files(args: &Value, workspace: &Path) -> ToolResultEnvelope {
        super::find_files(
            args,
            FileScope::Unprepared(workspace),
            ReadBy::Model,
            WorkspaceIoLimits::default(),
            &|| false,
        )
    }

    #[test]
    fn directory_listing_can_stop_while_traversing_entries() {
        let dir = workspace();
        let checks = AtomicUsize::new(0);
        let stop = || checks.fetch_add(1, Ordering::Relaxed) >= 2;
        let result = super::find_files(
            &serde_json::json!({}),
            FileScope::Unprepared(dir.path()),
            ReadBy::Model,
            WorkspaceIoLimits::default(),
            &stop,
        );

        assert_eq!("cancelled", result.status);
        assert_eq!(3, checks.load(Ordering::Relaxed));
    }

    #[test]
    fn directory_listing_reports_incomplete_coverage_before_entries() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["first.txt", "second.txt"] {
            fs::write(dir.path().join(file), "").unwrap();
        }
        let result = super::find_files(
            &serde_json::json!({}),
            FileScope::Unprepared(dir.path()),
            ReadBy::Model,
            WorkspaceIoLimits {
                scan_entries: 1,
                ..Default::default()
            },
            &|| false,
        );
        assert!(
            result
                .model_content
                .starts_with("Directory scan incomplete")
        );
        assert!(
            result
                .model_content
                .contains("List a smaller folder with path")
        );
        let facts = result.structured.unwrap();
        assert_eq!(facts["scan_complete"], false);
        assert_eq!(facts["entry_count"], 1);
        assert_eq!(facts["page_truncated"], false);
        assert_eq!(facts["next_after"], Value::Null);
    }

    #[test]
    #[cfg(unix)]
    fn a_lossy_filename_cannot_become_an_ambiguous_page_cursor() {
        let dir = tempfile::tempdir().unwrap();
        let name = "\u{fffd}.txt";
        fs::write(dir.path().join(name), "").unwrap();
        let args = serde_json::json!({"limit":1});
        let page = find_files(&args, dir.path()).structured.unwrap();
        assert_eq!(page["paths"], serde_json::json!([name]));
        assert_eq!(page["has_more"], false);

        if super::super::test_helpers::add_non_unicode_file(dir.path()) {
            let result = find_files(&args, dir.path());
            assert_eq!(result.status, "error");
            assert!(result.model_content.contains("non-Unicode"));
        }
    }

    #[test]
    fn find_files_defaults_to_immediate_entries_with_dirs_first() {
        let dir = workspace();
        let result = find_files(&serde_json::json!({"path": "."}), dir.path());

        assert_eq!(result.status, "ok");
        let lines: Vec<_> = result.model_content.lines().collect();
        assert!(lines.contains(&"docs/"), "dirs with trailing /: {lines:?}");
        assert!(lines.contains(&"README.md"));
        assert!(
            lines
                .iter()
                .all(|entry| !entry.trim_end_matches('/').contains('/'))
        );
        assert!(!result.model_content.contains(".git"));
        let structured = result.structured.unwrap();
        assert_eq!(structured["entry_count"], lines.len());
        assert_eq!(structured["paths"], serde_json::json!(lines));
        assert!(structured.get("entries").is_none());
        let nested = find_files(&serde_json::json!({"path": "docs"}), dir.path());
        assert_eq!(nested.model_content, "docs/tools.md");
    }

    #[test]
    fn find_files_filters_globs_and_distinguishes_absolute_paths_from_relative_escapes() {
        let dir = workspace();
        let md = find_files(
            &serde_json::json!({"path": ".", "pattern": "*.md"}),
            dir.path(),
        );
        assert_eq!(
            md.model_content.lines().collect::<Vec<_>>(),
            vec!["README.md", "docs/tools.md"]
        );

        let docs = find_files(
            &serde_json::json!({"path": ".", "pattern": "docs/*"}),
            dir.path(),
        );
        assert_eq!(docs.model_content, "docs/tools.md");

        let recursive_docs = find_files(
            &serde_json::json!({"path": ".", "pattern": "docs/**/*.md"}),
            dir.path(),
        );
        assert_eq!(recursive_docs.model_content, "docs/tools.md");

        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("notes.txt"), "outside").unwrap();
        let expected = outside.path().join("notes.txt").canonicalize().unwrap();
        for args in [
            serde_json::json!({"path":outside.path()}),
            serde_json::json!({"path":outside.path(),"pattern":"./notes.txt"}),
        ] {
            let absolute = find_files(&args, dir.path());
            assert_eq!(absolute.status, "ok");
            assert_eq!(absolute.model_content, expected.to_str().unwrap());
        }
        let protected = outside.path().join(".ssh").join("nested");
        std::fs::create_dir_all(&protected).unwrap();
        let protected = find_files(&serde_json::json!({"path": protected}), dir.path());
        assert_eq!(protected.status, "blocked");
        let blocked = find_files(&serde_json::json!({"path": ".."}), dir.path());
        assert_eq!(blocked.status, "blocked");
    }

    #[test]
    fn file_globs_use_the_search_root_and_page_with_display_paths() {
        let dir = workspace();
        fs::create_dir(dir.path().join("src/nested")).unwrap();
        fs::write(dir.path().join("src/nested/main.rs"), "").unwrap();
        for pattern in ["main.rs", "*.rs"] {
            let mut args = serde_json::json!({"path":"src","pattern":pattern,"limit":1});
            let page = find_files(&args, dir.path()).structured.unwrap();
            assert_eq!(page["entry_count"], 2);
            assert_eq!(page["paths"], serde_json::json!(["src/main.rs"]));
            assert_eq!(page["next_after"], "src/main.rs");
            args["after"] = page["next_after"].clone();
            let last = find_files(&args, dir.path()).structured.unwrap();
            assert_eq!(last["paths"], serde_json::json!(["src/nested/main.rs"]));
            assert_eq!(last["has_more"], false);
        }
        for (path, pattern, expected) in [
            ("src", "./main.rs", "src/main.rs"),
            ("src", "./*.rs", "src/main.rs"),
            ("src", "nested/main.rs", "src/nested/main.rs"),
            ("src/main.rs", "./main.rs", "src/main.rs"),
            #[cfg(windows)]
            ("src", r".\nested\main.rs", "src/nested/main.rs"),
        ] {
            let args = serde_json::json!({"path":path,"pattern":pattern});
            assert_eq!(find_files(&args, dir.path()).model_content, expected);
        }
    }

    #[test]
    fn file_globs_page_only_matching_files_and_keep_literal_brackets() {
        let dir = workspace();
        fs::create_dir(dir.path().join("src/nested")).unwrap();
        for path in ["src/[id].rs", "src/nested/main.rs", "src/nested/i.rs"] {
            fs::write(dir.path().join(path), "").unwrap();
        }
        for (pattern, expected) in [
            ("src/*.rs", vec!["src/[id].rs", "src/main.rs"]),
            ("**/main.rs", vec!["src/main.rs", "src/nested/main.rs"]),
            ("**/[id].rs", vec!["src/[id].rs"]),
            ("*/nested/?.rs", vec!["src/nested/i.rs"]),
            ("src/**/ma*.rs", vec!["src/main.rs", "src/nested/main.rs"]),
            (
                "**/*.rs",
                vec![
                    "src/[id].rs",
                    "src/main.rs",
                    "src/nested/i.rs",
                    "src/nested/main.rs",
                ],
            ),
        ] {
            let mut args = serde_json::json!({"pattern":pattern,"limit":1});
            for (index, path) in expected.iter().enumerate() {
                let facts = find_files(&args, dir.path()).structured.unwrap();
                assert_eq!(facts["scan_complete"], true);
                assert_eq!(facts["entry_count"], expected.len(), "{pattern}");
                assert_eq!(facts["directory_count"], 0);
                assert_eq!(facts["paths"], serde_json::json!([path]), "{pattern}");
                assert_eq!(facts["has_more"], index + 1 < expected.len());
                args["after"] = facts["next_after"].clone();
            }
        }
    }

    #[test]
    fn find_files_respects_max_depth() {
        let dir = workspace();
        std::fs::create_dir_all(dir.path().join("a/b/c")).unwrap();
        std::fs::write(dir.path().join("a/b/c/deep.txt"), "deep").unwrap();

        let shallow = find_files(
            &serde_json::json!({"path": ".", "max_depth": 1}),
            dir.path(),
        );
        let lines: Vec<_> = shallow.model_content.lines().collect();
        assert!(lines.contains(&"a/"), "a/ at depth 0: {lines:?}");
        assert!(lines.contains(&"a/b/"), "a/b/ at depth 1: {lines:?}");
        assert!(
            !lines.iter().any(|l| l.starts_with("a/b/c")),
            "a/b/c at depth 2 should be excluded: {lines:?}"
        );
    }

    #[test]
    fn find_files_excludes_build_dirs() {
        let dir = workspace();
        std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("target/debug/build.txt"), "build").unwrap();
        std::fs::write(dir.path().join("node_modules/pkg/index.js"), "js").unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();

        let result = find_files(
            &serde_json::json!({"path": ".", "max_depth": 2}),
            dir.path(),
        );
        assert!(!result.model_content.contains("target"));
        assert!(!result.model_content.contains("node_modules"));
        assert!(result.model_content.contains("src/main.rs"));
    }

    #[test]
    fn find_files_penetrates_excluded_dirs_when_explicit_path() {
        let dir = workspace();
        std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
        std::fs::write(dir.path().join("target/debug/build.txt"), "build").unwrap();

        let result = find_files(
            &serde_json::json!({"path": "target", "max_depth": 1}),
            dir.path(),
        );
        assert!(result.model_content.contains("debug/"));
        assert!(result.model_content.contains("build.txt"));
    }

    #[test]
    fn quoted_page_paths_keep_the_raw_cursor_and_fit_the_rendered_budget() {
        let paths = (0..60)
            .map(|id| format!("{id:02}-目录\n{}\u{2028}file", "<".repeat(32)))
            .collect::<Vec<_>>();
        let mut seen = Vec::new();
        let mut after = None::<String>;
        loop {
            let mut listing = Listing {
                limit: 100,
                after: after
                    .as_deref()
                    .map(|path| entry_key(EntryKind::File, path)),
                ..Listing::default()
            };
            for path in &paths {
                listing.push(path.clone(), EntryKind::File);
            }
            let page = render_listing(listing, ".", &Value::Null, None, ReadBy::Model);
            assert!(page.model_content.len() <= FIND_FILES_MAX_BYTES);
            let facts = page.structured.unwrap();
            let (rows, footer) = page.model_content.rsplit_once('\n').unwrap();
            assert!(footer.starts_with("<kuku_page>"));
            assert!(!rows.contains(['<', '\u{2028}']));
            let decoded = rows
                .lines()
                .map(|row| serde_json::from_str::<String>(row).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(facts["paths"], serde_json::json!(decoded));
            seen.extend(decoded);
            assert!(seen.len() <= paths.len());
            if facts["has_more"] == false {
                break;
            }
            after = Some(facts["next_after"].as_str().unwrap().to_owned());
            assert_eq!(after.as_ref(), seen.last());
        }
        assert_eq!(seen, paths);
    }

    #[test]
    fn a_path_larger_than_the_preview_still_advances_the_script_cursor() {
        // Exercise Windows-length paths on every host without depending on its filesystem.
        let dir = "subdirectory/".repeat(650);
        let first = format!("{dir}a.md");
        let last = format!("{dir}b.md");
        let page = |read_by, after: Option<&str>| {
            let mut listing = Listing {
                limit: 100,
                after: after.map(|path| entry_key(EntryKind::File, path)),
                ..Listing::default()
            };
            for path in [&last, &first] {
                listing.push(path.clone(), EntryKind::File);
            }
            render_listing(listing, ".", &Value::Null, None, read_by)
        };
        let preview = page(ReadBy::Model, None);
        assert!(preview.model_content.len() <= FIND_FILES_MAX_BYTES);
        assert!(preview.model_content.contains("exceeds the preview limit"));
        let start = page(ReadBy::Executor, None).structured.unwrap();
        assert_eq!(start["paths"], serde_json::json!([first]));
        assert_eq!(start["has_more"], true);
        assert_eq!(start["next_after"], first);
        let end = page(ReadBy::Executor, start["next_after"].as_str())
            .structured
            .unwrap();
        assert_eq!(end["paths"], serde_json::json!([last]));
        assert_eq!(end["has_more"], false);
        assert_eq!(end["entry_count"], 2);
    }

    #[test]
    fn oversized_listing_keeps_its_count_and_narrowing_hint_inside_the_result_budget() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..180 {
            fs::write(
                dir.path().join(format!("{i:03}-{}.txt", "字".repeat(24))),
                "",
            )
            .unwrap();
        }
        let result = find_files(&serde_json::json!({"limit":1000}), dir.path());
        assert!(result.truncated);
        assert!(result.model_content.len() <= FIND_FILES_MAX_BYTES);
        assert!(
            result
                .model_content
                .contains("\n<kuku_page>Found 180 entries")
        );
        assert!(result.model_content.contains("narrow path or pattern"));
        let data = result.structured.unwrap();
        assert_eq!(data["entry_count"], 180);
        assert_eq!(data["scan_complete"], true);
        assert_eq!(data["page_truncated"], true);
        assert_eq!(
            data["next_after"],
            *data["paths"].as_array().unwrap().last().unwrap()
        );
        assert_eq!(
            data["paths"].as_array().unwrap().len() + 1,
            result.model_content.lines().count()
        );
        let next = find_files(
            &serde_json::json!({"limit":1000,"after":data["next_after"]}),
            dir.path(),
        );
        assert!(next.model_content.ends_with("End of results.</kuku_page>"));
        let facts = next.structured.unwrap();
        assert_eq!(facts["entry_count"], 180);
        assert_eq!(facts["next_after"], Value::Null);
        let first_page = data["page_count"].as_u64().unwrap();
        assert_eq!(first_page + facts["page_count"].as_u64().unwrap(), 180);
        assert!(
            facts["paths"][0]
                .as_str()
                .unwrap()
                .starts_with(&format!("{first_page:03}-"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn literal_backslashes_do_not_collide_with_directory_separators() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("a")).unwrap();
        fs::write(dir.path().join("a/b"), "nested").unwrap();
        fs::write(dir.path().join(r"a\b"), "literal").unwrap();
        let first = find_files(&serde_json::json!({"pattern":"**", "limit":1}), dir.path())
            .structured
            .unwrap();
        assert_eq!(first["next_after"], r"a\b");
        let second = find_files(
            &serde_json::json!({"pattern":"**", "after":first["next_after"]}),
            dir.path(),
        )
        .structured
        .unwrap();
        assert_eq!(second["paths"], serde_json::json!(["a/b"]));
        let exact = find_files(&serde_json::json!({"pattern":r"a\b"}), dir.path())
            .structured
            .unwrap();
        assert_eq!(exact["paths"], first["paths"]);
    }

    #[test]
    fn listing_pages_resume_across_directory_depth_and_file_boundaries() {
        let dir = workspace();
        fs::create_dir(dir.path().join("docs/nested")).unwrap();
        let expected = [
            "docs/",
            "src/",
            "docs/nested/",
            "README.md",
            "docs/tools.md",
            "src/main.rs",
        ];
        let mut args = serde_json::json!({"max_depth": 2, "limit": 1});
        for (index, path) in expected.iter().enumerate() {
            let result = find_files(&args, dir.path());
            let data = result.structured.unwrap();
            let more = index + 1 < expected.len();
            assert_eq!(data["entry_count"], expected.len());
            assert_eq!(data["directory_count"], 3);
            assert_eq!(data["file_count"], 3);
            assert_eq!(data["page_count"], 1);
            assert_eq!(data["paths"], serde_json::json!([path]));
            assert_eq!(data["has_more"], more);
            assert_eq!(result.truncated, more);
            if more {
                assert_eq!(data["next_after"], *path);
                assert!(result.model_content.contains(&format!("after={path:?}")));
            } else {
                assert_eq!(data["next_after"], Value::Null);
            }
            args["after"] = Value::from(*path);
        }
        let end = find_files(&args, dir.path()).structured.unwrap();
        assert_eq!(end["entry_count"], expected.len());
        assert_eq!(end["page_count"], 0);
        assert_eq!(end["next_after"], Value::Null);
    }

    #[test]
    fn listing_rejects_malformed_filters_and_page_parameters() {
        let dir = workspace();
        for args in [
            serde_json::json!({"path":""}),
            serde_json::json!({"path":false}),
            serde_json::json!({"pattern":""}),
            serde_json::json!({"pattern":["*.rs"]}),
            serde_json::json!({"pattern":"*.rs","max_depth":-1}),
            serde_json::json!({"max_depth":"0"}),
            serde_json::json!({"max_depth":u64::from(u32::MAX) + 1}),
            serde_json::json!({"limit":0}),
            serde_json::json!({"after":""}),
            serde_json::json!({"after":4}),
        ] {
            assert_eq!(find_files(&args, dir.path()).status, "error", "{args}");
        }
    }
}
