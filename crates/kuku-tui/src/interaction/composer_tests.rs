use crossterm::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use kuku::config::ModelRef;
use kuku_client::{Action, HistoryKind, HistoryPage, OutputReference, Timing};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Modifier;
use serde_json::json;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, KeyboardFocus, Modal};
use crate::jobs::{Job, Update};
use crate::menu::{ChoiceKind, PickerKind};
use crate::setup::ThinkingDefaults;

use super::tests::{connected_app, insert_message, press};

fn load_model(app: &mut App, applied: Option<&str>, next: Option<&str>) {
    let selection = |effort| {
        json!({
            "connection": "fixture",
            "protocol": "openai-responses",
            "model": "gemini-4-neon",
            "context_window_tokens": 100_000,
            "max_output_tokens": 4_000,
            "settings": {"reasoning_effort": effort},
            "capabilities": {
                "reasoning_efforts": ["low", "medium", "high", "high", "max"],
                "profile": "openrouter",
                "service_tiers": ["priority", "provider-custom"],
                "service_tier_source": "model_list",
                "reasoning_default": {"value": "max", "source": "model_list"}
            },
            "tools": [],
        })
    };
    let config = |effort| json!({"connection":"fixture", "model":"gemini-4-neon", "reasoning_effort":effort});
    let snapshot = serde_json::from_value(json!({
        "session_id": app.active.session,
        "workspace": app.workspace,
        "cursor": 52,
        "pending": [],
        "session_costs":kuku_client::SessionCostSummary::default(), "agents": [],
        "selection": selection(applied.filter(|effort| *effort != "provider-default")),
        "pending_selection": next.map(|effort| selection(Some(effort))),
        "agent": {
            "address": app.active.agent,
            "creation_event_id": 1,
            "config": config(next.or(applied)),
            "active_config": next.map(|_| config(applied)),
            "status": "running",
            "turn": 10,
            "pending_inputs": 0,
            "execution_id": 52,
            "usage": {"model_requests":0,"unreported_requests":0},
        }
    }))
    .unwrap();
    app.update(Update::Loaded(
        app.selection(),
        Box::new(snapshot),
        HistoryPage {
            entries: Vec::new(),
            rewind_groups: Vec::new(),
            next_before: None,
        },
    ));
    app.update(Update::WatchConnected(app.selection()));
    app.effects.clear();
}

fn action_picker(app: &mut App, query: &str) {
    app.key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
    press(app, KeyCode::Char('/'));
    app.paste(query);
}

#[test]
fn picker_search_does_not_exit_on_a_description_or_a_pending_skill() {
    for (query, skill, key) in [
        ("learn", None, KeyCode::Enter),
        ("ex", Some("ex"), KeyCode::Enter),
        ("qui", Some("qui"), KeyCode::Enter),
        ("qt", Some("qt"), KeyCode::Enter),
        ("qt", Some("qt-tools"), KeyCode::Tab),
    ] {
        let mut app = connected_app();
        action_picker(&mut app, query);
        let Some(Modal::Picker(picker)) = &app.modal else {
            panic!("missing action menu")
        };
        let ticket = picker.ticket;
        press(&mut app, KeyCode::Enter);
        assert!(!app.quit && matches!(app.modal, Some(Modal::Picker(_))));

        let choices = skill
            .into_iter()
            .map(|name| {
                crate::menu::Choice::new(
                    format!("/skill:{name}"),
                    "Skill",
                    ChoiceKind::Skill(name.into()),
                )
            })
            .collect();
        app.update(Update::Found(ticket, Ok((choices, String::new()))));
        press(&mut app, key);
        assert!(!app.quit, "{query}");
        if let Some(name) = skill {
            assert_eq!(app.pane().draft.text(), format!("/skill:{name} "));
        }
    }
}

#[test]
fn picker_search_quit_requires_a_full_alias_or_explicit_selection() {
    for query in ["ex", "qui", "qt"] {
        for failed in [false, true] {
            let mut app = connected_app();
            action_picker(&mut app, query);
            let Some(Modal::Picker(picker)) = &app.modal else {
                panic!()
            };
            let ticket = picker.ticket;
            let result = if failed {
                Err(kuku_client::Error::Options("offline".into()))
            } else {
                Ok((Vec::new(), String::new()))
            };
            app.update(Update::Found(ticket, result));
            press(&mut app, KeyCode::Enter);
            assert!(
                !app.quit && matches!(app.modal, Some(Modal::Picker(_))),
                "{query}"
            );
        }
    }
    for query in ["quit", "exit", "q", "EXIT"] {
        let mut app = connected_app();
        action_picker(&mut app, query);
        press(&mut app, KeyCode::Enter);
        assert!(app.quit, "{query}");
    }
    let mut app = connected_app();
    action_picker(&mut app, "ex");
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!()
    };
    let ticket = picker.ticket;
    let skill = crate::menu::Choice::new("/skill:ex", "", ChoiceKind::Skill("ex".into()));
    app.update(Update::Found(ticket, Ok((vec![skill], String::new()))));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.quit);
}

