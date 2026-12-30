use std::path::Path;

use serde_json::Value;

use crate::conversation::address::ConversationAddress;
use crate::event::StoredEvent;
use crate::tool::ToolResultEnvelope;

use super::common::{
    ExecutorObservation, ExecutorObservationSource, FileCancellation, FileScope, ReadBy,
    file_read_error, find_covering_read, optional_positive_usize, page_footer,
    requested_line_count, required_path, resolve_path,
};

mod scan;

// Four decimal line numbers, the continuation and the enclosing tag.
const PAGE_NOTICE_BYTES: usize = 144;
const PREVIEW_BYTES: usize = 4 * 1024;
const PREVIEW_LINES: usize = 80;

struct ReadRequest<'a> {
    path: &'a str,
    start_line: usize,
    limit: Option<usize>,
    tail: Option<usize>,
    preview: bool,
    reread: bool,
}

pub(crate) fn read_file(
    args: &Value,
    scope: FileScope<'_>,
    conversation: &ConversationAddress,
    prior_events: &[StoredEvent],
    read_event_id: u64,
    limits: &crate::RuntimeLimits,
    cancelled: &FileCancellation<'_>,
) -> ToolResultEnvelope {
    read_file_impl(
        args,
        scope,
        ReadBy::Model,
        limits.max_read_file_bytes - PAGE_NOTICE_BYTES,
        limits.workspace_io.scan_bytes,
        Some((prior_events, conversation, read_event_id)),
        cancelled,
    )
    .0
}

pub(crate) fn read_file_for_executor(
    args: &Value,
    scope: FileScope<'_>,
    max_bytes: usize,
    scan_bytes: u64,
    cancelled: &FileCancellation<'_>,
) -> (ToolResultEnvelope, Option<ExecutorObservation>) {
    read_file_impl(
        args,
        scope,
        ReadBy::Executor,
        max_bytes,
        scan_bytes,
        None,
        cancelled,
    )
}

