use super::catalog::{EXAMPLES, Part};
use super::*;
use kuku_client::HistoryKind;
use ratatui::{Terminal, backend::TestBackend};
use serde_json::Value;
use std::collections::BTreeSet;

fn assert_arguments(name: &str, args: &Value, schema: &Value) {
    let fields = &schema["properties"];
    for (key, value) in args.as_object().unwrap() {
        assert!(fields.get(key).is_some(), "{name}: unknown field {key}");
        if let Some(choices) = fields[key]["enum"].as_array() {
            assert!(choices.contains(value), "{name}.{key} = {value}");
        }
    }
    let complete = |rule: &Value| {
        rule["required"]
            .as_array()
            .is_none_or(|keys| keys.iter().all(|k| args.get(k.as_str().unwrap()).is_some()))
    };
    assert!(complete(schema), "{name} requires {}", schema["required"]);
    if let Some(choices) = schema["oneOf"].as_array() {
        assert_eq!(
            choices.iter().filter(|rule| complete(rule)).count(),
            1,
            "{name} requires exactly one of {choices:?}"
        );
    }
}

#[test]
fn fixtures_follow_the_registered_tools_and_script_operations() {
    let schemas = kuku::test_support::workspace_tool_schemas();
    let mut calls = BTreeSet::new();
    let mut actions = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut checkpoints = BTreeSet::new();
    for scene in scenes::all() {
        for &(id, n) in &scene.checkpoints {
            assert!(checkpoints.insert(id) && (1..=scene.steps.len()).contains(&n));
        }
        assert!(ids.insert(scene.id));
        let mut host = Workspace::new(Part::Replay, 1);
        for (i, step) in scene.steps.iter().enumerate() {
            host.apply(step, i + 1);
            let Some(entry) = step.entry() else {
                continue;
            };
            assert_ne!(entry.kind, HistoryKind::Other);
            if entry.kind == HistoryKind::ToolCall {
                let name = entry.details["tool"].as_str().unwrap();
                assert_arguments(name, &entry.details["args"], &schemas[name]);
                calls.insert(name.to_owned());
            }
            if let Some(facts) = entry.details.get("structured") {
                match facts["kind"].as_str() {
                    Some("workspace_script_result") => {
                        let script = kuku::WorkspaceScriptFacts::from_structured(facts).unwrap();
                        for action in script.actions {
                            actions.insert(action.tool.name());
                            if action.tool == kuku::WorkspaceScriptOperation::RunCommand {
                                kuku::execution::CommandExecutionFacts::from_structured(
                                    &action.result,
                                )
                                .unwrap();
                            }
                        }
                    }
                    Some("file_write" | "file_edit" | "file_remove") => {
                        kuku::execution::FileMutationFacts::from_structured(facts).unwrap();
                    }
                    Some("command_result") => {
                        kuku::execution::CommandExecutionFacts::from_structured(facts).unwrap();
                    }
                    _ => {}
                }
            }
        }
        let visible = host
            .app
            .pane()
            .transcript
            .recent
            .records
            .iter()
            .filter_map(|r| r.tool())
            .count();
        assert_eq!(
            visible,
            scene
                .steps
                .iter()
                .filter(|s| s.entry().is_some_and(|e| e.kind == HistoryKind::ToolCall))
                .count(),
            "{} lost a tool",
            scene.id
        );
    }
    assert_eq!(
        checkpoints,
        EXAMPLES
            .iter()
            .filter(|e| e.part == Part::Replay)
            .map(|e| e.id)
            .collect()
    );
    assert_eq!(calls, schemas.into_keys().collect());
    assert_eq!(
        actions,
        kuku::test_support::workspace_script_operations().collect()
    );
}

fn row_text(row: &[ratatui::buffer::Cell]) -> String {
    use ratatui::buffer::CellWidth;
    let mut text = String::new();
    let mut x = 0;
    while let Some(cell) = row.get(x) {
        text.push_str(cell.symbol());
        x += usize::from(cell.cell_width().max(1));
    }
    text
}

