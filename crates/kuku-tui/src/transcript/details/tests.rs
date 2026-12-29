use kuku_client::{HistoryEntry, HistoryPage};
use serde_json::{Value, json};

use super::super::{AnchorLine, HistoryRequest, Transcript, TranscriptView};
use super::{DetailKey, DetailKind};
use crate::transcript::tests::card_text;

#[derive(Default)]
struct Journal(Vec<HistoryEntry>);

impl Journal {
    fn push(&mut self, turn: u64, agent: &str, mut event: Value) {
        event["id"] = json!(self.0.len() as u64 + 1);
        event["turn"] = json!(turn);
        event["agent"] = json!(agent);
        self.0.push(serde_json::from_value(event).unwrap());
    }

    fn tool(&mut self, name: &str, args: Value, mut result: Value) {
        let id = format!("call-{}", self.0.len());
        self.push(
            7,
            "main",
            json!({"type":"tool_call", "tool":name, "tool_call_id":id, "args":args}),
        );
        result["type"] = json!("tool_result");
        result["tool_call_id"] = json!(id);
        self.push(7, "main", result);
    }

    fn read(&mut self, turn: u64, agent: &str, path: &str) {
        let id = format!("read-{}", self.0.len());
        self.push(turn, agent, json!({"type":"tool_call","tool":"read_file","tool_call_id":id,"args":{"path":path,"offset":2}}));
        self.push(turn, agent, json!({"type":"tool_result","tool_call_id":id,"status":"ok","summary":format!("read {path}"),"model_content":format!("2\tcontents for {path}"),"structured":{"kind":"file_content","path":path,"start_line":2,"line_count":1,"total_lines":3}}));
    }

    fn load(self) -> Transcript {
        let mut transcript = Transcript::default();
        transcript.replace_recent(HistoryPage {
            entries: self.0,
            rewind_groups: Vec::new(),
            next_before: None,
        });
        transcript
    }
}