fn read_file_impl(
    args: &Value,
    scope: FileScope<'_>,
    read_by: ReadBy,
    max_bytes: usize,
    scan_bytes: u64,
    model_history: Option<(&[StoredEvent], &ConversationAddress, u64)>,
    cancelled: &FileCancellation<'_>,
) -> (ToolResultEnvelope, Option<ExecutorObservation>) {
    let request = match read_request(args, read_by) {
        Ok(request) => request,
        Err(result) => return (result, None),
    };
    let resolved = match scope.resolve(request.path, resolve_path) {
        Ok(resolved) => resolved,
        Err(result) => return (result, None),
    };
    if let Some(lines) = request.tail {
        let tail = match scan::tail(&resolved.path, lines, max_bytes, scan_bytes, cancelled) {
            Ok(tail) => tail,
            Err(error) => return (file_read_error(Path::new(&resolved.relative), error), None),
        };
        let count = tail.text.lines().count();
        let summary = format!("read end of {}, {count} lines", resolved.relative);
        let mut structured = serde_json::json!({
            "kind": "file_tail", "path": resolved.relative, "read_by": read_by,
            "start_byte": tail.size - tail.text.len() as u64, "end_byte": tail.size,
            "size_bytes": tail.size, "line_count": count, "raw_text": tail.text,
            "line_numbered": false, "is_full_file_snapshot": false,
        });
        if matches!(read_by, ReadBy::Model) {
            structured["canonical_path"] = serde_json::json!(resolved.path);
        }
        let content = match read_by {
            ReadBy::Executor => summary.clone(),
            ReadBy::Model if tail.truncated => {
                format!("[Tail truncated to the newest text]\n{}", tail.text)
            }
            ReadBy::Model if tail.size == 0 => "[Empty file]".into(),
            ReadBy::Model => tail.text,
        };
        let result = if tail.truncated {
            ToolResultEnvelope::ok_truncated(summary, content, structured)
        } else {
            ToolResultEnvelope::ok(summary, content, structured)
        };
        return (result, None);
    }
    let mut view = match scan::scan(
        &resolved.path,
        &request,
        read_by,
        max_bytes,
        scan_bytes,
        cancelled,
    ) {
        Ok(view) => view,
        Err(error) => {
            return (file_read_error(Path::new(&resolved.relative), error), None);
        }
    };
    let requested = requested_line_count(request.start_line, request.limit, view.total_lines);
    view.truncated |= view.line_count < requested;
    let is_full_file_snapshot =
        request.start_line == 1 && view.line_count == view.total_lines && !view.truncated;
    if matches!(read_by, ReadBy::Executor) && view.truncated && view.line_count == 0 {
        let mut message = format!(
            "Line {} exceeds the {max_bytes}-byte page limit. Use tools.read_file({{path, stream:true}}) for lines within the .lines() limit.",
            request.start_line
        );
        if request.start_line < view.total_lines {
            message.push_str(&format!(
                " To skip this line, use start_line={}.",
                request.start_line + 1
            ));
        }
        return (
            ToolResultEnvelope::error("file line exceeds the script page limit", message),
            None,
        );
    }
    if matches!(read_by, ReadBy::Executor)
        && !is_full_file_snapshot
        && args.get("start_line").is_none()
        && request.limit.is_none()
    {
        return (
            ToolResultEnvelope::error(
                "file exceeds the script snapshot limit",
                "Use tools.read_file({path, stream:true}) and iterate .lines(), or request a page with start_line and limit.",
            ),
            None,
        );
    }
    let end_byte = view.start_byte + view.raw_text.len();
    // Only complete lines belong to the page. A prefix grants no coverage.
    let end_line = (view.line_count != 0).then_some(request.start_line - 1 + view.line_count);
    let sampled_line = if matches!(read_by, ReadBy::Model) && view.truncated && view.line_count == 0
    {
        Some(request.start_line)
    } else {
        None
    };
    // Supplying start_line always selects the explicit page budget. Retry
    // the same line only when that grows the preview's actual text budget.
    let retry_sample = sampled_line.is_some() && view.content_limit < max_bytes;
    let next_start_line = if retry_sample {
        sampled_line
    } else {
        end_line
            .or(sampled_line)
            .filter(|end| *end < view.total_lines)
            .map(|end| end + 1)
    };
    if matches!(read_by, ReadBy::Model) {
        if let Some(line) = sampled_line {
            let detail = if retry_sample {
                "A larger page is available."
            } else {
                "Rest of line omitted."
            };
            file_page_footer(
                &mut view.model_content,
                format_args!(
                    "Line {line} of {} truncated to a prefix. {detail}",
                    view.total_lines
                ),
                next_start_line,
            );
        } else if let Some(last) = end_line {
            if !request.preview || view.truncated {
                file_page_footer(
                    &mut view.model_content,
                    format_args!(
                        "Lines {}-{last} of {}.",
                        request.start_line, view.total_lines
                    ),
                    next_start_line,
                );
            }
        } else if view.total_lines == 0 {
            view.model_content = "[Empty file]".into();
        } else {
            page_footer(
                &mut view.model_content,
                format_args!(
                    "End of file. start_line={} exceeds total_lines={}.",
                    request.start_line, view.total_lines
                ),
            );
        }
    }
    let prior = model_history
        .filter(|_| !request.reread && view.line_count != 0)
        .and_then(|(events, conversation, _)| {
            find_covering_read(
                events,
                conversation,
                &resolved.path,
                &view.content_hash,
                request.start_line,
                view.line_count,
                &view.model_content,
            )
        });
    let mut structured = serde_json::json!({
        "kind": "file_content",
        "path": resolved.relative,
        "canonical_path": resolved.path.to_string_lossy(),
        "content_hash": view.content_hash,
        "size_bytes": view.size_bytes,
        "read_by": read_by,
        "start_byte": view.start_byte,
        "end_byte": end_byte,
        "start_line": request.start_line,
        "end_line": end_line,
        "line_count": view.line_count,
        "total_lines": view.total_lines,
        "has_more": next_start_line.is_some(),
        "next_start_line": next_start_line,
        "sampled_line": sampled_line,
        "line_numbered": matches!(read_by, ReadBy::Model),
        "is_full_file_snapshot": is_full_file_snapshot,
        "cached": prior.is_some(),
    });
    if let Some((_, _, event_id)) = model_history {
        structured["read_event_id"] = event_id.into();
    }
    if view.prefix_bytes != 0 {
        // The prefix can expose another match, but is never a complete line.
        structured["prefix_end_byte"] = (view.start_byte + view.prefix_bytes).into();
    }
    if let Some(start) = view.end_sample_start {
        structured["end_sample_bytes"] = [start, view.size_bytes].into();
    }
    structured["raw_text"] = view.raw_text.into();
    let summary = if let Some((event_id, end_line)) = prior.zip(end_line) {
        structured["prior_read_event_id"] = event_id.into();
        view.model_content = String::new();
        file_page_footer(
            &mut view.model_content,
            format_args!(
                "Lines {}-{end_line} of {} unchanged since event {event_id}. Use reread=true to show again.",
                request.start_line, view.total_lines
            ),
            next_start_line,
        );
        format!(
            "already read {}; unchanged since event {event_id}",
            resolved.relative
        )
    } else {
        read_summary(
            &resolved.relative,
            request.start_line,
            end_line,
            view.total_lines,
            view.truncated,
        )
    };
    let observation = if matches!(read_by, ReadBy::Executor) {
        view.model_content = summary.clone();
        Some(ExecutorObservation {
            canonical_path: resolved.path,
            content_hash: view.content_hash,
            range: view.start_byte..end_byte,
            size_bytes: view.size_bytes,
            complete: is_full_file_snapshot,
            source: ExecutorObservationSource::Read,
        })
    } else {
        None
    };
    let result = if view.truncated {
        ToolResultEnvelope::ok_truncated(summary, view.model_content, structured)
    } else {
        ToolResultEnvelope::ok(summary, view.model_content, structured)
    };
    (result, observation)
}

fn read_request(args: &Value, read_by: ReadBy) -> Result<ReadRequest<'_>, ToolResultEnvelope> {
    let path = required_path("read_file", args)?;
    if args.as_object().is_some_and(|fields| {
        fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "path" | "start_line" | "limit" | "tail" | "reread"
            )
        })
    }) {
        return Err(ToolResultEnvelope::error(
            "unknown read_file argument",
            "Use path, start_line and limit for a range, or path and tail for the last lines. Set reread=true to show unchanged lines again.",
        ));
    }
    let tail = optional_positive_usize(args, "tail")?;
    if tail.is_some() && (args.get("start_line").is_some() || args.get("limit").is_some()) {
        return Err(ToolResultEnvelope::error(
            "invalid read_file range",
            "Use tail alone for the last lines, or start_line and limit for a numbered range.",
        ));
    }
    let start_line = optional_positive_usize(args, "start_line")?;
    let limit = optional_positive_usize(args, "limit")?;
    let reread = match args.get("reread") {
        Some(Value::Bool(value)) => *value,
        None => false,
        Some(_) => {
            return Err(ToolResultEnvelope::error(
                "failed: reread must be a boolean",
                "read_file reread must be true or false",
            ));
        }
    };
    Ok(ReadRequest {
        path,
        start_line: start_line.unwrap_or(1),
        limit,
        tail,
        preview: matches!(read_by, ReadBy::Model)
            && start_line.is_none()
            && limit.is_none()
            && tail.is_none(),
        reread,
    })
}