#[test]
fn picker_search_failed_skill_lookup_preserves_selection_and_guards_tab() {
    let mut app = connected_app();
    action_picker(&mut app, "it");
    press(&mut app, KeyCode::Down);
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!()
    };
    let ticket = picker.ticket;
    assert!(matches!(
        picker.selected_choice(),
        Some(ChoiceKind::Command(crate::menu::CommandMenu::InputHistory))
    ));
    app.update(Update::Found(
        ticket,
        Err(kuku_client::Error::Options("offline".into())),
    ));
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.pane().draft.text(), "/input-history");

    let mut app = connected_app();
    action_picker(&mut app, "qt");
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!()
    };
    let ticket = picker.ticket;
    press(&mut app, KeyCode::Tab);
    assert!(app.pane().draft.text().is_empty());
    app.update(Update::Found(
        ticket,
        Err(kuku_client::Error::Options("offline".into())),
    ));
    press(&mut app, KeyCode::Tab);
    assert!(app.pane().draft.text().is_empty());
    assert!(matches!(app.modal, Some(Modal::Picker(_))));
}

#[test]
fn picker_search_strips_mixed_case_skill_prefix_before_request_and_ranking() {
    let mut app = connected_app();
    action_picker(&mut app, "sKiLl:KUKU-docs");
    let Some(Job::Find(ticket, crate::jobs::Search::Skills(query))) = app.effects.last() else {
        panic!("missing Skill request");
    };
    assert_eq!(query, "KUKU-docs");
    let skills = ["other", "kuku-docs"]
        .into_iter()
        .map(|name| {
            crate::menu::Choice::new(
                format!("/skill:{name}"),
                "kuku-docs",
                ChoiceKind::Skill(name.into()),
            )
        })
        .collect();
    app.update(Update::Found(*ticket, Ok((skills, String::new()))));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.pane().draft.text(), "/skill:kuku-docs ");
}

#[test]
fn picker_search_offline_edits_discard_results_and_retire_pending_requests() {
    for (kind, query, choice) in [
        (
            PickerKind::Paths(0..0),
            "docs",
            ChoiceKind::Path("docs".into()),
        ),
        (
            PickerKind::Commands,
            "/docs",
            ChoiceKind::Skill("docs".into()),
        ),
        (
            PickerKind::Sessions,
            "docs",
            ChoiceKind::Session {
                id: "docs".into(),
                title: "docs".into(),
                exists: true,
            },
        ),
    ] {
        for late in [false, true] {
            let mut app = connected_app();
            app.picker(kind.clone(), Vec::new());
            app.paste(query);
            let Some(Modal::Picker(picker)) = &app.modal else {
                panic!()
            };
            let ticket = picker.ticket;
            let result = || {
                Update::Found(
                    ticket,
                    Ok((
                        vec![crate::menu::Choice::new("docs", "", choice.clone())],
                        String::new(),
                    )),
                )
            };
            if !late {
                app.update(result());
                assert!(
                    matches!(&app.modal, Some(Modal::Picker(p)) if p.selected_choice().is_some())
                );
            }
            app.connection_problem = Some("offline".into());
            press(&mut app, KeyCode::Delete); // Already at the end of the query.
            assert!(matches!(&app.modal, Some(Modal::Picker(p)) if p.ticket == ticket));
            app.paste("zzz");
            if late {
                assert!(matches!(app.effects.last(), Some(Job::ClosePicker)));
                app.update(result());
            }
            let Some(Modal::Picker(picker)) = &app.modal else {
                panic!()
            };
            assert_ne!(picker.ticket, ticket);
            assert!(
                !picker.loading && picker.selected_choice().is_none(),
                "{kind:?}"
            );
            press(&mut app, KeyCode::Enter);
            assert!(matches!(app.modal, Some(Modal::Picker(_))));
            assert!(app.pane().draft.text().is_empty());
        }
    }
}

#[test]
fn picker_search_keeps_an_explicit_command_when_a_better_skill_arrives() {
    let mut app = connected_app();
    action_picker(&mut app, "mo");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!("missing action menu")
    };
    let ticket = picker.ticket;
    let skill = crate::menu::Choice::new("/skill:mo", "", ChoiceKind::Skill("mo".into()));
    app.update(Update::Found(ticket, Ok((vec![skill], String::new()))));
    let Some(Modal::Picker(picker)) = &app.modal else {
        panic!("missing action menu")
    };
    assert_eq!(picker.visible_choices()[0].label, "/skill:mo");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.pane().draft.text(), "/model");
}

fn frame(app: &mut App, width: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, 28)).unwrap();
    terminal
        .draw(|frame| crate::ui::render(frame, app))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn lines(buffer: &Buffer) -> Vec<String> {
    buffer
        .content
        .chunks(usize::from(buffer.area.width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect()
}

fn position(buffer: &Buffer, text: &str) -> (u16, u16) {
    lines(buffer)
        .iter()
        .enumerate()
        .find_map(|(row, line)| {
            line.find(text)
                .map(|index| (line[..index].width() as u16, row as u16))
        })
        .unwrap_or_else(|| panic!("Missing {text} in\n{}", lines(buffer).join("\n")))
}

#[test]
fn slash_deletion_closes_the_list_without_changing_the_draft() {
    let mut app = connected_app();
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('m'));
    press(&mut app, KeyCode::Backspace);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.query.text() == "/"));
    press(&mut app, KeyCode::Backspace);
    assert!(app.modal.is_none());
    press(&mut app, KeyCode::Char('n'));
    assert_eq!(app.pane().draft.text(), "n");

    action_picker(&mut app, "model");
    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Delete);
    assert!(app.modal.is_none());
    assert_eq!(app.pane().draft.text(), "n");
}

