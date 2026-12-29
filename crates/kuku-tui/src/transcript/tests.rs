use kuku_client::{HistoryEntry, HistoryKind, HistoryPage};
use serde_json::json;

use super::{HISTORY_PAGE, HistoryRequest, Key, MessageId, Transcript};

fn response(id: u64, body: String) -> HistoryEntry {
    HistoryEntry {
        id,
        agent: "main".into(),
        turn: Some(1),
        kind: HistoryKind::Assistant,
        text: Some(body),
        source: None,
        turn_summary: None,
        details: [("turn_number".into(), json!(1))].into_iter().collect(),
    }
}

fn page(first: u64, before: u64) -> HistoryPage {
    HistoryPage {
        entries: (first..before)
            .map(|id| response(id, format!("Answer {id}")))
            .collect(),
        rewind_groups: Vec::new(),
        next_before: (first > 1).then_some(first),
    }
}

pub(super) fn card_text(row: &str) -> &str {
    let row = row.trim();
    row.strip_prefix(['▎', '✦', '▸', '│']).unwrap_or(row).trim()
}

fn rows(transcript: &mut Transcript) -> Vec<String> {
    transcript
        .project(44, 16)
        .lines
        .iter()
        .map(|line| card_text(&line.to_string()).to_owned())
        .collect()
}

fn compact(text: &str) -> String {
    text.split_whitespace()
        .filter(|word| *word != "│")
        .collect()
}

#[test]
fn catalog_notices_are_visible_once_and_cannot_impersonate_a_message() {
    let mut transcript = Transcript::default();
    let entry: HistoryEntry = serde_json::from_value(json!({
        "id": 7, "agent": "main", "turn": 1, "type": "catalog_changed",
        "catalog_changes": ["tools", "skills"], "text": "not a user request"
    }))
    .unwrap();
    transcript.apply(entry.clone(), None);
    transcript.apply(entry, None);
    let visible = rows(&mut transcript).join("\n");
    assert_eq!(visible.matches("Catalog updated").count(), 1, "{visible}");
    assert!(
        visible.contains("Tools") && visible.contains("Skills"),
        "{visible}"
    );
    assert!(!visible.contains("not a user request"));
}

#[test]
fn compaction_progress_updates_the_same_card_and_reveals_the_checkpoint_on_request() {
    let mut transcript = Transcript::default();
    let started = serde_json::from_value(json!({
        "id": 4, "agent": "main", "turn": 1, "type": "compaction",
        "request_id": "compact-1", "status": "running", "provider_limit": true,
        "ts": "2020-01-02T03:04:05Z",
    }))
    .unwrap();
    transcript.apply(started, None);
    let running = rows(&mut transcript).join("\n");
    assert!(
        running.contains("Compacting context after provider limit") && running.contains("elapsed")
    );

    let completed = serde_json::from_value(json!({
        "id": 5, "agent": "main", "turn": 1, "type": "compaction",
        "request_id": "compact-1", "status": "completed", "elapsed_ms": 2120,
        "estimated_input_tokens_before": 16000, "estimated_input_tokens_after": 8000,
        "summary_output_tokens": 3376,
        "checkpointed_messages": 7,
        "text": "Earlier work verified.\n\nInspect the parser at parse_range.",
    }))
    .unwrap();
    transcript.apply(completed, None);
    let preview = rows(&mut transcript).join("\n");
    assert!(!preview.contains("Compacting context"));
    assert!(preview.contains("Context compacted · 2.1s"));
    assert!(preview.contains("~16K → ~8K input tokens"));
    assert!(preview.contains("Summary · 3376 output tokens"));
    assert!(preview.contains("7 messages summarized"));
    assert!(!preview.contains("Earlier work verified.") && !preview.contains("parse_range"));
    let wide = transcript.project(90, 16);
    let context = wide
        .lines
        .iter()
        .find(|line| line.to_string().contains("~16K → ~8K input tokens"))
        .unwrap();
    assert!(
        context
            .spans
            .iter()
            .all(|span| span.style.bg == crate::theme::transcript_background().bg)
    );
    let summary = wide
        .lines
        .iter()
        .find(|line| line.to_string().contains("Summary · 3376 output tokens"))
        .unwrap();
    use crate::theme::{MUTED, USAGE};
    for (line, text, color) in [
        (context, "~16K", USAGE),
        (context, " → ", MUTED),
        (context, "~8K", USAGE),
        (context, " input tokens", MUTED),
        (summary, "Summary · ", MUTED),
        (summary, "3376", USAGE),
        (summary, " output tokens", MUTED),
    ] {
        assert!(
            line.spans
                .iter()
                .any(|span| span.content == text && span.style.fg == Some(color)),
            "{text}"
        );
    }
    let narrow = transcript.project(32, 16);
    assert!(narrow.lines.windows(2).any(|lines| {
        lines[0].to_string().contains("Context compacted · 2.1s")
            && lines[1].to_string().contains("~16K → ~8K input tokens")
    }));
    rows(&mut transcript);
    let (detail, _, _) = transcript
        .visible_detail_choices()
        .into_iter()
        .next()
        .unwrap();
    assert!(transcript.toggle_detail(&detail));
    let open = rows(&mut transcript).join("\n");
    assert!(open.contains("Context compacted · 2.1s"));
    assert!(open.contains("~16K → ~8K input tokens"));
    assert_eq!(open.matches("7 messages summarized").count(), 1);
    assert!(open.contains("Earlier work verified.") && open.contains("parse_range"));
    assert!(transcript.toggle_detail(&detail));
    assert_eq!(preview, rows(&mut transcript).join("\n"));
}

