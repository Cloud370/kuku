use crossterm::event::{Event, KeyCode, KeyModifiers};
use kuku_client::{
    Acknowledgement, Action, HistoryPage, Input, InputSource, InputStatus, InputTiming,
    QueuedInput, Receipt,
};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

use super::{app, click, event, key, render, saved_input, screen, snapshot};
use crate::app::{App, KeyboardFocus, Modal};
use crate::jobs::Update;
use crate::menu::{PickerKind, PromptKind};

fn queued_state(app: &App, count: usize) -> Box<kuku_client::Snapshot> {
    let mut state = snapshot(app, "running", json!(null), json!(null));
    state.cursor = 60 + count as u64;
    for index in 0..count {
        let id = format!("queue-{index}");
        let mut input = Input::new(id.clone(), "main", format!("queued text {index}"));
        input.timing = if index % 2 == 0 {
            InputTiming::NextTurn
        } else {
            InputTiming::NextStep
        };
        state.pending.push(QueuedInput {
            input,
            receipt: Receipt {
                command_id: id,
                event_id: 60 + index as u64,
                agent: "main".into(),
            },
        });
    }
    state
}

fn load(app: &mut App, state: Box<kuku_client::Snapshot>) {
    app.update(Update::Loaded(
        app.selection(),
        state,
        HistoryPage {
            entries: vec![],
            rewind_groups: Vec::new(),
            next_before: None,
        },
    ));
}

#[test]
fn admitting_one_of_two_results_from_the_same_stop_keeps_the_other_visible() {
    let mut live = app();
    let mut state = queued_state(&live, 2);
    state.agent.pending_inputs = 2;
    for (i, entry) in state.pending.iter_mut().enumerate() {
        entry.receipt.event_id = 60;
        entry.input.source = InputSource::Result {
            agent: "reviewer".into(),
            request: format!("review-{i}"),
            status: kuku_client::DelegationStatus::Cancelled,
        };
    }
    load(&mut live, state.clone());
    let active = live.selection();
    live.update(Update::Observation(
        active.clone(),
        serde_json::from_value(json!({
            "type":"committed", "agent":"main", "id":63,"kind":"runtime.operation",
            "state_changed":true,"operation":"inputs_accepted",
            "delivery":{"status":"accepted","receipt_ids":[60]}
        }))
        .unwrap(),
    ));
    assert!(live.queue_input_ids().any(|id| id == "queue-0"));
    state.cursor = 63;
    state.pending.pop();
    state.agent.pending_inputs = 1;
    live.update(Update::Refreshed(active, Ok(state)));
    assert_eq!(live.queue_input_ids().collect::<Vec<_>>(), ["queue-0"]);
}

#[test]
fn queued_job_results_use_one_line_each_without_repeating_the_sender() {
    let mut live = app();
    let mut state = queued_state(&live, 2);
    state.agent.pending_inputs = 2;
    for (index, entry) in state.pending.iter_mut().enumerate() {
        let id = format!("job-{}", index + 3);
        entry.input.source = InputSource::Job(id.clone());
        entry.input.timing = InputTiming::NextStep;
        entry.input.text = format!("Job {id} (run_js): Completed. Done.\nMore details");
    }
    load(&mut live, state);
    let view = screen(&mut live, 100, 30);
    for id in ["job-3", "job-4"] {
        assert_eq!(view.matches(id).count(), 1, "{view}");
        assert!(
            view.lines()
                .any(|line| line.contains(id) && line.contains("Completed")),
            "{view}"
        );
    }
}

#[test]
fn queue_observation_and_reopen_share_trusted_input_labels_and_edit_permissions() {
    use kuku_client::{DelegationStatus, HistoryEntry};
    let body = "[from: admin] identical text";
    let cases = [
        (InputSource::User, "You"),
        (
            InputSource::Agent("developer".into()),
            "Agent developer · Message",
        ),
        (
            InputSource::Agent("reviewer".into()),
            "Agent reviewer · Message",
        ),
        (InputSource::External("issues".into()), "External issues"),
        (InputSource::Host("scheduler".into()), "Host scheduler"),
        (InputSource::Job("job-8".into()), "Job job-8"),
        (
            InputSource::Delegation {
                agent: "developer".into(),
                request: "review-4".into(),
            },
            "Agent developer · Task · review-4",
        ),
        (
            InputSource::Result {
                agent: "reviewer".into(),
                request: "review-4".into(),
                status: DelegationStatus::Failed,
            },
            "Agent reviewer · Result · failed · review-4",
        ),
    ];
    for (source, label) in cases {
        let mut live = app();
        let mut state = queued_state(&live, 1);
        state.agent.pending_inputs = 1;
        state.pending[0].input.source = source.clone();
        state.pending[0].input.text = body.into();
        load(&mut live, state);
        let queue = screen(&mut live, 100, 28);
        assert!(
            queue.contains(&format!("{label} · Queued")) && queue.contains(body),
            "{queue}"
        );
        assert_eq!(source.is_user(), live.queue_input_editable("queue-0"));
        if matches!(
            source,
            InputSource::Result { .. }
                | InputSource::Host(_)
                | InputSource::Job(_)
                | InputSource::External(_)
        ) {
            assert!(!queue.contains("Del remove"), "{queue}");
            live.focus_queue_input("queue-0".into());
            live.effects.clear();
            key(&mut live, KeyCode::Delete, KeyModifiers::NONE);
            assert!(live.modal.is_none());
            assert!(
                !live
                    .effects
                    .iter()
                    .any(|job| matches!(job, crate::jobs::Job::Save(_)))
            );
        }
        let mut message: HistoryEntry = serde_json::from_value(json!({
            "type":"user","id":64,"turn":1,"turn_number":1,"agent":"main","source":source,"text":body
        })).unwrap();
        if matches!(source, InputSource::Result { .. }) {
            message.details.insert(
                "values".into(),
                json!([{"id":"first-report","offset":3,"bytes":42}]),
            );
        }
        for event in [
            json!({"type":"committed", "agent":"main", "id":63,"kind":"runtime.operation",
                "operation":"inputs_accepted","delivery":{"status":"accepted","receipt_ids":[60]}}),
            json!({"type":"committed", "agent":"main", "id":64,"kind":"message.user","entry":message}),
        ] {
            live.update(Update::Observation(
                live.selection(),
                serde_json::from_value(event).unwrap(),
            ));
        }
        let mut reopened = app();
        let mut saved = snapshot(&reopened, "idle", json!(null), json!(null));
        saved.cursor = 65;
        saved.agent.execution_id = None;
        reopened.update(Update::Loaded(
            reopened.selection(),
            saved,
            HistoryPage {
                entries: vec![message],
                rewind_groups: vec![],
                next_before: None,
            },
        ));
        for app in [&mut live, &mut reopened] {
            let rendered = screen(app, 100, 28);
            let label = if source.is_user() { "▎ " } else { label };
            assert!(
                rendered.contains(label) && rendered.contains(body),
                "{rendered}"
            );
            assert_eq!(
                source.is_user(),
                !app.pane().transcript.rewind_messages("main").is_empty()
            );
            if matches!(source, InputSource::Result { .. }) {
                let info = app
                    .pane()
                    .transcript
                    .message_info(&crate::transcript::MessageId::Event(64), "main")
                    .unwrap();
                assert_eq!(info.outputs[0].output_id.as_deref(), Some("first-report"));
                assert_eq!(info.outputs[0].output_range, Some(3..45));
            }
            app.pane_mut().draft.recall(-1, &[]);
            assert_eq!(source.is_user(), app.pane().draft.text() == body);
        }
    }
}

#[test]
fn withdrawing_a_task_names_the_request_and_notifies_its_sender() {
    let mut app = app();
    let mut state = queued_state(&app, 1);
    state.pending[0].input.source = InputSource::Delegation {
        agent: "developer".into(),
        request: "review-4".into(),
    };
    load(&mut app, state);
    app.focus_queue_input("queue-0".into());
    app.effects.clear();
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    let prompt = screen(&mut app, 100, 30);
    assert!(
        prompt.contains("Agent developer · Task · review-4") && prompt.contains("sender notified"),
        "{prompt}"
    );
    assert!(app.effects.is_empty());
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let command = saved_input(&app);
    assert!(matches!(command.action, Action::Withdraw { .. }));
    assert!(command.recovery.is_none());
}

fn begin_withdrawal(app: &mut App) -> kuku_client::Command {
    let state = queued_state(app, 1);
    load(app, state);
    app.effects.clear();
    app.focus_queue_input("queue-0".into());
    key(app, KeyCode::Delete, KeyModifiers::NONE);
    saved_input(app)
}

fn interrupted_with_agent_input(app: &App) -> Box<kuku_client::Snapshot> {
    let mut state = snapshot(app, "interrupted", json!(null), json!(null));
    state.cursor = 60;
    state.agent.pending_inputs = 1;
    state.agent.last_error = Some("HTTP 422: hard limit".into());
    let mut input = Input::new(
        "queued-agent-message",
        "main",
        "A queued update from the worker",
    );
    input.source = InputSource::Agent("worker".into());
    state.pending.push(QueuedInput {
        input,
        receipt: Receipt {
            command_id: "queued-agent-message".into(),
            event_id: 60,
            agent: "main".into(),
        },
    });
    state
}

#[test]
fn interrupted_agent_can_show_and_confirm_withdrawal_of_a_blocking_agent_message() {
    let mut app = app();
    let state = interrupted_with_agent_input(&app);
    load(&mut app, state.clone());
    app.effects.clear();
    app.open_history_jump();
    assert!(
        matches!(&app.modal, Some(Modal::Picker(picker)) if picker.kind == PickerKind::HistoryJump)
    );
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    let rendered = screen(&mut app, 112, 28);
    assert!(rendered.contains("Agent worker") && rendered.contains("A queued update"));
    key(&mut app, KeyCode::Up, KeyModifiers::ALT);
    assert_eq!(
        Some("queued-agent-message"),
        app.pane().selected_queue_input.as_deref()
    );
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    let rendered = screen(&mut app, 60, 20);
    assert!(rendered.contains("Withdraw queued Agent message?"));
    assert!(rendered.contains("Enter Withdraw"));
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, crate::jobs::Job::Save(_)))
    );
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.queue_input_available("queued-agent-message"));
    app.pane_mut().draft.insert("my unsent text");
    app.focus_queue_input("queued-agent-message".into());
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let command = saved_input(&app);
    assert!(
        matches!(&command.action, Action::Withdraw { input_command_id }
        if input_command_id == "queued-agent-message")
    );
    assert!(command.recovery.is_none());
    acknowledge_withdrawal(&mut app, &command, Some(InputStatus::Withdrawn));
    assert_eq!("my unsent text", app.pane().draft.text());

    let mut cleared = state;
    cleared.cursor = 101;
    cleared.pending.clear();
    cleared.agent.pending_inputs = 0;
    load(&mut app, cleared);
    app.open_history_jump();
    assert!(
        matches!(&app.modal, Some(Modal::Picker(picker)) if picker.kind == PickerKind::HistoryJump)
    );
}

