use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use super::super::file_stream::{read, requested};
use super::WorkspaceScriptLimits;
use crate::tool::ToolResultEnvelope;

fn first() -> Value {
    json!({"path":"data", "stream":true})
}

fn next(page: &Value) -> Value {
    json!({
        "path":page["path"], "stream":true,
        "byte_offset":page["end_byte"], "stream_version":page["stream_version"],
    })
}

fn page(root: &Path, args: &Value, file_bytes: usize) -> ToolResultEnvelope {
    let limits = WorkspaceScriptLimits {
        file_bytes,
        ..Default::default()
    };
    read(args, root, &limits, 1024, &|| false)
}

#[test]
fn streamed_pages_advance_by_valid_utf8_bytes_and_preserve_split_crlf() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    fs::write(root.join("data"), "abc🦉\r\n中\n").unwrap();
    let mut args = first();
    for (start, end, text) in [(0, 3, "abc"), (3, 8, "🦉\r"), (8, 13, "\n中\n")] {
        let result = page(&root, &args, 5);
        assert_eq!("ok", result.status, "{}", result.model_content);
        assert!(!result.truncated);
        let fields = result.structured.unwrap();
        assert_eq!(start, fields["start_byte"]);
        assert_eq!(end, fields["end_byte"]);
        assert_eq!(end < 13, fields["has_more"]);
        assert_eq!(text, fields["raw_text"]);
        assert_eq!(false, fields["is_full_file_snapshot"]);
        assert!(fields.get("content_hash").is_none());
        args = next(&fields);
    }
    assert_eq!("error", page(&root, &args, 5).status);
    fs::write(root.join("data"), "").unwrap();
    let empty = page(&root, &first(), 5).structured.unwrap();
    assert_eq!("", empty["raw_text"]);
    assert_eq!(false, empty["has_more"]);
}

#[test]
fn streaming_does_not_scan_ahead_or_treat_incomplete_utf8_as_eof() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    for data in [b"row\n\xff".as_slice(), b"row\n\xe4\xb8"] {
        fs::write(root.join("data"), data).unwrap();
        let initial = page(&root, &first(), 4).structured.unwrap();
        assert_eq!("row\n", initial["raw_text"]);
        let failure = page(&root, &next(&initial), 4);
        assert_eq!("error", failure.status);
        assert!(failure.model_content.contains("UTF-8"));
    }
    fs::write(root.join("data"), "中\n").unwrap();
    let narrow = page(&root, &first(), 2);
    assert_eq!("resource_limit", narrow.structured.unwrap()["reason_code"]);
}

#[test]
fn continuation_is_bound_to_the_prepared_path_and_opened_file_version() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    fs::write(root.join("data"), "row\nmore").unwrap();
    fs::hard_link(root.join("data"), root.join("alias")).unwrap();
    let initial = page(&root, &first(), 4).structured.unwrap();
    let mut args = next(&initial);
    args["path"] = json!("alias");
    let other_path = page(&root, &args, 4);
    assert_eq!(
        "snapshot_stale",
        other_path.structured.unwrap()["reason_code"]
    );
    fs::write(root.join("data"), "row\nmodified").unwrap();
    let changed = page(&root, &next(&initial), 4);
    assert_eq!("snapshot_stale", changed.structured.unwrap()["reason_code"]);
}

#[test]
fn stream_reads_respect_cancellation_scan_budget_and_host_json_expansion() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    fs::write(root.join("data"), [0; 1024]).unwrap();
    let limits = WorkspaceScriptLimits {
        host_bytes: 1024,
        ..Default::default()
    };
    let cancelled = read(&first(), &root, &limits, 1024, &|| true);
    assert_eq!("cancelled", cancelled.status);
    let over = read(&first(), &root, &limits, 1023, &|| false);
    assert_eq!("resource_limit", over.structured.unwrap()["reason_code"]);
    let result = read(&first(), &root, &limits, 1024, &|| false);
    let fields = result.structured.unwrap();
    assert_eq!(true, fields["has_more"]);
    assert!(!fields["raw_text"].as_str().unwrap().is_empty());
    let response = json!({"status":"ok","truncated":false,"result":fields});
    assert!(serde_json::to_vec(&response).unwrap().len() <= limits.host_bytes);
}

#[test]
fn ordinary_reads_keep_their_default_and_malformed_stream_ranges_are_rejected() {
    assert!(!requested(&json!({"path":"data"})));
    assert!(!requested(&json!({"path":"data","stream":false})));
    for invalid in [
        json!({"path":"data","stream":true,"start_line":1}),
        json!({"path":"data","stream":true,"tail":1}),
        json!({"path":"data","stream":true,"limit":1}),
        json!({"path":"data","stream":"true"}),
        json!({"path":"data","stream":true,"byte_offset":1}),
        json!({"path":"data","stream":true,"stream_version":"unpaired"}),
        json!({"path":"data","byte_offset":1,"stream_version":"unpaired"}),
    ] {
        assert!(requested(&invalid));
        let result = page(Path::new("."), &invalid, 8);
        assert!(result.summary.starts_with("invalid read_file"), "{invalid}");
    }
}
