use std::borrow::Cow;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde_json::Value;

use crate::tool::ToolResultEnvelope;
pub(super) use crate::util::path::is_default_excluded_dir;
use crate::util::path::{is_blocked_relative_path, normalize_path_sep};

mod file_io;
mod snapshot;

pub(crate) use file_io::{
    FILE_BUFFER_BYTES, FILE_SCAN_BYTES, FileCancellation, IoLimit, LimitedReader, ScanDeadline,
    StableFile, Utf8Reader, WorkspaceFiles, append_text, charge_entry, content_hash, ensure_active,
    file_read_error, file_version, file_version_with_text, format_content_hash, invalid_utf8,
    is_cancellation, is_io_limit, mutation_preview, publish_file, read_file_as_utf8_bounded,
    remove_observed_file, valid_utf8_prefix, write_atomically,
};
pub(crate) use file_io::{Publication, WorkspaceCommitError};
pub(super) use snapshot::{
    EditMatch, WriteEvidence, WriteSnapshotLookup, expected_version, find_covering_read,
    require_version, snapshot_stale_error, text_matches,
};
pub(crate) use snapshot::{ExecutorObservation, ExecutorObservationSource};

pub(super) struct ResolvedPath {
    pub(super) workspace: PathBuf,
    pub(super) path: PathBuf,
    pub(super) relative: String,
    pub(super) external: bool,
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadBy {
    Model,
    Executor,
}

// The last, unnumbered line is for the model. Hosts and scripts use the
// structured fields directly, even if the file itself contains this tag.
pub(super) fn page_footer(text: &mut String, notice: impl std::fmt::Display) {
    use std::fmt::Write;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let _ = write!(text, "<kuku_page>{notice}</kuku_page>");
}

// Keep a path on one row and distinguish literal names from page notices.
// Quoted paths are JSON strings. Cursors and structured rows keep the raw name.
pub(super) fn page_path(path: &str) -> Cow<'_, str> {
    if path.starts_with('"') || path.contains(['<', '\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']) {
        Cow::Owned(path_literal(path))
    } else {
        Cow::Borrowed(path)
    }
}