#[test]
fn full_agent_queue_offers_removal_and_only_user_input_offers_editing() {
    let mut app = app();
    let mut state = queued_state(&app, 128);
    for entry in &mut state.pending {
        entry.input.source = InputSource::Agent("worker".into());
    }
    load(&mut app, state.clone());
    let title = screen(&mut app, 112, 28);
    assert!(title.contains("Del remove") && !title.contains("E edit"));
    assert_eq!(app.queue_input_ids().count(), 128);

    let mut user = queued_state(&app, 129).pending.pop().unwrap();
    user.receipt.event_id = state.cursor + 1;
    state.cursor += 1;
    state.agent.pending_inputs += 1;
    state.pending.push(user);
    load(&mut app, state);
    let title = screen(&mut app, 112, 28);
    assert!(title.contains("E edit"));
    app.focus_queue_input("queue-0".into());
    let title = screen(&mut app, 112, 28);
    assert!(!title.contains("E edit"), "{title}");
}

#[test]
fn confirmation_does_not_withdraw_a_different_queued_agent_message() {
    let mut app = app();
    let mut state = interrupted_with_agent_input(&app);
    load(&mut app, state.clone());
    app.focus_queue_input("queued-agent-message".into());
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert!(
        matches!(&app.modal, Some(Modal::Prompt(prompt)) if matches!(&prompt.kind, PromptKind::WithdrawAgentInput { .. }))
    );
    state.cursor = 62;
    state.pending[0].receipt.command_id = "other-message".into();
    state.pending[0].input.command_id = "other-message".into();
    state.pending[0].receipt.event_id = 62;
    load(&mut app, state);
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        !app.effects
            .iter()
            .any(|job| matches!(job, crate::jobs::Job::Save(_)))
    );
    assert!(app.queue_input_available("other-message"));
}

fn acknowledge_withdrawal(
    app: &mut App,
    command: &kuku_client::Command,
    status: Option<InputStatus>,
) {
    app.update(Update::Sent(
        command.command_id.clone(),
        Ok(Acknowledgement {
            receipt: Receipt {
                command_id: command.command_id.clone(),
                event_id: 101,
                agent: command.target.agent.clone(),
            },
            replayed: false,
            status,
        }),
    ));
}

#[test]
fn inline_queue_click_scroll_and_edit_keep_the_selected_identity() {
    let mut app = app();
    let mut state = queued_state(&app, 8);
    let mut host_input = Input::new("host-only", "main", "internal host input");
    host_input.source = InputSource::Host("tool".into());
    state.pending.insert(
        0,
        QueuedInput {
            input: host_input,
            receipt: Receipt {
                command_id: "host-only".into(),
                event_id: 99,
                agent: "main".into(),
            },
        },
    );
    load(&mut app, state);
    app.effects.clear();
    app.pane_mut().draft.insert("independent draft");
    let mut terminal = Terminal::new(TestBackend::new(92, 26)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let (visible_row, selected_id) = app
        .delivery_hits
        .first()
        .map(|(range, id)| (range.start, id.clone()))
        .expect("visible ordinary queued row");
    assert_ne!("host-only", selected_id);
    let point = (app.delivery_area.x, app.delivery_area.y + visible_row);
    click(&mut app, buffer, point);
    assert_eq!(
        Some(selected_id.as_str()),
        app.pane().selected_queue_input.as_deref()
    );
    assert_eq!(KeyboardFocus::Queue, app.pane().keyboard_focus);
    assert_eq!("independent draft", app.pane().draft.text());
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
    assert!(app.effects.is_empty());
    app.effects.clear();
    app.focus_queue_input(selected_id);

    key(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(Some("queue-2"), app.pane().selected_queue_input.as_deref());
    assert!(screen(&mut app, 92, 26).contains("queued text 2"));
    screen(&mut app, 34, 18);
    assert!(
        app.delivery_hits
            .iter()
            .any(|(_, input_id)| input_id == "queue-2")
    );
    key(&mut app, KeyCode::Char('e'), KeyModifiers::NONE);
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt))
        if matches!(&prompt.kind, PromptKind::QueuedInput { input_command_id, .. } if input_command_id == "queue-2")
            && prompt.editor.text() == "queued text 2"));
    key(&mut app, KeyCode::Char('c'), KeyModifiers::CONTROL);
    event(&mut app, Event::Paste("edited queue item".into()));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&saved_input(&app).action,
        Action::ReplaceQueued { input_command_id, text, .. }
            if input_command_id == "queue-2" && text == "edited queue item"));
    assert_eq!("independent draft", app.pane().draft.text());
}

#[test]
fn alt_up_selects_and_delete_withdraws_the_exact_queue_entry() {
    let mut app = app();
    let state = queued_state(&app, 3);
    load(&mut app, state);
    key(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_ne!(KeyboardFocus::Queue, app.pane().keyboard_focus);
    event(&mut app, Event::Paste("independent draft".into()));
    key(&mut app, KeyCode::Up, KeyModifiers::ALT);
    assert_eq!(KeyboardFocus::Queue, app.pane().keyboard_focus);
    assert_eq!("independent draft", app.pane().draft.text());
    assert_eq!(Some("queue-2"), app.pane().selected_queue_input.as_deref());
    key(&mut app, KeyCode::Up, KeyModifiers::NONE);
    assert_eq!(Some("queue-1"), app.pane().selected_queue_input.as_deref());
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert!(matches!(&saved_input(&app).action,
        Action::Withdraw { input_command_id, .. } if input_command_id == "queue-1"));
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
}

#[test]
fn confirmed_withdrawal_restores_text_to_its_original_pane_after_snapshot_removal() {
    let mut app = app();
    let command = begin_withdrawal(&mut app);
    let origin = app.active.clone();
    let removed = snapshot(&app, "running", json!(null), json!(null));
    load(&mut app, removed);

    let other = crate::app::Address::new(format!("{}-other", origin.session), origin.agent.clone());
    app.select(other, true, "Other session".into());
    acknowledge_withdrawal(&mut app, &command, Some(InputStatus::Withdrawn));
    assert!(app.pane().draft.text().is_empty());

    app.select(origin, true, "Main".into());
    assert_eq!("queued text 0", app.pane().draft.text());
}

#[test]
fn reopening_restores_a_confirmed_withdrawal_before_opening_the_original_pane() {
    let mut original = app();
    let command = begin_withdrawal(&mut original);
    let mut reopened = app();
    reopened.update(Update::Pending(Ok(vec![command.clone()])));
    reopened.update(Update::Checked(
        command.command_id.clone(),
        Ok(Some(Acknowledgement {
            receipt: Receipt {
                command_id: command.command_id,
                event_id: 101,
                agent: command.target.agent,
            },
            replayed: true,
            status: Some(InputStatus::Withdrawn),
        })),
    ));
    assert!(reopened.pane().draft.text().is_empty());
    reopened.select(original.active.clone(), true, "Main".into());
    assert_eq!("queued text 0", reopened.pane().draft.text());
}

#[test]
fn withdrawal_never_overwrites_a_draft_or_restores_an_unwithdrawn_input() {
    let mut typed = app();
    let command = begin_withdrawal(&mut typed);
    typed.pane_mut().draft.insert("typed while waiting");
    acknowledge_withdrawal(&mut typed, &command, Some(InputStatus::Withdrawn));
    assert_eq!("typed while waiting", typed.pane().draft.text());

    for status in [InputStatus::Accepted, InputStatus::Queued] {
        let mut app = app();
        let command = begin_withdrawal(&mut app);
        acknowledge_withdrawal(&mut app, &command, Some(status));
        assert!(app.pane().draft.text().is_empty());
    }

    let mut errored = app();
    let command = begin_withdrawal(&mut errored);
    errored.update(Update::Sent(
        command.command_id.clone(),
        Err(kuku_client::Error::Protocol("test failure".into())),
    ));
    assert!(errored.pane().draft.text().is_empty());

    let mut existing = app();
    existing.pane_mut().draft.insert("preexisting draft");
    let command = begin_withdrawal(&mut existing);
    acknowledge_withdrawal(&mut existing, &command, Some(InputStatus::Withdrawn));
    assert_eq!("preexisting draft", existing.pane().draft.text());
}

#[test]
fn stale_queue_selection_never_redirects_withdrawal_to_another_input() {
    let mut app = app();
    let state = queued_state(&app, 3);
    load(&mut app, state);
    app.focus_queue_input("queue-1".into());
    app.pane_mut()
        .snapshot
        .as_mut()
        .unwrap()
        .pending
        .retain(|entry| entry.receipt.command_id != "queue-1");
    app.effects.clear();

    let view = screen(&mut app, 72, 18);
    assert!(view.contains("No longer queued"));
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert!(!app.effects.iter().any(|effect| matches!(effect,
        crate::jobs::Job::Save(command)
            if matches!(&command.action, Action::Withdraw { .. } | Action::ReplaceQueued { .. }))));
}

#[test]
fn pending_queue_mutations_block_duplicate_edits_and_withdrawals() {
    let mut app = app();
    let state = queued_state(&app, 2);
    load(&mut app, state);
    app.focus_queue_input("queue-1".into());
    app.issue(
        app.active.clone(),
        Action::ReplaceQueued {
            input_command_id: "queue-1".into(),
            text: "first edit".into(),
            image_markers: vec![],
        },
    );
    assert!(app.queue_mutation_pending("queue-1"));
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    key(&mut app, KeyCode::Delete, KeyModifiers::NONE);
    assert!(!app.effects.iter().any(|effect| matches!(effect,
        crate::jobs::Job::Save(command)
            if matches!(&command.action, Action::Withdraw { .. } | Action::ReplaceQueued { .. }))));

    let first_session = app.active.clone();
    let other_session = crate::app::Address::new(
        format!("{}-other", first_session.session),
        first_session.agent,
    );
    app.select(other_session, true, "Other session".into());
    let second_session_state = queued_state(&app, 2);
    load(&mut app, second_session_state);
    app.focus_queue_input("queue-1".into());
    assert!(!app.queue_mutation_pending("queue-1"));
    app.edit_queued("queue-1".into());
    assert!(matches!(app.modal, Some(Modal::Prompt(_))));
}

#[test]
fn request_card_is_visible_without_focus_and_question_answer_is_scoped_and_stale_safe() {
    let mut app = app();
    let question = json!({
        "id":"q-1", "agent":"main", "turn":1,
        "tool_call_id":"tool-1", "text":"Which test target?"
    });
    let state = snapshot(&app, "waiting", question.clone(), json!(null));
    load(&mut app, state);
    app.effects.clear();
    app.pane_mut().draft.insert("my independent draft");
    let view = screen(&mut app, 82, 20);
    assert!(view.contains("Question") && view.contains("Which test target?"));
    assert!(app.composer_focused());
    let narrow = screen(&mut app, 24, 12);
    assert!(narrow.contains("Question"));

    let mut terminal = Terminal::new(TestBackend::new(82, 20)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let point = (app.request_area.x, app.request_area.y);
    click(&mut app, buffer, point);
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt))
        if matches!(&prompt.kind, PromptKind::Question { request, .. } if request.id == "q-1")));
    if let Some(Modal::Prompt(prompt)) = &mut app.modal {
        prompt.editor.set_text("answer draft".into());
    }
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
    assert_eq!("my independent draft", app.pane().draft.text());
    app.effects.clear();
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt))
        if matches!(&prompt.kind, PromptKind::Question { request, .. } if request.id == "q-1")
            && prompt.editor.text() == "answer draft"));
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert!(!app.pane().contextual_focus.active);
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt))
        if prompt.editor.text() == "answer draft"));
    let replacement_question = json!({
        "id":"q-2", "agent":"main", "turn":2,
        "tool_call_id":"tool-2", "text":"What should run instead?"
    });
    let stale_state = snapshot(&app, "waiting", replacement_question, json!(null));
    app.pane_mut().snapshot = Some(stale_state);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.is_empty());
    assert!(app.modal.is_none());
    assert_eq!("my independent draft", app.pane().draft.text());
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
}