#[test]
fn failed_model_catalog_keeps_the_add_action_visible_and_clickable() {
    let mut app = connected_app();
    app.open_models();
    let Some(Modal::Picker(picker)) = &mut app.modal else {
        panic!()
    };
    picker.loading = false;
    picker.problem = Some("Cannot load models".into());
    for width in [96, 40] {
        let buffer = frame(&mut app, width);
        position(&buffer, "Cannot load models");
        let (x, y) = position(&buffer, "Alt+A Add");
        assert!(
            !lines(&buffer)
                .iter()
                .any(|line| line.contains("No matches"))
        );
        let Some(Modal::Picker(picker)) = &app.modal else {
            panic!()
        };
        assert!(
            picker
                .shortcuts
                .iter()
                .any(|(rect, _)| rect.contains((x, y).into()))
        );
    }
}

#[test]
fn command_and_model_lists_wrap_and_stay_above_the_composer() {
    let mut app = connected_app();
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Up);
    assert!(
        matches!(&app.modal, Some(Modal::Picker(picker)) if matches!(
            picker.selected_choice(), Some(crate::menu::ChoiceKind::Command(crate::menu::CommandMenu::Quit))
        ))
    );
    press(&mut app, KeyCode::Down);
    let buffer = frame(&mut app, 120);
    assert_eq!(
        position(&buffer, "Actions and Skills").1,
        position(&buffer, "Actions and Skills   /").1
    );
    assert!(lines(&buffer).iter().any(|line| line.contains("› /new")));
    press(&mut app, KeyCode::Esc);

    app.pane_mut().draft.set_text("keep this draft".into());
    app.open_models();
    let Some(Modal::Picker(p)) = &mut app.modal else {
        panic!()
    };
    assert!(p.visible_choices().is_empty());
    let model = serde_json::from_value(json!({"connection":"fixture","model":"one"})).unwrap();
    p.set_results(
        vec![crate::menu::Choice::new(
            "one",
            "fixture",
            ChoiceKind::ModelRoute {
                model: Box::new(model),
                current: true,
            },
        )],
        String::new(),
    );
    let buffer = frame(&mut app, 60);
    position(&buffer, "Alt+A Add");
    position(&buffer, "Alt+X Remove");
    assert_eq!(
        position(&buffer, "Model route").1,
        position(&buffer, "Search models…").1
    );
    assert!(position(&buffer, "Alt+D Default").1 < position(&buffer, "keep this draft").1);
    position(&buffer, "Alt+E Edit");
    let narrow = frame(&mut app, 36);
    position(&narrow, "Alt+D Default");
    position(&narrow, "Alt+E Edit");
    press(&mut app, KeyCode::Down);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.selected == 0));
}

#[test]
fn jobs_alias_preserves_arguments_through_completion_paste_and_execution() {
    let mut app = connected_app();
    app.pane_mut().exists = true;
    press(&mut app, KeyCode::Char('/'));
    for character in "job  cancel JOB-8".chars() {
        press(&mut app, KeyCode::Char(character));
    }
    press(&mut app, KeyCode::Tab);
    assert_eq!("/jobs  cancel JOB-8", app.pane().draft.text());
    assert!(app.modal.is_none());
    press(&mut app, KeyCode::Enter);
    let check_preview = |app: &mut App, id: &str| {
        assert!(
            matches!(app.effects.last(),Some(Job::Browse(_,s,crate::jobs::background::Request::Preview{key,..})) if s==&app.selection() && key.id==id)
        );
        press(app, KeyCode::Esc);
    };
    check_preview(&mut app, "JOB-8");
    assert!(app.alias_hint.is_none());

    app.paste("/job cancel JOB-9");
    press(&mut app, KeyCode::Enter);
    check_preview(&mut app, "JOB-9");
    assert_eq!("/job → /jobs", app.alias_hint.take().unwrap().text);
    app.paste("/job cancel JOB-10");
    press(&mut app, KeyCode::Enter);
    check_preview(&mut app, "JOB-10");
    assert!(app.alias_hint.is_none());

    app.effects.clear();
    app.paste("/job cancel");
    press(&mut app, KeyCode::Enter);
    assert_eq!("/job cancel", app.pane().draft.text());
    assert_eq!("Use /jobs or /jobs cancel <id>", app.notice.unwrap().text);
    assert!(app.effects.is_empty());
}

#[test]
fn bare_exit_words_only_open_local_confirmation_on_both_submit_keys() {
    for (text, modifiers) in [
        ("  exit  ", KeyModifiers::NONE),
        ("  quit ", KeyModifiers::ALT),
    ] {
        let mut app = connected_app();
        load_model(&mut app, Some("low"), None);
        app.paste(text);
        press(&mut app, KeyCode::Left);
        let cursor = app.pane().draft.cursor();
        app.key(KeyEvent::new(KeyCode::Enter, modifiers));
        assert!(matches!(app.modal, Some(Modal::ExitConfirmation)));
        app.key(KeyEvent {
            kind: KeyEventKind::Repeat,
            ..KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)
        });
        assert!(!app.quit);
        for width in [60, 120] {
            let buffer = frame(&mut app, width);
            let (x, y) = position(&buffer, "Exit kuku? Enter exit · Esc edit");
            assert_eq!(app.composer_area.x, x);
            assert_eq!(buffer[(x, y - 1)].bg, crate::theme::INPUT);
            assert_eq!(buffer[(x, y + 1)].bg, crate::theme::INPUT);
            assert!(y < app.composer_area.y && app.composer_area.y - y <= 5);
        }
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
        assert!(!app.quit);
        assert_eq!(text, app.pane().draft.text());
        assert_eq!(cursor, app.pane().draft.cursor());
        assert_eq!(Some(52), app.pane().execution());
        assert!(app.pending.is_empty() && app.effects.is_empty());

        app.key(KeyEvent::new(KeyCode::Enter, modifiers));
        press(&mut app, KeyCode::Enter);
        assert!(app.quit);
        assert!(app.pending.is_empty() && app.effects.is_empty());
    }
}