pub(super) fn path_literal(path: &str) -> String {
    serde_json::to_string(path)
        .expect("serialize a path string")
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{85}', "\\u0085")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

#[derive(Clone, Copy)]
pub(crate) enum FileScope<'a> {
    #[cfg(test)]
    Unprepared(&'a Path),
    Prepared(&'a Path),
}

impl FileScope<'_> {
    pub(super) fn resolve(
        self,
        path: &str,
        resolver: fn(&Path, &str) -> Result<ResolvedPath, ToolResultEnvelope>,
    ) -> Result<ResolvedPath, ToolResultEnvelope> {
        match self {
            #[cfg(test)]
            Self::Unprepared(workspace) => resolver(workspace, path),
            Self::Prepared(workspace) => {
                let resolved = resolver(workspace, path)?;
                if resolved.path != workspace.join(path) {
                    return Err(workspace_target_changed());
                }
                Ok(resolved)
            }
        }
    }
}

fn workspace_target_changed() -> ToolResultEnvelope {
    ToolResultEnvelope::blocked(
        "workspace target changed after preparation",
        "read the new target before requesting another action",
    )
}

fn prepare_workspace_path(
    tool: &str,
    args: &Value,
    workspace: &Path,
) -> Result<Option<PathBuf>, ToolResultEnvelope> {
    let optional_path = args.get("path").and_then(Value::as_str);
    let resolved = match tool {
        "find_files" | "search_text" => resolve_path(workspace, optional_path.unwrap_or(".")),
        "read_file" | "edit_file" | "view_image" => {
            resolve_path(workspace, required_path(tool, args)?)
        }
        "write_file" | "stat_file" => resolve_stat_path(workspace, required_path(tool, args)?),
        "remove_file" => resolve_remove_path(workspace, required_path(tool, args)?),
        _ => return Ok(None),
    }?;
    Ok(Some(resolved.path))
}

pub(crate) fn prepare_file_target(
    name: &str,
    args: &mut Value,
    workspace: &Path,
    data_dir: &Path,
) -> Result<(), ToolResultEnvelope> {
    if let Some(target) = file_target(name, args, workspace, data_dir)? {
        args["path"] = target.into();
    }
    Ok(())
}

fn file_target(
    name: &str,
    args: &Value,
    workspace: &Path,
    data_dir: &Path,
) -> Result<Option<String>, ToolResultEnvelope> {
    let Some(path) = prepare_workspace_path(name, args, workspace)? else {
        return Ok(None);
    };
    if matches!(name, "edit_file" | "write_file" | "remove_file") {
        if crate::skill::bundle::is_managed_path(data_dir, &path) {
            return Err(ToolResultEnvelope::blocked(
                "built-in Skill files are read-only",
                "bundled Skill files are managed by kuku and cannot be changed with file tools",
            ));
        }
        if managed_memory_file(data_dir, &path) {
            return Err(ToolResultEnvelope::blocked(
                "memory files are read-only to file tools",
                "Only an authorized memory action can change these files.",
            ));
        }
    }
    let relative = path.strip_prefix(workspace).unwrap_or(&path);
    let target = relative.to_str().ok_or_else(|| {
        ToolResultEnvelope::error("invalid file path", "target must be valid Unicode")
    })?;
    Ok(Some(if target.is_empty() { "." } else { target }.into()))
}

fn managed_memory_file(home: &Path, target: &Path) -> bool {
    let Some(name) = target.file_name() else {
        return false;
    };
    if ![
        "memory.md",
        "memory.json",
        "memory.lock",
        "memory.mode",
        "memory.mode.lock",
    ]
    .iter()
    .any(|reserved| name.eq_ignore_ascii_case(reserved))
    {
        return false;
    }
    let Ok(home) = home.canonicalize() else {
        return false;
    };
    target
        .parent()
        .and_then(|dir| dir.strip_prefix(home).ok())
        .is_some_and(|relative| {
            relative
                .components()
                .next()
                .is_none_or(|part| part.as_os_str().eq_ignore_ascii_case("p"))
        })
}

/// Recheck the prepared target after authorization, before either caller records dispatch.
pub(crate) fn changed_workspace_target(
    name: &str,
    args: &Value,
    workspace: &Path,
    data_dir: &Path,
) -> Option<ToolResultEnvelope> {
    if name == "run_command" {
        return super::run_command::changed_command_directory(args);
    }
    match file_target(name, args, workspace, data_dir) {
        Ok(Some(path)) if args["path"] != path => Some(workspace_target_changed()),
        Ok(_) => None,
        Err(result) => Some(result),
    }
}

pub(super) fn required_path<'a>(
    tool: &str,
    args: &'a Value,
) -> Result<&'a str, ToolResultEnvelope> {
    args.get("path").and_then(Value::as_str).ok_or_else(|| {
        ToolResultEnvelope::error("failed: missing path", format!("{tool} requires path"))
    })
}

pub(super) fn resolve_path(
    workspace: &Path,
    path: &str,
) -> Result<ResolvedPath, ToolResultEnvelope> {
    let (workspace, joined) = workspace_path(workspace, path, false)?;
    let resolved = joined
        .canonicalize()
        .map_err(|error| path_error(path, error))?;
    checked_resolved_path(workspace, resolved, path)
}

pub(super) fn resolve_stat_path(
    workspace: &Path,
    path: &str,
) -> Result<ResolvedPath, ToolResultEnvelope> {
    let (workspace, joined) = workspace_path(workspace, path, true)?;
    let resolved = resolve_with_missing_tail(&joined).map_err(|error| path_error(path, error))?;
    checked_resolved_path(workspace, resolved, path)
}