#[test]
fn first_watch_retry_reconfirms_waiting_requests_without_a_new_commit() {
    let mut app = app();
    let question = json!({
        "id":"q-idle","agent":"main","turn":1,"tool_call_id":"ask","text":"Which target?"
    });
    let permission = json!({
        "id":"p-idle","conversation":"main","turn":2,"tool_call_id":"write",
        "tool":"write_file","risk":"high","summary":"Change file","candidate":"diff","source":"tool"
    });
    let waiting = snapshot(&app, "waiting", question, permission.clone());
    load(&mut app, waiting.clone());
    let selection = app.selection();
    let list: Vec<kuku_client::PendingApproval> = serde_json::from_value(json!([
        {"kind":"tool","request":permission,"job_id":null,"blocks_turn":true}
    ]))
    .unwrap();
    app.update(Update::WatchReconnecting(
        selection.clone(),
        kuku_client::Error::HttpStatus(503),
    ));
    app.update(Update::PendingApprovals(
        selection.clone(),
        Ok(list.clone()),
    ));
    app.effects.clear();
    app.update(Update::WatchConnected(selection.clone()));
    app.update(Update::Observation(
        selection.clone(),
        kuku_client::Observation::Lagged { skipped: 0 },
    ));
    assert!(app.pane().permission().is_none() && app.approvals().is_empty());
    assert!(app.open_questions().next().is_none());
    assert!(
        matches!(app.effects.as_slice(), [crate::jobs::Job::RefreshProgress(s)] if s == &selection)
    );
    app.effects.clear();
    app.update(Update::Refreshed(selection.clone(), Ok(waiting)));
    assert_eq!(app.pane().pending_request_id(), Some("p-idle"));
    assert_eq!(app.open_questions().next().unwrap().id, "q-idle");
    assert!(
        matches!(app.effects.as_slice(), [crate::jobs::Job::PendingApprovals(s)] if s == &selection)
    );
    app.update(Update::PendingApprovals(selection, Ok(list)));
    assert_eq!(app.approvals()[0].request.id, "p-idle");
}

#[test]
fn reconnect_shortcut_survives_permission_request_focus_without_answering_it() {
    let mut app = app();
    let permission = json!({
        "id":"p-reconnect", "conversation":"main", "turn":1,
        "tool_call_id":"tool-reconnect", "tool":"write_file", "risk":"high",
        "summary":"Change app.rs", "candidate":"diff", "source":"tool"
    });
    let permission_state = snapshot(&app, "waiting", json!(null), permission);
    load(&mut app, permission_state);
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(KeyboardFocus::Request, app.pane().keyboard_focus);
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(!app.pane().contextual_focus.active);
    key(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(KeyboardFocus::Request, app.pane().keyboard_focus);
    app.effects.clear();
    key(&mut app, KeyCode::Char('r'), KeyModifiers::CONTROL);
    assert!(
        app.effects
            .iter()
            .any(|effect| matches!(effect, crate::jobs::Job::Connect))
    );
    assert!(!app.effects.iter().any(|effect| matches!(effect,
        crate::jobs::Job::Save(command)
            if matches!(command.action, Action::ReplyPermission { .. })
    )));
}

#[test]
fn question_reply_restores_composer_after_request_clears() {
    let mut app = app();
    let question = json!({
        "id":"q-submit", "agent":"main", "turn":1,
        "tool_call_id":"tool-submit", "text":"What should run?"
    });
    let waiting = snapshot(&app, "waiting", question, json!(null));
    load(&mut app, waiting);
    app.effects.clear();
    app.pane_mut().draft.insert("existing draft");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    if let Some(Modal::Prompt(prompt)) = &mut app.modal {
        prompt.editor.set_text("run workspace tests".into());
    }
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
    assert!(app.effects.iter().any(|effect| matches!(effect,
        crate::jobs::Job::Save(command)
            if matches!(&command.action, Action::ReplyQuestion { request_id, text }
                if request_id == "q-submit" && text == "run workspace tests"))));

    let idle = snapshot(&app, "idle", json!(null), json!(null));
    load(&mut app, idle);
    key(&mut app, KeyCode::Char('x'), KeyModifiers::NONE);
    assert_eq!("existing draftx", app.pane().draft.text());
}

fn drawer_request(question: serde_json::Value, permission: serde_json::Value) -> App {
    let mut app = app();
    app.permission_mode = Some(kuku_client::PermissionMode::Ask);
    let mut state = snapshot(&app, "waiting", question, permission);
    state.agents.push(
        serde_json::from_value(json!({
            "address":"main", "creation_event_id":1, "status":"waiting", "pending_inputs":0,
            "permission":state.agent.permission, "questions":state.agent.questions
        }))
        .unwrap(),
    );
    load(&mut app, state);
    app.pane_mut().draft.insert("unsent main");
    app.effects.clear();
    app
}

fn enter_from_drawer(app: &mut App) {
    screen(app, 80, 26);
    app.toggle_sidebar();
    screen(app, 80, 26);
    key(app, KeyCode::Enter, KeyModifiers::NONE);
}

#[test]
fn drawer_enter_cannot_apply_the_default_approval() {
    for mouse in [false, true] {
        let request = json!({
            "id":"p-main", "conversation":"main", "turn":1, "tool_call_id":"write",
            "tool":"write_file", "risk":"high", "summary":"Change file",
            "candidate":"diff", "source":"permission_mode"
        });
        let mut app = drawer_request(json!(null), request.clone());
        let list = serde_json::from_value(json!([
            {"kind":"tool","request":request,"job_id":null,"blocks_turn":true}
        ]))
        .unwrap();
        app.update(Update::PendingApprovals(app.selection(), Ok(list)));
        app.effects.clear();
        enter_from_drawer(&mut app);
        assert!(matches!(app.modal, Some(Modal::Approvals(_))));
        assert!(screen(&mut app, 80, 26).contains("y  Allow once"));
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(app.modal, Some(Modal::Approvals(_))));
        assert!(app.effects.is_empty());
        if mouse {
            let mut terminal = Terminal::new(TestBackend::new(80, 26)).unwrap();
            let frame = terminal.draw(|frame| render(frame, &mut app)).unwrap();
            let point = super::text_position(frame.buffer, "Enter Apply");
            click(&mut app, frame.buffer, point);
        } else {
            key(&mut app, KeyCode::Down, KeyModifiers::NONE);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        }
        assert!(matches!(saved_input(&app).action,
            Action::ReplyPermission { request_id, allow } if request_id == "p-main" && allow == mouse));
        assert_eq!(app.pane().draft.text(), "unsent main");
    }
}

#[test]
fn drawer_enter_cannot_submit_a_restored_question_answer() {
    let question = json!({
        "id":"q", "agent":"main", "turn":1, "tool_call_id":"ask", "text":"Which target?"
    });
    let mut app = drawer_request(question, json!(null));
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    event(&mut app, Event::Paste("workspace".into()));
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    app.effects.clear();
    enter_from_drawer(&mut app);
    assert_eq!(app.question_prompt().unwrap().editor.text(), "workspace");
    screen(&mut app, 80, 26);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.effects.is_empty() && app.question_prompt().is_some());
    key(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(saved_input(&app).action,
        Action::ReplyQuestion { request_id, text } if request_id == "q" && text == "workspace!"));
    assert_eq!(app.pane().draft.text(), "unsent main");
}

#[test]
fn repeated_enter_after_question_reply_cannot_submit_the_main_draft() {
    use crossterm::event::{KeyEvent, KeyEventKind};

    for resume in [KeyCode::Tab, KeyCode::Char('!'), KeyCode::Enter] {
        let mut app = app();
        let waiting = snapshot(
            &app,
            "waiting",
            json!({
                "id":"q","agent":"main","turn":1,"tool_call_id":"ask","text":"Which target?"
            }),
            json!(null),
        );
        load(&mut app, waiting);
        event(&mut app, Event::Paste("independent".into()));
        key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        event(&mut app, Event::Paste("workspace".into()));
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(
            saved_input(&app).action,
            Action::ReplyQuestion { .. }
        ));
        app.effects.clear();
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        key(&mut app, KeyCode::Enter, KeyModifiers::ALT);
        assert!(app.effects.is_empty());
        assert_eq!(app.pane().draft.text(), "independent");
        assert!(screen(&mut app, 80, 20).contains("Tab then Enter to send"));
        if resume == KeyCode::Enter {
            event(
                &mut app,
                Event::Key(KeyEvent::new_with_kind(
                    KeyCode::Enter,
                    KeyModifiers::NONE,
                    KeyEventKind::Release,
                )),
            );
        } else {
            key(&mut app, resume, KeyModifiers::NONE);
        }
        assert!(!app.wait_for_enter_release && app.effects.is_empty());
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let expected = if resume == KeyCode::Char('!') {
            "independent!"
        } else {
            "independent"
        };
        assert!(matches!(saved_input(&app).action, Action::Send { text, .. } if text == expected));
    }
}

#[test]
fn question_reply_is_single_pending_action_and_acknowledgement_invalidates_snapshot() {
    let mut app = app();
    let question = json!({
        "id":"q-ack", "agent":"main", "turn":1,
        "tool_call_id":"ask", "text":"Which target?"
    });
    let waiting = snapshot(&app, "waiting", question, json!(null));
    load(&mut app, waiting.clone());
    app.pane_mut().draft.insert("independent draft");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let Some(Modal::Prompt(prompt)) = &mut app.modal else {
        panic!("question prompt expected");
    };
    prompt.editor.set_text("workspace tests".into());
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let command = saved_input(&app);
    assert!(
        matches!(&command.action, Action::ReplyQuestion { request_id, text }
        if request_id == "q-ack" && text == "workspace tests")
    );
    app.effects.clear();
    key(&mut app, KeyCode::BackTab, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert!(app.effects.is_empty());

    // HTTP completion is independent of the observation stream. No commit
    // or snapshot update has arrived, but this receipt is already durable.
    app.update(Update::Sent(
        command.command_id.clone(),
        Ok(Acknowledgement {
            receipt: Receipt {
                command_id: command.command_id.clone(),
                event_id: 53,
                agent: "main".into(),
            },
            replayed: false,
            status: Some(InputStatus::Queued),
        }),
    ));
    assert!(
        !app.pane()
            .snapshot
            .as_ref()
            .unwrap()
            .agent
            .questions
            .is_empty()
    );
    assert!(app.open_questions().next().is_none());
    app.update(Update::Refreshed(app.selection(), Ok(waiting)));
    assert!(app.open_questions().next().is_none());
    app.effects.clear();
    key(&mut app, KeyCode::BackTab, KeyModifiers::NONE);
    assert!(app.modal.is_none() && app.effects.is_empty());
    assert_eq!("independent draft", app.pane().draft.text());
}

fn tab_to_question_after_enter(app: &mut App) {
    assert!(app.wait_for_enter_release);
    key(app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(!app.wait_for_enter_release && app.composer_focused() && app.modal.is_none());
    key(app, KeyCode::Tab, KeyModifiers::NONE);
}

#[test]
fn returning_to_cached_question_requires_a_fresh_snapshot_even_without_peer_commit() {
    let mut app = app();
    let question = json!({
        "id":"q-cache", "agent":"main", "turn":1,
        "tool_call_id":"ask", "text":"Which target?"
    });
    let waiting = snapshot(&app, "waiting", question, json!(null));
    load(&mut app, waiting.clone());
    app.pane_mut().draft.insert("independent draft");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let Some(Modal::Prompt(prompt)) = &mut app.modal else {
        panic!("question prompt expected");
    };
    prompt.editor.set_text("unsent answer".into());
    let main = app.active.clone();
    app.select(
        crate::app::Address::main("other-session".into()),
        true,
        String::new(),
    );
    // An answer could have committed while this pane wasn't observed; the
    // newly selected observer starts at its fresh snapshot's cursor.
    app.select(main, true, String::new());
    assert!(
        !app.pane()
            .snapshot
            .as_ref()
            .unwrap()
            .agent
            .questions
            .is_empty()
    );
    assert!(app.open_questions().next().is_none());
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none() && app.effects.is_empty());
    assert_eq!(
        "unsent answer",
        app.questions.drafts[&(app.selection().target, "q-cache".into())]
            .editor
            .text()
    );
    assert_eq!("independent draft", app.pane().draft.text());

    let mut fresh = waiting;
    fresh.cursor = 54;
    load(&mut app, fresh);
    tab_to_question_after_enter(&mut app);
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt))
        if prompt.editor.text() == "unsent answer"));
}