#[test]
fn exit_phrases_multiline_and_attached_input_still_submit() {
    for (text, attached) in [
        ("explain exit", false),
        ("quit\n# code", false),
        ("EXIT", false),
        ("/unrecognized", false),
        ("/quit with arguments", false),
        ("quit", true),
    ] {
        let mut app = connected_app();
        app.paste(text);
        if attached {
            app.pane_mut().value_attachments.push((
                "notes".into(),
                OutputReference {
                    id: "saved-notes".into(),
                    offset: 0,
                    bytes: 12,
                },
            ));
        }
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert!(
            matches!(app.effects.as_slice(), [Job::Save(command)]
            if matches!(&command.action, Action::Send { text: sent, timing: Timing::NextTurn, values, .. }
                if sent == text && values.len() == usize::from(attached))),
            "{text}"
        );
    }
    for alias in ["/quit", "/exit", "/q"] {
        let mut app = connected_app();
        app.paste(alias);
        press(&mut app, KeyCode::Enter);
        assert!(app.quit && app.modal.is_none());
        assert!(app.alias_hint.is_none());
        assert!(app.effects.is_empty());
    }
}

#[test]
fn submitting_previous_without_a_peer_protects_attached_values() {
    let mut app = connected_app();
    app.pane_mut().value_attachments.push((
        "notes".into(),
        OutputReference {
            id: "saved-notes".into(),
            offset: 0,
            bytes: 12,
        },
    ));
    let screen = Buffer::empty(ratatui::layout::Rect::default());
    app.event(Event::Paste("/previous".into()), &screen);
    let press = |app: &mut App, code| {
        app.event(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)), &screen);
    };
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert!(app.pane().draft.text().is_empty());
    assert!(app.guarded_draft());
    assert!(app.pending.is_empty());
    assert_eq!(app.pane().value_attachments.len(), 1);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(
        app.effects
            .iter()
            .any(|job| matches!(job, Job::Save(command)
        if matches!(&command.action, Action::Send { values, .. } if values.len() == 1)))
    );
}