#[test]
fn background_job_start_and_terminal_event_are_separate_transcript_entries() {
    let start: HistoryEntry = serde_json::from_value(json!({
        "id": 8, "agent": "main", "turn": 1, "turn_number": 1,
        "type": "tool_result", "tool_call_id": "call-1",
        "status": "ok", "summary": "job-1 running: Run tests",
        "structured": {"kind": "job", "job_id": "job-1", "status": "running",
                       "tool": "run_command", "output_id": "out-1", "title":"Run tests",
                       "elapsed_ms":1234},
    }))
    .unwrap();
    let finish: HistoryEntry = serde_json::from_value(json!({
        "id": 9, "agent": "main", "turn": 1, "turn_number": 1,
        "type": "job_finished", "job_id": "job-1", "status": "completed",
        "summary": "command exited 0 in 161877ms, stdout 4 lines, stderr 0 lines",
        "elapsed_ms":161900,
        "command":{"termination":"exited","exit_code":0,"duration_ms":161877},
        "output_id": "out-1",
    }))
    .unwrap();
    let mut transcript = Transcript::default();
    transcript.apply(start, None);
    transcript.apply(finish, None);
    let rendered = transcript
        .project(100, 24)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(rendered.contains("Run tests"));
    assert!(rendered.contains("started in background"));
    assert!(rendered.contains("job-1 · Detached after 1.2s"));
    assert!(rendered.contains("job-1 · Completed · exit 0 · 2m 42s total"));
    assert!(!rendered.contains("161877ms"));
    let info = transcript
        .message_info(&super::MessageId::Event(9), "main")
        .unwrap();
    assert_eq!(info.outputs[0].output_id.as_deref(), Some("out-1"));
    assert!(info.outputs[0].evidence.contains("161877ms"));
}

#[test]
fn job_stop_origin_signal_and_cleanup_remain_distinct_across_languages() {
    let entry = serde_json::from_value(json!({
        "id": 6, "agent":"main", "turn":1, "type":"job_finished",
        "job_id":"job-7", "status":"interrupted", "stop_source":"user",
        "command":{"termination":"cancelled","signal":9}, "cleanup_incomplete":true
    }))
    .unwrap();
    let notice = super::job::JobNotice::from_entry(&entry);
    for (locale, expected) in [
        (
            crate::i18n::Locale::En,
            ["User requested stop", "9", "Cleanup unconfirmed"],
        ),
        (crate::i18n::Locale::Zh, ["用户请求停止", "9", "清理未确认"]),
    ] {
        let text = locale.using(|| notice.text());
        assert!(expected.iter().all(|part| text.contains(part)), "{text}");
    }
}

#[test]
fn frozen_history_survives_older_page_arrival_and_many_recent_commits() {
    let mut transcript = Transcript::default();
    transcript.replace_recent(page(51, 70));
    let older = transcript.scroll(-200, 44, 10);
    assert_eq!(Some(HistoryRequest::Older(51)), older);
    let anchored = rows(&mut transcript);
    transcript.apply_page(older.unwrap(), page(3, 51));
    for id in 70..240 {
        transcript.apply(response(id, format!("Answer {id}")), Some(100));
    }
    assert_eq!(anchored, rows(&mut transcript));
    transcript.show_latest();
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.contains("Answer 239"))
    );
}

#[test]
fn rewind_invalidation_discards_reading_window_and_saved_anchor() {
    let mut transcript = Transcript::default();
    transcript.replace_recent(page(51, 91));
    assert!(transcript.scroll(-200, 44, 10).is_some());
    assert!(transcript.is_reading());

    transcript.invalidate_after_rewind();

    assert!(!transcript.is_reading());
    assert_eq!(None, transcript.restore_request());
    assert!(rows(&mut transcript).is_empty());
}

#[test]
fn rewind_picker_uses_display_turn_number_and_keeps_event_identity() {
    let mut transcript = Transcript::default();
    transcript.replace_recent(HistoryPage {
        entries: vec![HistoryEntry {
            id: 99,
            agent: "main".into(),
            turn: Some(23),
            kind: HistoryKind::User,
            text: Some("selected prompt".into()),
            source: Some(kuku_client::InputSource::User),
            turn_summary: None,
            details: [("turn_number".into(), json!(2))].into_iter().collect(),
        }],
        rewind_groups: Vec::new(),
        next_before: None,
    });

    assert_eq!(
        vec![(99, 2, "selected prompt".into())],
        transcript.rewind_messages("main")
    );
}

#[test]
fn evicted_view_restores_its_saved_anchor_from_durable_history() {
    let mut transcript = Transcript::default();
    transcript.replace_recent(page(51, 91));
    transcript.scroll(-36, 44, 10);
    let anchored = rows(&mut transcript);
    transcript.suspend();
    let request = transcript.restore_request().unwrap();
    let before = request.before();
    transcript.replace_recent(page(101, 141));
    transcript.apply_page(request, page(before - HISTORY_PAGE as u64, before));
    assert_eq!(anchored, rows(&mut transcript));
    assert_eq!(
        Some(HistoryRequest::Newer(before - 1)),
        transcript.scroll(1000, 44, 16)
    );
}

#[test]
fn deep_history_pages_forward_past_the_old_backtrack_limit() {
    use kuku_client::ForwardHistoryPage;

    let newest = 140 * HISTORY_PAGE as u64;
    let mut transcript = Transcript::default();
    transcript.replace_recent(page(newest - HISTORY_PAGE as u64 + 1, newest + 1));
    while let Some(HistoryRequest::Older(before)) = transcript.scroll(-1000, 44, 10) {
        transcript.apply_page(
            HistoryRequest::Older(before),
            page(before.saturating_sub(HISTORY_PAGE as u64).max(1), before),
        );
    }
    let mut fetched = 0;
    while let Some(HistoryRequest::Newer(after)) = transcript.scroll(1000, 44, 10) {
        assert!(after < newest);
        let through = (after + HISTORY_PAGE as u64).min(newest);
        transcript.apply_forward_page(
            HistoryRequest::Newer(after),
            ForwardHistoryPage {
                page: page(after + 1, through + 1),
                next_after: (through < newest).then_some(through),
            },
        );
        assert_eq!(
            Some(through),
            transcript.reading.as_ref().unwrap().window.last_position()
        );
        fetched += 1;
    }
    assert!(fetched > 128);
    assert!(!transcript.is_reading());
}