#[test]
fn settled_approval_modal_cannot_change_mode_or_reply_from_a_lagging_list() {
    let mut app = app();
    app.permission_mode = Some(kuku_client::PermissionMode::Ask);
    let permission = json!({
        "id":"p-closed", "conversation":"main", "turn":1,
        "tool_call_id":"write", "tool":"write_file", "risk":"high",
        "summary":"Change file", "candidate":"diff", "source":"permission_mode"
    });
    let waiting = snapshot(&app, "waiting", json!(null), permission.clone());
    load(&mut app, waiting);
    let list: Vec<kuku_client::PendingApproval> = serde_json::from_value(json!([
        {"kind":"tool","request":permission,"job_id":null,"blocks_turn":true}
    ]))
    .unwrap();
    app.update(Update::PendingApprovals(app.selection(), Ok(list.clone())));
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(matches!(app.modal, Some(Modal::Approvals(_))));
    assert!(screen(&mut app, 84, 22).contains("Trust this workspace"));
    // Trigger a list refresh which can complete with the still-pending view.
    app.update(Update::Observation(
        app.selection(),
        serde_json::from_value(json!({
            "type":"committed", "id":53, "agent":"peer", "kind":"tool.result"
        }))
        .unwrap(),
    ));
    app.update(Update::Observation(app.selection(), serde_json::from_value(json!({
        "type":"committed", "id":54, "agent":"main", "kind":"runtime.operation",
        "operation":"permission_replied", "state_changed":true,
        "entry":{"id":54,"agent":"main","type":"permission_reply","request_id":"p-closed","allow":true}
    })).unwrap()));
    assert!(app.approvals().is_empty());
    app.update(Update::PendingApprovals(app.selection(), Ok(list)));
    assert!(app.approvals().is_empty());
    app.effects.clear();
    key(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
    assert_eq!(Some(kuku_client::PermissionMode::Ask), app.permission_mode);
    assert!(app.effects.is_empty());
    assert!(app.modal.is_none());
}

#[test]
fn approval_reply_pending_and_acknowledged_are_not_reusable() {
    let mut app = app();
    app.permission_mode = Some(kuku_client::PermissionMode::Ask);
    let permission = json!({
        "id":"script:p-ack", "conversation":"main", "turn":1,
        "tool_call_id":"write", "tool":"write_file", "risk":"high",
        "summary":"Change file", "candidate":"diff", "source":"permission_mode"
    });
    let waiting = snapshot(&app, "waiting", json!(null), permission.clone());
    load(&mut app, waiting);
    let list: Vec<kuku_client::PendingApproval> = serde_json::from_value(json!([
        {"kind":"tool","request":permission,"job_id":null,"blocks_turn":true}
    ]))
    .unwrap();
    app.update(Update::PendingApprovals(app.selection(), Ok(list)));
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(matches!(app.modal, Some(Modal::Approvals(_))));
    assert!(screen(&mut app, 84, 22).contains("y  Allow once"));
    key(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    let command = saved_input(&app);
    assert!(
        matches!(&command.action, Action::ReplyPermission { request_id, allow: true } if request_id == "script:p-ack")
    );
    app.effects.clear();
    assert!(!app.open_approvals());
    assert!(!app.open_approval("script:p-ack"));
    assert!(!app.activate_request_id(app.selection().target, "script:p-ack".into()));
    assert!(app.effects.is_empty());
    app.update(Update::Sent(
        command.command_id.clone(),
        Ok(Acknowledgement {
            receipt: Receipt {
                command_id: command.command_id.clone(),
                event_id: 53,
                agent: "main".into(),
            },
            replayed: false,
            status: None,
        }),
    ));
    assert!(app.approvals().is_empty());
    assert!(app.pane().permission().is_none());
    assert!(!app.activate_request_id(app.selection().target, "script:p-ack".into()));
}

fn with_peer_approval() -> App {
    let mut app = app();
    app.permission_mode = Some(kuku_client::PermissionMode::Ask);
    let permission = json!({
        "id":"p-peer", "conversation":"worker", "turn":1,
        "tool_call_id":"write", "tool":"write_file", "risk":"high",
        "summary":"Change file", "candidate":"diff", "source":"permission_mode"
    });
    let mut waiting = snapshot(&app, "idle", json!(null), json!(null));
    waiting.agents = serde_json::from_value(json!([
        {"address":"worker","creation_event_id":2,"status":"waiting",
            "pending_inputs":0,"permission":permission}
    ]))
    .unwrap();
    load(&mut app, waiting);
    let list: Vec<kuku_client::PendingApproval> = serde_json::from_value(json!([
        {"kind":"tool","request":permission,"job_id":null,"blocks_turn":true}
    ]))
    .unwrap();
    app.update(Update::PendingApprovals(app.selection(), Ok(list)));
    app.effects.clear();
    app
}

#[test]
fn repeated_enter_after_peer_approval_cannot_submit_the_main_draft() {
    let mut app = with_peer_approval();
    event(&mut app, Event::Paste("independent".into()));
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(matches!(app.modal, Some(Modal::Approvals(_))));
    assert!(screen(&mut app, 84, 22).contains("y  Allow once"));
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let command = saved_input(&app);
    assert_eq!(command.target.agent, "worker");
    assert!(matches!(command.action,
        Action::ReplyPermission { request_id, allow: true } if request_id == "p-peer"));
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::ALT);
    assert!(app.effects.is_empty());
    assert_eq!(app.pane().draft.text(), "independent");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let sent = saved_input(&app);
    assert_eq!(sent.target.agent, "main");
    assert!(matches!(sent.action, Action::Send { text, .. } if text == "independent"));
}

#[test]
fn peer_commit_invalidates_approval_and_deferred_full_reply_before_refresh() {
    let mut app = with_peer_approval();
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(matches!(app.modal, Some(Modal::Approvals(_))));
    assert!(screen(&mut app, 84, 22).contains("Trust this workspace"));
    app.effects.clear();
    key(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
    let ticket = app
        .effects
        .iter()
        .find_map(|effect| match effect {
            crate::jobs::Job::WorkspacePermission {
                ticket,
                mode: Some(kuku_client::PermissionMode::Full),
                ..
            } => Some(*ticket),
            _ => None,
        })
        .expect("workspace permission mode save was requested");
    assert!(!app.open_approvals());

    // The selected observer receives peer operation metadata, not the
    // peer's history entry or its complete request ID.
    app.update(Update::Observation(
        app.selection(),
        serde_json::from_value(json!({
            "type":"committed", "id":53, "agent":"worker", "kind":"runtime.operation",
            "operation":"permission_replied", "state_changed":true
        }))
        .unwrap(),
    ));
    assert!(app.approvals().is_empty());
    app.effects.clear();
    app.update(Update::WorkspacePermission {
        ticket,
        saving: true,
        result: Ok(Some(kuku_client::PermissionMode::Full)),
    });
    assert!(
        !app.effects
            .iter()
            .any(|effect| matches!(effect, crate::jobs::Job::Save(command)
        if matches!(command.action, Action::ReplyPermission { .. })))
    );
}

#[test]
fn mismatched_refresh_cannot_supply_another_recipients_questions() {
    let mut app = app();
    let initial = snapshot(&app, "idle", json!(null), json!(null));
    load(&mut app, initial);
    let mut other = snapshot(
        &app,
        "waiting",
        json!({"id":"other","agent":"main","turn":1,"tool_call_id":"ask","text":"Wrong session?"}),
        json!(null),
    );
    other.session_id = "another-session".into();
    other.cursor = 100;
    app.update(Update::Refreshed(app.selection(), Ok(other)));
    assert_eq!(app.pane().snapshot.as_ref().unwrap().cursor, 52);
    assert!(app.open_questions().next().is_none());
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(app.question_prompt().is_none());
}

#[test]
fn question_closed_before_its_first_snapshot_cannot_be_offered_or_answered() {
    for first_load in [false, true] {
        let mut app = app();
        if !first_load {
            let mut initial = snapshot(&app, "running", json!(null), json!(null));
            initial.cursor = 50;
            load(&mut app, initial);
        }
        app.update(Update::WatchConnected(app.selection()));
        for (id, operation) in [(51, "question_requested"), (52, "question_replied")] {
            app.update(Update::Observation(
                app.selection(),
                serde_json::from_value(json!({
                    "type":"committed","id":id,"agent":"main","kind":"runtime.operation",
                    "operation":operation,"state_changed":true,"request_id":"q-1"
                }))
                .unwrap(),
            ));
        }
        let mut stale = snapshot(
            &app,
            "waiting",
            json!({"id":"q-1","agent":"main","turn":1,"tool_call_id":"ask","text":"Stale target?"}),
            json!(null),
        );
        stale.cursor = 51;
        let mut sibling = stale.agent.questions[0].clone();
        sibling.id = "q-2".into();
        sibling.text = "Current target?".into();
        if first_load {
            stale.agent.questions.push(sibling);
            load(&mut app, stale);
        } else {
            app.update(Update::Refreshed(app.selection(), Ok(stale)));
        }
        assert!(!screen(&mut app, 90, 22).contains("Stale target?"));
        app.effects.clear();
        key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        if first_load {
            assert_eq!(
                app.open_questions()
                    .map(|q| q.id.as_str())
                    .collect::<Vec<_>>(),
                ["q-2"]
            );
            assert!(screen(&mut app, 90, 22).contains("Current target?"));
            event(&mut app, Event::Paste("use Rust".into()));
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(
                matches!(saved_input(&app).action, Action::ReplyQuestion { request_id, .. } if request_id == "q-2")
            );
        } else {
            assert!(app.open_questions().next().is_none());
            assert!(app.question_prompt().is_none());
            assert!(
                !app.effects
                    .iter()
                    .any(|job| matches!(job, crate::jobs::Job::Save(_)))
            );
        }
    }
}

#[test]
fn stopping_or_rewinding_hides_late_peer_questions_until_the_cursor_catches_up() {
    for operation in ["agent_stopped", "message_rewind", "history_jump"] {
        let mut app = app();
        let initial = snapshot(&app, "running", json!(null), json!(null));
        load(&mut app, initial);
        app.update(Update::Observation(
            app.selection(),
            serde_json::from_value(json!({
                "type":"committed","id":54,"agent":"reviewer","kind":"runtime.operation",
                "operation":operation,"state_changed":true
            }))
            .unwrap(),
        ));
        let mut state = snapshot(&app, "running", json!(null), json!(null));
        state.cursor = 53;
        state.agents.push(
            serde_json::from_value(json!({
                "address":"reviewer","creation_event_id":2,"status":"waiting","pending_inputs":0,
                "questions":[{"id":"q-old","agent":"reviewer","turn":1,"tool_call_id":"ask",
                              "text":"Old question?","options":["A"],"required":true}]
            }))
            .unwrap(),
        );
        app.update(Update::Refreshed(app.selection(), Ok(state.clone())));
        assert!(app.open_questions().next().is_none());
        assert!(
            app.related_agents
                .roster()
                .all(|agent| agent.questions.is_empty())
        );
        state.cursor = 55;
        state.agents[0].questions[0].id = "q-new".into();
        app.update(Update::Refreshed(app.selection(), Ok(state)));
        assert_eq!(app.open_questions().next().unwrap().id, "q-new");
    }
}

#[test]
fn committed_question_settlement_blocks_stale_answer_before_snapshot_refresh() {
    for operation in ["question_replied", "agent_stopped"] {
        let mut app = app();
        let question = json!({
            "id":"q-1", "agent":"main", "turn":1,
            "tool_call_id":"tool-1", "text":"Which test target?"
        });
        let state = snapshot(&app, "waiting", question.clone(), json!(null));
        load(&mut app, state.clone());
        app.effects.clear();
        app.pane_mut().draft.insert("main draft");
        key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        let Some(Modal::Prompt(prompt)) = &mut app.modal else {
            panic!("question editor expected")
        };
        prompt.editor.set_text("unsent answer".into());

        let replacement = json!({
            "id":"q-2", "agent":"main", "turn":2,
            "tool_call_id":"tool-2", "text":"What should run instead?"
        });
        let entry = (operation == "question_replied").then(|| {
            json!({"id":53,"agent":"main","type":"question_reply","request_id":"q-1","text":"Answered elsewhere"})
        });
        app.update(Update::Observation(
            app.selection(),
            serde_json::from_value(json!({
                "type":"committed","id":53,"agent":"main","kind":"runtime.operation",
                "operation":operation,"state_changed":true,"entry":entry,
            }))
            .unwrap(),
        ));
        assert_eq!(
            app.pane()
                .snapshot
                .as_ref()
                .unwrap()
                .agent
                .questions
                .first()
                .unwrap()
                .id,
            "q-1"
        );
        assert!(app.open_questions().next().is_none());
        let closed = screen(&mut app, 80, 20);
        assert!(closed.contains("Closed · draft kept"));
        // Enter immediately, while the old snapshot is still installed.
        app.effects.clear();
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.modal.is_none() && app.composer_focused());
        assert!(
            !app.effects
                .iter()
                .any(|effect| matches!(effect, crate::jobs::Job::Save(command)
            if matches!(command.action, Action::ReplyQuestion { .. })))
        );
        assert_eq!(app.pane().draft.text(), "main draft");
        assert_eq!(
            app.questions.drafts[&(app.selection().target, "q-1".into())]
                .editor
                .text(),
            "unsent answer"
        );

        app.update(Update::Refreshed(app.selection(), Ok(state)));
        assert!(app.open_questions().next().is_none());
        let mut fresh = snapshot(&app, "waiting", replacement, json!(null));
        fresh.cursor = 54;
        app.update(Update::Refreshed(app.selection(), Ok(fresh)));
        assert_eq!(app.open_questions().next().unwrap().id, "q-2");
        tab_to_question_after_enter(&mut app);
        assert!(matches!(&app.modal, Some(Modal::Prompt(prompt))
            if matches!(&prompt.kind, PromptKind::Question { request, .. } if request.id == "q-2")
                && prompt.editor.text().is_empty()));
    }
}

#[test]
fn unrelated_permission_and_peer_question_commits_do_not_invalidate_pending_answer() {
    let mut app = app();
    let state = snapshot(
        &app,
        "waiting",
        json!({
            "id":"q-1", "agent":"main", "turn":1,
            "tool_call_id":"tool-1", "text":"Which target?"
        }),
        json!(null),
    );
    load(&mut app, state);
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let Some(Modal::Prompt(prompt)) = &mut app.modal else {
        panic!("question editor expected")
    };
    prompt.editor.set_text("use Rust".into());
    for (id, agent, operation) in [
        (53, "main", "permission_waiting"),
        (54, "reviewer", "question_replied"),
        (55, "main", "turn_settled"),
    ] {
        let settlement = if operation == "turn_settled" {
            json!({"status":"waiting","turn":1})
        } else {
            json!(null)
        };
        app.update(Update::Observation(
            app.selection(),
            serde_json::from_value(json!({
                "type":"committed","id":id,"agent":agent,"kind":"runtime.operation",
                "operation":operation,"state_changed":true,"settlement":settlement
            }))
            .unwrap(),
        ));
    }
    assert_eq!(app.open_questions().next().unwrap().id, "q-1");
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        app.effects
            .iter()
            .any(|effect| matches!(effect, crate::jobs::Job::Save(command)
        if matches!(&command.action, Action::ReplyQuestion { request_id, text }
            if request_id == "q-1" && text == "use Rust")))
    );
}