#[test]
fn composer_lists_keep_alignment_draft_selection_and_reading_position() {
    for width in [60, 120] {
        let mut app = connected_app();
        load_model(&mut app, Some("low"), Some("medium"));
        for id in 1..30 {
            insert_message(
                &mut app,
                id,
                HistoryKind::Assistant,
                &format!("Reading line {id}"),
                Default::default(),
            );
        }
        app.paste("draft stays in place");
        press(&mut app, KeyCode::Left);
        let cursor = app.pane().draft.cursor();
        let baseline = frame(&mut app, width);
        assert!(
            lines(&baseline)
                .iter()
                .any(|line| line.contains("Running") && line.contains("Next Medium"))
        );
        app.scroll(-6);
        assert_eq!(KeyboardFocus::Transcript, app.pane().keyboard_focus);
        let anchor = app.pane().transcript.reading_anchor().cloned();
        assert!(anchor.is_some());
        let (column, row) = position(&baseline, "draft stays in place");
        let button = MouseButton::Left;
        for (kind, col) in [
            (MouseEventKind::Down(button), column),
            (MouseEventKind::Drag(button), column + 4),
        ] {
            app.event(
                Event::Mouse(MouseEvent {
                    kind,
                    column: col,
                    row,
                    modifiers: KeyModifiers::NONE,
                }),
                &baseline,
            );
        }
        action_picker(&mut app, "models");
        let suggestions = frame(&mut app, width);
        let label = lines(&suggestions)
            .into_iter()
            .find(|line| line.contains("› /model "))
            .unwrap();
        assert_eq!(
            (column, row),
            position(&suggestions, "draft stays in place")
        );
        assert_eq!(column, position(&suggestions, "› /model ").0);
        assert!(label.trim_end().width() <= 76 + usize::from(column));
        let menu_row = position(&suggestions, "Actions and Skills").1;
        let right = width - crate::theme::horizontal_gutter(width) - 1;
        assert_eq!(suggestions[(right, menu_row)].bg, crate::theme::INPUT);
        assert_eq!(suggestions[(right, row)].bg, crate::theme::INPUT);
        assert!(
            suggestions[(column, row)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        press(&mut app, KeyCode::Esc);

        action_picker(&mut app, "thinking");
        press(&mut app, KeyCode::Enter);
        let Some(Job::ThinkingDefaults(ticket, ..)) = app.effects.last() else {
            panic!("The inherited value must resolve without the Agent override");
        };
        app.update(Update::ThinkingDefaults(
            *ticket,
            ThinkingDefaults {
                inherited: Some(
                    serde_json::from_value::<kuku::ProviderSettings>(
                        json!({"reasoning_effort":"low"}),
                    )
                    .unwrap(),
                ),
                save: None,
            },
        ));
        press(&mut app, KeyCode::Down);
        let thinking = frame(&mut app, width);
        let text = lines(&thinking).join("\n");
        assert_eq!(column, position(&thinking, "Thinking · gemini-4-neon").0);
        assert_eq!(
            column + 2,
            position(&thinking, "Use default · Model default · Low").0
        );
        assert!(text.contains("Medium ✓ · Agent override"), "{text}");
        assert!(text.contains("Provider declares · Max"), "{text}");
        assert!(text.contains("gemini-4-neon low"), "{text}");
        assert!(
            text.contains("Thinking · gemini-4-neon · Next request"),
            "{text}"
        );
        assert_eq!(1, text.matches("High").count());
        press(&mut app, KeyCode::Char('d'));
        assert!(
            matches!(&app.modal, Some(Modal::Picker(picker)) if picker.kind == PickerKind::Thinking
            && picker.thinking.as_ref().is_some_and(|thinking| thinking.confirm.is_none()))
        );
        press(&mut app, KeyCode::Esc);

        assert_eq!(KeyboardFocus::Transcript, app.pane().keyboard_focus);
        assert_eq!(anchor.as_ref(), app.pane().transcript.reading_anchor());
        assert_eq!(cursor, app.pane().draft.cursor());
        assert_eq!("draft stays in place", app.pane().draft.text());
        assert!(app.pending.is_empty());
    }
}

#[test]
fn cycling_respects_pending_model_settings_and_changes_only_the_active_agent() {
    let mut app = connected_app();
    load_model(&mut app, Some("low"), Some("high"));
    app.paste("draft to keep");
    press(&mut app, KeyCode::Left);
    app.focus_history();
    let cursor = app.pane().draft.cursor();
    let cycle = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
    app.key(cycle);
    assert!(matches!(app.effects.as_slice(), [Job::Save(command)]
        if command.target == app.selection().target &&
        matches!(&command.action, Action::Configure { config }
            if config.reasoning_effort.as_deref() == Some("max") && config.connection.as_deref() == Some("fixture") && config.model.as_deref() == Some("gemini-4-neon"))));
    app.key(cycle);
    assert_eq!(1, app.effects.len());
    assert!(app.notice.is_none());
    assert_eq!(KeyboardFocus::Transcript, app.pane().keyboard_focus);
    assert_eq!(cursor, app.pane().draft.cursor());
    assert_eq!("draft to keep", app.pane().draft.text());
    assert_eq!(
        Some("low"),
        app.pane().effective_model_identity().unwrap().2
    );
}

#[test]
fn thinking_cycle_keeps_the_draft_route_and_other_cells_stable_until_it_resolves() {
    for width in [60, 120] {
        let workspace = std::path::PathBuf::from("/workspace");
        let mut app = App::new(workspace.clone(), None);
        app.update(Update::Connected {
            endpoint: "http://127.0.0.1:6789".into(),
            workspace,
        });
        app.complete_test_permissions();
        let version = app
            .effects
            .iter()
            .find_map(|effect| match effect {
                Job::Model(_, version) => Some(*version),
                _ => None,
            })
            .expect("initial model request");
        let model: kuku_client::ModelSelection = serde_json::from_value(json!({
            "connection": "fixture",
            "protocol": "openai-responses",
            "model": "gemini-4-neon",
            "context_window_tokens": 100_000,
            "settings": {"reasoning_effort": "low"},
            "capabilities": {"reasoning_efforts": ["low", "medium", "high"]}
        }))
        .unwrap();
        app.update(Update::DefaultModel(version, Ok(model.clone())));
        app.effects.clear();
        app.paste("keep this draft");
        let before = frame(&mut app, width);
        let cycle = KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL);
        app.key(cycle);
        app.key(cycle);
        let during = frame(&mut app, width);
        assert_eq!(before, during);
        let [Job::Model(config, version)] = app.effects.as_slice() else {
            panic!("Expected one in-flight model preview");
        };
        assert_eq!(config.reasoning_effort.as_deref(), Some("medium"));
        let mut model = model;
        model.settings.reasoning_effort = Some("medium".into());
        app.update(Update::DefaultModel(*version, Ok(model)));
        let after = frame(&mut app, width);
        let (x, y) = position(&before, "low");
        assert_eq!((x, y), position(&after, "medium"));
        assert_eq!(
            position(&before, "Ctrl+T think"),
            position(&after, "Ctrl+T think")
        );
        for (index, (previous, current)) in before.content.iter().zip(&after.content).enumerate() {
            let diff_x = (index % usize::from(width)) as u16;
            let diff_y = (index / usize::from(width)) as u16;
            if diff_y != y || !(x..x + 7).contains(&diff_x) {
                assert_eq!(previous, current, "changed cell at {diff_x},{diff_y}");
            }
        }
    }
}

#[test]
fn use_default_clears_a_legacy_override_without_reconfiguring_the_route() {
    let mut app = connected_app();
    load_model(&mut app, Some("provider-default"), None);
    app.open_thinking();
    let screen = frame(&mut app, 60);
    let text = lines(&screen).join("\n");
    assert!(text.contains("gemini-4-neon Default"), "{text}");
    assert!(text.contains("Current · Default"), "{text}");
    assert!(!text.contains("Provider default"), "{text}");
    app.effects.clear();
    press(&mut app, KeyCode::Enter);
    assert!(
        matches!(app.effects.as_slice(), [Job::Save(command), Job::ClosePicker]
        if matches!(&command.action, Action::Configure { config }
            if config.reasoning_effort.is_none() && config.connection.as_deref() == Some("fixture") && config.model.as_deref() == Some("gemini-4-neon")))
    );
}

#[test]
fn speed_uses_the_composer_and_applies_declared_tiers_without_probing() {
    let mut app = connected_app();
    load_model(&mut app, Some("high"), None);

    action_picker(&mut app, "speed");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker))
        if picker.kind == PickerKind::Speed && picker.kind.compact_list()));
    assert!(
        app.effects
            .iter()
            .all(|job| !matches!(job, Job::CustomSpeed(..)))
    );

    app.paste("provider-cu");
    press(&mut app, KeyCode::Tab);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker))
        if picker.query.text() == "provider-custom"));
    press(&mut app, KeyCode::Enter);
    assert!(
        app.effects
            .iter()
            .any(|job| matches!(job, Job::Save(command)
        if command.target.agent == "main"
        && matches!(&command.action, Action::Configure { config }
            if config.service_tier.as_deref() == Some("provider-custom")
            && config.reasoning_effort.as_deref() == Some("high"))))
    );
}