#[test]
fn durable_response_replaces_its_live_preview() {
    let mut transcript = Transcript::default();
    transcript.live(
        7,
        Some(1),
        Some(1),
        &json!({"type":"text","content":"temporary preview"}),
    );
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.contains("temporary preview"))
    );
    transcript.apply(response(8, "settled response".into()), Some(7));
    let rendered = rows(&mut transcript).join("\n");
    assert!(!rendered.contains("temporary preview"));
    assert!(rendered.contains("settled response"));
}

#[test]
fn retry_stop_and_explicit_error_code_remain_readable_in_history() {
    let stopped = HistoryEntry {
        id: 8,
        agent: "main".into(),
        turn: Some(2),
        kind: HistoryKind::Retry,
        text: None,
        source: None,
        turn_summary: None,
        details: [(
            "retry".into(),
            json!({
                "source":"runtime.model_retry","phase":"stopped","attempt":3,
                "failed_kind":"transport","will_retry":false,
                "stop_reason":"attempt_limit"
            }),
        )]
        .into_iter()
        .collect(),
    };
    let error = HistoryEntry {
        id: 9,
        agent: "main".into(),
        turn: Some(2),
        kind: HistoryKind::Error,
        text: Some("connection reset".into()),
        source: None,
        turn_summary: None,
        details: [("code".into(), json!("transport"))].into_iter().collect(),
    };
    let mut transcript = Transcript::default();
    transcript.apply(stopped, None);
    transcript.apply(error, None);
    let rendered = rows(&mut transcript).join(" ");
    let compacted = compact(&rendered);
    assert!(rendered.contains("No automatic retry"));
    assert!(
        compacted.contains(&compact("attempt limit reached")),
        "{rendered}"
    );
    assert!(rendered.contains("connection reset"));
    assert!(
        compacted.contains(&compact("Wait/check service/network; then Continue")),
        "{rendered}"
    );
    assert!(!rendered.contains("Esc stop"));
}

#[test]
fn unknown_error_text_is_not_reclassified_by_message_content() {
    let error = HistoryEntry {
        id: 10,
        agent: "main".into(),
        turn: Some(3),
        kind: HistoryKind::Error,
        text: Some("authentication failed while contacting a service".into()),
        source: None,
        turn_summary: None,
        details: [("code".into(), json!("unknown"))].into_iter().collect(),
    };
    let mut transcript = Transcript::default();
    transcript.apply(error, None);
    let rendered = rows(&mut transcript).join(" ");
    let compacted = compact(&rendered);
    assert!(rendered.contains("Execution error"));
    assert!(
        compacted.contains(&compact("authentication failed while contacting a service")),
        "{rendered}"
    );
    assert!(rendered.contains("Fix the cause, then Continue"));
    assert!(!rendered.contains("Check credentials"));
    assert!(!rendered.contains("Provider error"));
}

#[test]
fn model_text_does_not_signal_client_truncation() {
    let mut transcript = Transcript::default();
    let literal = "An example\n… Display limit reached";
    transcript.apply(response(2, literal.into()), None);
    let reply = transcript
        .message_info(&MessageId::Event(2), "main")
        .unwrap();
    assert!(!reply.fetch_source);
    assert_eq!(literal, reply.copy_text);
}

#[test]
fn interrupted_reply_replaces_preview_and_preserves_previous_copy_target() {
    let previous = response(2, "Last complete reply".into());
    let interruption: HistoryEntry = serde_json::from_value(json!({
        "id":9,"agent":"main","turn":7,"turn_number":2,"execution_id":8,
        "type":"status","status":"interrupted","text":"Interrupted **body**.","truncated":true,
    }))
    .unwrap();
    let mut transcript = Transcript::default();
    transcript.apply(previous.clone(), None);
    transcript.live(
        8,
        Some(7),
        Some(2),
        &json!({"type":"text","content":"Interrupted **body**."}),
    );
    transcript.apply(interruption.clone(), None);

    let rendered = rows(&mut transcript).join("\n");
    assert!(
        rendered
            .lines()
            .collect::<Vec<_>>()
            .windows(2)
            .any(|pair| pair[0].starts_with("Turn 2  ─") && pair[1] == "Interrupted")
    );
    assert_eq!(1, rendered.matches("Interrupted body.").count());
    assert!(
        transcript
            .message_info(&MessageId::Event(9), "main")
            .unwrap()
            .copy_text
            .starts_with("Interrupted **body**.")
    );
    assert_eq!(
        transcript
            .message_info(&MessageId::Event(2), "main")
            .unwrap()
            .copy_text,
        "Last complete reply"
    );
    assert!(
        compact(&rendered).contains(&compact("Display limit reached")),
        "{rendered}"
    );
    crate::i18n::Locale::Zh.using(|| {
        let zh = rows(&mut transcript).join("\n");
        assert!(
            zh.contains("已达显示上限") && !zh.contains("Display limit reached"),
            "{zh}"
        );
        let reply = transcript
            .message_info(&MessageId::Event(9), "main")
            .unwrap();
        assert_eq!(reply.copy_text, "Interrupted **body**.");
    });
    transcript.replace_recent(HistoryPage {
        entries: vec![previous, interruption],
        rewind_groups: Vec::new(),
        next_before: None,
    });
    assert_eq!(rendered, rows(&mut transcript).join("\n"));
    let narrow = transcript
        .project(24, 50)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(narrow.contains("Interrupted") && narrow.contains("▸ Interrupted"));
    assert!(compact(&narrow).contains(&compact("Interrupted body.")));
}