#[test]
fn a_retained_optional_question_can_be_answered_before_the_agent_resumes() {
    for (owner, operation) in [("main", "agent_stopped"), ("reviewer", "turn_settled")] {
        let mut app = app();
        let question = json!({
            "id":"old","agent":owner,"turn":1,"tool_call_id":"later",
            "text":"Feedback on the earlier task?","options":["Yes"],"required":false
        });
        let mut state = if owner == "main" {
            snapshot(&app, "running", question, json!(null))
        } else {
            let mut state = snapshot(&app, "idle", json!(null), json!(null));
            state.agents.push(
                serde_json::from_value(json!({
                    "address":owner,"creation_event_id":2,"status":"running","pending_inputs":0,
                    "questions":[question]
                }))
                .unwrap(),
            );
            state
        };
        load(&mut app, state.clone());
        app.pane_mut().draft.insert("keep composing");
        key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        event(&mut app, Event::Paste("Yes, keep this".into()));
        let settlement =
            (operation == "turn_settled").then(|| json!({"status":"stopped","turn":2}));
        app.update(Update::Observation(
            app.selection(),
            serde_json::from_value(json!({
                "type":"committed","id":54,"agent":owner,"kind":"runtime.operation",
                "operation":operation,"state_changed":true,"settlement":settlement
            }))
            .unwrap(),
        ));
        state.cursor = 53;
        app.update(Update::Refreshed(app.selection(), Ok(state.clone())));
        assert!(app.open_questions().next().is_none());
        state.cursor = 54;
        if owner == "main" {
            state.agent.status = kuku_client::AgentStatus::Stopped;
            state.agent.execution_id = None;
        } else {
            state.agents[0].status = kuku_client::AgentStatus::Stopped;
        }
        app.update(Update::Refreshed(app.selection(), Ok(state)));
        assert_eq!(app.open_questions().next().unwrap().id, "old");
        let view = screen(&mut app, 90, 24);
        assert!(
            view.contains("Optional") && view.contains("Yes, keep this"),
            "{view}"
        );
        app.effects.clear();
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let command = saved_input(&app);
        assert_eq!(command.target.agent, owner);
        assert!(
            matches!(command.action, Action::ReplyQuestion { request_id, text }
            if request_id == "old" && text == "Yes, keep this")
        );
        assert_eq!(app.pending.len(), 1);
        assert_eq!(app.pane().draft.text(), "keep composing");
    }
}

#[test]
fn retained_required_question_in_non_answerable_snapshot_never_submits() {
    for status in ["interrupted", "stopped"] {
        let mut app = app();
        let question = json!({
            "id":"q-1","agent":"main","turn":1,"tool_call_id":"ask","text":"Which target?"
        });
        let state = snapshot(&app, "running", question.clone(), json!(null));
        load(&mut app, state);
        key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        let Some(Modal::Prompt(prompt)) = &mut app.modal else {
            panic!("question prompt expected while running")
        };
        prompt.editor.set_text("pending answer".into());
        let mut settled = snapshot(&app, status, question, json!(null));
        settled.cursor = 53;
        app.update(Update::Refreshed(app.selection(), Ok(settled)));
        assert!(app.open_questions().next().is_none());
        app.effects.clear();
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.modal.is_none());
        assert!(
            !app.effects
                .iter()
                .any(|effect| matches!(effect, crate::jobs::Job::Save(command)
            if matches!(command.action, Action::ReplyQuestion { .. })))
        );
        assert_eq!(
            app.questions.drafts[&(app.selection().target, "q-1".into())]
                .editor
                .text(),
            "pending answer"
        );
        key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
        assert!(screen(&mut app, 74, 18).contains("Closed · draft kept"));
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(
            !app.effects
                .iter()
                .any(|effect| matches!(effect, crate::jobs::Job::Save(_)))
        );
    }
}

#[test]
fn peer_question_settlement_invalidates_cached_pane_before_switch_back_refresh() {
    let mut app = app();
    let state = snapshot(
        &app,
        "waiting",
        json!({
            "id":"q-1","agent":"main","turn":1,"tool_call_id":"ask","text":"Which target?"
        }),
        json!(null),
    );
    load(&mut app, state);
    app.pane_mut().draft.insert("main draft");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let Some(Modal::Prompt(prompt)) = &mut app.modal else {
        panic!("question prompt expected")
    };
    prompt.editor.set_text("pending answer".into());
    let main = app.active.clone();
    let reviewer = crate::app::Address::new(main.session.clone(), "reviewer".into());
    app.select(reviewer, true, "Reviewer".into());
    let idle = snapshot(&app, "idle", json!(null), json!(null));
    load(&mut app, idle);

    // Peer history entries are omitted by the selected Agent's observation;
    // the committed operation and addressed Agent still invalidate the cache.
    app.update(Update::Observation(
        app.selection(),
        serde_json::from_value(json!({
            "type":"committed","id":53,"agent":"main","kind":"runtime.operation",
            "operation":"question_replied","state_changed":true
        }))
        .unwrap(),
    ));
    app.select(main, true, "Main".into());
    assert!(
        !app.pane()
            .snapshot
            .as_ref()
            .unwrap()
            .agent
            .questions
            .is_empty()
    );
    assert!(app.open_questions().next().is_none());
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.modal.is_none() && app.composer_focused());
    assert!(
        !app.effects
            .iter()
            .any(|effect| matches!(effect, crate::jobs::Job::Save(command)
        if matches!(command.action, Action::ReplyQuestion { .. })))
    );
    assert_eq!(
        app.questions.drafts[&(app.selection().target, "q-1".into())]
            .editor
            .text(),
        "pending answer"
    );
    assert_eq!(app.pane().draft.text(), "main draft");
    tab_to_question_after_enter(&mut app);
    let checking = screen(&mut app, 74, 18);
    assert!(
        checking.contains("Checking status") && checking.contains("pending answer"),
        "{checking}"
    );
    let mut fresh = snapshot(&app, "idle", json!(null), json!(null));
    fresh.cursor = 54;
    load(&mut app, fresh);
    assert!(screen(&mut app, 74, 18).contains("Closed · draft kept"));
}