/// Automatic context reads never have the explicit external-path access of a file tool.
/// Keep the logical directory for provenance, including any in-workspace aliases.
pub(crate) fn context_directory(workspace: &Path, scope: &str) -> io::Result<Option<PathBuf>> {
    if scope.is_empty()
        || Path::new(scope)
            .components()
            .any(|part| !matches!(part, Component::CurDir | Component::Normal(_)))
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let resolved =
        resolve_stat_path(workspace, scope).map_err(|_| io::ErrorKind::PermissionDenied)?;
    // Session setup has already bound the canonical workspace. Reject a retargeted root.
    if resolved.external || resolved.workspace != workspace {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    match fs::symlink_metadata(resolved.path) {
        Ok(metadata) if metadata.is_dir() => {
            Ok(Some(normalize_existing_components(workspace.join(scope))))
        }
        Ok(_) => Err(io::ErrorKind::NotADirectory.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Return the exact workspace-relative target to authorize. A dangling link is
/// an unavailable source, even though opening its target would report NotFound.
pub(crate) fn context_file_target(workspace: &Path, path: &Path) -> io::Result<Option<PathBuf>> {
    // Most scopes have no rules. Only resolve a link chain for an existing entry.
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let target = path.canonicalize()?;
    let relative = target
        .strip_prefix(workspace)
        .map_err(|_| io::ErrorKind::PermissionDenied)?;
    let name = relative.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    if workspace_path_blocked(name) || !fs::symlink_metadata(&target)?.is_file() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(Some(relative.to_owned()))
}

pub(super) fn resolve_remove_path(
    workspace: &Path,
    path: &str,
) -> Result<ResolvedPath, ToolResultEnvelope> {
    let (workspace, joined) = workspace_path(workspace, path, false)?;
    let metadata = fs::symlink_metadata(&joined).map_err(|error| path_error(path, error))?;
    if metadata.is_symlink() {
        return Err(ToolResultEnvelope::blocked(
            format!("blocked: symbolic link: {path}"),
            "remove_file requires the regular file's own path",
        ));
    }
    let resolved = joined
        .canonicalize()
        .map_err(|error| path_error(path, error))?;
    checked_resolved_path(workspace, resolved, path)
}

fn workspace_path(
    workspace: &Path,
    path: &str,
    allow_missing: bool,
) -> Result<(PathBuf, PathBuf), ToolResultEnvelope> {
    let workspace = workspace.canonicalize().map_err(|_| {
        ToolResultEnvelope::error(
            "failed: workspace not found",
            "workspace path does not exist",
        )
    })?;
    let mut joined = workspace.join(path);
    let lexical = normalize_existing_components(joined.clone());
    if let Ok(relative) = lexical.strip_prefix(&workspace) {
        guard_relative(&relative.to_string_lossy())?;
    } else if Path::new(path).is_absolute() {
        guard_relative(path)?;
    }
    let requested = Path::new(path);
    if requested
        .components()
        .any(|part| part == Component::ParentDir)
    {
        joined = resolve_parents(&workspace, requested, allow_missing)
            .map_err(|error| path_error(path, error))?;
    }
    Ok((workspace, joined))
}

// Some platforms collapse "file/.." during canonicalization. Resolve each link
// and verify the directory before stepping up, even after a missing component.
fn resolve_parents(workspace: &Path, path: &Path, allow_missing: bool) -> io::Result<PathBuf> {
    let mut target = workspace.to_owned();
    for part in path.components() {
        if part != Component::ParentDir {
            target.push(part);
            continue;
        }
        match canonical_if_present(&target)? {
            Some(dir) => {
                if !dir.metadata()?.is_dir() {
                    return Err(io::ErrorKind::NotADirectory.into());
                }
                target = dir;
            }
            None if !allow_missing => return Err(io::ErrorKind::NotFound.into()),
            None => {}
        }
        target.pop();
    }
    Ok(target)
}

fn canonical_if_present(path: &Path) -> io::Result<Option<PathBuf>> {
    match path.canonicalize() {
        Ok(target) => Ok(Some(target)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // A dangling symlink is an existing entry, never a place to create a file.
            match fs::symlink_metadata(path) {
                Ok(_) => Err(error),
                Err(missing) if missing.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(other) => Err(other),
            }
        }
        Err(error) => Err(error),
    }
}

fn resolve_with_missing_tail(path: &Path) -> io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        let Some(mut target) = canonical_if_present(ancestor)? else {
            continue;
        };
        if ancestor != path {
            if !target.metadata()?.is_dir() {
                return Err(io::ErrorKind::NotADirectory.into());
            }
            target.push(path.strip_prefix(ancestor).expect("ancestor is a prefix"));
        }
        return Ok(target);
    }
    Err(io::ErrorKind::NotFound.into())
}

fn checked_resolved_path(
    mut workspace: PathBuf,
    resolved: PathBuf,
    requested: &str,
) -> Result<ResolvedPath, ToolResultEnvelope> {
    let external = !resolved.starts_with(&workspace);
    if external {
        if !Path::new(requested).is_absolute() {
            return Err(outside_workspace(requested));
        }
        guard_relative(&resolved.to_string_lossy())?;
        // Anchor operations at an existing directory so relative opens stay pinned.
        workspace = resolved
            .ancestors()
            .skip(1)
            .find(|path| path.is_dir())
            .or_else(|| resolved.is_dir().then_some(resolved.as_path()))
            .ok_or_else(|| outside_workspace(requested))?
            .to_owned();
    }
    let relative = relative_path(&resolved, &workspace);
    guard_relative(&relative)?;
    Ok(ResolvedPath {
        workspace,
        path: resolved,
        relative,
        external,
    })
}

fn guard_relative(relative: &str) -> Result<(), ToolResultEnvelope> {
    if workspace_path_blocked(relative) {
        return Err(ToolResultEnvelope::blocked(
            format!("blocked: path is protected: {relative}"),
            format!("path is blocked by workspace guard: {relative}"),
        ));
    }
    Ok(())
}

pub(super) fn workspace_path_blocked(relative: &str) -> bool {
    #[cfg(windows)]
    let relative = &relative.to_ascii_lowercase();
    is_blocked_relative_path(relative)
}

pub(super) fn verify_directory(path: &Path) -> io::Result<()> {
    if path.canonicalize()? != path {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "directory target changed while it was being scanned",
        ));
    }
    Ok(())
}