#[test]
fn cancellation_without_visible_reply_still_renders_a_turn_marker() {
    let mut transcript = Transcript::default();
    let entry: HistoryEntry = serde_json::from_value(json!({
        "id":9,"agent":"main","turn":7,"turn_number":1,"execution_id":8,
        "type":"status","status":"interrupted"
    }))
    .unwrap();
    transcript.apply(entry.clone(), None);
    for width in [18, 80] {
        let rendered = transcript
            .project(width, 20)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("Turn 1") && rendered.contains("Reply interrupted"),
            "{rendered}"
        );
        assert!(
            !rendered.contains('╭') && !rendered.contains('╰'),
            "{rendered}"
        );
        assert_eq!(1, rendered.matches("Reply interrupted").count());
        assert!(
            transcript
                .message_info(&MessageId::Event(9), "main")
                .is_none()
        );
        let mut reopened = Transcript::default();
        reopened.replace_recent(HistoryPage {
            entries: vec![entry.clone()],
            rewind_groups: vec![],
            next_before: None,
        });
        let reopened_render = reopened
            .project(width, 20)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(rendered, reopened_render);
    }
}

#[test]
fn no_reply_interruption_with_a_known_reason_stays_compact_in_durable_history() {
    let entry: HistoryEntry = serde_json::from_value(json!({
        "id":9,"agent":"main","turn":7,"turn_number":1,
        "type":"status","status":"interrupted","text":"length",
        "turn_summary":{"tool_calls":3}
    }))
    .unwrap();
    for width in [18, 80] {
        let mut transcript = Transcript::default();
        transcript.apply(entry.clone(), None);
        let projected = transcript.project(width, 20);
        let text = projected
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("length"), "{text}");
        assert!(
            text.contains("Execution interrupted") || text.contains("Run stopped"),
            "{text}"
        );
        assert!(!text.contains('╭') && !text.contains('╰'), "{text}");
        assert!(projected.lines.len() <= 4, "{text}");
        assert!(
            transcript
                .message_info(&MessageId::Event(9), "main")
                .is_none()
        );

        let mut reopened = Transcript::default();
        reopened.replace_recent(HistoryPage {
            entries: vec![entry.clone()],
            rewind_groups: vec![],
            next_before: None,
        });
        assert_eq!(projected.lines, reopened.project(width, 20).lines);
    }
}

