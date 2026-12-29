use crate::i18n::ui;
use std::io::{self, IsTerminal, Stdout, Write};
use std::time::{Duration, Instant, SystemTime};

use base64::{Engine, engine::general_purpose::STANDARD};
use crossterm::cursor::{Hide, MoveTo, Show};
#[cfg(feature = "ui-lab")]
use crossterm::event;
#[cfg(not(windows))]
use crossterm::event::EventStream;
use crossterm::event::{
    DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::{execute, queue};
#[cfg(not(windows))]
use futures_util::StreamExt;
use kuku_client::{ConnectionOptions, Observation};
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Buffer, Cell, CellDiffOption, CellWidth};
use ratatui::layout::{Position, Rect, Size};
use ratatui::{CompletedFrame, Terminal};

use crate::app::{Address, App};
use crate::jobs::{Job, Jobs, Update};
use crate::ui::{self, ActivityClock, ActivityFrame};

#[cfg(windows)]
mod windows;

const FRAME_INTERVAL: Duration = Duration::from_millis(25);
const ACTIVITY_SAMPLE_INTERVAL: Duration = Duration::from_millis(33);
const MAX_RENDER_COOLDOWN: Duration = Duration::from_millis(60);
const UPDATE_BATCH: usize = 32;

/// Read without echo. Completion and cancellation both restore the terminal input mode.
pub async fn read_hidden_line(prompt: &str, max_bytes: usize) -> io::Result<String> {
    if !io::stdin().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            ui().service_terminal(),
        ));
    }
    let _mode = HiddenInput::enter()?;
    write!(io::stderr(), "{prompt}")?;
    io::stderr().flush()?;
    read_hidden_events(max_bytes).await
}

struct HiddenInput {
    bracketed: bool,
    _raw: RawMode,
}

impl HiddenInput {
    fn enter() -> io::Result<Self> {
        let raw = RawMode::enter()?;
        let bracketed = io::stderr().is_terminal()
            && std::env::var("TERM").as_deref() != Ok("dumb")
            && execute!(io::stderr(), EnableBracketedPaste).is_ok();
        Ok(Self {
            bracketed,
            _raw: raw,
        })
    }
}

impl Drop for HiddenInput {
    fn drop(&mut self) {
        let mut output = io::stderr();
        if self.bracketed {
            let _ = execute!(output, DisableBracketedPaste);
        }
        let _ = output.write_all(b"\r\n");
        let _ = output.flush();
    }
}

struct RawMode;

impl RawMode {
    fn enter() -> io::Result<Self> {
        crossterm::terminal::enable_raw_mode()?;
        Ok(Self)
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

async fn read_hidden_events(max_bytes: usize) -> io::Result<String> {
    #[cfg(not(windows))]
    let mut events = EventStream::new();
    #[cfg(windows)]
    let mut events = windows::Input::new()?;
    let mut value = String::new();
    let mut too_long = false;
    while let Some(event) = events.next().await {
        match event? {
            Event::Paste(text) => value.push_str(&text),
            Event::Key(key) if key.kind != KeyEventKind::Release => match key.code {
                KeyCode::Enter if too_long => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        ui().service_too_long(),
                    ));
                }
                KeyCode::Enter => return Ok(value),
                KeyCode::Esc => {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        ui().service_cancel(),
                    ));
                }
                KeyCode::Backspace => {
                    value.pop();
                }
                KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    return Err(io::Error::new(
                        io::ErrorKind::Interrupted,
                        ui().service_cancel(),
                    ));
                }
                KeyCode::Char(character)
                    if !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                {
                    value.push(character);
                }
                _ => {}
            },
            _ => {}
        }
        too_long |= value.len() > max_bytes;
        if too_long {
            value.clear();
        }
    }
    Err(io::Error::from(io::ErrorKind::UnexpectedEof))
}

struct PaintSchedule {
    dirty: bool,
    urgent: bool,
    next_stream: Instant,
}

impl PaintSchedule {
    fn request(&mut self, urgent: bool) {
        self.dirty = true;
        self.urgent |= urgent;
    }

    fn deadline(&self, now: Instant) -> Option<Instant> {
        self.dirty
            .then_some(if self.urgent { now } else { self.next_stream })
    }

    fn ready(&self, now: Instant) -> bool {
        self.deadline(now).is_some_and(|deadline| deadline <= now)
    }