fn file_page_footer(text: &mut String, range: std::fmt::Arguments<'_>, next: Option<usize>) {
    match next {
        Some(line) => page_footer(
            text,
            format_args!("{range} Continue with start_line={line}."),
        ),
        None => page_footer(text, format_args!("{range} End of file.")),
    }
}

fn read_summary(
    path: &str,
    start_line: usize,
    end_line: Option<usize>,
    total_lines: usize,
    truncated: bool,
) -> String {
    if total_lines == 0 {
        return format!("read {path}, 0 lines of 0");
    }
    let Some(end_line) = end_line else {
        if truncated {
            return format!("read {path}, line {start_line} exceeds the result byte limit");
        }
        return format!("read {path}, no lines at start_line={start_line} of {total_lines}");
    };
    if truncated {
        format!("read {path}, lines {start_line}-{end_line} of {total_lines}, results truncated")
    } else {
        format!("read {path}, lines {start_line}-{end_line} of {total_lines}")
    }
}

#[cfg(test)]
mod tests {
    use super::super::common::content_hash;
    use super::super::test_helpers::{stored_read_event, workspace};
    use super::*;

    const TEST_PREVIEW_BYTES: usize = 1024;

    fn read_file(
        args: &Value,
        workspace: &Path,
        prior_events: &[StoredEvent],
        read_event_id: u64,
    ) -> ToolResultEnvelope {
        super::read_file(
            args,
            FileScope::Unprepared(workspace),
            &crate::conversation::address::ConversationAddress::MAIN,
            prior_events,
            read_event_id,
            &test_limits(),
            &|| false,
        )
    }

    fn test_limits() -> crate::RuntimeLimits {
        crate::RuntimeLimits {
            max_read_file_bytes: TEST_PREVIEW_BYTES,
            ..crate::RuntimeLimits::default()
        }
    }

    #[test]
    fn tail_preserves_line_endings_and_omits_version_evidence() {
        let dir = workspace();
        let path = dir.path().join("worker.log");
        for (source, last, expected) in [
            ("", 3, ""),
            ("only", 2, "only"),
            ("one\r\n二\r\nthree\r\n", 2, "二\r\nthree\r\n"),
            ("one\n\n", 1, "\n"),
            ("one\n二\nthree", 1, "three"),
        ] {
            std::fs::write(&path, source).unwrap();
            let args = serde_json::json!({"path":"worker.log","tail":last});
            let model = read_file(&args, dir.path(), &[], 17);
            assert_eq!("ok", model.status);
            assert!(!model.truncated);
            assert_eq!(
                if source.is_empty() {
                    "[Empty file]"
                } else {
                    expected
                },
                model.model_content
            );
            let (read, evidence) = read_file_for_executor(
                &args,
                FileScope::Unprepared(dir.path()),
                1024,
                1024,
                &|| false,
            );
            assert!(evidence.is_none());
            let result = read.structured.unwrap();
            assert_eq!("file_tail", result["kind"]);
            assert_eq!(expected, result["raw_text"]);
            assert_eq!(source.len() - expected.len(), result["start_byte"]);
            assert_eq!(source.len(), result["end_byte"]);
            assert_eq!(false, result["is_full_file_snapshot"]);
            assert!(result.get("content_hash").is_none());
        }
    }

    #[test]
    fn tail_scans_only_the_suffix_and_truncates_at_whole_lines_or_utf8() {
        let dir = workspace();
        let path = dir.path().join("worker.log");
        let read = |lines, max_bytes, scan_bytes| {
            read_file_for_executor(
                &serde_json::json!({"path":"worker.log","tail":lines}),
                FileScope::Unprepared(dir.path()),
                max_bytes,
                scan_bytes,
                &|| false,
            )
            .0
        };
        let last = format!("{}\n", "界".repeat(4000));
        std::fs::write(&path, format!("{}\n{last}", "a".repeat(30000))).unwrap();
        let result = read(1, last.len(), 16000);
        assert!(!result.truncated);
        assert_eq!(last, result.structured.unwrap()["raw_text"]);
        let result = read(1, 8, 16000);
        assert!(result.truncated);
        assert_eq!("界界\n", result.structured.unwrap()["raw_text"]);
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let result = read(3, 1024, 8);
        assert!(result.truncated);
        assert_eq!("three\n", result.structured.unwrap()["raw_text"]);
        std::fs::write(&path, b"one\n\xff\n").unwrap();
        assert_eq!("error", read(1, 1024, 1024).status);
    }

    #[test]
    fn read_request_rejects_invalid_or_overlapping_arguments() {
        for args in [
            serde_json::json!({"path":"a","page":2}),
            serde_json::json!({"path":"a","tail":0}),
            serde_json::json!({"path":"a","tail":-1}),
            serde_json::json!({"path":"a","tail":2,"start_line":1}),
            serde_json::json!({"path":"a","tail":2,"limit":2}),
            serde_json::json!({"path":"a","reread":"false"}),
        ] {
            assert!(read_request(&args, ReadBy::Model).is_err(), "{args}");
        }
    }