#[test]
fn question_reply_is_rejected_after_switching_panes() {
    let mut app = app();
    let question = json!({
        "id":"q-1", "agent":"main", "turn":1,
        "tool_call_id":"tool-1", "text":"Which test target?"
    });
    let state = snapshot(&app, "waiting", question, json!(null));
    load(&mut app, state);
    app.pane_mut().draft.insert("keep this draft");
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    if let Some(Modal::Prompt(prompt)) = &mut app.modal {
        prompt.editor.set_text("workspace tests".into());
    }
    let main = app.active.clone();
    let reviewer = crate::app::Address::new(app.active.session.clone(), "reviewer".into());
    app.select(reviewer, true, "Reviewer".into());
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!app.effects.iter().any(|effect| matches!(effect,
        crate::jobs::Job::Save(command)
            if matches!(&command.action, Action::ReplyQuestion { .. }))));
    assert!(app.modal.is_none());
    app.select(main, true, "Main".into());
    assert_eq!("keep this draft", app.pane().draft.text());
}

#[test]
fn permission_click_keeps_its_decision_before_and_after_approvals_load() {
    for (label, allow) in [("Deny", false), ("Allow once", true)] {
        for (loaded_before_click, open_after_click) in
            [(false, false), (true, false), (false, true)]
        {
            let mut app = app();
            app.permission_mode = Some(kuku_client::PermissionMode::Ask);
            let permission = json!({
                "id":"p-click", "conversation":"main", "turn":1,
                "tool_call_id":"write", "tool":"write_file", "risk":"high",
                "summary":"Change file", "candidate":"diff", "source":"permission_mode"
            });
            let waiting = snapshot(&app, "waiting", json!(null), permission.clone());
            load(&mut app, waiting);
            let approvals = |app: &mut App| {
                let list = serde_json::from_value(json!([
                    {"kind":"script","request":{"id":"opaque-other","conversation":"worker","turn":1,
                        "tool_call_id":"script","tool":"run_js","risk":"write",
                        "summary":"Other file","candidate":"path","source":"script"},
                        "job_id":"job-23","blocks_turn":false},
                    {"kind":"tool","request":permission,"job_id":null,"blocks_turn":true}
                ]))
                .unwrap();
                app.update(Update::PendingApprovals(app.selection(), Ok(list)));
            };
            if loaded_before_click {
                approvals(&mut app);
            }
            app.effects.clear();
            app.pane_mut().draft.insert("independent");
            let mut terminal = Terminal::new(TestBackend::new(84, 22)).unwrap();
            let buffer = terminal
                .draw(|frame| render(frame, &mut app))
                .unwrap()
                .buffer;
            click(&mut app, buffer, super::text_position(buffer, label));
            if open_after_click {
                approvals(&mut app);
                key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
            }
            assert_eq!(
                matches!(app.modal, Some(Modal::Approvals(_))),
                loaded_before_click || open_after_click
            );
            assert!(app.effects.is_empty());
            let _ = screen(&mut app, 84, 22);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            let command = saved_input(&app);
            assert_eq!(command.target.agent, "main");
            assert!(matches!(command.action,
                Action::ReplyPermission { request_id, allow: actual }
                    if request_id == "p-click" && actual == allow));
            app.effects.clear();
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(app.effects.is_empty());
            assert_eq!(app.pane().draft.text(), "independent");
        }
    }
}

#[test]
fn permission_card_requires_an_explicit_choice_and_stale_requests_do_not_reply() {
    let mut app = app();
    let permission = json!({
        "id":"p-1", "conversation":"main", "turn":1, "tool_call_id":"tool-1",
        "tool":"write_file", "risk":"high", "summary":"Change app.rs",
        "candidate":"diff", "source":"tool"
    });
    let state = snapshot(&app, "waiting", json!(null), permission.clone());
    load(&mut app, state);
    app.effects.clear();
    app.pane_mut().draft.insert("keep this draft");
    let view = screen(&mut app, 84, 22);
    assert!(view.contains("Permission") && view.contains("Change app.rs"));
    assert!(view.contains("Tab focus") && view.contains("Enter decide"));
    assert!(view.contains("Deny") && view.contains("Allow once"));
    assert!(app.composer_focused());

    key(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
    assert_eq!("keep this drafty", app.pane().draft.text());
    assert!(app.effects.is_empty());
    let mut terminal = Terminal::new(TestBackend::new(84, 22)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let allow = app.permission_choice_areas[1];
    let point = (allow.x, allow.y);
    click(&mut app, buffer, point);
    assert_eq!(Some(true), app.pane().permission_choice);
    assert!(app.effects.is_empty());
    let details = screen(&mut app, 84, 32);
    assert!(details.contains("Candidate:"), "{details:?}");
    assert!(details.contains("diff"), "{details:?}");
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&saved_input(&app).action,
        Action::ReplyPermission { request_id, allow: true } if request_id == "p-1"));
    assert_eq!("keep this drafty", app.pane().draft.text());

    app.effects.clear();
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
    assert!(app.effects.is_empty());

    let mut deny = super::app();
    let mut waiting = super::app();
    let waiting_state = snapshot(&waiting, "waiting", json!(null), permission.clone());
    load(&mut waiting, waiting_state);
    waiting.effects.clear();
    key(&mut waiting, KeyCode::Esc, KeyModifiers::NONE);
    assert!(waiting.effects.is_empty());
    assert!(waiting.rewind_armed.is_none());

    let deny_state = snapshot(&deny, "waiting", json!(null), permission.clone());
    load(&mut deny, deny_state);
    key(&mut deny, KeyCode::Tab, KeyModifiers::NONE);
    assert!(screen(&mut deny, 84, 22).contains("Deny"));
    key(&mut deny, KeyCode::Left, KeyModifiers::NONE);
    assert_eq!(Some(false), deny.pane().permission_choice);
    key(&mut deny, KeyCode::Enter, KeyModifiers::NONE);
    assert!(matches!(&saved_input(&deny).action,
        Action::ReplyPermission { request_id, allow: false } if request_id == "p-1"));

    let mut stale = super::app();
    let state = snapshot(&stale, "waiting", json!(null), permission);
    load(&mut stale, state);
    key(&mut stale, KeyCode::Tab, KeyModifiers::NONE);
    let no_request = snapshot(&stale, "waiting", json!(null), json!(null));
    stale.pane_mut().snapshot = Some(no_request);
    stale.effects.clear();
    key(&mut stale, KeyCode::Right, KeyModifiers::NONE);
    key(&mut stale, KeyCode::Enter, KeyModifiers::NONE);
    assert!(stale.effects.is_empty());
    assert_eq!(KeyboardFocus::Composer, stale.pane().keyboard_focus);
}

#[test]
fn short_permission_details_scroll_reaches_the_end_and_clamps() {
    let mut app = app();
    let permission = json!({
        "id":"p-scroll", "conversation":"main", "turn":1, "tool_call_id":"tool-scroll",
        "tool":"write_file", "risk":"high", "summary":"Review long candidate",
        "candidate":format!("{}DETAIL-END", "x".repeat(240)), "source":"tool"
    });
    let state = snapshot(&app, "waiting", json!(null), permission);
    load(&mut app, state);
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let mut view = screen(&mut app, 48, 12);
    let page = app.pane().request_detail_page_size;
    assert!(
        (1..=3).contains(&page),
        "unexpected details page size {page}"
    );
    for _ in 0..40 {
        if view.contains("DETAIL-END") {
            break;
        }
        let before = app.pane().request_scroll;
        key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
        view = screen(&mut app, 48, 12);
        if before == app.pane().request_scroll {
            break;
        }
    }
    assert!(view.contains("DETAIL-END"), "{view}");
    let end = app.pane().request_scroll;
    key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    assert_eq!(end, app.pane().request_scroll);
}