    fn painted(&mut self, start: Instant, end: Instant) {
        let render_cost = end.duration_since(start);
        self.next_stream = (start + FRAME_INTERVAL).max(end + render_cost.min(MAX_RENDER_COOLDOWN));
        self.dirty = false;
        self.urgent = false;
    }
}

fn apply_update(
    app: &mut App,
    update: Update,
    activity: &mut ActivityClock,
    paint: &mut PaintSchedule,
) {
    if matches!(update, Update::Observation(_, Observation::Heartbeat)) {
        return;
    }
    let delta = matches!(&update, Update::Observation(_, Observation::Live { event, .. })
        if matches!(event["type"].as_str(), Some("text" | "thinking" | "reasoning_preview" | "tool_arguments" | "tool_output" | "model_output_usage")));
    app.update(update);
    activity.observe(app, Instant::now());
    paint.request(!delta);
}

/// Only the event source and the clock differ from an ordinary workspace.
/// No connection, effect executor, preferences or input dispatcher exists here.
#[cfg(feature = "ui-lab")]
pub(crate) fn replay(path: &std::path::Path) -> io::Result<()> {
    let mut terminal = Screen::new(Address::main(String::new()))?;
    let mut resized = false;
    'restart: loop {
        let mut reader = crate::recording::Replay::open(path)?;
        let mut next = reader.next_frame()?;
        if next.is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, ui().lab_empty()));
        }
        let mut app = App::with_session(Default::default(), None, String::new());
        let mut clock = ActivityClock::default();
        let start = Instant::now();
        let mut wall_start = SystemTime::now();
        let mut elapsed = Duration::ZERO;
        let mut paused = false;
        loop {
            let before = Instant::now();
            for _ in 0..UPDATE_BATCH {
                if paused || next.as_ref().is_none_or(|f| f.at > elapsed) {
                    break;
                }
                let frame = next.take().unwrap();
                let at = frame.at;
                if let Some(time) = frame.wall_time() {
                    wall_start = time.checked_sub(at).unwrap_or(time);
                }
                frame.apply(&mut app);
                clock.observe(&app, start + at);
                next = reader.next_frame()?;
            }
            let locale = app.locale();
            terminal.notice = Some(if next.is_none() {
                locale.lab_finished()
            } else if paused {
                locale.lab_paused()
            } else {
                locale.lab_replay()
            });
            let wall = wall_start.checked_add(elapsed).unwrap_or(wall_start);
            app.replaying = true;
            let activity = clock.sample(&app, start + elapsed, wall);
            let animate = activity.changes_with_time() || clock.confirming_phase();
            terminal.draw(&mut app, activity, std::mem::take(&mut resized))?;
            app.effects.clear();

            // Sleep through quiet periods, and wait for input indefinitely
            // when paused or finished. Only time spent playing advances events.
            if !paused && let Some(frame) = &next {
                let mut delay = frame.at.saturating_sub(elapsed);
                if !delay.is_zero() {
                    delay = delay.max(FRAME_INTERVAL);
                }
                if animate {
                    delay = delay.min(ACTIVITY_SAMPLE_INTERVAL);
                } else if app.next_deadline().is_some() {
                    delay = delay.min(Duration::from_secs(1));
                }
                let ready = event::poll(delay.saturating_sub(before.elapsed()))?;
                elapsed += before.elapsed();
                if !ready {
                    continue;
                }
            }
            match event::read()? {
                Event::Resize(..) => resized = true,
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Esc | KeyCode::Char('q') => return Ok(()),
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        return Ok(());
                    }
                    KeyCode::Char('r' | 'R') => continue 'restart,
                    KeyCode::Char(' ') if next.is_some() => paused = !paused,
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

fn connected_app(options: &ConnectionOptions) -> App {
    let workspace = options
        .workspace
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let mut app = App::new(workspace, options.remote.clone());
    app.remote |= options.token.is_some();
    app.input_history = crate::app::input_history::InputHistory::new(options);
    app.preferences(crate::config::Preferences::load(options));
    app
}

pub(crate) async fn run(
    options: ConnectionOptions,
    build: &'static str,
    #[cfg(feature = "ui-lab")] mut recorder: Option<crate::recording::Recorder>,
) -> io::Result<()> {
    let mut app = connected_app(&options);
    let mut jobs = Jobs::new(options, build);
    let mut terminal = Screen::new(app.active.clone())?;
    #[cfg(feature = "ui-lab")]
    let mut recording_error = None;
    #[cfg(feature = "ui-lab")]
    if recorder.is_some() {
        terminal.notice = Some(app.locale().lab_recording());
    }
    #[cfg(not(windows))]
    let mut events = EventStream::new();
    #[cfg(windows)]
    let mut events = windows::Input::new()?;
    let mut clipboard = Clipboard::default();
    let mut next_animation = Instant::now() + ACTIVITY_SAMPLE_INTERVAL;
    let mut activity = ActivityClock::default();
    let mut painted_activity = activity.sample(&app, Instant::now(), SystemTime::now());
    let (mut screen, mut activity_visible) =
        terminal.draw(&mut app, painted_activity.clone(), false)?;
    let mut resized = false;
    dispatch(&mut app, &mut jobs, &mut clipboard);
    let mut paint = PaintSchedule {
        dirty: false,
        urgent: false,
        next_stream: Instant::now(),
    };
    while !app.quit {
        let animate = activity.confirming_phase()
            || (activity_visible && painted_activity.changes_with_time());
        let wake = [
            paint.deadline(Instant::now()),
            animate.then_some(next_animation),
            app.next_deadline(),
        ]
        .into_iter()
        .flatten()
        .min();
        tokio::select! {
            event = events.next() => match event {
                Some(Ok(event)) => {
                    resized |= matches!(event, Event::Resize(..));
                    app.event(event, screen.buffer);
                    activity.observe(&app, Instant::now());
                    paint.request(true);
                }
                Some(Err(error)) => return Err(error),
                None => break,
            },
            _ = async {
                match app.model_editor.as_deref_mut() {
                    Some(editor) => editor.wait_for_callback().await,
                    None => std::future::pending().await,
                }
            } => paint.request(true),
            event = jobs.next() => {
                if let Some(event) = event {
                    let mut apply = |update| {
                        #[cfg(feature = "ui-lab")]
                        if let Some(writer) = &mut recorder
                            && let Err(error) = writer.record(&app, &update)
                        {
                            // A full recording volume must not interrupt a real Session.
                            recorder = None;
                            recording_error = Some(error);
                            paint.request(true);
                        }
                        apply_update(&mut app, update, &mut activity, &mut paint);
                    };
                    apply(event);
                    for _ in 1..UPDATE_BATCH {
                        let Some(event) = jobs.try_next() else { break };
                        apply(event);
                    }
                }
            },
            _ = tokio::time::sleep_until(wake.unwrap_or(next_animation).into()), if wake.is_some() => {
                if app.locale().using(||app.tick()) {
                    paint.request(true);
                }
                let start = Instant::now();
                if start >= next_animation {
                    next_animation = start + ACTIVITY_SAMPLE_INTERVAL;
                }
                let frame = activity.sample(&app, start, SystemTime::now());
                if frame.phase_changed(&painted_activity) || (activity_visible && frame != painted_activity) {
                    paint.request(false);
                }
                if paint.ready(start) {
                    #[cfg(feature = "ui-lab")]
                    if terminal.notice.is_some() {
                        terminal.notice = Some(if recording_error.is_some() {
                            app.locale().lab_failed()
                        } else {
                            app.locale().lab_recording()
                        });
                    }
                    (screen, activity_visible) = terminal.draw(&mut app, frame.clone(), std::mem::take(&mut resized))?;
                    painted_activity = frame;
                    paint.painted(start, Instant::now());
                }
            },
        }
        if app.terminal_bell.take(Instant::now()) {
            write_bell(io::stdout().lock())?;
        }
        dispatch(&mut app, &mut jobs, &mut clipboard);
    }
    #[cfg(feature = "ui-lab")]
    {
        drop(terminal);
        if let Some(error) = recording_error {
            return Err(error);
        }
        if let Some(writer) = recorder {
            writer.finish()?;
        }
    }
    Ok(())
}

fn write_bell(mut output: impl Write) -> io::Result<()> {
    output.write_all(b"\x07")?;
    output.flush()
}

fn dispatch(app: &mut App, jobs: &mut Jobs, clipboard: &mut Clipboard) {
    app.locale().using(|| {
        for effect in std::mem::take(&mut app.effects) {
            if let Job::Copy(text) = effect {
                match clipboard.copy(text) {
                    Ok(method) => app.confirmation(method),
                    Err(error) => app.problem(ui().service_copy_error(error.to_string())),
                }
            } else {
                jobs.start(effect);
            }
        }
    });
}

struct Screen {
    terminal: Terminal<FrameBackend<Stdout>>,
    painted_target: Address,
    #[cfg(feature = "ui-lab")]
    notice: Option<&'static str>,
    wide_cells: WideCells,
    _restore: Restore,
}

impl Screen {
    fn new(painted_target: Address) -> io::Result<Self> {
        let mut restore = Restore::new()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableBracketedPaste, Hide)?;
        restore.enable_input_modes(&mut stdout)?;
        let terminal = Terminal::new(FrameBackend::new(stdout))?;
        Ok(Self {
            terminal,
            painted_target,
            #[cfg(feature = "ui-lab")]
            notice: None,
            wide_cells: WideCells::default(),
            _restore: restore,
        })
    }

    fn draw(
        &mut self,
        app: &mut App,
        activity: ActivityFrame,
        resized: bool,
    ) -> io::Result<(CompletedFrame<'_>, bool)> {
        let authorization_link = match app.model_editor.as_ref().filter(|_| !app.showing_link()) {
            Some(editor) => {
                let size = self.terminal.size()?;
                app.locale()
                    .using(|| editor.authorization_link(Rect::new(0, 0, size.width, size.height)))
            }
            None => None,
        };
        self.terminal
            .backend_mut()
            .set_authorization_link(authorization_link);
        let target_changed = self.painted_target != app.active;
        if target_changed {
            self.painted_target.clone_from(&app.active);
        }
        // A shrink and a grow can collapse into one event at the old size.
        // The terminal may have discarded cells even if Ratatui sees no size change.
        if target_changed || resized {
            let size = self.terminal.size()?;
            self.terminal.resize(size.into())?;
            self.wide_cells.spans.clear();
        }
        let mut activity_visible = false;
        let wide_cells = &mut self.wide_cells;
        let frame = self.terminal.draw(|frame| {
            let area = frame.area();
            #[cfg(feature = "ui-lab")]
            let area = if let Some(notice) = self.notice
                && area.height > 1
                && app.model_editor.is_none()
            {
                let footer = Rect::new(area.x, area.bottom() - 1, area.width, 1);
                frame.render_widget(
                    ratatui::text::Line::styled(notice, crate::theme::panel()),
                    footer,
                );
                Rect {
                    height: area.height - 1,
                    ..area
                }
            } else {
                area
            };
            activity_visible = ui::render_at(frame, area, app, activity);
            app.palette.apply(frame.buffer_mut());
            wide_cells.repair(frame.buffer_mut());
        })?;
        Ok((frame, activity_visible))
    }
}