fn reviewer_speed_fixture() -> App {
    let mut app = connected_app();
    load_model(&mut app, Some("low"), None);
    let reviewer = crate::app::Address::new(app.active.session.clone(), "reviewer".into());
    app.select(reviewer, true, String::new());
    load_model(&mut app, Some("high"), None);
    let mut snapshot = app.pane().snapshot.clone().unwrap();
    snapshot.cursor += 1;
    snapshot.agent.config.service_tier = Some("priority".into());
    let model = snapshot.selection.as_mut().unwrap();
    model.model = "reviewer-model".into();
    model.connection = "reviewer-gateway".into();
    model.settings.service_tier = Some("priority".into());
    model.capabilities.service_tiers.push("ultrafast".into());
    app.update(Update::Refreshed(app.selection(), Ok(snapshot)));
    app.effects.clear();
    app
}

#[test]
fn picker_search_completes_real_tiers_before_follow_and_matches_declared_aliases() {
    for query in ["ft", "priority", "prio", "prty"] {
        let mut app = reviewer_speed_fixture();
        action_picker(&mut app, "service-tier");
        press(&mut app, KeyCode::Enter);
        app.paste(query);
        let Some(Modal::Picker(picker)) = &app.modal else {
            panic!("missing tier menu")
        };
        assert_eq!(picker.visible_choices()[0].label, "fast", "{query}");
        press(&mut app, KeyCode::Tab);
        assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.query.text() == "fast"));
        press(&mut app, KeyCode::Enter);
        assert!(
            app.effects
                .iter()
                .any(|job| matches!(job, Job::Save(command)
            if command.target.agent == "reviewer" && matches!(&command.action,
                Action::Configure { config } if config.service_tier.as_deref() == Some("fast")
                    && config.reasoning_effort.as_deref() == Some("high")))),
            "{query}"
        );
    }
    let mut app = reviewer_speed_fixture();
    app.open_speed(None);
    app.paste("pyt");
    assert!(matches!(&app.modal, Some(Modal::Picker(picker))
        if matches!(picker.selected_choice(),
            Some(ChoiceKind::Speed(crate::app::speed::SpeedAction::Custom(tier))) if tier == "pyt")));
}

#[test]
fn speed_commands_configure_the_selected_agent() {
    for (command, tier) in [
        ("speed", "ultrafast"),
        ("fast", "fast"),
        ("ultrafast", "ultrafast"),
        ("ultra", "ultrafast"),
        ("uf", "ultrafast"),
    ] {
        let mut app = reviewer_speed_fixture();
        action_picker(&mut app, command);
        press(&mut app, KeyCode::Enter);
        if command == "speed" {
            assert!(matches!(&app.modal, Some(Modal::Picker(picker))
                if picker.kind == PickerKind::Speed && picker.header == "reviewer · reviewer-model"));
            app.paste("uf");
            assert!(matches!(&app.modal, Some(Modal::Picker(picker))
                if matches!(picker.selected_choice(),
                    Some(ChoiceKind::Speed(crate::app::speed::SpeedAction::Apply(Some(ref tier))))
                    if tier == "ultrafast")));
            press(&mut app, KeyCode::Enter);
        }
        let mut changes = app.effects.iter().filter_map(|job| match job {
            Job::Save(command) => Some(command),
            _ => None,
        });
        let change = changes
            .next()
            .expect("selected Agent configuration command");
        assert_eq!(change.target.agent, "reviewer");
        assert!(matches!(&change.action, Action::Configure { config }
            if config.service_tier.as_deref() == Some(tier) && config.reasoning_effort.as_deref() == Some("high")));
        assert!(changes.next().is_none());
        assert!(!app.notice.as_ref().unwrap().text.contains("Cache may miss"));
    }
}

#[test]
fn custom_speed_can_be_saved_without_probing_and_then_applied() {
    use kuku::config::CustomServiceTier;

    use crate::setup::service_tier::{SpeedResult, SpeedWork};

    let mut app = connected_app();
    load_model(&mut app, Some("high"), None);
    action_picker(&mut app, "speed turbo");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker))
        if picker.kind == PickerKind::CustomSpeed && picker.kind.compact_list()));
    for width in [60, 120] {
        let buffer = frame(&mut app, width);
        let (text_x, heading_y) = position(&buffer, "Custom service tier");
        let (cursor_x, first_y) = position(&buffer, "› Probe and use");
        assert_eq!(text_x, cursor_x);
        assert_eq!(buffer[(text_x, heading_y - 1)].bg, crate::theme::INPUT);
        assert_eq!(buffer[(text_x, heading_y - 1)].symbol(), " ");
        assert_eq!(buffer[(cursor_x + 1, first_y)].bg, crate::theme::FOCUS);
        assert_eq!(buffer[(cursor_x + 1, first_y)].symbol(), " ");
        assert_eq!(buffer[(cursor_x - 1, first_y)].bg, crate::theme::FOCUS);
        assert_eq!(buffer[(cursor_x - 1, first_y)].symbol(), " ");
        assert_eq!(
            position(&buffer, "Skip probe and use"),
            (text_x + 2, first_y + 1)
        );
    }
    assert!(
        app.effects
            .iter()
            .all(|job| !matches!(job, Job::CustomSpeed(..)))
    );

    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let (ticket, target) = std::mem::take(&mut app.effects)
        .into_iter()
        .find_map(|job| match job {
            Job::CustomSpeed(
                ticket,
                target,
                SpeedWork::Save(tier, CustomServiceTier::Unverified),
            ) if tier == "turbo" => Some((ticket, target)),
            _ => None,
        })
        .expect("save without a probe");
    app.update(Update::SpeedFinished(
        ticket,
        target,
        Ok(SpeedResult::Saved("turbo".into())),
    ));
    assert!(app.effects.iter().any(|job| matches!(job, Job::Save(command)
        if matches!(&command.action, Action::Configure { config } if config.service_tier.as_deref() == Some("turbo")))));
}