fn outside_workspace(path: &str) -> ToolResultEnvelope {
    ToolResultEnvelope::blocked(
        format!("blocked: path outside workspace: {path}"),
        format!("path is outside the workspace: {path}"),
    )
}

fn path_error(path: &str, error: io::Error) -> ToolResultEnvelope {
    if error.kind() == io::ErrorKind::NotFound {
        return ToolResultEnvelope::error(
            format!("failed: path not found: {path}"),
            format!("path does not exist: {path}"),
        );
    }
    ToolResultEnvelope::error(
        format!("failed: {error}"),
        format!("cannot resolve path {path}: {error}"),
    )
}

pub(crate) fn normalize_existing_components(path: PathBuf) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            _ => normalized.push(component.as_os_str()),
        }
    }
    normalized
}

pub(super) fn relative_path(path: &Path, workspace: &Path) -> String {
    let path = path
        .strip_prefix(workspace)
        .unwrap_or(path)
        .to_string_lossy();
    if cfg!(windows) {
        normalize_path_sep(&path)
    } else {
        path.into_owned()
    }
}

// ---------- String helpers ----------

pub(super) fn bounded_lines<T: AsRef<str>>(lines: &[T], max_bytes: usize) -> &[T] {
    let mut bytes = 0;
    let count = lines
        .iter()
        .enumerate()
        .take_while(|(index, line)| {
            bytes += line.as_ref().len() + usize::from(*index != 0);
            bytes <= max_bytes
        })
        .count();
    &lines[..count]
}

pub(super) fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

// ---------- Glob ----------

pub(super) struct FileGlob<'a> {
    root: &'a Path,
    matcher: regex::Regex,
    directory: PathBuf,
    max_depth: usize,
}

impl<'a> FileGlob<'a> {
    pub(super) fn parse(
        args: &Value,
        field: &str,
        root: &'a Path,
    ) -> Result<Option<Self>, ToolResultEnvelope> {
        let Some(value) = args.get(field) else {
            return Ok(None);
        };
        let Some(pattern) = value.as_str().filter(|s| !s.is_empty()) else {
            return Err(ToolResultEnvelope::error(
                format!("failed: invalid {field}"),
                format!("{field} must be a non-empty file glob"),
            ));
        };
        let normalized = glob_path(pattern);
        let pattern = normalized.strip_prefix("./").unwrap_or(&normalized);
        // Bare names match at any depth. An explicit ./ anchors to the search root.
        let basename = !normalized.contains('/');
        let mut expression = String::from(r"(?s)\A");
        if basename {
            expression.push_str("(?:.*/)?");
        }
        let mut parts = pattern.split('/').peekable();
        while let Some(part) = parts.next() {
            if part == "**" {
                expression.push_str(if parts.peek().is_some() {
                    "(?:[^/]+/)*"
                } else {
                    ".*"
                });
                continue;
            }
            for c in part.chars() {
                match c {
                    '*' => expression.push_str("[^/]*"),
                    '?' => expression.push_str("[^/]"),
                    _ => {
                        if regex_syntax::is_meta_character(c) {
                            expression.push('\\');
                        }
                        expression.push(c);
                    }
                }
            }
            if parts.peek().is_some() {
                expression.push('/');
            }
        }
        expression.push_str(r"\z");
        let matcher = regex::Regex::new(&expression).map_err(|error| {
            ToolResultEnvelope::error(
                format!("failed: invalid {field}"),
                format!("cannot compile {field} glob: {error}"),
            )
        })?;
        let fixed = pattern.split(['*', '?']).next().unwrap_or_default();
        let directory = PathBuf::from(fixed.rsplit_once('/').map_or("", |(dir, _)| dir));
        let max_depth = if basename || pattern.split('/').any(|part| part == "**") {
            usize::MAX
        } else {
            pattern.matches('/').count()
        };
        Ok(Some(Self {
            root,
            matcher,
            directory,
            max_depth,
        }))
    }