#[derive(Default)]
struct WideCells {
    area: Rect,
    spans: Vec<std::ops::Range<usize>>,
}

impl WideCells {
    fn repair(&mut self, buffer: &mut Buffer) {
        if self.area == buffer.area {
            for span in self.spans.drain(..) {
                let current_width = buffer.content[span.start].cell_width() as usize;
                for cell in
                    &mut buffer.content[(span.start + current_width.max(1)).min(span.end)..span.end]
                {
                    if cell.diff_option == CellDiffOption::None {
                        cell.diff_option = CellDiffOption::AlwaysUpdate;
                    }
                }
            }
        } else {
            self.spans.clear();
        }
        self.area = buffer.area;
        let row_width = usize::from(self.area.width);
        if row_width == 0 {
            return;
        }
        for (index, cell) in buffer.content.iter().enumerate() {
            let width = cell.cell_width() as usize;
            if width > 1 {
                let end = index + width.min(row_width - index % row_width);
                self.spans.push(index..end);
            }
        }
    }
}

pub(crate) struct AuthorizationLink {
    url: String,
    pub(crate) label: &'static str,
    label_position: Position,
    area: Rect,
    first_row: usize,
}

impl AuthorizationLink {
    pub(crate) fn new(url: &str, label_position: Position, area: Rect, first_row: usize) -> Self {
        let mut link = Self {
            url: url.to_owned(),
            label: ui().auth_open(),
            label_position,
            area,
            first_row,
        };
        link.first_row = first_row.min(link.last_page_start());
        link
    }