    #[test]
    fn default_read_page_is_bounded_by_utf8_bytes_and_resumes_at_a_whole_line() {
        let dir = workspace();
        let line = "界".repeat(35);
        let source = format!("{line}\n").repeat(400);
        std::fs::write(dir.path().join("large.txt"), &source).unwrap();
        let read = |start_line| {
            super::read_file(
                &serde_json::json!({"path":"large.txt", "start_line":start_line}),
                FileScope::Unprepared(dir.path()),
                &ConversationAddress::MAIN,
                &[],
                17,
                &crate::RuntimeLimits::default(),
                &|| false,
            )
        };

        let first = read(1);
        assert_eq!("ok", first.status);
        assert!(first.truncated);
        assert!((32 * 1024 - 256..=32 * 1024).contains(&first.model_content.len()));
        let first = first.structured.unwrap();
        let next = first["next_start_line"].as_u64().unwrap();
        assert_eq!(next - 1, first["line_count"]);
        assert_eq!(next - 1, first["end_line"]);
        assert_eq!(true, first["has_more"]);

        let last = read(next);
        assert_eq!("ok", last.status);
        assert!(!last.truncated);
        assert!(last.model_content.starts_with(&format!("{next}\t{line}\n")));
        let last = last.structured.unwrap();
        assert!(last["next_start_line"].is_null());
        assert_eq!(false, last["has_more"]);
        assert_eq!(400, last["end_line"]);
        assert_eq!(first["end_byte"], last["start_byte"]);
        assert_eq!(
            format!(
                "{}{}",
                first["raw_text"].as_str().unwrap(),
                last["raw_text"].as_str().unwrap()
            ),
            source
        );
    }

    #[test]
    fn read_file_returns_line_numbered_content_and_snapshot_metadata() {
        let dir = workspace();
        std::fs::write(dir.path().join("README.md"), "first\nsecond\nthird\n").unwrap();

        let result = read_file(
            &serde_json::json!({"path": "README.md", "start_line": 2, "limit": 2}),
            dir.path(),
            &[],
            17,
        );

        assert_eq!(result.status, "ok");
        assert_eq!(result.summary, "read README.md, lines 2-3 of 3");
        assert_eq!(
            result.model_content,
            "2\tsecond\n3\tthird\n<kuku_page>Lines 2-3 of 3. End of file.</kuku_page>"
        );
        let structured = result.structured.unwrap();
        assert_eq!(structured["kind"], "file_content");
        assert_eq!(structured["path"], "README.md");
        assert!(
            structured["canonical_path"]
                .as_str()
                .unwrap()
                .ends_with("README.md")
        );
        assert!(
            structured["content_hash"]
                .as_str()
                .unwrap()
                .starts_with("sha256:")
        );
        assert_eq!(structured["read_event_id"], 17);
        assert_eq!(structured["start_line"], 2);
        assert_eq!(structured["end_line"], 3);
        assert_eq!(structured["line_count"], 2);
        assert_eq!(structured["total_lines"], 3);
        assert_eq!(structured["line_numbered"], true);
        assert_eq!(structured["is_full_file_snapshot"], false);
        assert_eq!(structured["cached"], false);
    }

    #[test]
    fn only_identical_visible_model_reads_can_be_reused() {
        let dir = workspace();
        let path = dir.path().join("README.md");
        let content = "first\r\nsecond\r\n";
        std::fs::write(&path, content).unwrap();
        let args = serde_json::json!({"path": "README.md"});
        let fresh = read_file(&args, dir.path(), &[], 17);
        assert_eq!(fresh.summary, "read README.md, lines 1-2 of 2");
        assert_eq!(fresh.model_content, "1\tfirst\n2\tsecond");
        let mut facts = fresh.structured.unwrap();
        assert_eq!(facts["raw_text"], content);
        assert_eq!(facts["cached"], false);
        assert_eq!(facts["is_full_file_snapshot"], true);
        assert!(facts.get("context_visible").is_none());

        let repeat = |args: &Value, rendered: &str, facts: &Value| {
            let prior = stored_read_event(17, rendered, facts.clone());
            read_file(args, dir.path(), &[prior], 18)
        };
        let visible = &fresh.model_content;
        let recorded = repeat(&args, visible, &facts);
        assert_eq!(recorded.model_content, *visible);
        assert_eq!(recorded.structured.unwrap()["cached"], false);

        facts["context_visible"] = true.into();
        let cached = repeat(&args, visible, &facts);
        assert!(cached.model_content.contains("reread=true"));
        assert!(!cached.model_content.contains("first"));
        let cached = cached.structured.unwrap();
        assert_eq!(cached["cached"], true);
        assert_eq!(cached["prior_read_event_id"], 17);
        assert_eq!(cached["read_event_id"], 18);
        assert_eq!(cached["raw_text"], content);

        let rewind = StoredEvent {
            id: 18,
            payload: crate::event::EventPayload::Unknown(serde_json::json!({
                "kind": "runtime.operation",
                "record": {"operation": "message_rewind", "address": "main", "target_event_id": 16}
            })),
        };
        let prior = stored_read_event(17, visible, facts.clone());
        let rewound = read_file(&args, dir.path(), &[prior, rewind], 19);
        assert_eq!(rewound.structured.unwrap()["cached"], false);

        let forced = repeat(
            &serde_json::json!({"path":"README.md","reread":true}),
            visible,
            &facts,
        );
        assert_eq!(forced.model_content, *visible);
        assert_eq!(forced.structured.unwrap()["raw_text"], content);
        let narrower = repeat(
            &serde_json::json!({"path":"README.md","start_line":2}),
            visible,
            &facts,
        );
        assert_eq!(
            narrower.model_content,
            "2\tsecond\n<kuku_page>Lines 2-2 of 2. End of file.</kuku_page>"
        );
        assert_eq!(narrower.structured.unwrap()["cached"], false);

        assert_eq!(repeat(&args, "shortened", &facts).model_content, *visible);
        let mut executor = facts.clone();
        executor["read_by"] = "executor".into();
        assert_eq!(repeat(&args, visible, &executor).model_content, *visible);
        // The rendering is the same but the version changed from CRLF to LF.
        std::fs::write(&path, "first\nsecond\n").unwrap();
        let changed = repeat(&args, visible, &facts);
        assert_eq!(changed.model_content, *visible);
        assert_eq!(changed.structured.unwrap()["cached"], false);
    }