#[test]
fn interrupted_reply_does_not_claim_a_background_job_was_cancelled() {
    let events = [
        json!({"id":8,"agent":"main","turn":1,"type":"tool_result","tool":"run_command","tool_call_id":"start","status":"ok","structured":{"kind":"job","job_id":"job-1","status":"running","tool":"run_command"}}),
        json!({"id":9,"agent":"main","turn":1,"type":"status","status":"interrupted","execution_id":7}),
        json!({"id":10,"agent":"main","turn":1,"type":"job_finished","job_id":"job-1","status":"completed","summary":"Work finished independently"}),
    ].into_iter().map(|event| serde_json::from_value::<HistoryEntry>(event).unwrap()).collect::<Vec<_>>();
    let mut transcript = Transcript::default();
    for event in &events {
        transcript.apply(event.clone(), None);
    }
    for width in [24, 80] {
        let render = |transcript: &mut Transcript| {
            transcript
                .project(width, 50)
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let rendered = render(&mut transcript);
        assert!(
            rendered.contains("Reply interrupted") && rendered.contains("Completed"),
            "{rendered}"
        );
        assert!(!rendered.to_lowercase().contains("cancelled"), "{rendered}");
        assert!(
            compact(&rendered).contains(&compact("Work finished independently")),
            "{rendered}"
        );
        let mut reopened = Transcript::default();
        reopened.replace_recent(HistoryPage {
            entries: events.clone(),
            rewind_groups: vec![],
            next_before: None,
        });
        assert_eq!(rendered, render(&mut reopened));
    }
}

#[test]
fn question_request_and_tool_result_render_readably_without_repeating_text() {
    let text = "Which target?\nPlease confirm the integration route.";
    let request = json!({
        "id":"q-1","agent":"reviewer","turn":1,"tool_call_id":"ask",
        "text":text,"options":["Rust tests"],"required":true
    });
    let receipt = json!({"id":"q-1","status":"pending","required":true});
    let entries = [
        json!({"id":1,"agent":"reviewer","turn":1,"type":"tool_call","tool":"ask_user","tool_call_id":"ask","args":{"question":text,"options":["Rust tests"],"required":true}}),
        json!({"id":2,"agent":"reviewer","turn":1,"type":"question","request":request,"text":text}),
        json!({"id":3,"agent":"reviewer","turn":1,"type":"tool_result","tool":"ask_user","tool_call_id":"ask","status":"ok","summary":"question submitted","structured":request,"model_content":receipt.to_string()}),
    ].into_iter().map(|event| serde_json::from_value::<HistoryEntry>(event).unwrap()).collect::<Vec<_>>();
    let answer = serde_json::from_value::<HistoryEntry>(json!({
        "id":4,"agent":"reviewer","type":"question_reply","request_id":"q-1","text":"Use Rust tests."
    })).unwrap();
    for width in [24, 80] {
        let render = |transcript: &mut Transcript| {
            transcript
                .project(width, 60)
                .lines
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let mut transcript = Transcript::default();
        for entry in &entries {
            transcript.apply(entry.clone(), None);
        }
        let pending = render(&mut transcript);
        assert!(
            pending.contains("Question") && pending.contains("reviewer"),
            "{pending}"
        );
        assert_eq!(1, pending.matches("Which target?").count(), "{pending}");
        assert!(
            compact(&pending).contains(&compact("Please confirm the integration route.")),
            "{pending}"
        );
        assert!(
            !pending.contains("tool_call_id") && !pending.contains("Answered"),
            "{pending}"
        );
        assert!(transcript.contains_question("q-1"));
        transcript.apply(answer.clone(), None);
        let answered = render(&mut transcript);
        assert!(
            answered.contains("Answered question") && answered.contains("Use Rust tests."),
            "{answered}"
        );
        assert_eq!(1, answered.matches("Which target?").count(), "{answered}");
        let mut reopened = Transcript::default();
        reopened.replace_recent(HistoryPage {
            entries: entries
                .iter()
                .cloned()
                .chain(std::iter::once(answer.clone()))
                .collect(),
            rewind_groups: vec![],
            next_before: None,
        });
        assert_eq!(answered, render(&mut reopened));

        // Paging can begin at the tool result, without its request event.
        reopened.replace_recent(HistoryPage {
            entries: vec![entries[2].clone()],
            rewind_groups: vec![],
            next_before: Some(3),
        });
        let result_only = render(&mut reopened);
        assert!(
            result_only.contains("Which target?") && !result_only.contains("tool_call_id"),
            "{result_only}"
        );
        assert!(reopened.contains_question("q-1"));
    }
}

#[test]
fn paged_ask_user_result_recovers_long_question_from_structured_facts_without_tool_name() {
    let mut transcript = Transcript::default();
    let text = format!("{}\nFinal verification?", "x".repeat(13 * 1024));
    let request = json!({
        "id":"question:reviewer:5:ask","agent":"reviewer","turn":5,
        "tool_call_id":"ask","text":text,"options":["Yes"],"required":false
    });
    // The compact receipt does not repeat the question. Recover it from the
    // structured result even when the call and request are on an older page.
    let receipt = json!({"id":request["id"],"status":"pending","required":false});
    let entry: HistoryEntry = serde_json::from_value(json!({
        "id":8,"agent":"reviewer","turn":5,"type":"tool_result",
        "tool_call_id":"ask","status":"ok","summary":"question submitted",
        "structured":request,"model_content":receipt.to_string()
    }))
    .unwrap();
    transcript.replace_recent(HistoryPage {
        entries: vec![entry],
        rewind_groups: vec![],
        next_before: Some(8),
    });
    assert!(transcript.contains_question("question:reviewer:5:ask"));
    assert_eq!(transcript.tools()[0].name, "ask_user");
    for width in [24, 80] {
        let rendered = transcript
            .project(width, 768)
            .lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("Final verification?"),
            "last question line lost at width {width}"
        );
        assert!(
            !rendered.contains("tool_call_id"),
            "raw result leaked into question preview"
        );
    }
}

#[test]
fn roles_and_file_details_are_readable_without_styles_at_narrow_widths() {
    let mut transcript = Transcript::default();
    let mut question = response(1, "看一下 e\u{301} 👩‍💻".into());
    question.kind = HistoryKind::User;
    question.source = Some(kuku_client::InputSource::User);
    transcript.apply(question, None);
    transcript.apply(response(2, "我来检查".into()), None);
    transcript.apply(
        serde_json::from_value(json!({
            "id": 3, "agent": "main", "turn": 1, "type": "tool_call",
            "tool": "read_file", "tool_call_id": "read", "args": {"path": "中文.txt"}
        }))
        .unwrap(),
        None,
    );
    transcript.apply(
        serde_json::from_value(json!({
            "id": 4, "agent": "main", "turn": 1, "type": "tool_result",
            "tool_call_id": "read", "status": "error", "summary": "Unable to read",
            "model_content": "文件丢失"
        }))
        .unwrap(),
        None,
    );

    for width in [17, 72] {
        let view = transcript.project(width, 32);
        let plain: Vec<_> = view.lines.iter().map(ToString::to_string).collect();
        let gap = 1;
        assert!(plain[0].starts_with('▎'));
        assert_eq!("看一下 e\u{301} 👩‍💻", card_text(&plain[0]));
        assert_eq!(if width < 18 { 1 } else { 2 }, view.row_insets[0].left);
        assert!(
            view.lines[0]
                .spans
                .iter()
                .all(|span| span.style.bg == Some(crate::theme::SURFACE))
        );
        assert!(plain[gap].is_empty());
        assert!(view.lines[gap].style.bg.is_none());
        assert!(plain[gap + 1].starts_with('✦'));
        assert_eq!(card_text(&plain[gap + 1]), "我来检查");
        assert!(
            plain
                .iter()
                .any(|row| card_text(row).starts_with("Read file"))
        );
        assert!(plain.iter().any(|row| row.contains("error")));
        assert!(plain.iter().any(|row| card_text(row) == "中文.txt"));
        assert!(plain.iter().any(|row| card_text(row) == "文件丢失"));
        assert!(view.lines.iter().all(|line| line.width() <= width));
    }

    assert!(
        transcript.project(14, 40).lines[0]
            .to_string()
            .starts_with('▎')
    );

    let compact: Vec<_> = transcript
        .project(8, 40)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(compact[0].starts_with("Turn 1"));
    assert_eq!("You", compact[1].trim());
    assert!(compact.iter().any(|row| row.trim() == "AI"));
    assert!(compact.iter().any(|row| card_text(row) == "文件丢失"));
}

#[test]
fn toggling_tool_previews_preserves_the_reading_anchor_through_settlement() {
    let mut transcript = Transcript::default();
    transcript.apply(response(1, "Earlier reply".into()), None);
    transcript.apply(
        serde_json::from_value(json!({
            "id": 2, "agent": "main", "turn": 1, "type": "tool_call",
            "tool": "run_command", "tool_call_id": "cmd", "args": {"program":"check-workspace","title":"Check workspace"}
        }))
        .unwrap(),
        None,
    );
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.contains("requested"))
    );
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.contains("Check workspace"))
    );

    transcript.live(
        9,
        Some(1),
        Some(1),
        &json!({
            "type": "tool_start", "id": "cmd", "tool": "run_command", "summary": "Checking"
        }),
    );
    transcript.scroll(-50, 60, 5);
    let anchor = transcript.reading.as_ref().unwrap().anchor.clone();
    assert!(transcript.toggle_details());
    assert!(!transcript.toggle_details());
    transcript.live(
        9,
        Some(1),
        Some(1),
        &json!({
            "type": "tool_output", "id": "cmd", "event": {"stdout": "working output"}
        }),
    );
    let collapsed = rows(&mut transcript).join("\n");
    assert!(collapsed.contains("running"));
    assert!(!collapsed.contains("working output"));
    assert!(transcript.toggle_details());
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.contains("working output"))
    );

    transcript.live(
        9,
        Some(1),
        Some(1),
        &json!({
            "type": "tool_end", "id": "cmd", "status": "error", "summary": "Live failure",
            "model_content": "live diagnostic"
        }),
    );
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.contains("live diagnostic"))
    );
    transcript.apply(serde_json::from_value(json!({
        "id": 3, "agent": "main", "turn": 1, "type": "tool_result",
        "tool_call_id": "cmd", "status": "ok", "summary": "Command completed",
        "model_content": "durable diagnostic", "structured": {"exit_code": 7, "output_id": "out"}
    })).unwrap(), Some(9));
    transcript.live(
        9,
        Some(1),
        Some(1),
        &json!({
            "type": "tool_output", "id": "cmd", "event": {"stderr": "late duplicate"}
        }),
    );
    let settled = transcript.project(60, 20);
    let plain: Vec<_> = settled.lines.iter().map(ToString::to_string).collect();
    assert_eq!(&anchor, &transcript.reading.as_ref().unwrap().anchor);
    assert!(plain[0].starts_with("Turn 1  ─"));
    assert_eq!("✦ Earlier reply", plain[1]);
    assert_eq!(
        1,
        plain
            .iter()
            .filter(|row| card_text(row).starts_with("Check workspace"))
            .count()
    );
    assert!(plain.iter().any(|row| row.contains("failed · exit 7")));
    assert!(
        plain
            .iter()
            .any(|row| card_text(row) == "durable diagnostic")
    );
    assert!(!plain.iter().any(|row| card_text(row) == "View output"));
    assert!(
        !plain
            .iter()
            .any(|row| row.contains("live diagnostic") || row.contains("late duplicate"))
    );
    let tools = transcript.tools();
    assert_eq!(Some("out"), tools[0].output_id.as_deref());
    assert_eq!("check-workspace", tools[0].invocation);
    let heading = plain
        .iter()
        .position(|row| card_text(row).starts_with("Check workspace"))
        .unwrap();
    let detail = transcript.detail_at(heading).unwrap().clone();
    assert!(transcript.toggle_detail(&detail));
    let inspected = transcript.project(60, 30);
    assert!(
        inspected
            .lines
            .iter()
            .any(|row| card_text(&row.to_string()) == "View output")
    );
    assert_eq!(&anchor, &transcript.reading.as_ref().unwrap().anchor);
}