    pub(crate) fn first_row(&self) -> usize {
        self.first_row
    }

    pub(crate) fn last_page_start(&self) -> usize {
        self.url
            .len()
            .div_ceil(usize::from(self.area.width.max(1)))
            .saturating_sub(self.area.height.into())
    }

    pub(crate) fn rows(&self) -> impl Iterator<Item = (u16, &str)> {
        self.url
            .as_bytes()
            .chunks(usize::from(self.area.width.max(1)))
            .skip(self.first_row)
            .take(usize::from(self.area.height))
            .enumerate()
            .map(|(row, text)| {
                (
                    self.area.y + row as u16,
                    std::str::from_utf8(text).expect("encoded URL is ASCII"),
                )
            })
    }

    fn draw(&self, commands: &mut Vec<u8>) -> io::Result<()> {
        queue!(
            commands,
            MoveTo(self.label_position.x, self.label_position.y)
        )?;
        write!(
            commands,
            "\x1b]8;;{}\x1b\\{}\x1b]8;;\x1b\\",
            self.url, self.label
        )?;
        if self.last_page_start() == 0 {
            queue!(commands, MoveTo(self.area.x, self.area.y))?;
            commands.write_all(self.url.as_bytes())?;
        }
        Ok(())
    }
}

pub(crate) struct FrameBackend<W> {
    output: W,
    commands: Vec<u8>,
    position: Position,
    visible: bool,
    painted_cursor: Option<Position>,
    authorization_link: Option<AuthorizationLink>,
}