fn text(view: &TranscriptView) -> String {
    view.lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn line(view: &TranscriptView, part: &str) -> usize {
    view.lines
        .iter()
        .position(|line| line.to_string().contains(part))
        .unwrap_or_else(|| panic!("missing {part:?}\n{}", text(view)))
}

fn collapse_auto_group(transcript: &mut Transcript) {
    transcript.project(120, 768);
    let key = transcript
        .detail_items
        .visible
        .iter()
        .find(|item| item.key.kind == DetailKind::Group && item.open)
        .expect("latest activity group is open by default")
        .key
        .clone();
    assert!(transcript.toggle_detail(&key));
}

fn agent_page(entries: Value) -> Value {
    json!({"agents":entries, "has_more":false, "next_after":null})
}

fn delegation_journal() -> Journal {
    let mut journal = Journal::default();
    journal.tool(
        "delegate",
        json!({"name":"writer","task":"Draft the report","instructions":"Check the data"}),
        json!({"status":"ok","structured":{"agent":"writer","request":"report-1","result_delivery":"automatic","event_id":2}}),
    );
    journal.tool(
        "list_agents",
        json!({}),
        json!({"status":"ok","summary":"session operation committed","structured":agent_page(json!([{"address":"writer","status":"running"}]))}),
    );
    journal
}

fn delegation_transcript() -> Transcript {
    let mut transcript = delegation_journal().load();
    collapse_auto_group(&mut transcript);
    transcript
}

fn delegation_action(transcript: &Transcript, tool_name: &str) -> DetailKey {
    let entry = transcript
        .message_entries("main")
        .find(|entry| entry.label.contains(tool_name))
        .unwrap();
    transcript
        .message_info(&entry.id, "main")
        .unwrap()
        .expandable
        .unwrap()
}

#[test]
fn agent_inspection_pins_its_automatically_open_delegation_timeline() {
    let mut journal = delegation_journal();
    let mut transcript = Journal(journal.0.clone()).load();
    let initial = text(&transcript.project(82, 60));
    assert!(
        initial.contains("▾ Timeline") && !initial.contains("Requested instructions"),
        "{initial}"
    );
    let action = delegation_action(&transcript, "delegate");
    assert!(transcript.toggle_detail(&action));
    let boundary = journal.0.len();
    journal.push(
        7,
        "main",
        json!({"type":"assistant","text":"Check its inputs."}),
    );
    for path in ["first.txt", "second.txt", "third.txt"] {
        journal.read(7, "main", path);
    }
    for entry in journal.0[boundary..].iter().cloned() {
        transcript.apply(entry, None);
    }
    let view = text(&transcript.project(82, 60));
    assert!(
        view.contains("▾ Timeline")
            && view.contains("Requested instructions")
            && view.contains("Read first.txt"),
        "{view}"
    );
}

#[test]
fn mixed_twenty_four_tools_compact_by_operation_and_remain_individually_inspectable() {
    let mut journal = Journal::default();
    for index in 1..=12 {
        journal.read(7, "main", &format!("samples/read-{index:02}.txt"));
    }
    for pattern in ["*.rs", "*.md", "*.toml"] {
        journal.tool(
            "find_files",
            json!({"pattern":pattern}),
            json!({"status":"ok","summary":"found files"}),
        );
    }
    for command in ["check-one", "check-two", "check-three"] {
        journal.tool(
            "run_command",
            json!({"program":command,"args":[],"cwd":".","timeout":5}),
            json!({"status":"ok","summary":"exited","structured":{"exit_code":0}}),
        );
    }
    journal.tool("run_command", json!({"program":"check-failed","args":[],"cwd":".","timeout":5}), json!({"status":"ok","summary":"check failed","model_content":"actual diagnostic","structured":{"exit_code":23}}));
    journal.tool("run_command", json!({"program":"check-warning","args":[],"cwd":".","timeout":5}), json!({"status":"ok","summary":"captured stderr","model_content":"actual warning","structured":{"exit_code":0,"stderr_lines":1}}));
    journal.tool("read_file", json!({"path":"missing.txt"}), json!({"status":"error","summary":"File is missing","model_content":"No such file: missing.txt"}));
    journal.tool(
        "ask_user",
        json!({"question":"Continue?","options":["Yes","No"],"required":true}),
        json!({"status":"ok","summary":"question submitted"}),
    );
    journal.push(
        7,
        "main",
        json!({"type":"permission","text":"Confirm the next operation"}),
    );
    journal.push(7, "main", json!({"type":"tool_call","tool":"run_command","tool_call_id":"active","args":{"program":"check-now","args":[],"cwd":".","timeout":5}}));
    journal.push(7, "main", json!({"type":"tool_call","tool":"read_file","tool_call_id":"requested","args":{"path":"queued.txt"}}));
    let mut transcript = journal.load();
    transcript.live(
        4,
        Some(7),
        None,
        &json!({"type":"tool_start","tool":"run_command","id":"active"}),
    );
    assert_eq!(24, transcript.tools().len());

    let compact = transcript.project(90, 64);
    let rendered = text(&compact);
    assert!(rendered.contains("12 file reads") && !rendered.contains("3 file searches"));
    assert_eq!(2, rendered.matches("ok · exit 0").count());
    assert!(rendered.contains("failed · exit 23"));
    for term in [
        "actual diagnostic",
        "ok with warnings",
        "actual warning",
        "No such file",
        "Permission",
        "Confirm the next operation",
        "running",
        "result not loaded",
    ] {
        assert!(rendered.contains(term), "{term} missing\n{rendered}");
    }
    assert!(!rendered.contains("samples/read-12.txt"));
    assert!(
        transcript.recent.records[..12]
            .iter()
            .all(|record| record.rendered.preview.is_none() && record.rendered.source.is_none())
    );
    assert_eq!(Some("Ctrl+O show"), compact.tool_hint.as_deref());
    let group = transcript
        .detail_at(line(&compact, "12 file reads"))
        .unwrap()
        .clone();
    assert!(transcript.toggle_detail(&group));
    let expanded = transcript.project(90, 64);
    assert_eq!(3, text(&expanded).matches("ok · exit 0").count());
    assert!(text(&expanded).contains("3 file searches"));
    assert!(text(&expanded).contains("samples/read-12.txt"));
    assert!(!text(&expanded).contains("contents for samples/read-12.txt"));
    let (record, _, _) = transcript
        .visible_detail_choices()
        .into_iter()
        .find(|(_, _, summary)| summary.contains("samples/read-12.txt"))
        .unwrap();
    transcript.project(36, 2);
    assert!(transcript.toggle_detail(&record));
    let detail = text(&transcript.project(90, 90));
    assert!(
        detail.contains("Requested arguments") && detail.contains("\"offset\":2"),
        "{detail}"
    );
    assert!(detail.contains("contents for samples/read-12.txt"));
    assert!(transcript.toggle_detail(&group));
    let compact_again = text(&transcript.project(90, 64));
    assert_eq!(rendered, compact_again);
}

#[test]
fn first_tool_message_opens_its_details_instead_of_its_group_heading() {
    let mut journal = Journal::default();
    journal.read(7, "main", "first.txt");
    journal.read(7, "main", "second.txt");
    let mut transcript = journal.load();
    transcript.project(90, 40);

    let group = transcript
        .visible_detail_choices()
        .into_iter()
        .find(|(key, _, _)| key.kind == DetailKind::Group)
        .map(|(key, _, _)| key)
        .expect("group heading is visible");
    let first_tool = transcript
        .message_entries("main")
        .find(|entry| entry.detail.contains("first.txt"))
        .expect("first tool message is available");
    let action = transcript
        .message_info(&first_tool.id, "main")
        .unwrap()
        .expandable
        .expect("tool details are available");

    assert_eq!(group.record, action.record);
    assert_eq!(DetailKind::Tool, action.kind);
    assert!(transcript.toggle_detail(&action));
    let detail = text(&transcript.project(90, 40));
    assert!(detail.contains("Requested arguments"));
    assert!(detail.contains("\"offset\":2"));
    assert!(detail.contains("contents for first.txt"));
}

#[test]
fn expand_first_delegation_message_opens_agent_card_inside_collapsed_group() {
    let mut transcript = delegation_transcript();
    let collapsed = transcript.project(82, 44);
    let collapsed_text = text(&collapsed);
    let group = transcript
        .visible_detail_choices()
        .into_iter()
        .find(|(key, _, _)| key.kind == DetailKind::Group)
        .map(|(key, _, _)| key)
        .expect("delegation group is visible");
    let action = delegation_action(&transcript, "delegate");

    assert_eq!(group.record, action.record);
    assert_eq!(DetailKind::Agent, action.kind);
    assert!(!collapsed_text.contains("Requested instructions"));
    assert!(transcript.toggle_detail(&action));

    let expanded = text(&transcript.project(82, 44));
    assert!(
        expanded.contains("Requested instructions"),
        "Agent detail remains hidden in its collapsed delegation group:\n{expanded}"
    );
}

#[test]
fn ordinary_messages_stay_independent_of_an_adjacent_delegation_to_the_same_agent() {
    let mut journal = delegation_journal();
    journal.tool(
        "send_message",
        json!({"to":"writer","message":"Please cite the sources"}),
        json!({"status":"ok","structured":{"agent":"writer","command_id":"send","event_id":6}}),
    );
    let mut transcript = journal.load();
    let projected = text(&transcript.project(82, 44));
    assert!(projected.contains("Delegated · report-1"), "{projected}");
    assert!(
        projected.contains("Message delivered") && projected.contains("Please cite the sources")
    );
    let action = delegation_action(&transcript, "send_message");
    assert!(transcript.toggle_detail(&action));
    let expanded = text(&transcript.project(82, 44));
    assert!(expanded.contains("Sent message") && !expanded.contains("Requested task"));
}

#[test]
fn collapsed_delegation_expand_reopens_group_without_closing_agent_inspection() {
    let mut transcript = delegation_transcript();
    transcript.project(82, 44);
    let group = transcript
        .visible_detail_choices()
        .into_iter()
        .find(|(key, _, _)| key.kind == DetailKind::Group)
        .map(|(key, _, _)| key)
        .expect("delegation group is visible");
    let action = delegation_action(&transcript, "delegate");

    assert!(transcript.toggle_detail(&group));
    assert!(!text(&transcript.project(82, 44)).contains("Requested instructions"));
    assert!(transcript.toggle_detail(&action));
    assert!(text(&transcript.project(82, 44)).contains("Requested instructions"));

    assert!(transcript.toggle_detail(&group));
    let collapsed = text(&transcript.project(82, 44));
    assert!(collapsed.contains("▸ Timeline"));
    assert!(!collapsed.contains("Requested instructions"));
    assert!(transcript.toggle_detail(&action));

    let reopened = text(&transcript.project(82, 44));
    assert!(reopened.contains("▾ Timeline"), "{reopened}");
    assert!(
        reopened.contains("Requested instructions"),
        "Opening the selected delegation detail must leave its inspection open:\n{reopened}"
    );
}

#[test]
fn an_agent_listing_keeps_its_row_and_surface_when_it_finishes() {
    let mut journal = Journal::default();
    journal.push(
        7,
        "main",
        json!({
            "type":"tool_call", "tool":"list_agents", "tool_call_id":"check",
            "args":{}
        }),
    );
    journal.push(
        7,
        "main",
        json!({
            "type":"tool_result", "tool_call_id":"check", "status":"ok",
            "summary":"session operation committed",
            "structured":agent_page(json!([{"address":"v4flash-tester","status":"idle"}]))
        }),
    );
    let result = journal.0.pop().unwrap();
    let mut transcript = journal.load();
    let waiting = transcript.project(90, 10);
    let row = line(&waiting, "Agent check · Listing agents");
    assert!(waiting.lines[row].style.bg.is_none());
    let check = transcript.detail_at(row).unwrap().clone();
    transcript.apply(result, None);
    let settled = transcript.project(90, 10);
    assert_eq!(line(&settled, "Agent check · v4flash-tester (Idle)"), row);
    assert!(settled.lines[row].style.bg.is_none());
    assert_eq!(transcript.detail_at(row), Some(&check));
    assert!(transcript.toggle_detail(&check));
    let detail = text(&transcript.project(90, 20));
    assert!(
        detail.contains("Tool ID · list_agents") && !detail.contains("Requested arguments"),
        "{detail}"
    );
}

#[test]
fn summaries_do_not_merge_across_prose_turns_addresses_or_missing_metadata() {
    let mut journal = Journal::default();
    journal.read(7, "main", "same.txt");
    journal.read(7, "main", "same.txt");
    journal.push(
        7,
        "main",
        json!({"type":"assistant","text":"I will check a different file."}),
    );
    journal.read(7, "main", "a.txt");
    journal.read(7, "reviewer", "b.txt");
    journal.read(9, "reviewer", "c.txt");
    journal.read(0, "main", "d.txt");
    journal.read(0, "main", "e.txt");
    let mut transcript = journal.load();
    let view = text(&transcript.project(90, 50));
    assert_eq!(1, view.matches("Read file ×2").count());
    assert!(!view.contains("Read 2 files"));
    for path in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"] {
        assert!(view.contains(path), "{path} missing\n{view}");
    }
}