    #[test]
    fn preview_samples_the_end_but_only_the_contiguous_page_counts_as_evidence() {
        use super::super::common::{EditMatch, WriteEvidence, WriteSnapshotLookup};

        let dir = workspace();
        let path = dir.path().join("sample.txt");
        let source = format!(
            "{}middle\r\n{}last\r\n",
            "界\r\n".repeat(80),
            "x\r\n".repeat(20)
        );
        std::fs::write(&path, &source).unwrap();
        let args = serde_json::json!({"path":"sample.txt"});
        let first = read_file(&args, dir.path(), &[], 1);
        assert!(first.truncated);
        assert!(first.model_content.len() <= TEST_PREVIEW_BYTES);
        assert!(first.model_content.contains("80\t界\n[End sample."));
        assert!(first.model_content.contains("Continue with start_line=81."));
        assert!(!first.model_content.contains("middle"));
        assert!(first.model_content.ends_with(
            "102\tlast\n<kuku_page>Lines 1-80 of 102. Continue with start_line=81.</kuku_page>"
        ));
        assert!(!first.model_content.contains('\r'));
        let facts = first.structured.unwrap();
        assert_eq!(facts["next_start_line"], 81);
        assert_eq!(facts["has_more"], true);
        assert_eq!(facts["end_line"], 80);
        assert_eq!(facts["line_count"], 80);
        assert_eq!(facts["raw_text"], "界\r\n".repeat(80));
        let tail = "x\r\nx\r\nx\r\nlast\r\n";
        assert_eq!(
            facts["end_sample_bytes"],
            serde_json::json!([source.len() - tail.len(), source.len()])
        );
        assert_eq!(facts["is_full_file_snapshot"], false);

        let next = read_file(
            &serde_json::json!({"path":"sample.txt","start_line":81}),
            dir.path(),
            &[],
            2,
        );
        assert!(next.model_content.starts_with("81\tmiddle"));
        let next = next.structured.unwrap();
        assert_eq!(facts["end_byte"], next["start_byte"]);
        assert_eq!(next["end_byte"], source.len());

        let prior = stored_read_event(1, &first.model_content, facts);
        let evidence = WriteEvidence::Model {
            conversation: &ConversationAddress::MAIN,
            events: std::slice::from_ref(&prior),
        };
        let canonical = path.canonicalize().unwrap();
        let hash = content_hash(source.as_bytes());
        let WriteSnapshotLookup::Found(snapshot) = evidence.find(&canonical, false, &hash) else {
            panic!("expected the visible page");
        };
        assert_eq!(snapshot.edit_matches(&source, "界").count(), 80);
        assert!(snapshot.edit_matches(&source, "middle").next().is_none());
        assert!(matches!(
            snapshot.edit_matches(&source, "last").next(),
            Some(EditMatch::Uncertain)
        ));
        assert!(matches!(
            evidence.find(&canonical, true, &hash),
            WriteSnapshotLookup::Rejected(crate::tool::ToolErrorReason::FullSnapshotRequired)
        ));

        let (script, observation) = read_file_for_executor(
            &args,
            FileScope::Unprepared(dir.path()),
            source.len(),
            u64::MAX,
            &|| false,
        );
        assert!(observation.unwrap().complete);
        assert_eq!(script.structured.unwrap()["raw_text"], source);
    }

    #[test]
    fn long_single_line_preview_points_to_the_larger_explicit_page() {
        let dir = workspace();
        let source = format!("{}\r\n", "界".repeat(5000));
        std::fs::write(dir.path().join("sample.txt"), &source).unwrap();
        let read = |args: Value| {
            super::read_file(
                &args,
                FileScope::Unprepared(dir.path()),
                &ConversationAddress::MAIN,
                &[],
                1,
                &crate::RuntimeLimits::default(),
                &|| false,
            )
        };
        let preview = read(serde_json::json!({"path":"sample.txt"}));
        assert!(preview.truncated);
        assert!(
            preview
                .model_content
                .contains("Continue with start_line=1.")
        );
        let facts = preview.structured.unwrap();
        assert_eq!(facts["line_count"], 0);
        assert_eq!(facts["raw_text"], "");
        assert!(facts["end_line"].is_null());
        assert_eq!(facts["has_more"], true);
        assert_eq!(facts["next_start_line"], 1);
        assert_eq!(facts["sampled_line"], 1);
        assert_eq!(facts["is_full_file_snapshot"], false);

        for args in [
            serde_json::json!({"path":"sample.txt","start_line":facts["next_start_line"]}),
            serde_json::json!({"path":"sample.txt","limit":1}),
        ] {
            let page = read(args);
            assert!(!page.truncated);
            let facts = page.structured.unwrap();
            assert_eq!(facts["raw_text"], source);
            assert_eq!(facts["is_full_file_snapshot"], true);
            assert_eq!(facts["has_more"], false);
            assert!(facts["next_start_line"].is_null());
        }

        // Even when the file is known to exceed the larger page, the first
        // cursor still retries this line. Only the explicit page ends here.
        std::fs::write(dir.path().join("sample.txt"), "x".repeat(40_000)).unwrap();
        let preview = read(serde_json::json!({"path":"sample.txt"}))
            .structured
            .unwrap();
        assert_eq!(preview["next_start_line"], 1);
        let page =
            read(serde_json::json!({"path":"sample.txt","start_line":preview["next_start_line"]}));
        assert!(page.truncated);
        assert!(page.model_content.contains("Rest of line omitted."));
        let facts = page.structured.unwrap();
        assert_eq!(facts["has_more"], false);
        assert!(facts["next_start_line"].is_null());
        assert_eq!(facts["is_full_file_snapshot"], false);
    }

