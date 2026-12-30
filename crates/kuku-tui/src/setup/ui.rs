use crate::i18n::ui;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};

use crate::editor::Editor;
use crate::terminal::AuthorizationLink;
use crate::text::{shorten_middle, single_line};
use crate::theme::{ACCENT, MUTED, SUCCESS, WARNING, emphasis, focused_row};

use super::config::Settings;
use super::dashboard::TestOverview;
use super::state::{ReviewAction, SetupIntent, SetupState, SetupStep, StopTests};
use super::{CredentialSource, Finish, SetupMode};

mod model_pages;

use model_pages::render_model_settings;

const MIN_WIDTH: u16 = 60;
const MIN_HEIGHT: u16 = 20;
const MAX_CONTENT_WIDTH: u16 = 88;

pub(super) fn authorization_link(state: &SetupState, outer: Rect) -> Option<AuthorizationLink> {
    if state.step != SetupStep::SubscriptionSignIn || !usable(outer.width, outer.height) {
        return None;
    }
    state.enrollment.as_ref()?.link(outer)
}

pub(super) fn usable(width: u16, height: u16) -> bool {
    width >= MIN_WIDTH && height >= MIN_HEIGHT
}

fn is_cancel(event: &Event) -> bool {
    match event {
        Event::Key(KeyEvent {
            code: KeyCode::Esc, ..
        }) => true,
        Event::Key(KeyEvent {
            code: KeyCode::Char('c'),
            modifiers,
            ..
        }) => modifiers.contains(KeyModifiers::CONTROL),
        _ => false,
    }
}

pub(super) fn handle_small_terminal_event(state: &mut SetupState, event: &Event) -> bool {
    if is_cancel(event)
        && !state
            .enrollment
            .as_ref()
            .is_some_and(|flow| flow.verifying())
    {
        state.finish = Some(Finish::Cancel);
        true
    } else {
        false
    }
}

fn dialog(screen: Rect, step: SetupStep) -> (Rect, Rect) {
    let (width, height) = match step {
        SetupStep::Consent => (66, 13),
        SetupStep::Connection => (74, 19),
        SetupStep::Address
        | SetupStep::Credential
        | SetupStep::CredentialSource
        | SetupStep::Network
        | SetupStep::AddressKind
        | SetupStep::ProxyAddress => (84, 18),
        SetupStep::ManualConfig => (80, 15),
        SetupStep::SubscriptionSignIn => (96, 34),
        _ => (92, 28),
    };
    let available = |cells: u16, minimum: u16, preferred: u16| {
        cells
            .saturating_sub(4)
            .max(minimum)
            .min(cells)
            .min(preferred)
    };
    let w = available(screen.width, MIN_WIDTH, width);
    let h = available(screen.height, MIN_HEIGHT, height);
    let outer = Rect::new(
        screen.x + (screen.width - w) / 2,
        screen.y + (screen.height - h) / 2,
        w,
        h,
    );
    let x = u16::from(w >= 60) + u16::from(w >= 64);
    let pad = Padding::new(
        x,
        x,
        u16::from(h >= 22 || h == 13),
        u16::from(h >= 22 || h == 13),
    );
    let inner = Block::new().borders(Borders::ALL).padding(pad).inner(outer);
    (outer, inner)
}