#[test]
fn history_page_join_only_marks_genuine_turn_boundaries_and_preserves_the_anchor() {
    let mut transcript = Transcript::default();
    let mut first = response(15, "First visible model step".into());
    first.turn = Some(6);
    let mut same_turn = response(19, "Another model step".into());
    same_turn.turn = Some(6);
    let mut later = response(24, "Different turn".into());
    later.turn = Some(23);
    later.details.insert("turn_number".into(), json!(2));
    transcript.replace_recent(HistoryPage {
        entries: vec![first, same_turn, later],
        rewind_groups: Vec::new(),
        next_before: Some(15),
    });
    let request = transcript.scroll(-100, 44, 10).expect("older history");
    let anchored = rows(&mut transcript);
    assert_eq!("First visible model step", anchored[0]);
    assert_eq!(
        1,
        anchored
            .iter()
            .filter(|row| row.starts_with("Turn 2  ─"))
            .count()
    );
    assert!(
        !anchored
            .iter()
            .any(|row| matches!(row.as_str(), "Turn 6" | "Turn 23"))
    );

    let mut first_message = response(8, "Inspect the file".into());
    first_message.kind = HistoryKind::User;
    first_message.source = Some(kuku_client::InputSource::User);
    first_message.turn = Some(6);
    let mut older_step = response(12, "Earlier model step".into());
    older_step.turn = Some(6);
    transcript.apply_page(
        request,
        HistoryPage {
            entries: vec![first_message, older_step],
            rewind_groups: Vec::new(),
            next_before: None,
        },
    );
    assert_eq!(anchored, rows(&mut transcript));

    transcript.scroll(-100, 72, 24);
    let all: Vec<_> = transcript
        .project(72, 24)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        vec!["2"],
        all.iter()
            .filter_map(|row| row
                .strip_prefix("Turn ")?
                .split_once("  ─")
                .map(|(number, _)| number))
            .collect::<Vec<_>>()
    );
    assert_eq!("▎ Inspect the file", all[0]);
}

#[test]
fn live_and_committed_turns_use_display_numbers_and_unknown_remains_generic() {
    let mut transcript = Transcript::default();
    let mut first = response(8, "First reply".into());
    first.turn = Some(6);
    transcript.apply(first, None);
    transcript.live(
        22,
        Some(23),
        Some(2),
        &json!({"type":"text","content":"Second reply"}),
    );
    let live = rows(&mut transcript);
    assert_eq!(
        1,
        live.iter()
            .filter(|row| row.starts_with("Turn 1  ─"))
            .count()
    );
    assert_eq!(
        1,
        live.iter()
            .filter(|row| row.starts_with("Turn 2  ─"))
            .count()
    );
    let turn_two = live
        .iter()
        .position(|row| row.starts_with("Turn 2  ─"))
        .expect("second turn heading");
    assert!(turn_two > 0 && live[turn_two - 1].is_empty());

    let mut settled = response(29, "Second reply".into());
    settled.turn = Some(23);
    settled.details.insert("turn_number".into(), json!(2));
    transcript.apply(settled, Some(22));
    let completed = rows(&mut transcript);
    assert_eq!(live, completed);

    let mut unknown = response(30, "Unnumbered reply".into());
    unknown.turn = Some(26);
    unknown.details.clear();
    transcript.replace_recent(HistoryPage {
        entries: vec![unknown],
        rewind_groups: Vec::new(),
        next_before: None,
    });
    assert!(rows(&mut transcript)[0].starts_with("Turn  ─"));
}