    #[test]
    fn explicit_page_can_reclaim_the_end_sample_budget_for_the_first_line() {
        let dir = workspace();
        let first = format!("{}\r\n", "a".repeat(3600));
        std::fs::write(
            dir.path().join("sample.txt"),
            format!("{first}{}", "tail\n".repeat(120)),
        )
        .unwrap();
        let limits = crate::RuntimeLimits {
            max_read_file_bytes: PREVIEW_BYTES,
            ..crate::RuntimeLimits::default()
        };
        let read = |args: Value| {
            super::read_file(
                &args,
                FileScope::Unprepared(dir.path()),
                &ConversationAddress::MAIN,
                &[],
                1,
                &limits,
                &|| false,
            )
        };
        let preview = read(serde_json::json!({"path":"sample.txt"}))
            .structured
            .unwrap();
        assert_eq!(preview["sampled_line"], 1);
        assert_eq!(preview["next_start_line"], 1);
        let page = read(
            serde_json::json!({"path":"sample.txt","start_line":preview["next_start_line"],"limit":1}),
        );
        assert!(!page.truncated);
        let facts = page.structured.unwrap();
        assert_eq!(facts["raw_text"], first);
        assert_eq!(facts["next_start_line"], 2);
    }

    #[test]
    fn read_file_blocks_sensitive_paths_and_rejects_invalid_pagination() {
        let dir = workspace();
        std::fs::write(dir.path().join(".env"), "TOKEN=secret").unwrap();
        std::fs::write(dir.path().join("credentials.json"), "{}").unwrap();

        let blocked_env = read_file(&serde_json::json!({"path": ".env"}), dir.path(), &[], 1);
        assert_eq!(blocked_env.status, "blocked");

        let blocked_credentials = read_file(
            &serde_json::json!({"path": "credentials.json"}),
            dir.path(),
            &[],
            1,
        );
        assert_eq!(blocked_credentials.status, "blocked");

        let invalid_start_line = read_file(
            &serde_json::json!({"path": "README.md", "start_line": 0}),
            dir.path(),
            &[],
            1,
        );
        assert_eq!(invalid_start_line.status, "error");
        assert!(
            invalid_start_line
                .model_content
                .contains("start_line must be >= 1")
        );

        let invalid_limit = read_file(
            &serde_json::json!({"path": "README.md", "limit": 0}),
            dir.path(),
            &[],
            1,
        );
        assert_eq!(invalid_limit.status, "error");
        assert!(invalid_limit.model_content.contains("limit must be >= 1"));
    }

    #[test]
    fn read_file_reports_empty_and_eof_ranges_explicitly() {
        let dir = workspace();
        std::fs::write(dir.path().join("empty.txt"), "").unwrap();

        let empty = read_file(
            &serde_json::json!({"path": "empty.txt"}),
            dir.path(),
            &[],
            1,
        );
        assert_eq!(empty.summary, "read empty.txt, 0 lines of 0");
        assert_eq!(empty.model_content, "[Empty file]");
        assert_eq!(empty.structured.unwrap()["raw_text"], "");

        let canonical = dir.path().join("README.md").canonicalize().unwrap();
        let prior = stored_read_event(
            17,
            "1\t# Project",
            serde_json::json!({
                "kind": "file_content",
                "path": "README.md",
                "canonical_path": canonical.to_string_lossy(),
                "content_hash": content_hash(b"# Project"),
                "read_event_id": 17,
                "start_line": 1,
                "line_count": 1,
                "total_lines": 1,
                "is_full_file_snapshot": true,
                "cached": false,
            }),
        );
        let eof = read_file(
            &serde_json::json!({"path": "README.md", "start_line": 99}),
            dir.path(),
            &[prior],
            2,
        );
        assert_eq!(
            eof.summary,
            "read README.md, no lines at start_line=99 of 1"
        );
        assert_eq!(
            eof.model_content,
            "<kuku_page>End of file. start_line=99 exceeds total_lines=1.</kuku_page>"
        );
        let page = eof.structured.unwrap();
        assert_eq!(page["cached"], false);
        assert_eq!(page["raw_text"], "");
        assert_eq!(page["has_more"], false);
        assert!(page["next_start_line"].is_null());
    }