impl<W: Write> FrameBackend<W> {
    pub(crate) fn new(output: W) -> Self {
        Self {
            output,
            commands: Vec::new(),
            position: Position::ORIGIN,
            visible: false,
            painted_cursor: None,
            authorization_link: None,
        }
    }

    pub(crate) fn set_authorization_link(&mut self, link: Option<AuthorizationLink>) {
        self.authorization_link = link;
    }

    fn begin(&mut self) -> io::Result<()> {
        if self.commands.is_empty() {
            queue!(self.commands, BeginSynchronizedUpdate)?;
            if self.painted_cursor.is_some() {
                queue!(self.commands, Hide)?;
            }
        }
        Ok(())
    }
}

impl<W: Write> Backend for FrameBackend<W> {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        let mut content = content.peekable();
        if content.peek().is_none() {
            return Ok(());
        }
        self.begin()?;
        CrosstermBackend::new(&mut self.commands).draw(content)
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.visible = false;
        Ok(())
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.visible = true;
        Ok(())
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        self.position = position.into();
        Ok(())
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        CrosstermBackend::new(io::sink()).get_cursor_position()
    }

    fn size(&self) -> io::Result<Size> {
        CrosstermBackend::new(io::sink()).size()
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        CrosstermBackend::new(io::sink()).window_size()
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_region(ClearType::All)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.begin()?;
        CrosstermBackend::new(&mut self.commands).clear_region(clear_type)
    }

    fn flush(&mut self) -> io::Result<()> {
        let cursor = self.visible.then_some(self.position);
        if self.commands.is_empty() && cursor == self.painted_cursor {
            return Ok(());
        }
        self.begin()?;
        let bytes = &mut self.commands;
        if let Some(link) = &self.authorization_link {
            link.draw(bytes)?;
        }
        if let Some(Position { x, y }) = cursor {
            queue!(bytes, MoveTo(x, y), Show)?;
        }
        queue!(bytes, EndSynchronizedUpdate)?;
        self.output.write_all(bytes)?;
        self.output.flush()?;
        bytes.clear();
        self.painted_cursor = cursor;
        Ok(())
    }
}

struct Restore {
    enhanced_keyboard: bool,
    #[cfg(not(windows))]
    _raw: RawMode,
    #[cfg(windows)]
    _modes: windows::ConsoleModes,
}

impl Restore {
    fn new() -> io::Result<Self> {
        Ok(Self {
            enhanced_keyboard: false,
            #[cfg(not(windows))]
            _raw: RawMode::enter()?,
            #[cfg(windows)]
            _modes: windows::ConsoleModes::enter()?,
        })
    }

    #[cfg(not(windows))]
    fn enable_input_modes(&mut self, stdout: &mut Stdout) -> io::Result<()> {
        use crossterm::event::{
            EnableMouseCapture, KeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
        };

        execute!(stdout, EnableMouseCapture)?;
        self.enhanced_keyboard = execute!(
            stdout,
            PushKeyboardEnhancementFlags(
                KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                    | KeyboardEnhancementFlags::REPORT_EVENT_TYPES
            )
        )
        .is_ok();
        Ok(())
    }