    pub(super) fn matches(&self, path: &Path) -> bool {
        let Ok(relative) = path.strip_prefix(self.root) else {
            return false;
        };
        // When the requested path is a file, match its own name.
        let name = if relative.as_os_str().is_empty() {
            path.file_name().and_then(|name| name.to_str())
        } else {
            relative.to_str()
        };
        name.is_some_and(|name| self.matcher.is_match(&glob_path(name)))
    }

    pub(super) fn may_match_below(&self, directory: &Path) -> bool {
        let Ok(directory) = directory.strip_prefix(self.root) else {
            return false;
        };
        (self.max_depth == usize::MAX || directory.components().count() <= self.max_depth)
            && (directory.starts_with(&self.directory) || self.directory.starts_with(directory))
    }
}

fn glob_path(path: &str) -> Cow<'_, str> {
    if cfg!(windows) && path.contains('\\') {
        Cow::Owned(normalize_path_sep(path))
    } else {
        Cow::Borrowed(path)
    }
}

// ---------- Parse helpers ----------

pub(super) fn optional_positive_usize(
    args: &Value,
    field: &str,
) -> Result<Option<usize>, ToolResultEnvelope> {
    let Some(value) = args.get(field) else {
        return Ok(None);
    };
    let Some(value) = value.as_u64() else {
        return Err(ToolResultEnvelope::error(
            format!("failed: {field} must be a positive integer"),
            format!("{field} must be a positive integer"),
        ));
    };
    if value == 0 {
        return Err(ToolResultEnvelope::error(
            format!("failed: {field} must be >= 1"),
            format!("{field} must be >= 1"),
        ));
    }
    usize::try_from(value).map(Some).map_err(|_| {
        ToolResultEnvelope::error(
            format!("failed: {field} is too large"),
            format!("{field} is too large"),
        )
    })
}