    #[test]
    fn truncated_read_snapshot_ends_at_last_fully_rendered_line() {
        let dir = workspace();
        let visible_line = "a".repeat(TEST_PREVIEW_BYTES - PAGE_NOTICE_BYTES - 2);
        let content = format!("{visible_line}\nhidden tail\n");
        std::fs::write(dir.path().join("README.md"), &content).unwrap();

        let result = read_file(
            &serde_json::json!({"path": "README.md"}),
            dir.path(),
            &[],
            17,
        );

        assert!(result.truncated);
        assert!(result.model_content.len() <= TEST_PREVIEW_BYTES);
        assert!(
            result
                .model_content
                .ends_with("Continue with start_line=2.</kuku_page>")
        );
        let structured = result.structured.unwrap();
        assert_eq!(structured["raw_text"], format!("{visible_line}\n"));
        assert_eq!(structured["line_count"], 1);
        assert_eq!(structured["total_lines"], 2);
        assert_eq!(structured["is_full_file_snapshot"], false);
        assert_eq!(2, structured["next_start_line"]);
        assert_eq!(visible_line.len() + 1, structured["end_byte"]);

        let next = read_file(
            &serde_json::json!({"path": "README.md", "start_line": structured["next_start_line"], "limit": 100}),
            dir.path(),
            &[],
            18,
        );
        assert!(!next.truncated);
        assert_eq!(
            "2\thidden tail\n<kuku_page>Lines 2-2 of 2. End of file.</kuku_page>",
            next.model_content
        );
        let next = next.structured.unwrap();
        assert_eq!(structured["end_byte"], next["start_byte"]);
        assert_eq!(content.len(), next["end_byte"]);
        assert!(next["next_start_line"].is_null());
    }

    #[test]
    fn oversized_utf8_line_is_sampled_without_granting_file_evidence() {
        let dir = workspace();
        let line = "文".repeat(30_000);
        let content = format!("{line}\r\nnext\r\n");
        std::fs::write(dir.path().join("sample.txt"), &content).unwrap();
        let args = serde_json::json!({"path": "sample.txt"});
        let result = read_file(&args, dir.path(), &[], 1);

        assert!(result.truncated);
        assert!(result.model_content.len() <= TEST_PREVIEW_BYTES);
        assert!(
            result
                .model_content
                .starts_with(&format!("1\t{}\n", "文".repeat(85)))
        );
        assert!(
            result
                .model_content
                .ends_with("Continue with start_line=2.</kuku_page>")
        );
        assert!(result.model_content.contains("Rest of line omitted."));
        assert!(!result.model_content.contains("run_js"));
        let facts = result.structured.unwrap();
        assert_eq!(1, facts["sampled_line"]);
        assert!(facts["end_line"].is_null());
        assert_eq!(true, facts["has_more"]);
        assert_eq!(2, facts["next_start_line"]);
        assert_eq!(0, facts["line_count"]);
        assert_eq!(facts["start_byte"], facts["end_byte"]);
        assert_eq!("", facts["raw_text"]);
        assert_eq!(false, facts["is_full_file_snapshot"]);

        let args = serde_json::json!({"path": "sample.txt", "start_line": 1, "limit": 1});
        let (local, observation) = read_file_for_executor(
            &args,
            FileScope::Unprepared(dir.path()),
            content.len(),
            u64::MAX,
            &|| false,
        );
        assert!(!local.truncated);
        let observation = observation.unwrap();
        assert_eq!(0..line.len() + 2, observation.range);
        assert_eq!(format!("{line}\r\n"), local.structured.unwrap()["raw_text"]);
    }