pub(super) fn render(
    frame: &mut Frame<'_>,
    settings: &Settings,
    state: &mut SetupState,
    mode: SetupMode,
) {
    let t = ui();
    let screen = frame.area();
    // A long authorization URL needs contiguous, copyable rows without a border.
    if usable(screen.width, screen.height)
        && state.step == SetupStep::SubscriptionSignIn
        && let Some(flow) = &mut state.enrollment
        && flow.render_authorization(frame, screen, state.problem.as_deref())
    {
        return;
    }
    let (area, inner) = dialog(screen, state.step);
    let title = if mode == SetupMode::FirstRun {
        t.models_title()
    } else {
        t.models_configure()
    };
    frame.render_widget(Clear, area);
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(Span::styled(
            format!("  kuku   /   {title}  "),
            emphasis(ACCENT),
        ))
        .style(crate::theme::panel())
        .border_style(Style::new().fg(crate::theme::TURN_RULE));
    frame.render_widget(block, area);
    if !usable(screen.width, screen.height) {
        let guidance = if mode == SetupMode::FirstRun {
            format!("{} · {}", t.models_guide(), t.models_exit())
        } else {
            t.models_small_exit().to_owned()
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(t.models_compact(), emphasis(WARNING)),
                Line::raw(t.models_minimum()),
                Line::raw(t.models_resize()),
                Line::raw(guidance),
            ]),
            inner,
        );
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);
    render_step(frame, chunks[0], settings, state, mode);
    let (escape, keys) = match state.step {
        SetupStep::Consent => (t.models_exit(), t.models_navigate().to_owned()),
        SetupStep::ManualConfig => (t.models_back(), t.models_close().to_owned()),
        SetupStep::Address
        | SetupStep::ProxyAddress
        | SetupStep::Model
        | SetupStep::Credential
        | SetupStep::Override => (t.models_back(), t.models_type().into()),
        SetupStep::SubscriptionSignIn
            if state
                .enrollment
                .as_ref()
                .is_some_and(|flow| flow.verifying()) =>
        {
            return;
        }
        SetupStep::SubscriptionSignIn => (t.models_back(), t.models_stop().into()),
        SetupStep::TrialResults => (t.models_back(), t.models_results().into()),
        _ => (
            t.models_back(),
            format!("{} · {}", t.models_navigate(), t.models_stop()),
        ),
    };
    frame.render_widget(
        Line::from(vec![
            Span::styled(escape, emphasis(ACCENT)),
            Span::styled(format!(" · {keys}"), Style::new().fg(MUTED)),
        ]),
        chunks[1],
    );
}

fn render_step(
    frame: &mut Frame<'_>,
    area: Rect,
    settings: &Settings,
    state: &mut SetupState,
    mode: SetupMode,
) {
    let mut area = area;
    area.width = area.width.min(MAX_CONTENT_WIDTH);
    let mut row = 0;
    match state.step {
        SetupStep::Consent => {
            line(frame, area, &mut row, ui().models_consent(), ACCENT);
            row += 1;
            for (index, name) in [ui().models_discover(), ui().models_manual()]
                .iter()
                .enumerate()
            {
                option(frame, area, &mut row, name, index == state.models.cursor);
            }
            row += 1;
            let help = if state.models.cursor == 0 {
                ui().models_probe_cost()
            } else {
                ui().models_probe_none()
            };
            line(frame, area, &mut row, help, MUTED);
            if mode == SetupMode::FirstRun {
                line(frame, area, &mut row, ui().models_guide(), MUTED);
            }
        }
        SetupStep::ManualConfig => {
            line(frame, area, &mut row, ui().setup_manual(), ACCENT);
            line(
                frame,
                area,
                &mut row,
                &settings.config_path.display().to_string(),
                MUTED,
            );
            line(frame, area, &mut row, ui().setup_set_default(), MUTED);
            line(frame, area, &mut row, ui().setup_validate(), MUTED);
            if mode == SetupMode::FirstRun {
                line(frame, area, &mut row, ui().models_guide(), MUTED);
            }
        }
        SetupStep::Connection => {
            line(frame, area, &mut row, ui().setup_provider(), ACCENT);
            row += 1;
            let available = area.height.saturating_sub(row + 1) as usize;
            let first = state
                .selected
                .saturating_sub(available / 2)
                .min(state.choices.len().saturating_sub(available));
            for (index, choice) in state.choices.iter().enumerate().skip(first).take(available) {
                option(
                    frame,
                    area,
                    &mut row,
                    &settings.choice_label(choice),
                    index == state.selected,
                );
            }
        }
        SetupStep::SubscriptionSignIn => {
            if let Some(flow) = &mut state.enrollment {
                flow.render(frame, area, &mut row);
            }
        }
        SetupStep::Model => {
            line(frame, area, &mut row, "Model ID", ACCENT);
            line(
                frame,
                area,
                &mut row,
                &match &state.intent {
                    SetupIntent::Default => ui().setup_default_id().into(),
                    SetupIntent::Add => ui().setup_add_model().into(),
                    SetupIntent::Edit(id) => {
                        ui().setup_editing(id.model.as_str(), id.connection.as_str())
                    }
                },
                MUTED,
            );
            field(frame, area, &mut row, &mut state.model);
            line(
                frame,
                area,
                &mut row,
                &ui().setup_conn(state.connection_label(settings)),
                MUTED,
            );
            trial_usage(frame, area, &mut row, state);
        }
        SetupStep::CredentialSource => {
            line(frame, area, &mut row, ui().setup_key_source(), ACCENT);
            let environment_status = if state.environment_set() {
                ui().setup_detected()
            } else {
                ui().setup_undetected()
            };
            for (source, label) in [
                (
                    CredentialSource::Environment,
                    ui().setup_env_label(environment_status, state.environment.text().trim()),
                ),
                (CredentialSource::StoredKey, ui().setup_store().into()),
            ] {
                let selected = source == state.credential_source;
                let marker = if selected { "› " } else { "  " };
                let style = if selected {
                    Style::default().add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                };
                render_line(
                    frame,
                    area,
                    &mut row,
                    Line::styled(format!("{marker}{label}"), style),
                );
            }
            line(frame, area, &mut row, ui().setup_verify_after(), MUTED);
            if !settings.can_store_key() {
                line(frame, area, &mut row, settings.storage_problem(), WARNING);
            }
        }
        SetupStep::Credential => {
            line(frame, area, &mut row, ui().setup_api_key(), ACCENT);
            match state.credential_source {
                CredentialSource::Environment => {
                    line(frame, area, &mut row, ui().setup_key_variable(), MUTED);
                    field(frame, area, &mut row, &mut state.environment);
                    let status = if state.environment_set() {
                        ui().setup_found()
                    } else {
                        ui().setup_missing_key()
                    };
                    line(
                        frame,
                        area,
                        &mut row,
                        status,
                        if state.environment_set() {
                            SUCCESS
                        } else {
                            WARNING
                        },
                    );
                }
                CredentialSource::StoredKey => {
                    line(frame, area, &mut row, ui().setup_paste_key(), MUTED);
                    key_preview_field(frame, area, &mut row, &state.stored_key);
                    line(frame, area, &mut row, ui().setup_plaintext(), WARNING);
                    if let Some(hint) = state.saved_key_hint(settings) {
                        line(frame, area, &mut row, hint, SUCCESS);
                    }
                }
            }
        }
        SetupStep::Review => render_review(frame, area, &mut row, settings, state, mode),
        SetupStep::ConfirmStop(action) => {
            render_stop_confirmation(frame, area, &mut row, state, action)
        }
        SetupStep::ReviewSettings => {
            render_review_settings(frame, area, &mut row, settings, state, mode)
        }
        SetupStep::Protocol
        | SetupStep::Address
        | SetupStep::AddressKind
        | SetupStep::Network
        | SetupStep::ProxyAddress
        | SetupStep::ModelSource
        | SetupStep::Discover
        | SetupStep::CheckingApi
        | SetupStep::TrialResults
        | SetupStep::RecoveryModels
        | SetupStep::RecoveryActions
        | SetupStep::RecoveryDefault
        | SetupStep::DefaultModel
        | SetupStep::Thinking
        | SetupStep::Service
        | SetupStep::Output
        | SetupStep::Pricing
        | SetupStep::Rates
        | SetupStep::Advanced
        | SetupStep::Override => render_model_settings(frame, area, &mut row, settings, state),
    }
    if let Some(problem) = &state.problem {
        line(frame, area, &mut row, problem, WARNING);
    }
}