fn model_route_choice(name: &str, current: bool) -> crate::menu::Choice {
    let model = serde_json::from_value(json!({"connection":"gateway", "model":name})).unwrap();
    crate::menu::Choice::new(
        name,
        "gateway",
        ChoiceKind::ModelRoute {
            model: Box::new(model),
            current,
        },
    )
}

#[test]
fn model_picker_search_keeps_every_character_before_and_after_catalog_arrival() {
    use crate::jobs::Search;

    for (early, pasted, query, expected) in [
        (true, false, "deepseek", "provider/deepseek"),
        (false, false, "ember", "ember-model"),
        (true, true, "quartz", "quartz-model"),
        (false, true, "provider/deepseek", "provider/deepseek"),
    ] {
        let mut app = connected_app();
        press(&mut app, KeyCode::Char('/'));
        app.paste("model");
        press(&mut app, KeyCode::Enter);
        let ticket = app
            .effects
            .iter()
            .find_map(|job| match job {
                Job::Find(ticket, Search::Models(_)) => Some(*ticket),
                _ => None,
            })
            .expect("model picker requests the catalog");
        app.effects.clear();

        let load_catalog = |app: &mut App| {
            app.update(Update::Found(
                ticket,
                Ok((
                    vec![
                        model_route_choice("quartz-model", true),
                        model_route_choice("provider/deepseek", false),
                        model_route_choice("ember-model", false),
                    ],
                    String::new(),
                )),
            ));
        };

        if !early {
            load_catalog(&mut app);
            assert!(matches!(&app.modal, Some(Modal::Picker(picker))
                if matches!(picker.selected_choice(), Some(ChoiceKind::ModelRoute { model, .. }) if model.model == "quartz-model")));
        }
        if pasted {
            app.paste(query);
        } else {
            let mut typed = String::new();
            for character in query.chars() {
                press(&mut app, KeyCode::Char(character));
                typed.push(character);
                assert!(matches!(&app.modal, Some(Modal::Picker(picker))
                    if picker.kind == PickerKind::Models && picker.query.text() == typed && picker.ticket == ticket));
            }
        }
        if early {
            assert!(matches!(&app.modal, Some(Modal::Picker(picker))
                if picker.loading && picker.query.text() == query && picker.ticket == ticket));
            load_catalog(&mut app);
        }
        assert!(matches!(&app.modal, Some(Modal::Picker(picker))
            if !picker.loading && picker.ticket == ticket && picker.query.text() == query
                && picker.visible_choices().len() == 1
                && matches!(picker.selected_choice(), Some(ChoiceKind::ModelRoute { model, .. }) if model.model == expected)));
        assert!(app.effects.is_empty());
        assert!(app.pane().config().model.is_none());
        assert!(app.model_editor.is_none());
        press(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none());
        assert!(app.pane().draft.text().is_empty());
    }
}

#[test]
fn model_picker_arrows_and_enter_switch_without_search() {
    let mut app = connected_app();
    app.pane_mut().draft.insert("Keep this draft");
    app.picker(
        PickerKind::Models,
        vec![
            model_route_choice("quartz-model", true),
            model_route_choice("ember-model", false),
        ],
    );
    press(&mut app, KeyCode::Up);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.selected == 1));
    press(&mut app, KeyCode::Down);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.selected == 0));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.modal.is_none());
    assert_eq!(app.pane().config().model.as_deref(), Some("ember-model"));
    assert_eq!(app.pane().draft.text(), "Keep this draft");
}

#[test]
fn model_picker_explicit_edit_action_uses_search_selection() {
    let mut app = connected_app();
    app.picker(
        PickerKind::Models,
        vec![model_route_choice("ember-model", false)],
    );
    press(&mut app, KeyCode::Char('e'));
    assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.query.text() == "e"));
    assert!(app.effects.is_empty());
    app.key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::ALT));
    assert!(matches!(app.effects.last(),
        Some(Job::OpenModelEditor(_, crate::setup::SetupIntent::Edit(route)))
        if route == &ModelRef::new("gateway", "ember-model")));
}

#[test]
fn model_picker_explicit_default_action_requires_confirmation() {
    let mut app = connected_app();
    app.picker(
        PickerKind::Models,
        vec![model_route_choice("provider/deep", false)],
    );
    press(&mut app, KeyCode::Char('d'));
    press(&mut app, KeyCode::Char('e'));
    assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.query.text() == "de"));
    assert!(app.effects.is_empty());

    app.key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::ALT));
    let (ticket, selection, route) = std::mem::take(&mut app.effects)
        .into_iter()
        .find_map(|job| match job {
            Job::PrepareDefault {
                ticket,
                selection,
                route,
                follow_current: false,
            } => Some((ticket, selection, route)),
            _ => None,
        })
        .expect("prepare the highlighted model as the new Session default");
    assert_eq!(ModelRef::new("gateway", "provider/deep"), route);

    app.pane_mut().draft.insert("Keep this draft");
    app.update(Update::PreparedDefault(
        ticket,
        selection.clone(),
        false,
        Ok(crate::model_default::test_plan(route)),
    ));
    assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.choice_count()==0));
    frame(&mut app, 100);
    assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.selected == 1));
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert!(
        app.effects
            .iter()
            .any(|job| matches!(job, Job::SaveDefault { .. }))
    );
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::Save(_) | Job::Model(..)))
    );
    app.update(Update::SavedDefault(ticket, selection, Ok(true)));
    assert_eq!(app.pane().draft.text(), "Keep this draft");
    assert!(app.pane().config().connection.is_none());
    assert!(app.pane().config().model.is_none());
}