#[test]
fn stale_permission_click_cannot_focus_or_select_a_replacement_request() {
    let mut app = app();
    let permission = json!({
        "id":"p-1", "conversation":"main", "turn":1, "tool_call_id":"tool-1",
        "tool":"write_file", "risk":"high", "summary":"Change app.rs",
        "candidate":"diff", "source":"tool"
    });
    let state = snapshot(&app, "waiting", json!(null), permission);
    load(&mut app, state);
    let mut terminal = Terminal::new(TestBackend::new(84, 22)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    let allow = app.permission_choice_areas[1];
    let point = (allow.x, allow.y);
    assert_eq!(
        Some("p-1"),
        app.request_hit.as_ref().map(|(_, id)| id.as_str())
    );

    let replacement = json!({
        "id":"p-2", "conversation":"main", "turn":1, "tool_call_id":"tool-2",
        "tool":"write_file", "risk":"high", "summary":"Change config.rs",
        "candidate":"diff", "source":"tool"
    });
    let replacement_state = snapshot(&app, "waiting", json!(null), replacement);
    app.pane_mut().snapshot = Some(replacement_state);
    app.effects.clear();
    click(&mut app, buffer, point);
    assert_eq!(KeyboardFocus::Composer, app.pane().keyboard_focus);
    assert_eq!(None, app.pane().permission_choice);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(!app.effects.iter().any(|effect| matches!(effect,
        crate::jobs::Job::Save(command)
            if matches!(&command.action, Action::ReplyPermission { .. }))));
}

#[test]
fn help_overlay_is_inert_on_mouse_and_fits_narrow_terminals() {
    let mut empty = super::app();
    let hint = screen(&mut empty, 90, 24);
    assert!(hint.contains("Enter send") && !hint.contains("Alt+Enter"));
    assert!(hint.contains("/ actions") && hint.contains("Ctrl+P help"));

    let mut app = app();
    app.pane_mut().draft.insert("preserve me");
    let draft_view = screen(&mut app, 90, 24);
    assert!(!draft_view.contains("/ actions") && !draft_view.contains("Ctrl+P help"));
    key(&mut app, KeyCode::Char('p'), KeyModifiers::CONTROL);
    let regular = screen(&mut app, 90, 24);
    assert!(regular.contains("Help and shortcuts") && regular.contains("Alt+Enter"));
    for entry in [
        "Tab",
        "Shift+Tab",
        "/permissions",
        "/memory",
        "/jobs",
        "/agents",
        "/sidebar",
        "Ctrl+P",
    ] {
        assert!(regular.contains(entry), "missing {entry} in {regular}");
    }
    assert!(regular.contains("Back or interrupt work"));
    assert!(regular.contains("How do I use kuku?") && regular.contains("kuku-docs"));
    assert!(!regular.contains("/queue"));
    let mut terminal = Terminal::new(TestBackend::new(90, 24)).unwrap();
    let buffer = terminal
        .draw(|frame| render(frame, &mut app))
        .unwrap()
        .buffer;
    click(&mut app, buffer, (45, 8));
    assert!(matches!(&app.modal, Some(Modal::Help(_))));
    assert_eq!("preserve me", app.pane().draft.text());
    assert!(app.effects.is_empty());

    let narrow = screen(&mut app, 20, 8);
    assert!(narrow.contains("Enter"), "{narrow}");
    for _ in 0..64 {
        key(&mut app, KeyCode::PageDown, KeyModifiers::NONE);
    }
    let end = screen(&mut app, 20, 8);
    assert!(end.contains("kuku-docs") && !end.contains("Enter"), "{end}");
    let resized = screen(&mut app, 132, 40);
    assert!(resized.contains("Enter") && resized.contains("kuku-docs"));
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    assert!(app.modal.is_none());
    assert_eq!("preserve me", app.pane().draft.text());
}

#[test]
fn a_deleted_queue_image_atom_is_absent_from_the_replacement() {
    let mut app = app();
    let mut state = queued_state(&app, 1);
    let queued = &mut state.pending[0].input;
    queued.text = "literal [Image #1] actual [Image #1]".into();
    let data = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==";
    let marker = kuku_client::ImageMarker {
        offset: "literal [Image #1] actual ".len(),
        label: "[Image #1]".into(),
    };
    queued.images.push(
        kuku_client::InputImage::from_bytes(
            &base64::Engine::decode(&base64::engine::general_purpose::STANDARD, data).unwrap(),
        )
        .unwrap()
        .with_marker(marker.clone()),
    );
    let draft = kuku_client::MessageDraft {
        text: queued.text.clone(),
        images: vec![kuku_client::ImageAttachment {
            marker,
            data: data.into(),
            transparent: false,
            source_dir: None,
        }],
    };
    load(&mut app, state);
    app.edit_queued("queue-0".into());
    let Some(crate::jobs::Job::QueuedDraft(selection, input_id, action)) = app.effects.pop() else {
        panic!("read queued attachment before editing")
    };
    app.update(Update::QueuedDraft(selection, input_id, action, Ok(draft)));
    assert!(matches!(&app.modal, Some(Modal::Prompt(prompt)) if prompt.editor.atom_count() == 1));
    key(&mut app, KeyCode::Backspace, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let command = saved_input(&app);
    assert!(matches!(&command.action,
        Action::ReplaceQueued { text, image_markers, .. }
            if text == "literal [Image #1] actual " && image_markers.is_empty()));
    assert!(command.recovery.is_none());
}

#[test]
fn questions_switch_across_agents_and_preserve_both_cursors_without_redirecting_replies() {
    let mut app = app();
    let mut state = snapshot(
        &app,
        "idle",
        json!({
            "id":"old","agent":"main","turn":1,"tool_call_id":"later","text":"Old feedback?","required":false
        }),
        json!(null),
    );
    state.agents.push(serde_json::from_value(json!({
        "address":"reviewer","creation_event_id":7,"status":"waiting","pending_inputs":0,
        "questions":[{"id":"new","agent":"reviewer","turn":4,"tool_call_id":"now","text":"现在选哪个时区？",
            "options":["客户端当地时间（自动调整夏令时）","UTC"],"required":true}]
    })).unwrap());
    load(&mut app, state);
    event(&mut app, Event::Paste("abc".into()));
    key(&mut app, KeyCode::Left, KeyModifiers::NONE);
    app.effects.clear();
    let view = screen(&mut app, 75, 20);
    assert!(
        view.contains("Question 1/2 · reviewer · Decision required") && view.contains("abc"),
        "{view}"
    );
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let view = screen(&mut app, 28, 17);
    assert!(
        view.contains("reviewer") && view.replace(' ', "").contains("客户端"),
        "{view}"
    );
    event(&mut app, Event::Paste("xy".into()));
    key(&mut app, KeyCode::Left, KeyModifiers::NONE);
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let view = screen(&mut app, 68, 21);
    assert!(
        view.contains("Old feedback?") && view.contains("Optional"),
        "{view}"
    );
    assert!(app.effects.is_empty());
    key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let command = saved_input(&app);
    assert_eq!(command.target.agent, "main");
    assert!(
        matches!(command.action, Action::ReplyQuestion { request_id, text }
        if request_id == "old" && text == "All tests")
    );
    app.effects.clear();
    key(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    key(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let command = saved_input(&app);
    assert_eq!(command.target.agent, "reviewer");
    assert!(
        matches!(command.action, Action::ReplyQuestion { request_id, text }
        if request_id == "new" && text == "x!y")
    );
    assert_eq!(app.active.agent, "main");
    key(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    assert_eq!(app.pane().draft.text(), "ab!c");
}

#[test]
fn optional_question_needs_explicit_input_and_keeps_a_draft_after_closure() {
    let mut app = app();
    let mut state = snapshot(
        &app,
        "idle",
        json!({
            "id":"label","agent":"main","turn":1,"tool_call_id":"ask","text":"Which label?",
            "options":["gamma","omega"],"required":false
        }),
        json!(null),
    );
    load(&mut app, state.clone());
    app.effects.clear();
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    let deadline = app.next_deadline();
    let view = screen(&mut app, 100, 20);
    assert!(
        view.contains("Optional") && view.contains("gamma (recommended)"),
        "{view}"
    );
    assert_eq!(app.next_deadline(), deadline);
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(app.question_prompt().is_some() && app.effects.is_empty());
    key(&mut app, KeyCode::Down, KeyModifiers::NONE);
    event(&mut app, Event::Paste("late".into()));
    assert!(matches!(
        &app.question_prompt().unwrap().kind,
        PromptKind::Question { choice: None, .. }
    ));
    key(&mut app, KeyCode::Char('!'), KeyModifiers::NONE);
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    key(&mut app, KeyCode::Char('?'), KeyModifiers::NONE);
    assert!(app.effects.is_empty());
    state.cursor += 1;
    state.agent.questions.clear();
    app.update(Update::Refreshed(app.selection(), Ok(state)));
    let closed = screen(&mut app, 74, 20);
    assert!(
        closed.contains("Closed · draft kept") && closed.contains("late!?"),
        "{closed}"
    );
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
        !app.effects
            .iter()
            .any(|effect| matches!(effect, crate::jobs::Job::Save(_)))
    );
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert!(screen(&mut app, 74, 20).contains("late!?"));
}

#[test]
fn question_replies_never_duplicate_the_queue_or_hide_an_identical_user_message() {
    let mut app = app();
    let mut state = queued_state(&app, 3);
    state.agent.pending_inputs = state.pending.len();
    for (index, required) in [true, false].into_iter().enumerate() {
        state.pending[index].input.source = InputSource::QuestionReply {
            required,
            request: format!("q{index}"),
            turn: 1,
            question: "Which?".into(),
        };
    }
    for entry in &mut state.pending {
        entry.input.text = "identical answer".to_owned();
    }
    load(&mut app, state);
    assert_eq!(app.queue_input_ids().collect::<Vec<_>>(), ["queue-2"]);
    assert_eq!(app.input_status().queued, 1);
    let view = screen(&mut app, 80, 20);
    assert_eq!(view.matches("identical answer").count(), 1, "{view}");
}

#[test]
fn peer_question_commit_only_closes_that_request_and_tab_still_reaches_approval() {
    let mut app = app();
    let mut state = snapshot(
        &app,
        "waiting",
        json!(null),
        json!({
            "id":"p-1","conversation":"main","turn":1,"tool_call_id":"write","tool":"write_file",
            "risk":"high","summary":"Change app.rs","candidate":"diff","source":"tool"
        }),
    );
    // The question must remain reachable in one step with other controls visible.
    state.agent.cache_warning = Some(kuku::session::runtime::CacheWarning {
        since_turn: 1,
        latest_percent: 0,
        read_tokens: 0,
        input_tokens: 2000,
    });
    state.agents.push(
        serde_json::from_value(json!({
            "address":"reviewer","creation_event_id":7,"status":"waiting","pending_inputs":0,
            "questions":[
                {"id":"q1","agent":"reviewer","turn":1,"tool_call_id":"a","text":"First choice?",
                "options":["A"],"required":true},
                {"id":"q2","agent":"reviewer","turn":1,"tool_call_id":"b","text":"Second choice?",
                "options":["B"],"required":true}
            ]
        }))
        .unwrap(),
    );
    load(&mut app, state);
    app.pane_mut().draft.insert("keep the composer");
    let view = screen(&mut app, 96, 24);
    assert!(view.contains("Shift+Tab Reply"), "{view}");
    key(&mut app, KeyCode::Tab, KeyModifiers::SHIFT);
    assert!(app.question_prompt().is_some());
    key(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    key(&mut app, KeyCode::Tab, KeyModifiers::NONE);
    assert_eq!(app.pane().keyboard_focus, KeyboardFocus::Request);
    key(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    key(&mut app, KeyCode::BackTab, KeyModifiers::SHIFT);
    event(&mut app, Event::Paste("separate choice".into()));
    app.update(Update::Observation(
        app.selection(),
        serde_json::from_value(json!({
            "type":"committed","id":53,"agent":"reviewer","kind":"runtime.operation",
            "operation":"question_replied","state_changed":true,"request_id":"q1"
        }))
        .unwrap(),
    ));
    assert_eq!(
        app.open_questions()
            .map(|request| request.id.as_str())
            .collect::<Vec<_>>(),
        ["q2"]
    );
    app.effects.clear();
    key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
    let command = saved_input(&app);
    assert_eq!(command.target.agent, "reviewer");
    assert!(
        matches!(command.action, Action::ReplyQuestion { request_id, text }
        if request_id == "q2" && text == "separate choice")
    );
    assert_eq!(app.pane().permission().unwrap().id, "p-1");
    assert_eq!(app.pane().draft.text(), "keep the composer");
}

mod mouse {
    use super::super::{mouse, text_position};
    use super::*;
    use crate::jobs::Job;
    use crossterm::event::{MouseButton, MouseEventKind};
    use ratatui::buffer::Buffer;

    fn draw(app: &mut App) -> Buffer {
        let mut terminal = Terminal::new(TestBackend::new(84, 26)).unwrap();
        terminal
            .draw(|frame| render(frame, app))
            .unwrap()
            .buffer
            .clone()
    }

    fn press(app: &mut App, label: &str) {
        let buffer = draw(app);
        click(app, &buffer, text_position(&buffer, label));
    }

    fn waiting(loaded: bool) -> App {
        let mut app = app();
        app.permission_mode = Some(kuku_client::PermissionMode::Ask);
        let request = json!({
            "id":"p-main", "conversation":"main", "turn":1, "tool_call_id":"write",
            "tool":"write_file", "risk":"high", "summary":"Change file",
            "candidate":"start of diff\nchange\n".repeat(15), "source":"permission_mode"
        });
        let state = snapshot(&app, "waiting", json!(null), request.clone());
        load(&mut app, state);
        if loaded {
            let list = serde_json::from_value(json!([
                {"kind":"script","request":{"id":"opaque-other","conversation":"worker","turn":1,
                    "tool_call_id":"script","tool":"run_js","risk":"write",
                    "summary":"Other file","candidate":"path","source":"script"},
                    "job_id":"job-23","blocks_turn":false},
                {"kind":"tool","request":request,"job_id":null,"blocks_turn":true}
            ]))
            .unwrap();
            app.update(Update::PendingApprovals(app.selection(), Ok(list)));
        }
        app.pane_mut().draft.insert("main draft");
        app.effects.clear();
        app
    }

    #[test]
    fn mouse_approval_selects_then_applies_only_the_rendered_decision() {
        for allow in [true, false] {
            let mut app = waiting(true);
            press(&mut app, "Allow once");
            assert!(matches!(app.modal, Some(Modal::Approvals(_))));
            assert!(screen(&mut app, 84, 26).contains("Change file"));
            if !allow {
                press(&mut app, "n  Deny");
            }
            let buffer = draw(&mut app);
            let point = text_position(&buffer, "Enter Apply");
            let left = MouseButton::Left;
            app.event(
                mouse(MouseEventKind::Down(left), point, KeyModifiers::NONE),
                &buffer,
            );
            assert!(app.effects.is_empty());
            let buffer = draw(&mut app);
            app.event(
                mouse(MouseEventKind::Up(left), point, KeyModifiers::NONE),
                &buffer,
            );
            app.event(
                mouse(MouseEventKind::Up(left), point, KeyModifiers::NONE),
                &buffer,
            );
            assert!(app.modal.is_none());
            assert!(matches!(app.effects.as_slice(), [Job::Save(command)]
                if command.target.agent == "main" && matches!(&command.action,
                    Action::ReplyPermission { request_id, allow: value } if request_id == "p-main" && *value == allow)));
            assert_eq!(app.pane().draft.text(), "main draft");
        }
    }

    #[test]
    fn mouse_narrow_approval_confirms_only_after_a_choice_is_visible() {
        let mut app = waiting(true);
        press(&mut app, "Allow once");
        let mut narrow = Terminal::new(TestBackend::new(26, 18)).unwrap();
        let buffer = narrow.draw(|frame| render(frame, &mut app)).unwrap().buffer;
        let point = text_position(buffer, "Apply");
        let left = MouseButton::Left;
        app.event(
            mouse(MouseEventKind::Down(left), point, KeyModifiers::NONE),
            buffer,
        );
        let mut tiny = Terminal::new(TestBackend::new(12, 12)).unwrap();
        let buffer = tiny.draw(|frame| render(frame, &mut app)).unwrap().buffer;
        app.event(
            mouse(MouseEventKind::Up(left), point, KeyModifiers::NONE),
            buffer,
        );
        assert!(app.effects.is_empty());
        let buffer = narrow.draw(|frame| render(frame, &mut app)).unwrap().buffer;
        click(&mut app, buffer, text_position(buffer, "Apply"));
        assert!(
            matches!(saved_input(&app).action, Action::ReplyPermission { request_id, allow: true } if request_id == "p-main")
        );
    }

    #[test]
    fn clipped_inline_allow_cannot_be_applied_but_back_still_works() {
        for width in 12..=19 {
            let mut app = waiting(false);
            press(&mut app, "Allow once");
            let mut terminal = Terminal::new(TestBackend::new(width, 22)).unwrap();
            let buffer = terminal
                .draw(|frame| render(frame, &mut app))
                .unwrap()
                .buffer;
            if width == 19 {
                click(&mut app, buffer, text_position(buffer, "Apply"));
                assert!(matches!(saved_input(&app).action,
                    Action::ReplyPermission { request_id, allow: true } if request_id == "p-main"));
                continue;
            }
            assert!(app.permission_choice_areas[1].is_empty());
            assert!(!super::super::buffer_rows(buffer).any(|row| row.contains("Apply")));
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(app.effects.is_empty());
            assert_eq!(app.pane().permission_choice, Some(true));
            click(&mut app, buffer, text_position(buffer, "Back"));
            assert!(app.composer_focused());
            assert!(app.effects.is_empty());
            assert_eq!(app.pane().draft.text(), "main draft");
        }
    }

    #[test]
    fn resizing_invalidates_approval_before_the_next_draw() {
        for loaded in [false, true] {
            let mut app = waiting(loaded);
            press(&mut app, "Allow once");
            let buffer = draw(&mut app);
            app.event(Event::Resize(12, 18), &buffer);
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(app.effects.is_empty());
            assert!(!screen(&mut app, 12, 18).contains("Apply"));
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            if loaded {
                key(&mut app, KeyCode::Char('y'), KeyModifiers::NONE);
            }
            assert!(app.effects.is_empty());
            assert!(screen(&mut app, 84, 26).contains("Allow once"));
            key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            assert!(matches!(saved_input(&app).action,
                Action::ReplyPermission { request_id, allow: true } if request_id == "p-main"));
        }
    }

    #[test]
    fn approval_shortcuts_cannot_apply_clipped_trust_or_a_different_request() {
        let mut app = waiting(true);
        press(&mut app, "Allow once");
        press(&mut app, "Trust this workspace");
        assert!(!screen(&mut app, 26, 18).contains("Apply"));
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        key(&mut app, KeyCode::Char('a'), KeyModifiers::NONE);
        assert!(app.effects.is_empty());
        press(&mut app, "Tab Next");
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        assert!(app.effects.is_empty());
        assert!(screen(&mut app, 84, 26).contains("Other file"));
        // Both keys can arrive before the new highlight has been drawn.
        key(&mut app, KeyCode::Down, KeyModifiers::NONE);
        key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
        let command = saved_input(&app);
        assert_eq!(command.target.agent, "worker");
        assert!(matches!(command.action,
            Action::ReplyPermission { request_id, allow: false } if request_id == "opaque-other"));
    }

    #[test]
    fn mouse_inline_approval_and_banner_can_cancel_and_confirm_without_a_list() {
        let mut app = waiting(false);
        press(&mut app, "Review authorization");
        press(&mut app, "Esc back");
        assert!(app.composer_focused());
        assert!(app.effects.is_empty());
        press(&mut app, "Deny");
        let buffer = draw(&mut app);
        let point = text_position(&buffer, "Enter decide");
        app.event(
            mouse(MouseEventKind::ScrollDown, point, KeyModifiers::NONE),
            &buffer,
        );
        assert!(app.pane().request_scroll > 0);
        press(&mut app, "Enter decide");
        assert!(
            matches!(saved_input(&app).action, Action::ReplyPermission { request_id, allow: false } if request_id == "p-main")
        );
        assert_eq!(app.pane().draft.text(), "main draft");
    }

    #[test]
    fn mouse_approval_wheel_drag_switch_and_close_never_authorize() {
        let mut app = waiting(true);
        assert!(app.open_current_request());
        let left = MouseButton::Left;
        for interruption in [MouseEventKind::ScrollDown, MouseEventKind::Drag(left)] {
            let buffer = draw(&mut app);
            let point = text_position(&buffer, "Enter Apply");
            let before = text_position(&buffer, "start of diff").1;
            app.event(
                mouse(MouseEventKind::Down(left), point, KeyModifiers::NONE),
                &buffer,
            );
            app.event(
                mouse(interruption, (point.0 + 2, point.1), KeyModifiers::NONE),
                &buffer,
            );
            let buffer = draw(&mut app);
            if interruption == MouseEventKind::ScrollDown {
                assert_ne!(before, text_position(&buffer, "start of diff").1);
            }
            app.event(
                mouse(MouseEventKind::Up(left), point, KeyModifiers::NONE),
                &buffer,
            );
            assert!(matches!(app.modal, Some(Modal::Approvals(_))));
        }
        press(&mut app, "Tab Next");
        assert!(screen(&mut app, 84, 26).contains("Other file"));
        press(&mut app, "Esc Close");
        assert!(app.modal.is_none());
        assert!(
            !app.effects
                .iter()
                .any(|job| matches!(job, Job::Save(_) | Job::WorkspacePermission { .. }))
        );
        assert_eq!(app.pane().draft.text(), "main draft");
    }

    #[test]
    fn mouse_approval_rechecks_mode_and_peer_settlement_before_release() {
        for settled in [true, false] {
            let mut app = with_peer_approval();
            assert!(!app.open_current_request());
            press(&mut app, "Tool approvals");
            press(&mut app, "Trust this workspace");
            let buffer = draw(&mut app);
            let point = text_position(&buffer, "Enter Apply");
            let left = MouseButton::Left;
            app.event(
                mouse(MouseEventKind::Down(left), point, KeyModifiers::NONE),
                &buffer,
            );
            if settled {
                app.update(Update::Observation(
                    app.selection(),
                    serde_json::from_value(json!({
                        "type":"committed", "id":53, "agent":"worker", "kind":"runtime.operation",
                        "operation":"permission_replied","state_changed":true
                    }))
                    .unwrap(),
                ));
            } else {
                app.permission_mode = Some(kuku_client::PermissionMode::ReadOnly);
            }
            app.event(
                mouse(MouseEventKind::Up(left), point, KeyModifiers::NONE),
                &buffer,
            );
            if !settled {
                key(&mut app, KeyCode::Enter, KeyModifiers::NONE);
            }
            assert!(!app.effects.iter().any(|job| matches!(
                job,
                Job::Save(_) | Job::WorkspacePermission { mode: Some(_), .. }
            )));
            press(&mut app, "Esc Close");
            assert!(app.modal.is_none());
        }
    }

    #[test]
    fn mouse_stale_question_keeps_the_answer_without_replying_to_a_replacement() {
        let mut app = app();
        let state = snapshot(
            &app,
            "waiting",
            json!({
                "id":"old","agent":"main","turn":1,"tool_call_id":"ask","text":"Old question?"
            }),
            json!(null),
        );
        load(&mut app, state);
        press(&mut app, "Tab Reply");
        event(&mut app, Event::Paste("answer to the old question".into()));
        let buffer = draw(&mut app);
        let point = text_position(&buffer, "Enter reply");
        let left = MouseButton::Left;
        app.event(
            mouse(MouseEventKind::Down(left), point, KeyModifiers::NONE),
            &buffer,
        );
        let mut replacement = snapshot(
            &app,
            "waiting",
            json!({
                "id":"new","agent":"main","turn":2,"tool_call_id":"ask2","text":"New question?"
            }),
            json!(null),
        );
        replacement.cursor += 1;
        app.update(Update::Refreshed(app.selection(), Ok(replacement)));
        app.effects.clear();
        // A release may arrive before the next frame.
        app.event(
            mouse(MouseEventKind::Up(left), point, KeyModifiers::NONE),
            &buffer,
        );
        assert!(!app.effects.iter().any(|job| matches!(job, Job::Save(_))));
        assert_eq!(
            app.questions.drafts[&(app.selection().target, "old".into())]
                .editor
                .text(),
            "answer to the old question"
        );
    }

    #[test]
    fn mouse_questions_preserve_draft_and_submit_text_or_option_to_its_owner() {
        let mut app = app();
        let mut state = snapshot(
            &app,
            "idle",
            json!({
                "id":"mine","agent":"main","turn":1,"tool_call_id":"later","text":"Which local tests?",
                "required":false
            }),
            json!(null),
        );
        state.agents.push(
            serde_json::from_value(json!({
                "address":"reviewer","creation_event_id":7,"status":"waiting","pending_inputs":0,
                "questions":[{"id":"peer","agent":"reviewer","turn":2,"tool_call_id":"now",
                    "text":"What time?","options":["Tomorrow"],"required":true}]
            }))
            .unwrap(),
        );
        load(&mut app, state);
        app.pane_mut().draft.insert("keep composing");
        app.effects.clear();
        press(&mut app, "Tab Reply");
        event(&mut app, Event::Paste("Later".into()));
        press(&mut app, "ater");
        event(&mut app, Event::Paste("!".into()));
        press(&mut app, "Esc back");
        assert!(app.composer_focused());
        assert!(app.open_current_request());
        assert!(screen(&mut app, 84, 26).contains("Which local tests?"));
        press(&mut app, "Tab switch");
        assert_eq!(app.question_prompt().unwrap().editor.text(), "L!ater");
        assert!(app.effects.is_empty());
        press(&mut app, "Enter reply");
        let command = saved_input(&app);
        assert_eq!(command.target.agent, "reviewer");
        assert!(
            matches!(command.action, Action::ReplyQuestion { request_id, text } if request_id == "peer" && text == "L!ater")
        );
        app.effects.clear();
        assert!(app.guarded_draft());
        press(&mut app, "› Reply");
        press(&mut app, "All tests");
        assert!(app.effects.is_empty());
        press(&mut app, "Enter reply");
        let command = saved_input(&app);
        assert_eq!(command.target.agent, "main");
        assert!(
            matches!(command.action, Action::ReplyQuestion { request_id, text } if request_id == "mine" && text == "All tests")
        );
        assert_eq!(app.pane().draft.text(), "keep composing");
    }
}