#[test]
fn delegation_groups_only_its_own_checks_and_keeps_the_result_separate_from_history() {
    let mut journal = Journal::default();
    let thought =
        json!({"type":"assistant","reasoning_preview":"Planning the next step","text":""});
    let snapshot =
        json!([{"address":"main","status":"running"},{"address":"writer","status":"running"}]);
    let check = |entries: Value| {
        let page = agent_page(entries);
        json!({"status":"ok","summary":"session operation committed","structured":page,"model_content":page.to_string()})
    };
    journal.push(7, "main", thought.clone());
    journal.tool(
        "delegate",
        json!({"to":"writer","task":"Draft the report"}),
        json!({"status":"ok","structured":{"agent":"writer","request":"report-1","result_delivery":"automatic","event_id":2}}),
    );
    for agents in [json!([{"address":"writer","status":"running"}]), snapshot] {
        journal.push(7, "main", thought.clone());
        journal.tool("list_agents", json!({}), check(agents));
    }
    journal.tool(
        "list_agents",
        json!({}),
        check(json!([{"address":"other","status":"idle"}])),
    );
    journal.tool(
        "list_agents",
        json!({}),
        check(json!([{"address":"writer","status":"waiting"}])),
    );
    journal.push(
        7,
        "main",
        json!({"type":"assistant","text":"Here is the report.","reasoning_preview":"Final check."}),
    );
    let mut transcript = journal.load();
    transcript.sync_agent_activity(
        1,
        [(
            "writer",
            crate::app::Activity::Finished,
            Some("# Report ready"),
        )],
    );
    let compact = transcript.project(82, 44);
    let summary = text(&compact);
    for label in [
        "Agent writer",
        "Delegated · report-1",
        "Timeline · 3 calls",
        "other (Idle)",
        "writer (Waiting)",
        "Assistant   View thinking",
        "Here is the report.",
    ] {
        assert!(summary.contains(label), "{label} missing in {summary}");
    }
    assert!(!summary.contains("writer (Running)") && !summary.contains("Planning the next step"));
    let footer = line(&compact, "Timeline");
    let key = transcript.detail_at(footer).unwrap().clone();
    assert!(transcript.detail_at(footer + 1).is_none());
    assert!(transcript.toggle_detail(&key));
    let expanded_view = transcript.project(82, 64);
    let opened = text(&expanded_view);
    assert_eq!(1, opened.matches("List Agents · 2 agents").count());
    let check_row = line(&expanded_view, "Agent check · writer (Running)");
    assert!(expanded_view.lines[check_row].style.bg.is_none());
    let check = transcript.detail_at(check_row).unwrap().clone();
    assert!(transcript.toggle_detail(&check));
    let inspected = text(&transcript.project(82, 64));
    assert!(
        inspected
            .lines()
            .map(str::trim_start)
            .collect::<String>()
            .contains(r#""writer","status":"running""#),
        "{inspected}"
    );
    assert!(opened.contains("▸ Delegated · report-1"));
    assert!(!opened.contains("Requested instructions") && !opened.contains("Draft the report"));
    assert!(!opened.contains("Report ready"));
    assert!(opened.contains("View thinking") && !opened.contains("Planning the next step"));
    assert!(transcript.toggle_detail(&key));
    assert_eq!(summary, text(&transcript.project(82, 44)));
}

#[test]
fn built_in_actions_use_human_labels_and_extensions_keep_their_names() {
    let mut journal = Journal::default();
    for name in [
        "search_text",
        "search_text",
        "write_file",
        "edit_file",
        "vendor_lookup",
    ] {
        journal.tool(name, json!({"path":"source.txt"}), json!({"status":"ok"}));
    }
    let mut transcript = journal.load();
    collapse_auto_group(&mut transcript);
    let collapsed = transcript.project(72, 32);
    assert!(text(&collapsed).contains("1 more call"));
    let activity = transcript
        .detail_at(line(&collapsed, "2 text searches"))
        .unwrap()
        .clone();
    assert!(transcript.toggle_detail(&activity));
    let view = text(&transcript.project(72, 32));
    for label in [
        "2 text searches",
        "Write    source.txt",
        "Edit     source.txt",
        "vendor_lookup",
    ] {
        assert!(view.contains(label), "{label} missing\n{view}");
    }
}

#[test]
fn missing_read_has_one_default_diagnostic_and_keeps_originals_in_its_details() {
    let mut journal = Journal::default();
    let path = "samples/missing.txt";
    let summary = format!("failed: path not found: {path}");
    let diagnostic = format!("path does not exist: {path}");
    journal.tool(
        "read_file",
        json!({"path":path}),
        json!({"status":"error","summary":summary,"model_content":diagnostic}),
    );
    let mut transcript = journal.load();
    let view = transcript.project(80, 20);
    let compact = text(&view);
    assert!(compact.contains("Read file · error") && compact.contains(&diagnostic));
    assert_eq!(1, compact.matches(path).count());
    assert!(!compact.contains(&summary));

    let key = transcript
        .detail_at(line(&view, "Read file · error"))
        .unwrap()
        .clone();
    assert!(transcript.toggle_detail(&key));
    let inspected = text(&transcript.project(80, 20));
    assert!(inspected.contains("Requested arguments · read_file"));
    assert!(inspected.contains(&summary) && inspected.contains(&diagnostic));
    let raw = &transcript.tools()[0];
    assert_eq!(diagnostic, raw.details);
    assert_eq!(summary, raw.summary);
}

#[test]
fn agent_listings_show_recorded_status_and_preserve_the_original_result() {
    let mut journal = Journal::default();
    let sample = agent_page(json!([
        {"address":"main","status":"running"},
        {"address":"reviewer","status":"idle"},
    ]));
    let source = sample.to_string();
    for _ in 0..3 {
        journal.tool("list_agents", json!({}), json!({"status":"ok", "summary":"session operation committed", "structured":sample, "model_content":source}));
    }
    let waiting = agent_page(json!([
        {"address":"main","status":"running"},
        {"address":"reviewer","status":"waiting","needs_approval":true,"pending_inputs":1},
        {"address":"audit","status":"idle","last_error":"Stopped with an error"},
        {"address":"another","status":"idle"},
    ]));
    journal.tool("list_agents", json!({}), json!({"status":"ok", "summary":"session operation committed", "structured":waiting, "model_content":waiting.to_string()}));
    let mut split_page = Transcript::default();
    split_page.apply(journal.0[1].clone(), None);
    let without_call = text(&split_page.project(90, 10));
    assert!(without_call.contains("2 agents"));
    assert!(!without_call.contains("next_after"));

    let mut transcript = journal.load();
    let view = transcript.project(108, 28);
    let compact = text(&view);
    for term in [
        "List Agents ×3",
        "2 agents",
        "reviewer (Idle)",
        "4 agents · 2 need attention",
        "reviewer (Waiting for approval, 1 queued)",
        "audit (Last run failed)",
        "+1 more",
    ] {
        assert!(compact.contains(term), "missing {term}\n{compact}");
    }
    assert!(!compact.contains("next_after") && !compact.contains("preset"));
    let row = line(&view, "List Agents ×3");
    assert!(card_text(&view.lines[row].to_string()).starts_with("List Agents ×3"));
    let group = transcript.detail_at(row).unwrap().clone();
    assert!(transcript.toggle_detail(&group));
    let expanded = transcript.project(108, 28);
    let member = transcript
        .detail_at(line(&expanded, "List Agents · 2 agents"))
        .unwrap()
        .clone();
    assert!(transcript.toggle_detail(&member));
    let detail = text(&transcript.project(108, 28));
    assert!(detail.contains("Raw result") && detail.contains("next_after"));
    assert_eq!(source, transcript.tools()[1].details);
}

#[test]
fn agent_listing_distinguishes_pending_questions_from_suspended_work() {
    let mut journal = Journal::default();
    let page = agent_page(json!([
        {"address":"main","status":"running"},
        {"address":"worker","status":"running","needs_reply":true},
        {"address":"reviewer","status":"waiting","needs_reply":true},
        {"address":"writer","status":"waiting","needs_approval":true,"needs_reply":true}
    ]));
    journal.tool(
        "list_agents",
        json!({}),
        json!({"status":"ok","summary":"session operation committed","structured":page}),
    );
    let view = text(&journal.load().project(160, 12));
    for term in [
        "4 agents · 3 need attention",
        "worker (Running, Question pending)",
        "reviewer (Waiting for reply)",
        "writer (Waiting for approval)",
    ] {
        assert!(view.contains(term), "missing {term}\n{view}");
    }
}

#[test]
fn an_open_listing_group_reads_each_agent_check_once() {
    let mut journal = Journal::default();
    for name in ["tester-a", "tester-b"] {
        journal.tool(
            "list_agents",
            json!({}),
            json!({
                "status":"ok",
                "summary":"session operation committed",
                "structured":agent_page(json!([{"address":name,"status":"idle"}]))
            }),
        );
    }
    let mut transcript = journal.load();
    collapse_auto_group(&mut transcript);
    let view = transcript.project(95, 24);
    let key = transcript
        .detail_at(line(&view, "List Agents ×2"))
        .unwrap()
        .clone();
    let last_result = "tester-b (Idle)";
    assert_eq!(1, text(&view).matches(last_result).count());
    assert!(text(&view).contains("Agent · tester-b (Idle)"));
    assert!(transcript.toggle_detail(&key));
    let opened = text(&transcript.project(95, 24));
    assert_eq!(1, opened.matches(last_result).count());
    assert!(opened.contains("Agent check · tester-a (Idle)"));
    assert!(opened.contains("Agent check · tester-b (Idle)"));
    assert!(!opened.contains("Agent · tester-b"));
}

#[test]
fn mixed_inspection_results_keep_the_same_heading_when_opened() {
    let mut journal = Journal::default();
    journal.tool(
        "list_agents",
        json!({}),
        json!({"status":"ok","summary":"session operation committed","structured":agent_page(json!([{"address":"main","status":"running"}]))}),
    );
    journal.tool(
        "find_files",
        json!({"path":"."}),
        json!({"status":"ok","summary":"found 0 entries under ."}),
    );
    let mut transcript = journal.load();
    collapse_auto_group(&mut transcript);
    for width in [60, 120] {
        let collapsed = transcript.project(width, 30);
        let heading = line(&collapsed, "Read-only activity");
        let group = transcript.detail_at(heading).unwrap().clone();
        let search = line(&collapsed, "Find files · found 0 entries under .");
        assert_eq!(search + 1, line(&collapsed, "Agent · main (Running)"));
        assert!(!text(&collapsed).contains("Agent listing"));
        assert!(transcript.toggle_detail(&group));
        let open = transcript.project(width, 30);
        let opened_heading = line(&open, "Read-only activity");
        let agent = line(&open, "Agent check · main (Running)");
        let files = line(&open, "Find files");
        assert_eq!(agent + 1, files);
        assert!(
            open.lines[files]
                .to_string()
                .contains("found 0 entries under .")
        );
        assert_ne!(transcript.detail_at(agent), transcript.detail_at(files));
        assert!(!text(&open).contains("Agent · main"));
        assert_eq!(
            collapsed.lines[heading].to_string(),
            open.lines[opened_heading].to_string(),
        );
        assert_eq!(1, text(&collapsed).matches("Read-only activity").count());
        assert_eq!(1, text(&open).matches("Read-only activity").count());
        assert!(transcript.toggle_detail(&group));
        assert_eq!(text(&collapsed), text(&transcript.project(width, 30)));
    }
}

#[test]
fn query_counts_preserve_observed_types_even_when_a_row_was_clipped() {
    let mut journal = Journal::default();
    let source = "[\n{\"kind\":\"message.user\",\"text\":\"Fixture input\"},\n{\"kind\":\"model.error\",\"text\":\"model failed\"},\n{\"kind\":\"runtime.model_retry\"},\n{\"kind\":\"tool.call\",\"args\": ...(truncated)\n]";
    journal.tool(
        "query_session",
        json!({"conversation":"reviewer", "after":16}),
        json!({"status":"ok", "summary":"不依赖英文摘要", "structured":{"events":[{"kind":"message.user"},{"kind":"model.error"},{"kind":"runtime.model_retry"},{}]}, "model_content":source}),
    );
    journal.tool("query_session", json!({"conversation":"reviewer", "after":22}), json!({"status":"error", "summary":"query_session failed", "model_content":"Session read was denied"}));
    journal.tool(
        "query_session",
        json!({"conversation":"reviewer", "after":22}),
        json!({"status":"ok", "summary":"没有结果", "structured":{"events":[]}, "model_content":"[]"}),
    );
    let mut transcript = journal.load();
    let compact = transcript.project(86, 30);
    let rendered = text(&compact);
    for term in [
        "4 events matched",
        "Agent reviewer · After #16",
        "1 model error · 1 retry · 1 message",
        "Preview incomplete",
        "Query Session · error",
        "Session read was denied",
        "0 events matched",
    ] {
        assert!(rendered.contains(term), "missing {term}\n{rendered}");
    }
    assert!(!rendered.contains("Fixture input") && !rendered.contains("\"kind\""));
    let call = transcript
        .detail_at(line(&compact, "4 events matched"))
        .unwrap()
        .clone();
    assert!(transcript.toggle_detail(&call));
    let inspected = text(&transcript.project(86, 30));
    assert!(
        inspected.contains("Requested arguments · query_session")
            && inspected.contains("Fixture input")
    );
    assert_eq!(source, transcript.tools()[2].details);
}

#[test]
fn a_full_window_of_agent_listings_keeps_default_paint_compact() {
    let mut journal = Journal::default();
    let snapshot = agent_page(json!([{"address":"reviewer","status":"idle"}]));
    let result = json!({"status":"ok", "summary":"session operation committed", "structured":snapshot, "model_content":snapshot.to_string()});
    for _ in 0..super::MAX_RECORDS {
        journal.tool("list_agents", json!({}), result.clone());
    }
    let mut transcript = journal.load();
    for width in [32, 72, 150].into_iter().cycle().take(120) {
        let view = transcript.project(width, 20);
        assert!(view.lines.len() <= 9, "{}", text(&view));
        assert!(text(&view).contains("Agent · reviewer"));
        assert!(!text(&view).contains("next_after"));
    }
    assert!(
        transcript
            .recent
            .records
            .iter()
            .all(|record| record.rendered.preview.is_none())
    );
}

#[test]
fn older_page_can_extend_an_open_group_without_moving_the_reader_or_invalidating_its_key() {
    let mut journal = Journal::default();
    for index in 1..=8 {
        journal.read(7, "main", &format!("p{index}.txt"));
    }
    let latest = journal.0.split_off(6);
    let mut transcript = Transcript::default();
    transcript.replace_recent(HistoryPage {
        entries: latest,
        rewind_groups: Vec::new(),
        next_before: Some(7),
    });
    collapse_auto_group(&mut transcript);
    assert_eq!(
        Some(HistoryRequest::Older(7)),
        transcript.scroll(-20, 72, 3)
    );
    let partial = transcript.project(72, 3);
    let group = transcript
        .detail_at(line(&partial, "Read 5 files"))
        .unwrap()
        .clone();
    assert!(transcript.toggle_detail(&group));
    transcript.scroll(2, 72, 3);
    let before = text(&transcript.project(72, 3));
    assert!(
        card_text(before.lines().next().unwrap()).starts_with("Read p5.txt"),
        "{before}"
    );
    let anchor = transcript.reading.as_ref().unwrap().anchor.clone();
    assert_eq!(AnchorLine::Body(0), anchor.line);

    transcript.apply_page(
        HistoryRequest::Older(7),
        HistoryPage {
            entries: journal.0,
            rewind_groups: Vec::new(),
            next_before: None,
        },
    );
    assert_eq!(before, text(&transcript.project(72, 3)));
    assert!(transcript.toggle_detail(&group));
    assert!(card_text(&transcript.project(72, 3).lines[0].to_string()).starts_with("Read 8 files"));
    assert_eq!(&anchor, &transcript.reading.as_ref().unwrap().anchor);
    assert!(transcript.toggle_detail(&group));
    assert_eq!(before, text(&transcript.project(72, 3)));
}

#[test]
fn a_narrow_group_heading_is_a_stable_reading_and_pointer_target() {
    let mut journal = Journal::default();
    journal.read(7, "main", "first.txt");
    journal.tool(
        "find_files",
        json!({"pattern":"*.txt"}),
        json!({"status":"ok"}),
    );
    journal.tool(
        "search_text",
        json!({"pattern":"notes"}),
        json!({"status":"ok"}),
    );
    journal.push(
        7,
        "main",
        json!({"type":"assistant","text":"first\n\nsecond\n\nthird\n\nfourth\n\nfifth"}),
    );
    let mut transcript = journal.load();
    transcript.scroll(-100, 37, 3);
    transcript.scroll(1, 37, 3);
    let view = transcript.project(37, 3);
    let caption = view.lines[0].to_string();
    assert!(caption.contains("1 file read · 1 file search"), "{caption}");
    let anchor = transcript.reading.as_ref().unwrap().anchor.clone();
    assert_eq!(AnchorLine::Group(0), anchor.line);
    let key = transcript.detail_at(0).unwrap().clone();
    assert!(transcript.toggle_detail(&key));
    assert_eq!(&anchor, &transcript.reading.as_ref().unwrap().anchor);
    assert_eq!(caption, transcript.project(37, 3).lines[0].to_string());
    assert!(transcript.toggle_detail(&key));
    assert_eq!(caption, transcript.project(37, 3).lines[0].to_string());
}

#[test]
fn live_result_joins_the_group_only_on_commit_and_reconnect_keeps_its_expansion() {
    let mut journal = Journal::default();
    journal.read(7, "main", "first.txt");
    journal.read(7, "main", "second.txt");
    let complete = journal.0.clone();
    let result = journal.0.pop().unwrap();
    let id = result.details["tool_call_id"].as_str().unwrap();
    let mut transcript = journal.load();
    transcript.live(4, Some(7), None, &json!({"type":"tool_end","id":id,"status":"ok","summary":"read second.txt","result":result.details["structured"]}));
    let provisional = text(&transcript.project(80, 20));
    assert!(provisional.contains("second.txt") && !provisional.contains("Read 2 files"));

    transcript.apply(result, Some(4));
    let expanded = transcript.project(80, 20);
    let key = transcript
        .detail_at(line(&expanded, "Read 2 files"))
        .unwrap()
        .clone();
    assert!(text(&expanded).contains("Read second.txt"));
    assert!(transcript.toggle_detail(&key));
    assert!(transcript.toggle_detail(&key));
    assert!(text(&transcript.project(80, 20)).contains("Read second.txt"));

    transcript.replace_recent(HistoryPage {
        entries: complete,
        rewind_groups: Vec::new(),
        next_before: None,
    });
    let restored = text(&transcript.project(80, 20));
    assert!(restored.contains("Read first.txt") && restored.contains("Read second.txt"));
    assert_eq!(1, restored.matches("Read 2 files").count());
}

#[test]
fn reasoning_reader_keeps_the_same_transcript_rows_and_preserves_the_draft_view() {
    let mut journal = Journal::default();
    let published = "Check the calculation";
    journal.push(
        7,
        "main",
        json!({"type":"assistant","reasoning_preview":published,"text":"answer"}),
    );
    let mut transcript = journal.load();
    let compact = transcript.project(55, 4);
    let key = transcript
        .detail_at(line(&compact, "View thinking"))
        .unwrap()
        .clone();
    assert_eq!(transcript.notes_at(&key).unwrap().0, published);
    assert!(transcript.open_notes(&key, 55, 4));
    let read = transcript.project(55, 4);
    assert!(text(&read).contains("Esc back") && text(&read).contains("answer"));
    let answer_row = line(&read, "answer");
    assert!(transcript.detail_at(answer_row).is_none());
    assert!(transcript.close_notes());
    assert!(!transcript.toggle_in_view(&key, 55, 4));
    assert!(!transcript.is_reading());
    assert_eq!(text(&compact), text(&transcript.project(55, 4)));
    assert!(transcript.detail_at(line(&compact, "answer")).is_none());
}

#[test]
fn a_reply_burst_preserves_the_first_answer_line_after_thinking() {
    let mut transcript = Transcript::default();
    transcript.live(12, Some(9), Some(2), &json!({"type":"thinking"}));
    let before = transcript.project(58, 9);
    let row = before.thinking_row.unwrap();
    let reply = (1..=45)
        .map(|n| format!("Paragraph {n}"))
        .collect::<Vec<_>>()
        .join("\n\n");
    transcript.live(
        12,
        Some(9),
        Some(2),
        &json!({"type":"text","content":reply}),
    );
    let view = transcript.project(58, 9);
    assert_eq!(card_text(&view.lines[row].to_string()), "Paragraph 1");
    assert!(transcript.is_reading());
    assert_eq!(transcript.history_hint(), None);
    transcript.scroll(1, 58, 9);
    assert_eq!(transcript.history_hint(), Some(true));
    transcript.show_latest();
    assert!(text(&transcript.project(58, 9)).contains("Paragraph 45"));
}

#[test]
fn thinking_before_a_tool_has_its_own_expandable_transcript_row() {
    let mut journal = Journal::default();
    journal.push(
        7,
        "main",
        json!({"type":"assistant","text":"","reasoning_preview":"Check the greeting"}),
    );
    journal.read(7, "main", "hello.py");
    let mut transcript = journal.load();
    let view = transcript.project(64, 10);
    assert!(text(&view).contains("View thinking ›"));
    assert!(!text(&view).contains("Assistant   View thinking"));
    let choice = transcript
        .visible_detail_choices()
        .into_iter()
        .find(|(_, _, text)| text == "Check the greeting")
        .unwrap();
    assert_eq!(Some(&choice.0), transcript.latest_notes().as_ref());
    assert_eq!(
        transcript.detail_at(line(&view, "View thinking")),
        Some(&choice.0)
    );
    assert_ne!(
        transcript.detail_at(line(&view, "Read hello.py")),
        Some(&choice.0)
    );
    assert!(transcript.open_notes(&choice.0, 64, 10));
    let read = transcript.project(64, 10);
    assert!(text(&read).contains("Check the greeting"));
    assert!(transcript.detail_at(line(&read, "Read hello.py")).is_some());
}

#[test]
fn global_scroll_keeps_expanded_thinking_with_its_message() {
    let mut journal = Journal::default();
    let published = (1..=40)
        .map(|n| format!("Note {n:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    journal.push(
        7,
        "main",
        json!({"type":"assistant","text":"Answer begins here","reasoning_preview":published}),
    );
    let mut transcript = journal.load();
    let closed = transcript.project(90, 24);
    let header = line(&closed, "View thinking");
    let key = transcript.detail_at(header).unwrap().clone();
    assert!(transcript.open_notes(&key, 90, 24));
    let open = transcript.project(90, 24);
    assert_eq!(line(&open, "Esc back"), header);
    assert!(text(&open).contains("Note 01") && !text(&open).contains("Note 40"));

    let note = line(&open, "Note 07");
    transcript.scroll(3, 90, 24);
    let down = transcript.project(90, 24);
    assert_eq!(line(&down, "Note 07"), note - 3);
    assert!(!text(&down).contains("Thinking ▾"));
    assert!(transcript.note_is_open(&key));

    transcript.scroll(100, 90, 24);
    let last = transcript.project(90, 24);
    assert!(!transcript.is_reading());
    assert!(text(&last).contains("Answer begins here") && text(&last).contains("Note 40"));

    transcript.scroll(-100, 90, 24);
    let restored = transcript.project(90, 24);
    assert_eq!(text(&open), text(&restored));
    assert!(transcript.close_notes());
    assert_eq!(text(&transcript.project(90, 24)), text(&closed));
}

#[test]
fn successful_script_reads_fold_with_direct_reads_and_partial_scripts_stay_visible() {
    let mut journal = Journal::default();
    journal.read(7, "main", "direct.txt");
    let script = |status: &str, not_dispatched: usize| {
        json!({
            "status":status,
            "structured":{
                "kind":"workspace_script_result",
                "value":{"raw":"script return preview"},
                "actions":[
                    {"id":"read","tool":"read_file","status":"ok","summary":"read script.txt","truncated":false,"result":{}},
                    {"id":"search","tool":"search_text","status":"ok","summary":"searched source","truncated":false,"result":{}}
                ],
                "timed_out":false,
                "cleanup_incomplete":false,
                "not_dispatched":not_dispatched
            }
        })
    };
    journal.tool("run_js", json!({"title":"Inspect files"}), script("ok", 0));
    journal.tool(
        "run_js",
        json!({"title":"Read with a failure"}),
        script("error", 1),
    );
    let mut transcript = journal.load();
    collapse_auto_group(&mut transcript);
    let compact = transcript.project(96, 40);
    assert!(text(&compact).contains("Read with a failure"));
    let group = transcript
        .detail_at(line(&compact, "3 file reads"))
        .unwrap()
        .clone();
    assert!(transcript.toggle_detail(&group));
    let expanded = transcript.project(96, 40);
    let rendered = text(&expanded);
    assert!(rendered.contains("2 text searches"));
    assert!(rendered.contains("direct.txt"));
    let row = line(&expanded, "Script   Inspect files");
    let script = transcript.detail_at(row).unwrap().clone();
    assert!(transcript.toggle_in_view(&script, 96, 40));
    let inspected = transcript.project(96, 40);
    assert_eq!(row, line(&inspected, "Script   Inspect files"));
    assert!(text(&inspected).contains("Actions · 2/2 completed"));
}

mod activity;