    #[cfg(windows)]
    fn enable_input_modes(&mut self, stdout: &mut Stdout) -> io::Result<()> {
        stdout.write_all(b"\x1b[?1002h\x1b[?1006h")?;
        self.enhanced_keyboard = true;
        stdout.write_all(b"\x1b[>1u")?;
        stdout.flush()
    }

    #[cfg(not(windows))]
    fn disable_input_modes(&self, stdout: &mut Stdout) {
        use crossterm::event::{DisableMouseCapture, PopKeyboardEnhancementFlags};

        if self.enhanced_keyboard {
            let _ = execute!(stdout, PopKeyboardEnhancementFlags);
        }
        let _ = execute!(stdout, DisableMouseCapture);
    }

    #[cfg(windows)]
    fn disable_input_modes(&self, stdout: &mut Stdout) {
        if self.enhanced_keyboard {
            let _ = stdout.write_all(b"\x1b[<1u");
        }
        let _ = stdout.write_all(b"\x1b[?1006l\x1b[?1002l");
        let _ = stdout.flush();
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        self.disable_input_modes(&mut stdout);
        let _ = execute!(stdout, DisableBracketedPaste);
        let _ = execute!(stdout, LeaveAlternateScreen);
        let _ = execute!(stdout, Show);
    }
}

#[derive(Default)]
struct Clipboard {
    native: Option<arboard::Clipboard>,
}

impl Clipboard {
    fn copy(&mut self, text: String) -> io::Result<&'static str> {
        if self.native.is_none() {
            self.native = arboard::Clipboard::new().ok();
        }
        if let Some(clipboard) = &mut self.native {
            if clipboard.set_text(text.as_str()).is_ok() {
                return Ok(ui().service_copied());
            }
        }
        send_to_terminal_clipboard(&text)?;
        Ok(ui().service_clipboard())
    }
}

pub(crate) fn send_to_terminal_clipboard(text: &str) -> io::Result<()> {
    let mut terminal = io::stdout().lock();
    write!(terminal, "\x1b]52;c;{}\x07", STANDARD.encode(text))?;
    terminal.flush()
}

#[cfg(test)]
mod tests {
    use ratatui::backend::{Backend, ClearType};
    use ratatui::buffer::Cell;
    use ratatui::layout::{Position, Rect};

    use super::{
        AuthorizationLink, Duration, FRAME_INTERVAL, FrameBackend, Instant, PaintSchedule,
    };

    #[test]
    fn notifications_write_one_terminal_bel() {
        let mut output = Vec::new();
        super::write_bell(&mut output).unwrap();
        assert_eq!(output, b"\x07");
    }

    #[test]
    fn color_suppression_preserves_attributes_across_color_changes() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::{Color, Style};

        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        buffer.set_string(0, 0, "X", Style::new().fg(Color::Yellow).bg(Color::Blue));
        buffer.set_string(
            1,
            0,
            "Y",
            Style::new().fg(Color::Green).bg(Color::Blue).underlined(),
        );
        toml::from_str::<crate::theme::Theme>("depth = 'mono'")
            .unwrap()
            .resolve()
            .unwrap()
            .apply(&mut buffer);