#[test]
fn a_thinking_only_commit_retires_the_preview_without_emitting_an_empty_assistant() {
    let mut transcript = Transcript::default();
    transcript.apply(response(1, "Previous reply".into()), None);
    transcript.live(
        7,
        Some(1),
        Some(1),
        &json!({"type":"text","content":"  \n "}),
    );
    let replies = |transcript: &mut Transcript| {
        transcript
            .project(44, 16)
            .lines
            .iter()
            .filter(|line| line.to_string().starts_with('✦'))
            .count()
    };
    assert_eq!(replies(&mut transcript), 1);
    transcript.live(
        7,
        Some(1),
        Some(1),
        &json!({"type":"text","content":"temporary answer"}),
    );
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.contains("temporary answer"))
    );
    transcript.apply(serde_json::from_value(json!({
        "id": 2, "agent": "main", "turn": 1, "type": "assistant", "text": "", "thinking": "Consult the tool"
    })).unwrap(), Some(7));
    let view = rows(&mut transcript);
    assert_eq!(replies(&mut transcript), 1);
    assert!(!view.iter().any(|row| row.contains("temporary answer")));
}

#[test]
fn assistant_markdown_keeps_the_model_sections_as_prose_and_raw_copy() {
    let mut transcript = Transcript::default();
    let reply = "## Checks\n\n**Tests failed.**\n\n| Check | Result |\n|---|---|\n| Build | 失败 |\n\n## Suggestions\n\n1. Inspect the log.\n\n_Should I proceed?_";
    transcript.apply(response(1, reply.into()), None);
    let rendered = transcript
        .project(72, 24)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let rendered_lines: Vec<_> = rendered.lines().map(card_text).collect();
    assert!(rendered_lines.windows(2).any(|pair| pair == ["Checks", ""]));
    assert!(rendered_lines.contains(&"Tests failed."));
    let narrow = transcript.project(24, 24);
    assert!(narrow.lines.iter().all(|line| line.width() <= 24));
    assert!(
        narrow
            .lines
            .iter()
            .any(|line| line.to_string().contains("失败"))
    );
    assert!(
        rendered_lines
            .windows(2)
            .any(|pair| pair == ["Suggestions", ""])
    );
    assert!(rendered_lines.contains(&"1. Inspect the log."));
    assert!(rendered_lines.contains(&"Should I proceed?"));
    assert!(!rendered.contains("Permission") && !rendered.contains("Tab Reply"));
}

#[test]
fn source_keeps_nested_fences_and_both_renderings_are_cached_until_the_reply_changes() {
    let mut transcript = Transcript::default();
    let chunk = "````markdown\n# Document\n\n```text\nsafe\u{001b}[31m\n```\n";
    transcript.live(7, Some(1), Some(1), &json!({"type":"text","content":chunk}));
    let preview = rows(&mut transcript);
    let cached_preview = transcript.recent.records[0]
        .rendered
        .streaming
        .as_ref()
        .unwrap()
        .rows()
        .as_ptr();

    assert!(transcript.toggle_source());
    let raw = rows(&mut transcript).join("\n");
    let raw_lines = raw.lines().map(card_text).collect::<Vec<_>>().join("\n");
    assert!(raw_lines.contains("````markdown\n# Document\n\n```text\nsafe␛[31m\n```"));
    assert!(!raw.contains('\u{001b}'));
    let cache = &transcript.recent.records[0].rendered;
    let cached_source = cache.source.as_ref().unwrap().1.as_ptr();
    assert_eq!(
        cached_preview,
        cache.streaming.as_ref().unwrap().rows().as_ptr()
    );

    assert!(!transcript.toggle_source());
    assert_eq!(preview, rows(&mut transcript));
    let cache = &transcript.recent.records[0].rendered;
    assert_eq!(
        cached_preview,
        cache.streaming.as_ref().unwrap().rows().as_ptr()
    );
    assert_eq!(cached_source, cache.source.as_ref().unwrap().1.as_ptr());

    assert!(transcript.toggle_source());
    transcript.live(
        7,
        Some(1),
        Some(1),
        &json!({"type":"text","content":"````\n"}),
    );
    let cache = &transcript.recent.records[0].rendered;
    assert!(cache.source.is_none());
    assert_eq!(
        cached_preview,
        cache.streaming.as_ref().unwrap().rows().as_ptr()
    );
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.trim_start() == "````")
    );

    let committed = format!("{chunk}````\n");
    transcript.apply(response(9, committed.clone()), Some(7));
    assert!(
        rows(&mut transcript)
            .iter()
            .any(|row| row.trim_start() == "````")
    );
}