    #[test]
    fn oversized_lines_retry_once_then_advance_with_no_snapshot_across_gaps() {
        let dir = workspace();
        let path = dir.path().join("sample.txt");
        let line = "界".repeat(12_000);
        let source = format!("{line}\r\nnext\r\n{line}");
        std::fs::write(&path, &source).unwrap();
        let mut events = Vec::new();
        let mut args = serde_json::json!({"path":"sample.txt"});
        for (id, start, next) in [
            (1, 1, Some(1)),
            (2, 1, Some(2)),
            (3, 2, Some(3)),
            (4, 3, None),
        ] {
            let result = super::read_file(
                &args,
                FileScope::Unprepared(dir.path()),
                &ConversationAddress::MAIN,
                &events,
                id,
                &crate::RuntimeLimits::default(),
                &|| false,
            );
            assert!(result.truncated);
            assert!(!result.model_content.contains("run_js"));
            let mut facts = result.structured.unwrap();
            assert_eq!(facts["start_line"], start);
            assert_eq!(facts["next_start_line"], serde_json::json!(next));
            assert_eq!(facts["has_more"], next.is_some());
            assert_eq!(facts["is_full_file_snapshot"], false);
            if start == 2 {
                assert_eq!(facts["raw_text"], "next\r\n");
                assert_eq!(facts["end_line"], 2);
            } else {
                assert_eq!(facts["sampled_line"], start);
                assert_eq!(facts["raw_text"], "");
                assert_eq!(facts["start_byte"], facts["end_byte"]);
                assert!(facts["end_line"].is_null());
                if id != 1 {
                    assert!(result.model_content.contains("Rest of line omitted."));
                }
            }
            args["start_line"] = facts["next_start_line"].clone();
            facts["context_visible"] = true.into();
            events.push(stored_read_event(id, &result.model_content, facts));
        }
        let write = super::super::write_file(
            &serde_json::json!({"path":"sample.txt","content":"replacement"}),
            FileScope::Unprepared(dir.path()),
            &ConversationAddress::MAIN,
            &events,
            crate::WorkspaceIoLimits::default(),
            &|| false,
        );
        assert_eq!(
            write.structured.unwrap()["reason_code"],
            "full_snapshot_required"
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), source);
    }

    #[test]
    fn whole_file_writes_require_same_version_pages_without_gaps() {
        let dir = workspace();
        let path = dir.path().join("sample.txt");
        let first = "a".repeat(TEST_PREVIEW_BYTES - PAGE_NOTICE_BYTES - 2);
        let original = format!("{first}\r\nold tail\r\n");
        let changed = format!("{first}\r\nnew tail\r\n");
        let page = |start_line, id, visible| {
            let args = serde_json::json!({"path":"sample.txt", "start_line":start_line});
            let result = read_file(&args, dir.path(), &[], id);
            let mut facts = result.structured.unwrap();
            if visible {
                facts["context_visible"] = true.into();
            }
            stored_read_event(id, &result.model_content, facts)
        };
        let write = |events: &[StoredEvent]| {
            super::super::write_file(
                &serde_json::json!({"path":"sample.txt", "content":"replacement\n"}),
                FileScope::Unprepared(dir.path()),
                &ConversationAddress::MAIN,
                events,
                crate::WorkspaceIoLimits::default(),
                &|| false,
            )
        };
        std::fs::write(&path, original).unwrap();
        let old_head = page(1, 1, true);
        std::fs::write(&path, &changed).unwrap();
        let tail = page(2, 2, true);
        assert_eq!("error", write(&[old_head, tail.clone()]).status);
        assert_eq!("error", write(std::slice::from_ref(&tail)).status);
        assert_eq!("error", write(&[tail.clone(), page(1, 3, false)]).status);

        let query = StoredEvent {
            id: 3,
            payload: crate::event::EventPayload::MessageUser {
                ts: "ts".into(),
                turn: 1,
                conversation: "main".into(),
                text: "Read the start of the file".into(),
                source: crate::InputSource::User,
                delivery: crate::event::types::MessageDelivery {
                    command_id: "input".into(),
                    channel: None,
                    steering: false,
                    values: Vec::new(),
                },
                images: Vec::new(),
            },
        };
        let head = page(1, 4, true);
        let rewind = StoredEvent {
            id: 5,
            payload: crate::event::EventPayload::Unknown(serde_json::json!({
                "kind": "runtime.operation",
                "record": {"operation": "message_rewind", "address": "main", "target_event_id": 3}
            })),
        };
        assert_eq!(
            "error",
            write(&[tail.clone(), query, head.clone(), rewind]).status
        );
        assert_eq!(changed, std::fs::read_to_string(&path).unwrap());
        assert_eq!("ok", write(&[tail, head]).status);
        assert_eq!("replacement\n", std::fs::read_to_string(path).unwrap());
    }

    #[test]
    fn executor_read_preserves_raw_lines_and_byte_ranges_across_utf8_buffer_boundaries() {
        let dir = workspace();
        let prefix = format!("{}中\n", "x".repeat(65_535));
        let content = format!("{prefix}第二行\r\n第三行\n最后");
        std::fs::write(dir.path().join("README.md"), &content).unwrap();

        let (result, observation) = read_file_for_executor(
            &serde_json::json!({"path":"README.md","start_line":2}),
            FileScope::Unprepared(dir.path()),
            "第二行\r\n第三行\n".len(),
            u64::MAX,
            &|| false,
        );

        assert!(result.truncated);
        let read = observation.unwrap();
        let raw = "第二行\r\n第三行\n";
        assert_eq!(prefix.len()..prefix.len() + raw.len(), read.range);
        assert_eq!(content_hash(content.as_bytes()), read.content_hash);
        assert_eq!(content.len(), read.size_bytes);
        assert!(!read.complete);
        let data = result.structured.unwrap();
        assert_eq!(raw, data["raw_text"]);
        assert_eq!(2, data["line_count"]);
        assert_eq!(4, data["total_lines"]);
        assert_eq!("executor", data["read_by"]);
        assert_eq!(false, data["line_numbered"]);
    }

    #[test]
    fn executor_read_rejects_invalid_utf8_outside_the_requested_lines() {
        let dir = workspace();
        std::fs::write(dir.path().join("README.md"), b"first\n\xff").unwrap();

        let (result, observation) = read_file_for_executor(
            &serde_json::json!({"path":"README.md","limit":1}),
            FileScope::Unprepared(dir.path()),
            80,
            u64::MAX,
            &|| false,
        );

        assert_eq!("error", result.status);
        assert!(observation.is_none());
        assert!(result.model_content.contains("not valid UTF-8"));
    }

    #[test]
    fn read_cache_is_scoped_to_active_conversation() {
        let dir = workspace();
        let content = "first\nsecond\n";
        std::fs::write(dir.path().join("README.md"), content).unwrap();
        let read = read_file(
            &serde_json::json!({"path": "README.md"}),
            dir.path(),
            &[],
            17,
        );
        let mut facts = read.structured.unwrap();
        facts["context_visible"] = true.into();
        let mut review_read = stored_read_event(17, &read.model_content, facts);
        if let crate::event::EventPayload::ToolResult { conversation, .. } =
            &mut review_read.payload
        {
            *conversation = "review".to_string();
        }

        let main_result = super::read_file(
            &serde_json::json!({"path": "README.md"}),
            FileScope::Unprepared(dir.path()),
            &crate::conversation::address::ConversationAddress::MAIN,
            std::slice::from_ref(&review_read),
            18,
            &test_limits(),
            &|| false,
        );
        let review_result = super::read_file(
            &serde_json::json!({"path": "README.md"}),
            FileScope::Unprepared(dir.path()),
            &crate::conversation::address::ConversationAddress::parse("review").unwrap(),
            &[review_read],
            19,
            &test_limits(),
            &|| false,
        );

        assert_eq!(main_result.structured.unwrap()["cached"], false);
        assert_eq!(review_result.structured.unwrap()["cached"], true);
    }
}