fn trial_usage(frame: &mut Frame<'_>, area: Rect, row: &mut u16, state: &SetupState) {
    if state.authorized && state.subscription.is_none() {
        line(frame, area, row, ui().setup_cost_warning(), MUTED);
    }
}

fn render_stop_confirmation(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    state: &SetupState,
    action: StopTests,
) {
    let testing = state.trials.pending();
    let (title, confirm) = match (action, testing) {
        (StopTests::Save, true) => (ui().setup_save_early(), ui().setup_stop_save()),
        (StopTests::Save, false) => (ui().setup_tested(), ui().setup_review()),
        (_, true) => (ui().setup_back_early(), ui().setup_stop_back()),
        (_, false) => (ui().setup_tested(), ui().setup_return()),
    };
    line(frame, area, row, title, ACCENT);
    if testing {
        line(frame, area, row, ui().setup_stop_tests(), WARNING);
    }
    *row += 1;
    let stay = if testing {
        ui().setup_keep_testing()
    } else {
        ui().setup_results()
    };
    option(frame, area, row, stay, state.models.cursor == 0);
    option(frame, area, row, confirm, state.models.cursor == 1);
}

fn render_review(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    settings: &Settings,
    state: &SetupState,
    mode: SetupMode,
) {
    let testing = state.trials.pending();
    let model = state.primary_model().unwrap_or_default();
    let models = state.model_ids().unwrap_or_default();
    let title = match (testing, models.len()) {
        (true, count) if count > 1 => ui().setup_testing_count(count),
        (false, count) if count > 1 => ui().setup_save_count(count),
        (true, _) => ui().setup_testing().into(),
        (false, _) => ui().setup_review().into(),
    };
    render_line(frame, area, row, Line::styled(title, emphasis(ACCENT)));
    if area.height > MIN_HEIGHT - 2 {
        *row += 1;
    }
    if models.len() > 1 && state.intent == SetupIntent::Default {
        summary_row(frame, area, row, ui().setup_default(), &model, None);
    }
    if state.subscription.is_some() {
        summary_row(
            frame,
            area,
            row,
            ui().setup_account(),
            &state.connection_label(settings),
            None,
        );
    } else if let Ok(url) = state.request_url() {
        summary_row(
            frame,
            area,
            row,
            ui().setup_url(),
            &super::probes::display_url(&url),
            None,
        );
    }
    let overview = TestOverview::new(&state.trials, &models);
    if state.trials.selected_rows().next().is_some() {
        overview.render_progress(frame, area, row);
        let progress = super::probes::review_status(&state.trials);
        let color = testing.then_some(ACCENT);
        summary_row(
            frame,
            area,
            row,
            ui().setup_request_count(),
            &progress,
            color,
        );
    }
    render_review_warnings(frame, area, row, settings, state, mode);
    let menu_rows = u16::try_from(state.review_choices(mode).len()).unwrap_or(area.height);
    let reserved = menu_rows + u16::from(state.problem.is_some());
    let room = area.height.saturating_sub(*row + reserved);
    let gap = u16::from(usize::from(room) > models.len().saturating_add(2));
    let connection = state.connection(settings).ok();
    overview.render_table(frame, area, row, connection.as_ref(), room - gap);
    *row += gap;
    let primary_failed = state.primary_failed();
    review_menu(frame, area, row, state, mode, |action| match action {
        ReviewAction::Save | ReviewAction::SaveAndExit if primary_failed => {
            Some(ui().setup_retain())
        }
        ReviewAction::TrialResults => super::probes::review_detail_hint(&state.trials),
        ReviewAction::FixModels => Some(ui().setup_retry_repair()),
        ReviewAction::UseAnotherDefault => Some(ui().setup_choose_ready()),
        _ => None,
    });
}