fn screen(lab: &mut Lab, w: u16, h: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(|frame| lab.draw_sample(frame)).unwrap();
    let b = term.backend().buffer();
    b.content
        .chunks(w as usize)
        .map(row_text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn details(lab: &mut Lab) {
    assert!(lab.input(
        &Event::Key(crossterm::event::KeyEvent::new(
            KeyCode::Char('o'),
            KeyModifiers::CONTROL
        )),
        &ratatui::buffer::Buffer::empty(Rect::ZERO)
    ));
}

fn press(lab: &mut Lab, key: KeyCode) {
    assert!(lab.input(
        &Event::Key(key.into()),
        &ratatui::buffer::Buffer::empty(Rect::ZERO)
    ));
}

#[test]
fn catalog_separates_components_from_replays_and_keeps_the_active_filter() {
    use KeyCode::*;
    let mut lab = Lab::new(Some("review"), None, 1).unwrap();
    let initial = screen(&mut lab, 140, 45);
    assert!(initial.contains("F9 对比样式") && initial.contains("运行报告测试"));
    assert!(!initial.contains("命令与脚本") && !initial.contains("当前客户端"));
    press(&mut lab, F(8));
    assert!(screen(&mut lab, 100, 32).contains("› 失败定位与恢复"));
    press(&mut lab, Tab);
    assert!(screen(&mut lab, 100, 32).contains("sidebar"));
    for c in "model".chars() {
        press(&mut lab, Char(c));
    }
    press(&mut lab, Enter);
    for c in "deepseek".chars() {
        press(&mut lab, Char(c));
    }
    press(&mut lab, F(8));
    press(&mut lab, Esc);
    press(&mut lab, F(10));
    let en = screen(&mut lab, 128, 38);
    assert!(en.contains("deepseek-flash") && en.contains("Current"));
    assert!(!en.contains("新会话默认") && !en.contains("gpt-6.1-terra"));
    assert!(lab.input(
        &Event::Key(crossterm::event::KeyEvent::new(
            Char('r'),
            KeyModifiers::ALT
        )),
        &ratatui::buffer::Buffer::empty(Rect::ZERO)
    ));
    assert!(screen(&mut lab, 128, 38).contains("gpt-6.1-terra"));
    assert!(Lab::new(Some("model"), Some(1), 1).is_err());
}

#[test]
fn provider_preview_stops_before_resolving_credentials() {
    let mut lab = Lab::new(Some("providers"), None, 1).unwrap();
    press(&mut lab, KeyCode::F(10));
    press(&mut lab, KeyCode::Enter);
    assert!(screen(&mut lab, 120, 38).contains(Locale::En.lab_limited()));
    assert!(lab.next_frame().is_none());
}

fn select_style(lab: &mut Lab, style: char) {
    press(lab, KeyCode::F(9));
    press(lab, KeyCode::Char(style));
    press(lab, KeyCode::Enter);
}

#[test]
fn compare_same_frame_in_every_layout_and_step_backward() {
    let mut lab = Lab::new(Some("stream"), Some(18), 1).unwrap();
    let initial = screen(&mut lab, 145, 46);
    press(&mut lab, KeyCode::Char('2'));
    assert_eq!(lab.replay.view().style, 1);
    press(&mut lab, KeyCode::F(9));
    press(&mut lab, KeyCode::Right);
    assert!(screen(&mut lab, 145, 46).contains("› 命令与脚本"));
    press(&mut lab, KeyCode::Esc);
    assert_eq!(initial, screen(&mut lab, 145, 46));
    let mut views = BTreeSet::new();
    for style in ['0', '1', '2', '3', '4'] {
        select_style(&mut lab, style);
        let text = screen(&mut lab, 145, 46);
        assert!(text.contains("DictReader"), "{style} lost streaming code");
        views.insert(text);
        assert_eq!(lab.replay.cursor, 18);
    }
    assert_eq!(views.len(), 5);
    let text = screen(&mut lab, 145, 46);
    press(&mut lab, KeyCode::Char(']'));
    press(&mut lab, KeyCode::Char('['));
    assert_eq!(text, screen(&mut lab, 145, 46));
    press(&mut lab, KeyCode::Char(' '));
    assert!(lab.next_frame().is_some());
    lab.advance();
    select_style(&mut lab, '1');
    assert!(lab.next_frame().is_none());
    assert_eq!(lab.replay.cursor, 19);
}

#[test]
fn offline_catalog_and_live_input_have_separate_ownership() {
    let mut lab = Lab::new(Some("review"), None, 1).unwrap();
    let text = screen(&mut lab, 160, 65);
    assert!(text.contains("read_output") && text.contains("run_js"));
    for c in "/edit_file".chars() {
        press(&mut lab, KeyCode::Char(c));
    }
    assert!(screen(&mut lab, 130, 25).contains("files"));
    press(&mut lab, KeyCode::Enter);
    assert_eq!(lab.replay.scene().id, "files");
    let files = screen(&mut lab, 132, 64);
    assert!(files.contains("+1") && files.contains("-1"), "{files}");
    for c in "/append_output".chars() {
        press(&mut lab, KeyCode::Char(c));
    }
    press(&mut lab, KeyCode::Enter);
    assert_eq!(lab.replay.scene().id, "scripts");
    let mut live = WorkspaceView::live(1);
    for key in [
        KeyCode::Char('1'),
        KeyCode::Char(' '),
        KeyCode::Char('q'),
        KeyCode::Char('i'),
        KeyCode::Enter,
        KeyCode::Tab,
    ] {
        assert!(!live.live_input(&Event::Key(key.into())));
    }
    for key in [KeyCode::F(9), KeyCode::Right, KeyCode::Enter] {
        assert!(live.live_input(&Event::Key(key.into())));
    }
    assert_eq!(live.view.style, 2);
    assert!(!live.live_input(&Event::Key(KeyCode::Enter.into())));
}

#[test]
fn every_scene_renders_expanded_and_compact() {
    let mut lab = Lab::new(Some("review"), None, 1).unwrap();
    for _ in 0..lab.replay.scenes.len() {
        for style in ['0', '1', '2', '3', '4'] {
            select_style(&mut lab, style);
            let _ = screen(&mut lab, 38, 12);
            details(&mut lab);
            let _ = screen(&mut lab, 120, 42);
            details(&mut lab);
            press(&mut lab, KeyCode::Char('t'));
            press(&mut lab, KeyCode::Char('d'));
            press(&mut lab, KeyCode::F(10));
        }
        press(&mut lab, KeyCode::Right);
    }
}

#[test]
fn compare_colors_preserves_the_tool_and_the_current_frame() {
    let mut lab = Lab::new(Some("agents"), None, 3).unwrap();
    let original = screen(&mut lab, 143, 50);
    assert!(original.contains("@tests  ·  消息") && original.contains("@tests  ·  失败"));
    assert!(!original.contains("原始结果"));
    let cursor = lab.replay.cursor;
    for i in 1..=2 {
        press(&mut lab, KeyCode::Char('p'));
        let board = screen(&mut lab, 143, 50);
        for name in ["海盐", "石墨"] {
            assert!(board.contains(name));
        }
        assert_eq!(board.matches("@tests  ·  失败").count(), 2);
        press(&mut lab, KeyCode::Char('t'));
        press(&mut lab, KeyCode::Char((b'0' + i) as char));
        let chosen = screen(&mut lab, 143, 50);
        assert!(chosen.contains("@audit") && chosen.contains("job-19"));
        assert_eq!(lab.replay.view().style, 3);
        assert_eq!(lab.replay.cursor, cursor);
    }
    press(&mut lab, KeyCode::Char('p'));
    let _ = screen(&mut lab, 40, 12);
    press(&mut lab, KeyCode::Char('1'));
    assert_eq!(original, screen(&mut lab, 143, 50));
    press(&mut lab, KeyCode::BackTab);
    press(&mut lab, KeyCode::Enter);
    let inspected = screen(&mut lab, 143, 50);
    assert!(inspected.contains("query_session") && !inspected.contains("原始结果"));
}

#[test]
fn comparison_wraps_the_entire_reply_identically_in_both_columns() {
    let mut lab = Lab::new(Some("review"), None, 1).unwrap();
    press(&mut lab, KeyCode::Char('p'));
    let mut term = Terminal::new(TestBackend::new(145, 64)).unwrap();
    term.draw(|frame| lab.draw_sample(frame)).unwrap();
    let b = term.backend().buffer();
    let mut reply = String::new();
    for row in b.content.chunks(145).skip(1).take(62) {
        let (lhs, rhs) = row.split_at(72);
        assert_eq!(row_text(lhs), row_text(&rhs[1..]));
        reply.push_str(row_text(lhs).trim());
    }
    assert!(
        reply.contains("原始日志保留在out_42。") || reply.contains("原始日志保留在 out_42。"),
        "{reply}"
    );
}

#[test]
fn prompts_are_continuous_and_replies_have_no_header_or_box() {
    let mut lab = Lab::new(Some("review"), None, 1).unwrap();
    let mut term = Terminal::new(TestBackend::new(146, 52)).unwrap();
    term.draw(|frame| lab.locale.using(|| lab.draw(frame)))
        .unwrap();
    let b = term.backend().buffer();
    let rows = b.content.chunks(146).map(row_text).collect::<Vec<_>>();
    let first = rows
        .iter()
        .position(|s| s.contains("跑一下报告测试"))
        .unwrap() as u16;
    let conversation = lab.replay.view().viewport();
    for y in first - 1..=first + 1 {
        assert_eq!(b[(conversation.x + 2, y)].bg, crate::theme::INPUT);
        assert_eq!(b[(conversation.right() - 3, y)].bg, crate::theme::INPUT);
    }
    assert!(conversation.right() < b.area.right() - 25);
    let draft = rows.iter().position(|s| s.contains("试写消息")).unwrap() as u16;
    let x = conversation.x + 2;
    assert_ne!(b[(x, draft - 2)].bg, crate::theme::INPUT);
    assert_eq!(b[(x, draft - 1)].bg, crate::theme::INPUT);
    for label in ["@audit", "deepseek-flash", "Ctrl+O 全部展开"] {
        assert!(
            rows.iter().any(|row| row.contains(label)),
            "missing {label}"
        );
    }
    let page = rows.join("\n");
    for forbidden in ["助手", "可以查看思考过程", "工具调用", "╭─", "┌─"] {
        assert!(!page.contains(forbidden), "{forbidden}: {page}");
    }
    assert!(page.contains("read_output") && page.contains("$ python3 -m unittest"));
}

#[test]
fn focus_groups_routine_work_without_burying_failures_or_edits() {
    use KeyCode::*;
    let mut lab = Lab::new(Some("review"), None, 4).unwrap();
    let initial = screen(&mut lab, 165, 55);
    let mut rows = initial.lines();
    for label in [
        "3 次工具调用",
        "失败 · exit 1",
        "部分完成",
        "2 次工具调用",
        "测试结论",
    ] {
        assert!(rows.any(|line| line.contains(label)), "{label}");
    }
    assert!(!initial.contains("provide exactly one") && !initial.contains("matches.output_ref"));
    assert_eq!(initial.matches("@main").count(), 1);
    press(&mut lab, Enter);
    let open = screen(&mut lab, 165, 55);
    assert!(open.contains("tests/test_report.py") && open.contains("self.assertLessEqual"));
    assert!(!open.contains("matches.output_ref"));
    press(&mut lab, Enter);
    assert_eq!(initial, screen(&mut lab, 165, 55));
    let mut files = Lab::new(Some("files"), None, 4).unwrap();
    let edits = screen(&mut files, 110, 50);
    assert!(edits.contains("+1") && edits.contains("-1"));
}

#[test]
fn focus_preserves_drafts_and_ink_while_comparing_layouts() {
    use KeyCode::*;
    let mut lab = Lab::new(Some("review"), None, 4).unwrap();
    let initial = screen(&mut lab, 165, 55);
    assert!(!initial.contains("@audit"));
    let frame = lab.replay.cursor;
    for key in [Char('e'), Char('稿'), Esc, F(9), Right] {
        press(&mut lab, key);
    }
    assert_eq!(lab.replay.view().style, 0);
    assert!(screen(&mut lab, 165, 55).contains("@audit"));
    press(&mut lab, Esc);
    let restored = screen(&mut lab, 165, 55);
    assert!(restored.contains('稿') && !restored.contains("@audit"));
    assert_eq!(lab.replay.cursor, frame);
    press(&mut lab, F(6));
    assert!(screen(&mut lab, 165, 55).contains("@audit"));
    press(&mut lab, F(6));
    assert!(screen(&mut lab, 38, 20).contains("离线回放"));
    press(&mut lab, Char('p'));
    let board = screen(&mut lab, 155, 55);
    assert!(board.contains("海盐") && board.contains("墨色"));
    assert_eq!(board.matches('稿').count(), 2);
    let mut sidebar = Lab::new(Some("sidebar"), None, 4).unwrap();
    assert!(screen(&mut sidebar, 165, 55).contains("@audit"));
}

#[test]
fn opening_a_call_separates_the_result_and_frames_only_the_source() {
    use crate::theme::{BACKGROUND, CODE_BACKGROUND};
    let mut lab = Lab::new(Some("review"), None, 1).unwrap();
    let _ = screen(&mut lab, 146, 56);
    for _ in 0..5 {
        press(&mut lab, KeyCode::Tab);
    }
    let collapsed = screen(&mut lab, 146, 56);
    press(&mut lab, KeyCode::Enter);
    lab.replay.view_mut().motion.as_mut().unwrap().settle();
    for width in [146, 46] {
        let mut term = Terminal::new(TestBackend::new(width, 64)).unwrap();
        term.draw(|frame| lab.locale.using(|| lab.draw(frame)))
            .unwrap();
        let b = term.backend().buffer();
        let area = lab.replay.view().viewport();
        let rows = b
            .content
            .chunks(width as usize)
            .map(|row| row_text(&row[..usize::from(area.right())]))
            .collect::<Vec<_>>();
        let pos = |label: &str| rows.iter().position(|s| s.contains(label)).unwrap() as u16;
        let head = pos("定位耗时断言");
        let source = pos("const matches");
        let next = pos("按用例汇总失败项");
        let section = rows[head as usize..next as usize].join("\n");
        for text in ["定位耗时断言", "部分完成", "read_output", "run_js"] {
            assert_eq!(section.matches(text).count(), 1, "{section}");
        }
        let result = pos("read_output");
        let start = source - 1;
        let end = next - 2;
        assert!(head + 1 < result && result + 1 < start && source < end);
        for y in [head + 1, start - 1, end + 1] {
            assert!(rows[y as usize].trim().is_empty(), "{section}");
        }
        for y in [head, result, source] {
            assert_eq!(b[(area.x, y)].bg, BACKGROUND);
        }
        let top = &rows[start as usize];
        let left = top.find('╭').unwrap() as u16;
        let right = left + top.matches('─').count() as u16 + 1;
        assert!(left > area.x && right < area.right() - 1);
        assert_eq!(b[(right, start)].symbol(), "╮");
        assert_eq!(b[(left, end)].symbol(), "╰");
        assert_eq!(b[(right, end)].symbol(), "╯");
        for y in source..end {
            assert_eq!(b[(left, y)].symbol(), "│");
            assert_eq!(b[(right, y)].symbol(), "│");
            assert_eq!(b[(left + 1, y)].bg, CODE_BACKGROUND);
            assert_eq!(b[(right + 1, y)].bg, BACKGROUND);
        }
    }
    let open = screen(&mut lab, 146, 56);
    assert_eq!(open.matches("provide exactly one").count(), 1);
    assert!(open.contains("matches.output_ref"));
    press(&mut lab, KeyCode::Enter);
    lab.replay.view_mut().motion.as_mut().unwrap().settle();
    assert_eq!(screen(&mut lab, 146, 56), collapsed);
}

#[test]
fn calls_expand_independently_and_keep_their_headers_in_place() {
    let mut lab = Lab::new(Some("review"), None, 1).unwrap();
    let snapshot = |lab: &mut Lab| screen(lab, 165, 52);
    let row = |text: &str, label: &str| text.lines().position(|l| l.contains(label)).unwrap();
    let _ = snapshot(&mut lab);
    for _ in 0..6 {
        press(&mut lab, KeyCode::Down);
    }
    let lower = "按用例汇总失败项";
    let upper = "定位耗时断言";
    let original = snapshot(&mut lab);
    press(&mut lab, KeyCode::Enter);
    lab.replay.view_mut().motion.as_mut().unwrap().settle();
    let first = snapshot(&mut lab);
    assert_eq!(row(&original, lower), row(&first, lower));
    assert!(row(&first, "\"total\"") < row(&first, "tools.read_file"));
    press(&mut lab, KeyCode::Up);
    let before = snapshot(&mut lab);
    press(&mut lab, KeyCode::Enter);
    lab.replay.view_mut().motion.as_mut().unwrap().settle();
    let both = snapshot(&mut lab);
    assert_eq!(row(&before, upper), row(&both, upper));
    assert!(both.contains("matches.output_ref") && both.contains("\"total\""));
    for style in ['2', '3', '1'] {
        select_style(&mut lab, style);
        let text = snapshot(&mut lab);
        assert!(
            text.contains("tools.search_text") && text.contains("tools.read_file"),
            "{text}"
        );
        assert_eq!(row(&original, "试写消息"), row(&text, "试写消息"));
    }
    let before_close = snapshot(&mut lab);
    press(&mut lab, KeyCode::Enter);
    lab.replay.view_mut().motion.as_mut().unwrap().settle();
    let closed = snapshot(&mut lab);
    assert_eq!(row(&before_close, upper), row(&closed, upper));
    assert!(!closed.contains("matches.output_ref") && closed.contains("\"total\""));
}

#[test]
fn replay_inspects_another_agents_job_without_leaving_the_conversation() {
    let mut lab = Lab::new(Some("agents"), None, 1).unwrap();
    let first = screen(&mut lab, 150, 55);
    assert!(first.contains("F5 Jobs") && first.contains("job-19"));
    let frame = lab.replay.cursor;
    press(&mut lab, KeyCode::F(5));
    press(&mut lab, KeyCode::Up);
    let failed = screen(&mut lab, 150, 55);
    assert!(failed.contains("test_retry.py") && failed.contains("AssertionError"));
    press(&mut lab, KeyCode::Enter);
    assert!(screen(&mut lab, 69, 28).contains("AssertionError"));
    press(&mut lab, KeyCode::Esc);
    assert!(lab.replay.host.app.modal.is_none());
    assert_eq!(lab.replay.host.app.active, lab.replay.main);
    assert_eq!(lab.replay.cursor, frame);
    details(&mut lab);
    assert!(screen(&mut lab, 150, 55).contains("Ctrl+O 全部收起"));
}

#[test]
fn offline_editor_owns_shortcuts_and_keeps_the_draft_across_views() {
    let mut lab = Lab::new(Some("review"), None, 1).unwrap();
    let _ = screen(&mut lab, 128, 38);
    let cursor = lab.replay.cursor;
    press(&mut lab, KeyCode::Char('e'));
    for c in "i 3?/q".chars() {
        press(&mut lab, KeyCode::Char(c));
    }
    press(&mut lab, KeyCode::Enter);
    assert!(lab.input(
        &Event::Paste("保留草稿".to_owned()),
        &ratatui::buffer::Buffer::empty(Rect::ZERO)
    ));
    let editing = screen(&mut lab, 128, 38);
    assert!(
        editing.contains("i 3?/q")
            && editing.contains("保留草稿")
            && editing.contains("Enter 换行")
    );
    assert_eq!(lab.replay.view().style, 1);
    assert_eq!(lab.replay.cursor, cursor);
    press(&mut lab, KeyCode::Esc);
    select_style(&mut lab, '2');
    press(&mut lab, KeyCode::Right);
    assert!(screen(&mut lab, 85, 29).contains("保留草稿"));
    press(&mut lab, KeyCode::Char('p'));
    assert_eq!(screen(&mut lab, 144, 40).matches("保留草稿").count(), 2);
}

#[test]
fn answering_shows_the_question_once_and_keeps_it_in_history() {
    let question = "这份报告包含哪些用例？";
    for style in 0..=4 {
        let mut lab = Lab::new(Some("question"), None, style).unwrap();
        let open = screen(&mut lab, 135, 45);
        assert_eq!(open.matches(question).count(), 1, "style {style}");
        assert!(
            !open.contains("ask_user") && open.contains("Enter 回复"),
            "style {style}"
        );
        press(&mut lab, KeyCode::Esc);
        let closed = screen(&mut lab, 135, 45);
        assert!(
            closed.contains(question) && closed.contains("F2"),
            "style {style}"
        );
    }
}

#[test]
fn focus_menu_examples_show_only_the_active_enter_action() {
    for (scene, hint) in [
        ("model", "Enter 切换"),
        ("thinking", "Enter 应用"),
        ("commands", "Enter 执行"),
    ] {
        let mut lab = Lab::new(Some(scene), None, 4).unwrap();
        let menu = screen(&mut lab, 140, 45);
        assert!(
            menu.contains(hint) && !menu.contains("Enter 发送"),
            "{scene}"
        );
        assert!(
            menu.contains("reports") && !menu.contains("@audit"),
            "{scene}"
        );
    }
}

#[test]
fn recorded_input_and_local_decisions_share_the_workspace() {
    use KeyCode::*;
    let mut lab = Lab::new(None, None, 1).unwrap();
    let mut panels = Vec::new();
    for _ in 0..lab.replay.scene().steps.len() {
        lab.advance();
        let app = &lab.replay.host.app;
        let panel = match &app.modal {
            Some(crate::app::Modal::Prompt(_)) => "question",
            Some(crate::app::Modal::Approvals(_)) => "approval",
            Some(crate::app::Modal::Jobs) if app.background.zoom => "zoom",
            Some(crate::app::Modal::Jobs) => "output",
            _ => continue,
        };
        panels.push(panel);
    }
    panels.dedup();
    assert_eq!(panels, ["question", "approval", "output", "zoom"]);
    assert!(screen(&mut lab, 145, 40).contains("已生成"));
    assert!(lab.next_frame().is_none());

    let mut lab = Lab::new(Some("question"), None, 1).unwrap();
    assert!(lab.replay.host.app.question_prompt().is_some());
    press(&mut lab, Enter);
    assert!(lab.replay.host.app.pending.is_empty());
    assert_eq!(lab.replay.host.app.open_questions().count(), 0);
    assert!(lab.next_frame().is_some());
    while lab.next_frame().is_some() && lab.replay.host.app.modal.is_none() {
        lab.advance();
    }
    assert!(screen(&mut lab, 125, 36).contains("python3 report.py"));
    press(&mut lab, Char('n'));
    press(&mut lab, Char(']'));
    let denied = screen(&mut lab, 140, 42);
    assert!(denied.contains("已拒绝") && !denied.contains("执行中"));
    assert!(lab.next_frame().is_none() && lab.replay.host.jobs.is_empty());
    assert!(lab.replay.host.app.pending.is_empty());
    press(&mut lab, Char('r'));
    assert!(lab.next_frame().is_some());
}

#[test]
fn checkpoint_seek_restores_the_job_and_pending_request() {
    let mut lab = Lab::new(Some("job-view"), None, 1).unwrap();
    assert!(screen(&mut lab, 112, 38).contains("[54/80]"));
    let n = lab.replay.cursor;
    press(&mut lab, KeyCode::Char(']'));
    press(&mut lab, KeyCode::Char(']'));
    assert!(screen(&mut lab, 69, 25).contains("Saved report.html"));
    press(&mut lab, KeyCode::Char('['));
    press(&mut lab, KeyCode::Char('['));
    assert_eq!(lab.replay.cursor, n);
    assert!(!screen(&mut lab, 112, 38).contains("Saved report.html"));
    let mut direct = Lab::new(Some("approval"), None, 1).unwrap();
    for _ in direct.replay.cursor..n {
        press(&mut lab, KeyCode::Char('['));
    }
    assert!(lab.replay.host.jobs.is_empty());
    for l in [&mut lab, &mut direct] {
        let approval = screen(l, 102, 34);
        assert!(
            approval.contains("python3 report.py") && approval.contains("仅允许这次"),
            "{approval}"
        );
        press(l, KeyCode::F(8));
        assert!(screen(l, 102, 34).contains("› 审核工具请求"));
        press(l, KeyCode::Esc);
        press(l, KeyCode::Char('y'));
        assert!(l.next_frame().is_some());
        l.advance();
        assert_eq!(l.replay.host.jobs[0].id, "job-17");
    }
}

#[test]
fn review_details_follow_new_calls_without_stepping_or_pausing_the_replay() {
    let mut lab = Lab::new(Some("review"), Some(1), 1).unwrap();
    press(&mut lab, KeyCode::Char(' '));
    let deadline = lab.replay.deadline.unwrap();
    details(&mut lab);
    assert_eq!(lab.replay.deadline, Some(deadline));
    let frame = lab
        .replay
        .scene()
        .steps
        .iter()
        .position(|s| {
            s.entry()
                .is_some_and(|e| e.kind == HistoryKind::ToolCall && e.details["tool"] == "run_js")
        })
        .unwrap()
        + 1;
    lab.replay.seek(frame);
    lab.replay.schedule();
    let running = screen(&mut lab, 155, 60);
    let title = running
        .lines()
        .find(|s| s.contains("定位耗时断言"))
        .unwrap();
    assert!(title.contains("执行中") && !title.contains('⌄'));
    assert!(lab.replay.view().motion.as_ref().unwrap().wake.is_some());
    assert!(!running.contains("F2 停止"));
    let narrow = screen(&mut lab, 72, 23);
    assert!(narrow.contains("Space 暂停") && narrow.contains("Ctrl+O 全部收起"));
    lab.replay.seek(frame + 1);
    lab.replay.schedule();
    assert_eq!(
        lab.replay.host.app.pane().activity(),
        crate::app::Activity::RunningTools
    );
    let working = screen(&mut lab, 155, 60);
    assert!(working.contains("正在执行工具"));
    press(&mut lab, KeyCode::Enter);
    assert!(lab.replay.deadline.is_some());
    lab.advance();
    assert_eq!(lab.replay.cursor, frame + 1);
    press(&mut lab, KeyCode::Char(' '));
    assert!(screen(&mut lab, 155, 60).contains("回放已暂停"));
    lab.replay.seek(usize::MAX);
    let full = screen(&mut lab, 155, 145);
    for text in [
        "tests/test_report.py:26",
        "provide exactly one",
        "matches.output_ref",
        "tools.read_file",
        "AssertionError: 600 > 500",
    ] {
        assert_eq!(full.matches(text).count(), 1, "{text}");
    }
    press(&mut lab, KeyCode::Char(' '));
    assert_eq!(lab.replay.cursor, 1);
    assert!(lab.replay.view().showing_details());
    details(&mut lab);
    assert!(lab.replay.deadline.is_some());
    lab.replay.seek(usize::MAX);
    let brief = screen(&mut lab, 155, 60);
    assert!(brief.contains("部分完成") && !brief.contains("matches.output_ref"));
    assert!(lab.next_frame().is_none());
}

#[test]
fn motion_ticks_are_local_and_the_user_can_interrupt_the_preview() {
    let mut lab = Lab::new(Some("motion"), None, 1).unwrap();
    let idle = screen(&mut lab, 110, 34);
    assert!(idle.contains("扫光") && idle.contains("run_js"));
    for key in ['1', '2', '3', '4'] {
        press(&mut lab, KeyCode::Char(key));
        assert_eq!(lab.replay.cursor, 1);
        while lab.replay.cursor < 3 {
            lab.replay.deadline = Some(Instant::now());
            lab.advance();
        }
        let running = screen(&mut lab, 110, 34);
        assert!(running.contains("执行中"));
        let view = lab.replay.view().motion.as_ref().unwrap();
        assert_eq!(view.wake.is_some(), key != '1');
        lab.advance();
        assert_eq!(lab.replay.cursor, 3);
        press(&mut lab, KeyCode::Char(' '));
        screen(&mut lab, 110, 34);
        assert!(lab.next_frame().is_none());
    }
    press(&mut lab, KeyCode::Char('1'));
    while lab.replay.cursor < 4 {
        lab.replay.deadline = Some(Instant::now());
        lab.advance();
    }
    let detail = screen(&mut lab, 146, 54);
    assert!(detail.contains("async function read") && detail.contains("+10.04 ms"));
    press(&mut lab, KeyCode::Enter);
    let closed = screen(&mut lab, 146, 54);
    assert!(!closed.contains("async function read"));
    assert!(lab.next_frame().is_none());
}