#[test]
fn toggling_markdown_source_keeps_the_reading_anchor_and_round_trips_the_view() {
    let mut transcript = Transcript::default();
    transcript.apply(response(1, "Earlier answer".into()), None);
    let body = (0..30)
        .map(|index| format!("## Section {index}\n\n- Item {index}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    transcript.apply(response(2, body), None);
    transcript.apply(response(3, "Latest answer".into()), None);
    transcript.scroll(-20, 44, 10);
    let anchor = transcript.reading.as_ref().unwrap().anchor.clone();
    assert_eq!(Key::Event(2), anchor.key);
    let preview = rows(&mut transcript);

    assert!(transcript.toggle_source());
    let source = transcript.project(44, 10);
    assert!(!source.following);
    assert!(
        source
            .lines
            .iter()
            .any(|row| card_text(&row.to_string()).starts_with("## Section"))
    );
    assert_eq!(&anchor, &transcript.reading.as_ref().unwrap().anchor);

    assert!(!transcript.toggle_source());
    assert_eq!(preview, rows(&mut transcript));
}

#[test]
fn streaming_tables_code_and_unicode_use_the_committed_markdown_layout() {
    let mut transcript = Transcript::default();
    let chunks = [
        "## 检查\n\n| 文件 |",
        " 状态 |\n|---|---|\n| 中文 | 完成 |\n\n```rust\n",
        "let text = \"中 e\u{301} 👩‍💻\";\n",
        "```\n",
    ];
    let width = 25;
    for chunk in chunks {
        transcript.live(
            4,
            Some(1),
            Some(1),
            &json!({"type": "text", "content": chunk}),
        );
        let view = transcript.project(width, 30);
        assert!(view.lines.iter().all(|line| line.width() <= width));
    }
    let live: Vec<_> = transcript
        .project(width, 30)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect();
    assert!(live.iter().any(|row| row.contains("完成")));
    assert!(
        live.iter()
            .map(|row| row.trim_start())
            .any(|row| row.contains("e\u{301}"))
    );
    assert!(live.iter().any(|row| row.contains("👩‍💻")));
    assert!(
        live.last().is_some_and(String::is_empty)
            && live.iter().filter(|line| line.starts_with("✦ ")).count() == 1,
        "{live:?}"
    );
    let source = chunks.concat();
    transcript.apply(response(8, source.clone()), Some(4));
    let committed: Vec<_> = transcript
        .project(width, 30)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(live, committed);
}

#[test]
fn message_entries_exclude_records_evicted_from_the_active_window() {
    let mut transcript = Transcript::default();
    transcript.apply(response(9, "Retained source".into()), None);
    for offset in 0..super::MAX_RECORDS as u64 {
        let mut entry = response(10 + offset, "Tool result".into());
        entry.kind = HistoryKind::ToolResult;
        transcript.apply(entry, None);
    }
    assert!(
        transcript
            .message_entries("main")
            .all(|entry| entry.id != MessageId::Event(9))
    );
}

#[test]
fn a_completed_compaction_without_token_estimates_stops_the_clock() {
    let mut transcript = Transcript::default();
    for event in [
        json!({"id":688, "agent":"main", "turn":6, "type":"compaction",
               "request_id":"compact-1", "status":"running", "ts":"2026-11-22T15:44:23Z"}),
        json!({"id":702, "agent":"main", "turn":6, "type":"compaction",
               "request_id":"compact-1", "status":"completed", "elapsed_ms":26643,
               "checkpointed_messages":28, "text":"Keep editing the documentation."}),
    ] {
        transcript.apply(serde_json::from_value(event).unwrap(), None);
    }
    let closed = rows(&mut transcript).join("\n");
    assert!(closed.contains("Context compacted · 26.6s"));
    assert!(!closed.contains("elapsed") && !closed.contains("tokens"));
    assert!(closed.contains("28 messages summarized"));
    let (detail, _, _) = transcript
        .visible_detail_choices()
        .into_iter()
        .next()
        .unwrap();
    assert!(transcript.toggle_detail(&detail));
    let open = rows(&mut transcript).join("\n");
    assert!(open.contains("28 messages summarized"));
    assert!(open.contains("Keep editing the documentation."));
}

#[test]
fn question_reply_and_an_identical_user_message_survive_reopen() {
    let entries = [
        json!({"id":1,"agent":"main","turn":3,"turn_number":1,"type":"question","request":{"id":"q-a","tool_call_id":"ask"},"text":"Use which build?"}),
        json!({"id":2,"agent":"main","turn":3,"turn_number":1,"type":"question_reply","request_id":"q-a","text":"beta"}),
        json!({"id":3,"agent":"main","turn":7,"turn_number":2,"type":"user","source":{"kind":"user"},"text":"beta"}),
    ].into_iter().map(|entry| serde_json::from_value(entry).unwrap()).collect();
    let mut transcript = Transcript::default();
    transcript.replace_recent(HistoryPage {
        entries,
        rewind_groups: vec![],
        next_before: None,
    });
    let view = transcript
        .project(80, 50)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        view.contains("Answered question") && view.contains("Answered · Turn 1"),
        "{view}"
    );
    assert_eq!(view.matches("beta").count(), 2, "{view}");
}

#[test]
fn old_question_reply_explains_its_origin_across_turns_without_copying_adjacent_questions() {
    let entries = [
        json!({"id":1,"agent":"reviewer","turn":3,"turn_number":1,"type":"question","request":{"id":"q1","tool_call_id":"ask"},"text":"Future language?"}),
        json!({"id":2,"agent":"reviewer","turn":8,"turn_number":2,"type":"question","request":{"id":"q2","tool_call_id":"ask-next"},"text":"Format?"}),
        json!({"id":3,"agent":"reviewer","turn":8,"turn_number":2,"type":"question_reply","request_id":"q2","text":"CSV","question_text":"Format?"}),
        json!({"id":4,"agent":"reviewer","turn":3,"turn_number":1,"type":"question_reply","request_id":"q1","text":"English","question_text":"Future language?"}),
    ].into_iter().map(|entry| serde_json::from_value(entry).unwrap()).collect();
    let mut transcript = Transcript::default();
    transcript.replace_recent(HistoryPage {
        entries,
        rewind_groups: vec![],
        next_before: None,
    });
    let view = transcript
        .project(80, 50)
        .lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(view.matches("Format?").count(), 1, "{view}");
    let late = view.split_once("Answered · Turn 1 · reviewer").unwrap().1;
    assert!(
        late.contains("Future language?") && late.contains("English"),
        "{view}"
    );
}

#[test]
fn memory_permission_denial_and_tool_errors_remain_visible() {
    for (status, reason) in [
        ("blocked", "permission denied"),
        ("error", "source changed"),
    ] {
        let mut transcript = Transcript::default();
        for entry in [
            json!({"id":1, "agent":"main", "turn":1, "type":"tool_call",
                   "tool_call_id":"edit", "tool":"update_memory", "args":{"text":"Include p50"}}),
            json!({"id":2, "agent":"main", "turn":1, "type":"tool_result",
                   "tool_call_id":"edit", "status":status, "summary":reason}),
        ] {
            transcript.apply(serde_json::from_value(entry).unwrap(), None);
        }
        let view = rows(&mut transcript).join("\n");
        assert!(
            view.contains("Update memory") && view.contains(reason) && view.contains(status),
            "{view}"
        );
    }
}