#[test]
fn model_picker_aligns_details_and_fits_the_account_and_route_markers() {
    use crate::menu::{Choice, ChoiceKind};

    let mut app = connected_app();
    let route = |name, detail| {
        let model = serde_json::from_value(json!({"connection":"fixture", "model":name})).unwrap();
        Choice::new(
            name,
            detail,
            ChoiceKind::ModelRoute {
                model: Box::new(model),
                current: false,
            },
        )
    };
    app.picker(
        PickerKind::Models,
        vec![
            route(
                "gpt-6.2-sol",
                "ChatGPT · team-operations · ali***e@exa***.com · Current · Default",
            ),
            route("gpt-6.2-astra", "ChatGPT · other · sam***e@exa***.com"),
        ],
    );
    let screen = frame(&mut app, 94);
    assert_eq!(
        position(&screen, "ChatGPT · team-operations").0,
        position(&screen, "ChatGPT · other").0
    );
    position(&screen, "ali***e@exa***.com · Current · Default");
}

fn paste_fixture_image(app: &mut App) {
    app.paste_clipboard();
    let ticket = app.pane().clipboard_ticket.unwrap();
    let rgba = image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 120, 0, 0]));
    app.update(Update::ClipboardPasted(
        app.selection(),
        ticket,
        Ok(crate::clipboard::Pasted::Image(
            crate::clipboard::ClipboardImage {
                pixels: image::DynamicImage::ImageRgba8(rgba),
                encoded: None,
                transparent: true,
                source_dir: None,
            },
        )),
    ));
}

#[test]
fn attached_image_marker_is_colored_and_deleted_as_one_unit() {
    let mut app = connected_app();
    paste_fixture_image(&mut app);
    app.paste("[Image #1]");

    let screen = frame(&mut app, 100);
    let area = app.composer_area;
    for offset in 0..10 {
        assert_eq!(screen[(area.x + offset, area.y)].fg, crate::theme::ACCENT);
        assert_ne!(
            screen[(area.x + 11 + offset, area.y)].fg,
            crate::theme::ACCENT
        );
    }

    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.pane().draft.cursor(), "[Image #1]".len());
    press(&mut app, KeyCode::Backspace);
    assert_eq!(app.pane().draft.text(), " [Image #1]");
    assert!(app.pane().draft_images.is_empty());
}

#[test]
fn image_quality_defaults_to_compressed_and_tab_stops_auto_send() {
    use std::time::{Duration, Instant};

    for choose_original in [false, true] {
        let mut app = connected_app();
        paste_fixture_image(&mut app);
        app.effects.clear();
        assert_eq!(app.pane().draft.text().trim(), "[Image #1]");
        assert!(
            lines(&frame(&mut app, 100))
                .join("\n")
                .contains("1 image attached · Transparency kept")
        );
        press(&mut app, KeyCode::Enter);
        assert!(matches!(&app.modal, Some(Modal::Picker(picker))
            if picker.kind == PickerKind::Images && picker.selected == 0));
        let painted = lines(&frame(&mut app, 100)).join("\n");
        assert!(
            painted.contains("Compressed")
                && painted.contains("Original")
                && painted.contains("Auto in 3s")
        );
        let after = Instant::now() + Duration::from_secs(4);
        if choose_original {
            let screen = frame(&mut app, 100);
            app.event(
                Event::Key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)),
                &screen,
            );
            assert!(matches!(&app.modal, Some(Modal::Picker(picker)) if picker.selected == 1));
            assert!(!app.tick_image_countdown(after));
            press(&mut app, KeyCode::Enter);
        } else {
            assert!(app.tick_image_countdown(after));
        }
        assert!(app.effects.iter().any(|effect| matches!(effect,
            Job::EncodeImages(_, preparation) if preparation.original == choose_original)));
        assert_eq!(app.pane().draft.text().trim(), "[Image #1]");
    }
}

#[test]
fn terminal_paste_reads_images_on_empty_events_and_preserves_text() {
    use crate::clipboard::PasteSource;

    let mut app = connected_app();
    let screen = frame(&mut app, 100);
    app.event(Event::Paste("pasted text".into()), &screen);
    assert_eq!(app.pane().draft.text(), "pasted text");
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, Job::PasteClipboard(..)))
    );

    app.event(Event::Paste(String::new()), &screen);
    assert!(app.effects.iter().any(|job| matches!(
        job,
        Job::PasteClipboard(_, _, PasteSource::Clipboard { image_only: true })
    )));
    assert_eq!(app.pane().draft.text(), "pasted text");

    let mut app = connected_app();
    app.event(
        Event::Key(KeyEvent::new(
            KeyCode::Char('V'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        )),
        &screen,
    );
    assert!(app.effects.iter().any(|job| matches!(
        job,
        Job::PasteClipboard(_, _, PasteSource::Clipboard { image_only: false })
    )));
}