fn render_review_warnings(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    settings: &Settings,
    state: &SetupState,
    mode: SetupMode,
) {
    if state.text_only_route(settings) {
        line(frame, area, row, ui().setup_tools(), WARNING);
    }
    if let super::ConnectionChoice::Existing(name) = state.choice() {
        if state.connection(settings).is_ok_and(|connection| {
            settings.provider(name).is_some_and(|previous| {
                previous.format != connection.format
                    || previous.base_url != connection.base_url
                    || previous.options.endpoint_url != connection.options.endpoint_url
                    || previous.api_key != connection.api_key
            })
        }) {
            let shared = settings
                .resolved
                .as_ref()
                .into_iter()
                .flat_map(|config| config.models.keys())
                .filter(|id| id.connection == *name && state.configured_model(settings) != Some(id))
                .map(|id| id.model.as_str())
                .collect::<Vec<_>>();
            if !shared.is_empty() {
                line(
                    frame,
                    area,
                    row,
                    &ui().setup_also(shared.join(", ")),
                    WARNING,
                );
            }
        }
    }
    if mode == SetupMode::FirstRun && !state.credential_ready() {
        let guidance = if settings.can_store_key() {
            ui().setup_need_key()
        } else {
            ui().setup_set_key()
        };
        line(frame, area, row, guidance, WARNING);
    }
}

fn render_review_settings(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    settings: &Settings,
    state: &SetupState,
    mode: SetupMode,
) {
    render_line(
        frame,
        area,
        row,
        Line::styled(ui().setup_settings(), emphasis(ACCENT)),
    );
    *row += 1;
    let selection = state.displayed_selection(settings);
    let effort = selection
        .as_ref()
        .and_then(|selection| selection.reasoning.value())
        .filter(|effort| *effort != "provider-default");
    let output = match state.output {
        kuku::config::RequestedOutput::Text => ui().setup_text(),
        kuku::config::RequestedOutput::Image => ui().setup_image_requested(),
    };
    let service = crate::text::service_tier_label(selection.as_ref().and_then(|s| s.service_tier));
    review_menu(frame, area, row, state, mode, |action| match action {
        ReviewAction::Thinking => Some(effort.unwrap_or(ui().setup_provider_default())),
        ReviewAction::Service => Some(service.as_str()),
        ReviewAction::Output => Some(output),
        ReviewAction::Pricing => Some(state.pricing_label()),
        ReviewAction::TestModel | ReviewAction::TestTools if state.subscription.is_some() => {
            Some(ui().setup_subscription())
        }
        _ => None,
    });
}