pub(super) fn requested_line_count(
    start_line: usize,
    limit: Option<usize>,
    total_lines: usize,
) -> usize {
    if start_line > total_lines {
        return 0;
    }
    let available = total_lines - start_line + 1;
    limit.map_or(available, |limit| limit.min(available))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::address::ConversationAddress;
    use crate::event::{EventPayload, StoredEvent};
    use crate::tool::builtin::test_helpers::stored_read_event;
    use snapshot::WriteSnapshot;

    fn visible_snapshot(events: &[StoredEvent], path: &Path, text: &str) -> Option<WriteSnapshot> {
        let content = std::fs::read_to_string(path).unwrap();
        let hash = content_hash(content.as_bytes());
        let evidence = WriteEvidence::Model {
            conversation: &ConversationAddress::MAIN,
            events,
        };
        let WriteSnapshotLookup::Found(snapshot) = evidence.find(path, false, &hash) else {
            return None;
        };
        if snapshot.content_hash != hash
            || !matches!(
                snapshot.edit_matches(&content, text).next(),
                Some(EditMatch::Visible(_))
            )
        {
            return None;
        }
        Some(snapshot)
    }

    fn snapshot_event(id: u64, turn: u64, conversation: &str, path: &Path) -> StoredEvent {
        let mut event = stored_read_event(
            id,
            "1\talpha",
            serde_json::json!({
                "kind": "file_content",
                "canonical_path": path.to_string_lossy(),
                "content_hash": content_hash(b"alpha\n"),
                "raw_text": "alpha\n",
                "read_event_id": id,
                "start_line": 1,
                "line_count": 1,
                "total_lines": 1,
                "is_full_file_snapshot": true,
                "cached": false,
            }),
        );
        if let EventPayload::ToolResult {
            turn: event_turn,
            conversation: event_conversation,
            ..
        } = &mut event.payload
        {
            *event_turn = turn;
            *event_conversation = conversation.to_owned();
        }
        event
    }

    #[cfg(unix)]
    #[test]
    fn write_atomically_rejects_existing_temp_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("safe.txt");
        let temp_path = dir.path().join("safe.txt.tmp");
        let outside = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(outside.path(), "outside\n").unwrap();

        std::os::unix::fs::symlink(outside.path(), &temp_path).unwrap();

        let result = write_atomically(&target, b"escaped\n");

        assert!(result.is_ok());
        assert_eq!("escaped\n", std::fs::read_to_string(&target).unwrap());
        assert_eq!(
            "outside\n",
            std::fs::read_to_string(outside.path()).unwrap()
        );
    }

    #[test]
    fn partial_snapshot_does_not_authorize_line_number_prefixes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.txt");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();
        let path = path.canonicalize().unwrap();
        let snapshot = stored_read_event(
            17,
            "1\talpha",
            serde_json::json!({
                "kind": "file_content",
                "canonical_path": path.to_string_lossy(),
                "content_hash": content_hash(b"alpha\nbeta\n"),
                "raw_text": "alpha\n",
                "read_event_id": 17,
                "start_line": 1,
                "line_count": 1,
                "total_lines": 2,
                "is_full_file_snapshot": false,
                "cached": false,
            }),
        );

        assert!(visible_snapshot(&[snapshot], &path, "1\talpha").is_none());
    }

    #[test]
    fn partial_snapshot_does_not_authorize_text_past_visible_boundary() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.txt");
        std::fs::write(&path, "alpha\nbeta\n").unwrap();
        let path = path.canonicalize().unwrap();
        let snapshot = stored_read_event(
            17,
            "1\talpha",
            serde_json::json!({
                "kind": "file_content",
                "canonical_path": path.to_string_lossy(),
                "content_hash": content_hash(b"alpha\nbeta\n"),
                "raw_text": "alpha\n",
                "read_event_id": 17,
                "start_line": 1,
                "line_count": 1,
                "total_lines": 2,
                "is_full_file_snapshot": false,
                "cached": false,
            }),
        );

        assert!(visible_snapshot(&[snapshot], &path, "alpha\nbeta").is_none());
    }

    #[test]
    fn partial_snapshot_does_not_treat_lf_as_crlf_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.txt");
        std::fs::write(&path, "alpha\r\nbeta\r\n").unwrap();
        let path = path.canonicalize().unwrap();
        let snapshot = stored_read_event(
            17,
            "1\talpha\n2\tbeta",
            serde_json::json!({
                "kind": "file_content",
                "canonical_path": path.to_string_lossy(),
                "content_hash": content_hash(b"alpha\r\nbeta\r\n"),
                "raw_text": "alpha\r\nbeta\r\n",
                "read_event_id": 17,
                "start_line": 1,
                "line_count": 2,
                "total_lines": 2,
                "is_full_file_snapshot": false,
                "cached": false,
            }),
        );

        assert!(visible_snapshot(&[snapshot], &path, "\nbeta").is_none());
    }

    #[test]
    fn raw_read_and_write_records_do_not_establish_whole_file_visibility() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        let hash = content_hash(b"alpha\n");
        let read = snapshot_event(1, 1, "main", &path);
        let write = stored_read_event(
            2,
            "written",
            serde_json::json!({
                "kind": "file_write",
                "canonical_path": path,
                "content_hash_after": hash,
                "commit_state": "committed",
                "supplied_full_write": true,
            }),
        );
        for event in [read, write] {
            let evidence = WriteEvidence::Model {
                conversation: &ConversationAddress::MAIN,
                events: std::slice::from_ref(&event),
            };
            for result in [
                evidence.find(&path, true, &hash),
                evidence.find_for_removal(&path, &hash),
            ] {
                assert!(matches!(
                    result,
                    WriteSnapshotLookup::Rejected(
                        crate::tool::ToolErrorReason::FullSnapshotRequired
                    )
                ));
            }
        }
    }

    #[test]
    fn write_snapshot_prefers_matching_hash_over_newer_stale_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.txt");
        std::fs::write(&path, "alpha\n").unwrap();
        let path = path.canonicalize().unwrap();
        let fresh = snapshot_event(17, 1, "main", &path);
        let mut stale = snapshot_event(18, 2, "main", &path);
        if let EventPayload::ToolResult {
            structured: Some(structured),
            ..
        } = &mut stale.payload
        {
            structured["content_hash"] = content_hash(b"stale\n").into();
        }
        let current_hash = content_hash(b"alpha\n");

        let evidence = WriteEvidence::Model {
            events: &[fresh, stale],
            conversation: &ConversationAddress::MAIN,
        };
        let result = evidence.find(&path, false, &current_hash);

        let WriteSnapshotLookup::Found(snapshot) = result else {
            panic!("expected a matching snapshot");
        };
        assert_eq!(snapshot.event_id, 17);
        assert_eq!(snapshot.content_hash, current_hash);
    }

    #[test]
    fn truncated_snapshot_does_not_authorize_raw_text_past_visible_line_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.txt");
        std::fs::write(&path, "alpha\nhidden tail\n").unwrap();
        let path = path.canonicalize().unwrap();
        let snapshot = stored_read_event(
            17,
            "1\talpha\n(Results are truncated. Use start_line and limit to read a smaller range.)",
            serde_json::json!({
                "kind": "file_content",
                "canonical_path": path.to_string_lossy(),
                "content_hash": content_hash(b"alpha\nhidden tail\n"),
                "raw_text": "alpha\nhidden tail\n",
                "read_event_id": 17,
                "start_line": 1,
                "line_count": 1,
                "total_lines": 2,
                "is_full_file_snapshot": false,
                "cached": false,
            }),
        );

        assert!(visible_snapshot(std::slice::from_ref(&snapshot), &path, "alpha").is_some());
        assert!(visible_snapshot(&[snapshot], &path, "hidden tail").is_none());
    }

    #[test]
    fn snapshot_from_another_conversation_cannot_authorize_main_edit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.txt");
        std::fs::write(&path, "alpha\n").unwrap();
        let path = path.canonicalize().unwrap();
        let snapshot = snapshot_event(1, 1, "review", &path);

        assert!(visible_snapshot(&[snapshot], &path, "alpha").is_none());
    }

    #[test]
    fn rewound_snapshot_cannot_authorize_main_edit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.txt");
        std::fs::write(&path, "alpha\n").unwrap();
        let path = path.canonicalize().unwrap();
        let snapshot = snapshot_event(2, 1, "main", &path);
        let rewind = StoredEvent {
            id: 3,
            payload: EventPayload::Unknown(serde_json::json!({
                "kind": "runtime.operation",
                "record": {"operation":"message_rewind", "address":"main", "target_event_id":1}
            })),
        };

        assert!(visible_snapshot(&[snapshot, rewind], &path, "alpha").is_none());
    }

    #[test]
    fn current_main_snapshot_still_authorizes_main_edit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("visible.txt");
        std::fs::write(&path, "alpha\n").unwrap();
        let path = path.canonicalize().unwrap();
        let first_read = snapshot_event(1, 1, "main", &path);
        let second_read = snapshot_event(2, 1, "main", &path);

        let snapshot = visible_snapshot(&[first_read, second_read], &path, "alpha").unwrap();

        assert_eq!(snapshot.event_id, 2);
    }

    #[test]
    fn executor_observation_is_not_model_visible_edit_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("observed.txt");
        std::fs::write(&path, "alpha\n").unwrap();
        let path = path.canonicalize().unwrap();
        let mut read = snapshot_event(1, 1, "main", &path);
        if let EventPayload::ToolResult {
            structured: Some(structured),
            ..
        } = &mut read.payload
        {
            structured["read_by"] = "executor".into();
        }

        assert!(visible_snapshot(&[read], &path, "alpha").is_none());
    }

    #[test]
    fn regular_files_cannot_be_traversed_as_directories() {
        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path();
        fs::write(root.join("file"), "regular file").unwrap();
        fs::write(root.join("note"), "existing file").unwrap();
        for tool in ["read_file", "remove_file", "stat_file", "write_file"] {
            for path in ["file/../note", "file/../missing", "missing/../file/../note"] {
                let args = serde_json::json!({"path":path});
                let error = prepare_workspace_path(tool, &args, root).unwrap_err();
                assert_eq!("error", error.status, "{tool}: {path}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn missing_path_resolves_links_after_cancelled_components_and_keeps_guards() {
        use std::os::unix::fs::symlink;

        let workspace = tempfile::tempdir().unwrap();
        let root = workspace.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.join("deep/sub")).unwrap();
        fs::create_dir_all(root.join(".git/sub")).unwrap();
        symlink("deep/sub", root.join("alias")).unwrap();
        symlink(".git/sub", root.join("protected")).unwrap();
        symlink(outside.path(), root.join("outside")).unwrap();
        symlink("gone", root.join("dangling")).unwrap();
        fs::write(root.join("file"), "regular file").unwrap();
        symlink("file", root.join("file-link")).unwrap();

        for tool in ["stat_file", "write_file"] {
            let prepare =
                |path: &str| prepare_workspace_path(tool, &serde_json::json!({"path":path}), &root);
            for path in ["alias/../missing/note", "missing/../alias/../missing/note"] {
                assert_eq!(Some(root.join("deep/missing/note")), prepare(path).unwrap());
            }
            for path in ["protected/../note", "missing/../outside/note"] {
                assert_eq!("blocked", prepare(path).unwrap_err().status);
            }
            for path in [
                "dangling",
                "dangling/../note",
                "missing/../dangling/note",
                "missing/../file-link/../note",
            ] {
                assert_eq!("error", prepare(path).unwrap_err().status);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn authorized_target_resolves_in_workspace_aliases_and_rejects_escape() {
        let workspace = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let original = workspace.path().join("original.txt");
        std::fs::write(&original, b"original").unwrap();
        std::os::unix::fs::symlink(&original, workspace.path().join("alias.txt")).unwrap();
        std::os::unix::fs::symlink(outside.path(), workspace.path().join("outside")).unwrap();

        let alias = serde_json::json!({"path":"alias.txt"});
        let prepared = prepare_workspace_path("read_file", &alias, workspace.path()).unwrap();
        assert_eq!(Some(original.canonicalize().unwrap()), prepared);
        let rejected = prepare_workspace_path("remove_file", &alias, workspace.path()).unwrap_err();
        assert_eq!("blocked", rejected.status);

        for tool in ["stat_file", "write_file"] {
            let outside = serde_json::json!({"path":"outside/uncreated/deeper.txt"});
            let result = prepare_workspace_path(tool, &outside, workspace.path()).unwrap_err();
            assert_eq!("blocked", result.status);
        }
    }

    #[test]
    fn only_managed_memory_files_require_a_memory_action() {
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let project = crate::session::project_home(data.path(), workspace.path()).unwrap();
        for path in [
            data.path().join("memory.md"),
            project.join("memory.json"),
            project.join("memory.mode"),
            project.join("memory.lock"),
            project.join("memory.mode.lock"),
        ] {
            let mut args = serde_json::json!({"path":path});
            let block = prepare_file_target("write_file", &mut args, workspace.path(), data.path())
                .unwrap_err();
            assert_eq!(block.status, "blocked");
        }
        let path = data.path().join("memory.md");
        std::fs::write(&path, "keep").unwrap();
        for tool in ["edit_file", "remove_file"] {
            let mut args = serde_json::json!({"path":path});
            assert!(prepare_file_target(tool, &mut args, workspace.path(), data.path()).is_err());
        }
        for path in [
            workspace.path().join("memory.md"),
            data.path().join("prompts/blocks/memory.md"),
        ] {
            let mut args = serde_json::json!({"path":path});
            prepare_file_target("write_file", &mut args, workspace.path(), data.path()).unwrap();
        }
    }

    #[test]
    fn a_write_cannot_create_the_managed_skill_cache() {
        let workspace = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        for target in [
            "skill-resources",
            "SKILL-RESOURCES/kuku-docs/any-version/SKILL.md",
        ] {
            let mut args = serde_json::json!({"path":data.path().join(target)});
            let rejected =
                prepare_file_target("write_file", &mut args, workspace.path(), data.path())
                    .unwrap_err();
            assert_eq!(rejected.status, "blocked");
            assert!(rejected.model_content.contains("managed by kuku"));
        }
        let mut sibling = serde_json::json!({"path":data.path().join("skill-resources-copy")});
        prepare_file_target("write_file", &mut sibling, workspace.path(), data.path()).unwrap();
    }
}