        let mut backend = FrameBackend::new(Vec::new());
        backend
            .draw(
                buffer
                    .content
                    .iter()
                    .enumerate()
                    .map(|(x, cell)| (x as u16, 0, cell)),
            )
            .unwrap();
        backend.flush().unwrap();
        assert!(String::from_utf8_lossy(&backend.output).contains("X\x1b[4mY"));
    }

    #[test]
    fn a_wide_glyph_moving_left_repaints_its_old_background() {
        use std::num::NonZeroU16;

        use ratatui::backend::{Backend, CrosstermBackend};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::{Modifier, Style};

        let area = Rect::new(0, 0, 5, 1);
        let blank = Buffer::empty(area);
        let mut old = blank.clone();
        let inverted = Style::new().add_modifier(Modifier::REVERSED);
        old.set_string(1, 0, "雪", inverted);
        let mut next = blank.clone();
        next.set_string(0, 0, "雪", inverted);
        let mut wide = super::WideCells::default();
        wide.repair(&mut old);
        let mut bytes = Vec::new();
        let mut backend = CrosstermBackend::new(&mut bytes);
        backend.draw(blank.diff_iter(&old)).unwrap();
        wide.repair(&mut next);
        backend.draw(old.diff_iter(&next)).unwrap();

        let mut terminal = vt100::Parser::new(NonZeroU16::MIN, NonZeroU16::new(5).unwrap(), 0);
        terminal.process(&bytes);
        let screen = terminal.screen();
        assert!(screen.cell(0, 0).unwrap().inverse());
        assert!(
            !screen.cell(0, 2).unwrap().inverse(),
            "{:?}",
            String::from_utf8_lossy(&bytes)
        );
    }

    #[test]
    fn an_authorization_badge_links_to_the_complete_raw_url() {
        let url = "https://example.test/authorize?state=example";
        let mut backend = FrameBackend::new(Vec::new());
        let link = AuthorizationLink::new(url, Position::new(1, 1), Rect::new(1, 3, 20, 3), 0);
        assert_eq!(url, link.rows().map(|(_, text)| text).collect::<String>());
        assert_eq!(0, link.last_page_start());
        backend.set_authorization_link(Some(link));
        let mut cell = Cell::EMPTY;
        cell.set_symbol("X");
        backend.draw([(1, 1, &cell)].into_iter()).unwrap();
        backend.flush().unwrap();
        let output = String::from_utf8(backend.output).unwrap();
        let hyperlink = format!(
            "\x1b[2;2H\x1b]8;;{url}\x1b\\{}\x1b]8;;\x1b\\",
            "[Open authorization link]"
        );
        assert!(output.contains(&hyperlink));
        assert!(output.contains(&format!("\x1b[4;2H{url}")));
        let scrolled =
            AuthorizationLink::new(url, Position::new(1, 1), Rect::new(1, 3, 20, 2), usize::MAX);
        assert_eq!(1, scrolled.first_row());
        assert_eq!(
            &url[20..],
            scrolled.rows().map(|(_, text)| text).collect::<String>()
        );
    }

    #[test]
    fn streaming_bursts_share_frames_and_input_bypasses_the_render_budget() {
        let start = Instant::now();
        let mut paint = PaintSchedule {
            dirty: false,
            urgent: false,
            next_stream: start,
        };
        for _ in 0..10_000 {
            paint.request(false);
        }
        assert!(paint.ready(start));
        let end = start + Duration::from_millis(40);
        paint.painted(start, end);
        assert!(!paint.ready(end));
        paint.request(false);
        assert!(!paint.ready(end + Duration::from_millis(39)));
        assert_eq!(paint.deadline(end), Some(end + Duration::from_millis(40)));
        assert!(paint.ready(end + Duration::from_millis(40)));
        paint.request(true);
        assert!(paint.ready(end));
    }
    #[test]
    fn short_frames_keep_a_fixed_interval_between_their_starts() {
        let start = Instant::now();
        let mut paint = PaintSchedule {
            dirty: true,
            urgent: false,
            next_stream: start,
        };
        let end = start + Duration::from_millis(2);
        paint.painted(start, end);
        paint.request(false);
        assert_eq!(paint.deadline(end), Some(start + FRAME_INTERVAL));
    }

    #[test]
    fn terminal_frames_keep_cursor_hidden_during_cell_updates_and_move_before_showing() {
        let mut backend = FrameBackend::new(Vec::new());
        backend.show_cursor().unwrap();
        backend.set_cursor_position((5, 4)).unwrap();
        backend.flush().unwrap();
        assert_eq!(backend.output, b"\x1b[?2026h\x1b[5;6H\x1b[?25h\x1b[?2026l");
        backend.output.clear();

        backend.clear_region(ClearType::All).unwrap();
        let mut cell = Cell::EMPTY;
        cell.set_symbol("X");
        backend.draw([(1, 1, &cell)].into_iter()).unwrap();
        backend.show_cursor().unwrap();
        backend.set_cursor_position((8, 6)).unwrap();
        assert!(backend.output.is_empty());
        backend.flush().unwrap();
        let output = String::from_utf8_lossy(&backend.output);
        assert!(output.starts_with("\x1b[?2026h\x1b[?25l\x1b[2J"));
        assert!(output.contains("\x1b[2;2HX"));
        assert!(output.ends_with("\x1b[7;9H\x1b[?25h\x1b[?2026l"));

        backend.output.clear();
        backend.draw(std::iter::empty()).unwrap();
        backend.flush().unwrap();
        assert!(backend.output.is_empty());
    }
}
