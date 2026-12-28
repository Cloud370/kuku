use std::path::Path;

use crate::event::{EventPayload, StoredEvent};

use super::common::content_hash;

pub(crate) fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("docs")).unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join(".git")).unwrap();
    std::fs::write(dir.path().join("README.md"), "# Project").unwrap();
    std::fs::write(dir.path().join("docs/tools.md"), "# Tools").unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(dir.path().join(".git/config"), "[core]").unwrap();
    dir
}

#[cfg(unix)]
pub(crate) fn add_non_unicode_file(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let name = std::ffi::OsStr::from_bytes(b"\xff.txt");
    match std::fs::write(dir.join(name), "hit\n") {
        Ok(()) => true,
        // Some Unix filesystems require valid UTF-8 even when creating an entry.
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => false,
        Err(error) => panic!("failed to create non-Unicode test file: {error}"),
    }
}

pub(crate) fn noisy_timeout_command(workspace: &Path) -> &'static str {
    std::fs::write(workspace.join("timeout-output.txt"), vec![b'x'; 100_000]).unwrap();
    if cfg!(windows) {
        "type timeout-output.txt && ping -n 11 127.0.0.1 >nul"
    } else {
        "cat timeout-output.txt && sleep 10"
    }
}

pub(crate) fn stored_read_event(
    id: u64,
    model_content: &str,
    structured: serde_json::Value,
) -> StoredEvent {
    StoredEvent {
        id,
        payload: EventPayload::ToolResult {
            turn: 1,
            ts: "2026-05-14T00:00:00Z".to_string(),
            conversation: "main".into(),
            tool_call_id: format!("tool_{id}"),
            status: "ok".to_string(),
            summary: "read".to_string(),
            model_content: model_content.to_string(),
            truncated: false,
            structured: Some(structured),
        },
    }
}

pub(crate) fn read_snapshot_event(
    id: u64,
    dir: &Path,
    path: &str,
    content: &[u8],
    full: bool,
    raw_text: &str,
    model_content: &str,
) -> StoredEvent {
    let canonical = dir.join(path).canonicalize().unwrap();
    stored_read_event(
        id,
        model_content,
        serde_json::json!({
            "kind": "file_content",
            "read_by": "model",
            "context_visible": true,
            "path": path,
            "canonical_path": canonical.to_string_lossy(),
            "content_hash": content_hash(content),
            "raw_text": raw_text,
            "read_event_id": id,
            "start_line": 1,
            "line_count": raw_text.lines().count(),
            "total_lines": String::from_utf8_lossy(content).lines().count(),
            "is_full_file_snapshot": full,
            "cached": false,
        }),
    )
}