fn summary_row(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    label: &str,
    value: &str,
    color: Option<ratatui::style::Color>,
) {
    const LABEL_WIDTH: usize = 10;
    let value = shorten_middle(
        &single_line(value),
        usize::from(area.width).saturating_sub(LABEL_WIDTH),
    );
    let style = color.map_or_else(Style::default, |color| Style::default().fg(color));
    render_line(
        frame,
        area,
        row,
        Line::from(vec![
            Span::styled(
                format!(
                    "{label}{}",
                    " ".repeat(
                        LABEL_WIDTH.saturating_sub(unicode_width::UnicodeWidthStr::width(label))
                    )
                ),
                Style::new().fg(MUTED),
            ),
            Span::styled(value, style),
        ]),
    );
}

fn review_menu<'a>(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    state: &SetupState,
    mode: SetupMode,
    value: impl Fn(ReviewAction) -> Option<&'a str>,
) {
    for (index, action) in state.review_choices(mode).into_iter().enumerate() {
        if *row
            >= area
                .height
                .saturating_sub(u16::from(state.problem.is_some()))
        {
            break;
        }
        let selected = index == state.review_selection;
        let marker = if selected { "› " } else { "  " };
        let label = action.label();
        let text = match value(action) {
            Some(value) => format!("{marker}{label:<19} {}", single_line(value)),
            None => format!("{marker}{label}"),
        };
        let style = if selected {
            focused_row().add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        frame.render_widget(
            Paragraph::new(text).style(style),
            Rect::new(area.x, area.y + *row, area.width, 1),
        );
        *row += 1;
    }
}

fn option(frame: &mut Frame<'_>, area: Rect, row: &mut u16, label: &str, selected: bool) {
    let marker = if selected { "› " } else { "  " };
    let style = if selected {
        crate::theme::focused_row().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    if *row < area.height {
        frame.render_widget(
            Paragraph::new(format!("{marker}{label}")).style(style),
            Rect::new(area.x, area.y + *row, area.width, 1),
        );
        *row += 1;
    }
}

pub(super) fn line(
    frame: &mut Frame<'_>,
    area: Rect,
    row: &mut u16,
    text: &str,
    color: ratatui::style::Color,
) {
    render_line(
        frame,
        area,
        row,
        Line::styled(text.to_owned(), Style::default().fg(color)),
    );
}

fn render_line(frame: &mut Frame<'_>, area: Rect, row: &mut u16, text: Line<'static>) {
    if *row < area.height {
        frame.render_widget(
            Paragraph::new(text),
            Rect::new(area.x, area.y + *row, area.width, 1),
        );
        *row += 1;
    }
}

pub(super) fn field(frame: &mut Frame<'_>, area: Rect, row: &mut u16, editor: &mut Editor) {
    let width = usize::from(area.width.saturating_sub(3));
    let view = editor.project(width, 1);
    let line = view.lines.first().cloned().unwrap_or_default();
    render_line(
        frame,
        area,
        row,
        Line::from(vec![Span::raw("> "), Span::raw(line)]),
    );
    if *row > 0 {
        frame.set_cursor_position((area.x + 2 + view.cursor.0 as u16, area.y + *row - 1));
    }
}

pub(super) fn masked_field(frame: &mut Frame<'_>, area: Rect, row: &mut u16, editor: &Editor) {
    let mut masked = Editor::default();
    masked.set_text("•".repeat(editor.text().chars().count()));
    field(frame, area, row, &mut masked);
}

fn key_preview_field(frame: &mut Frame<'_>, area: Rect, row: &mut u16, editor: &Editor) {
    let mut preview = Editor::default();
    preview.set_text(mask_key(editor.text()));
    field(frame, area, row, &mut preview);
}

pub(super) fn mask_key(value: &str) -> String {
    let characters: Vec<char> = value.chars().collect();
    let (prefix, suffix) = match characters.len() {
        16.. => (7, 5),
        8..=15 => (2, 2),
        _ => (0, 0),
    };
    characters[..prefix]
        .iter()
        .copied()
        .chain(std::iter::repeat_n('•', characters.len() - prefix - suffix))
        .chain(characters[characters.len() - suffix..].iter().copied())
        .collect()
}
