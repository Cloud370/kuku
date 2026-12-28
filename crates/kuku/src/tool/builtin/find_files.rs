use std::collections::BinaryHeap;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::WorkspaceIoLimits;
use crate::tool::ToolResultEnvelope;

use super::common::{
    FileCancellation, FileScope, ScanDeadline, bounded_lines, charge_entry, ensure_active,
    file_read_error, glob_match, is_default_excluded_dir, is_io_limit, optional_positive_usize,
    plural, relative_path, resolve_path, verify_directory, workspace_path_blocked,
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
    limits: WorkspaceIoLimits,
    cancelled: &FileCancellation<'_>,
) -> ToolResultEnvelope {
    let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
    let pattern = args.get("pattern").and_then(Value::as_str);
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
    let max_depth = args
        .get("max_depth")
        .and_then(Value::as_u64)
        .map(|v| u32::try_from(v).unwrap_or(u32::MAX))
        .unwrap_or_else(|| pattern.map_or(0, |_| u32::MAX));
    let root = match scope.resolve(path, resolve_path) {
        Ok(root) => root,
        Err(result) => return result,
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
        pattern,
        max_depth,
        0,
        &mut listing,
        cancelled,
    ) {
        Ok(()) => None,
        Err(error) if is_io_limit(&error) => Some(error.to_string()),
        Err(error) => return file_read_error(Path::new(path), error),
    };
    let scan_complete = budget_reason.is_none();
    let entry_count = listing.count;
    let entries: Vec<_> = listing
        .first
        .into_sorted_vec()
        .into_iter()
        .map(|(_, _, path)| path)
        .collect();
    let directory_count = listing.directories;
    let file_count = entry_count - directory_count;
    let overview = !scan_complete
        || after.is_some()
        || limit == 1
        || entry_count == 0
        || entries.len() < entry_count
        || listing.first_bytes > FIND_FILES_MAX_BYTES + 1;
    let visible = if overview {
        bounded_lines(&entries, FIND_FILES_MAX_BYTES - LISTING_NOTICE_BYTES)
    } else {
        &entries[..]
    };
    let page_count = visible.len();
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
    let model_content = if overview {
        let hint = if !scan_complete {
            " List a smaller folder with path.".to_owned()
        } else if let Some(last) = next_after {
            let cursor = serde_json::to_string(last).expect("serialize a path string");
            if cursor.len() <= 128 {
                format!(" Use after={cursor} to continue, or narrow path or pattern.")
            } else {
                " Pass the last listed path as after to continue, or narrow path or pattern."
                    .to_owned()
            }
        } else if page_truncated {
            " Next path exceeds the preview limit. Narrow path or pattern.".to_owned()
        } else {
            String::new()
        };
        let mut text = format!("{summary} Showing {page_count}.{hint}");
        for path in visible {
            text.push('\n');
            text.push_str(path);
        }
        text
    } else {
        visible.join("\n")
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
        "entries": visible,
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
    pattern: Option<&str>,
    max_depth: u32,
    depth: u32,
    listing: &mut Listing<'_>,
    cancelled: &FileCancellation<'_>,
) -> std::io::Result<()> {
    ensure_active(cancelled)?;
    if root.is_file() {
        push_entry(root, workspace, pattern, listing);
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
        let file_name_str = file_name.to_string_lossy();
        let path = entry.path();
        let relative = relative_path(&path, workspace);
        if workspace_path_blocked(&relative) {
            continue;
        }

        if file_type.is_dir() {
            if is_default_excluded_dir(&file_name_str) {
                continue;
            }
            let (add_dir, recurse) = match pattern {
                None => (true, true),
                Some(p) if !p.contains('/') => (false, true),
                Some(p) => {
                    let dir = format!("{relative}/");
                    let wildcard_prefix = p.split('*').next().unwrap_or("");
                    let dominated = if wildcard_prefix.is_empty() {
                        !p.contains("**")
                    } else {
                        !wildcard_prefix.starts_with(&dir) || wildcard_prefix.len() <= dir.len()
                    };
                    (!dominated, dir_should_traverse(p, &dir))
                }
            };
            if add_dir {
                let directory = if listing.absolute_paths {
                    format!("{}{}", path.display(), std::path::MAIN_SEPARATOR_STR)
                } else {
                    format!("{relative}/")
                };
                listing.push(directory, EntryKind::Directory);
            }
            if recurse && depth < max_depth {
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
            push_entry(&path, workspace, pattern, listing);
        }
    }
    Ok(())
}

fn dir_should_traverse(pattern: &str, dir: &str) -> bool {
    let pattern = pattern.replace('\\', "/");
    let dir = dir.replace('\\', "/");
    if pattern.starts_with("**/") {
        return true;
    }
    if let Some(after) = pattern.strip_prefix("**") {
        return after.is_empty() || after.starts_with('/');
    }
    let wildcard_prefix = pattern.split('*').next().unwrap_or("");
    if wildcard_prefix.is_empty() {
        return pattern.contains("**");
    }
    wildcard_prefix.starts_with(&dir)
}

fn push_entry(path: &Path, workspace: &Path, pattern: Option<&str>, listing: &mut Listing<'_>) {
    let Ok(relative) = path.strip_prefix(workspace) else {
        return;
    };
    let relative = relative.to_string_lossy().replace('\\', "/");

    if pattern.is_some_and(|p| !glob_match(p, &relative)) {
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
        let absolute = find_files(&serde_json::json!({"path": outside.path()}), dir.path());
        assert_eq!(absolute.status, "ok");
        let expected = outside.path().join("notes.txt").canonicalize().unwrap();
        assert_eq!(absolute.model_content, expected.to_str().unwrap());
        let protected = outside.path().join(".ssh").join("nested");
        std::fs::create_dir_all(&protected).unwrap();
        let protected = find_files(&serde_json::json!({"path": protected}), dir.path());
        assert_eq!(protected.status, "blocked");
        let blocked = find_files(&serde_json::json!({"path": ".."}), dir.path());
        assert_eq!(blocked.status, "blocked");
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
        assert!(result.model_content.starts_with("Found 180 entries"));
        assert!(result.model_content.contains("narrow path or pattern"));
        let data = result.structured.unwrap();
        assert_eq!(data["entry_count"], 180);
        assert_eq!(data["scan_complete"], true);
        assert_eq!(data["page_truncated"], true);
        assert_eq!(
            data["next_after"],
            *data["entries"].as_array().unwrap().last().unwrap()
        );
        assert_eq!(
            data["entries"].as_array().unwrap().len() + 1,
            result.model_content.lines().count()
        );
        let next = find_files(
            &serde_json::json!({"limit":1000,"after":data["next_after"]}),
            dir.path(),
        );
        let facts = next.structured.unwrap();
        assert_eq!(facts["entry_count"], 180);
        assert_eq!(facts["next_after"], Value::Null);
        let first_page = data["page_count"].as_u64().unwrap();
        assert_eq!(first_page + facts["page_count"].as_u64().unwrap(), 180);
        assert!(
            facts["entries"][0]
                .as_str()
                .unwrap()
                .starts_with(&format!("{first_page:03}-"))
        );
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
            assert_eq!(data["entries"], serde_json::json!([path]));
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
    fn listing_validates_page_parameters() {
        let dir = workspace();
        for args in [
            serde_json::json!({"limit":0}),
            serde_json::json!({"after":""}),
            serde_json::json!({"after":4}),
        ] {
            assert_eq!(find_files(&args, dir.path()).status, "error");
        }
    }
}
