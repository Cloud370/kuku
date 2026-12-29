use crate::i18n::ui;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use futures_util::FutureExt;
use kuku::adapter::{
    SubscriptionLogin, SubscriptionLoginProgress, SubscriptionLoginResult, SubscriptionStatus,
};
use kuku::config::{ProviderProxy, SubscriptionChannel};
use ratatui::{
    Frame,
    layout::{Position, Rect},
};
use tokio::task::JoinHandle;

use crate::editor::Editor;
use crate::terminal::{AuthorizationLink, send_to_terminal_clipboard};
use crate::theme::{ACCENT, MUTED, WARNING};

use super::super::config::Settings;
use super::super::state::{SetupState, SetupStep, edit_field};
use super::super::ui::{field, line};
use super::super::{ConnectionChoice, Finish};

const MAX_CALLBACK_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(35);
const RAW_URL_ROW: u16 = 3;

pub(in crate::setup) struct Enrollment {
    channel: SubscriptionChannel,
    name: Editor,
    callback: Editor,
    url_first_row: usize,
    url_copy_sent: bool,
    url_retry: bool,
    stage: Stage,
    next_poll: Option<Instant>,
}

type CallbackListener = std::pin::Pin<Box<dyn Future<Output = kuku::Result<String>> + Send + Sync>>;

#[derive(Default)]
enum Stage {
    #[default]
    Settings,
    Preparing(ProviderProxy, JoinHandle<kuku::Result<SubscriptionLogin>>),
    Authorizing {
        proxy: ProviderProxy,
        attempt: Box<SubscriptionLogin>,
        listener: Option<CallbackListener>,
    },
    Verifying(
        ProviderProxy,
        JoinHandle<kuku::Result<SubscriptionLoginProgress>>,
    ),
    // A callback can still be in the terminal's input queue when the attempt ends.
    Retry,
    Registered(ProviderProxy, SubscriptionLoginResult),
}

impl Stage {
    fn authorize(
        proxy: ProviderProxy,
        mut attempt: Box<SubscriptionLogin>,
    ) -> Result<Self, String> {
        let listener = attempt
            .listen_for_callback()
            .map_err(|err| err.to_string())?
            .map(|listener| Box::pin(listener) as CallbackListener);
        Ok(Self::Authorizing {
            proxy,
            attempt,
            listener,
        })
    }
}

impl Drop for Enrollment {
    fn drop(&mut self) {
        self.abort_pending();
    }
}

impl Enrollment {
    fn new(channel: SubscriptionChannel) -> Self {
        Self {
            channel,
            name: Editor::default(),
            callback: Editor::default(),
            url_first_row: 0,
            url_copy_sent: false,
            url_retry: false,
            stage: Stage::Settings,
            next_poll: None,
        }
    }

    fn abort_pending(&self) {
        match &self.stage {
            Stage::Preparing(_, task) => task.abort(),
            Stage::Verifying(_, task) => task.abort(),
            _ => {}
        }
    }

    fn begin(&mut self, settings: &Settings, selected_proxy: &ProviderProxy) -> Result<(), String> {
        let data_dir = settings
            .private_data_dir()
            .map_err(|err| err.to_string())?
            .to_owned();
        let channel = self.channel;
        let name = self.name.text().trim();
        let mut proxy = selected_proxy.clone();
        let saved = settings.subscription_connection(channel, name);
        let saved_proxy = saved.map(|(_, _, connection)| &connection.options.proxy);
        if let (
            ProviderProxy::Explicit { url, auth },
            Some(ProviderProxy::Explicit {
                url: saved_url,
                auth: saved_auth,
            }),
        ) = (&mut proxy, saved_proxy)
        {
            if url == saved_url && auth.is_none() {
                *auth = saved_auth.clone();
            }
        }
        let name = match saved {
            Some((_, account, _)) => {
                Some(account.name().map_err(|err| err.to_string())?.to_owned())
            }
            None => (!name.is_empty()).then(|| name.to_owned()),
        };
        let login_proxy = proxy.clone();
        let task = tokio::spawn(async move {
            SubscriptionLogin::start(&data_dir, channel, name.as_deref(), login_proxy).await
        });
        self.stage = Stage::Preparing(proxy, task);
        self.url_first_row = 0;
        self.url_copy_sent = false;
        self.url_retry = false;
        self.next_poll = Some(Instant::now());
        Ok(())
    }

    fn submit(&mut self, callback: String) {
        let Stage::Authorizing { proxy, attempt, .. } = std::mem::take(&mut self.stage) else {
            unreachable!("submitting an authorization callback");
        };
        let task = tokio::spawn(async move { attempt.complete_or_retry(&callback).await });
        self.stage = Stage::Verifying(proxy, task);
        self.next_poll = Some(Instant::now());
    }

    fn poll(&mut self) -> Option<Result<(), String>> {
        let now = Instant::now();
        if self.next_poll.is_none_or(|at| at > now) {
            return None;
        }
        let stage = match &mut self.stage {
            Stage::Preparing(proxy, task) => {
                ready(task)?.and_then(|attempt| Stage::authorize(proxy.clone(), Box::new(attempt)))
            }
            Stage::Verifying(proxy, task) => ready(task)?.and_then(|progress| match progress {
                SubscriptionLoginProgress::Completed(login) => {
                    Ok(Stage::Registered(proxy.clone(), login))
                }
                SubscriptionLoginProgress::Retry(attempt) => {
                    self.url_first_row = 0;
                    self.url_copy_sent = false;
                    self.url_retry = true;
                    Stage::authorize(proxy.clone(), attempt)
                }
            }),
            Stage::Registered(..) => return Some(Ok(())),
            _ => return None,
        };
        self.next_poll = None;
        match stage {
            Ok(stage) => {
                self.stage = stage;
                Some(Ok(()))
            }
            Err(error) => {
                self.stage = if self.verifying() {
                    Stage::Retry
                } else {
                    Stage::Settings
                };
                Some(Err(error))
            }
        }
    }

    fn edit_callback(&mut self, event: Event) -> Result<(), String> {
        match event {
            Event::Paste(text) if text.len() > MAX_CALLBACK_BYTES => {
                return Err(ui().setup_callback_long().into());
            }
            Event::Paste(text) => self.callback.set_text(text),
            Event::Key(key) if key.code == KeyCode::Enter => {
                if self.callback.text().trim().is_empty() {
                    return Err(ui().setup_callback_empty().into());
                }
                let callback = self.callback.take_text();
                self.submit(callback);
            }
            Event::Key(key)
                if key.code == KeyCode::Char('y')
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                if let Stage::Authorizing { attempt, .. } = &self.stage {
                    send_to_terminal_clipboard(attempt.authorization_url())
                        .map_err(|error| error.to_string())?;
                    self.url_copy_sent = true;
                }
            }
            Event::Key(key) if key.code == KeyCode::PageUp => {
                self.url_first_row = self.url_first_row.saturating_sub(8);
            }
            Event::Key(key) if key.code == KeyCode::PageDown => {
                self.url_first_row = self.url_first_row.saturating_add(8);
            }
            Event::Key(key)
                if key.code == KeyCode::Char('a')
                    && key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                self.callback.set_text(String::new());
            }
            Event::Key(key) if self.callback.text().len() < MAX_CALLBACK_BYTES - 4 => {
                edit_field(&mut self.callback, key);
            }
            _ => {}
        }
        Ok(())
    }

    pub(in crate::setup) fn link(&self, area: Rect) -> Option<AuthorizationLink> {
        let Stage::Authorizing { attempt, .. } = &self.stage else {
            return None;
        };
        Some(AuthorizationLink::new(
            attempt.authorization_url(),
            Position::new(area.x, area.y),
            Rect::new(
                area.x,
                area.y + RAW_URL_ROW,
                area.width,
                area.height.saturating_sub(RAW_URL_ROW + 5),
            ),
            self.url_first_row,
        ))
    }

    pub(in crate::setup) fn verifying(&self) -> bool {
        matches!(self.stage, Stage::Verifying(..))
    }

    pub(in crate::setup) fn render_authorization(
        &mut self,
        frame: &mut Frame<'_>,
        area: Rect,
        problem: Option<&str>,
    ) -> bool {
        let Some(link) = self.link(area) else {
            return false;
        };
        frame.render_widget(ratatui::widgets::Clear, area);
        self.url_first_row = link.first_row();
        let mut row = 0;
        let clipboard = if self.url_copy_sent {
            format!(" · {}", ui().auth_sent())
        } else {
            String::new()
        };
        let actions = format!("{}  [Ctrl+Y {}]{clipboard}", link.label, ui().auth_copy());
        line(frame, area, &mut row, &actions, ACCENT);
        let heading = if self.url_retry {
            ui().setup_auth_new()
        } else {
            ui().setup_auth_url()
        };
        line(frame, area, &mut row, heading, MUTED);
        row += 1;
        for (_, text) in link.rows() {
            line(frame, area, &mut row, text, ACCENT);
        }
        row += 1;
        let end = if link.last_page_start() == 0 {
            ui().setup_auth_end()
        } else {
            ui().setup_auth_scroll()
        };
        line(frame, area, &mut row, end, MUTED);
        if self.callback.text().is_empty() {
            let prompt = format!("{} > ", ui().auth_callback());
            let input_row = row;
            line(frame, area, &mut row, &prompt, ACCENT);
            if input_row < area.height {
                frame.set_cursor_position((
                    area.x + unicode_width::UnicodeWidthStr::width(prompt.as_str()) as u16,
                    area.y + input_row,
                ));
            }
            if problem.is_none() {
                let help = if self.url_retry {
                    ui().setup_auth_denied()
                } else if matches!(
                    self.stage,
                    Stage::Authorizing {
                        listener: Some(_),
                        ..
                    }
                ) {
                    ui().setup_auth_auto()
                } else {
                    ui().setup_auth_help()
                };
                line(frame, area, &mut row, help, MUTED);
            }
        } else {
            line(frame, area, &mut row, ui().setup_auth_pasted(), MUTED);
        }
        if let Some(problem) = problem {
            line(frame, area, &mut row, problem, WARNING);
        }
        line(frame, area, &mut row, ui().setup_auth_exit(), MUTED);
        true
    }

    pub(in crate::setup) fn render(&mut self, frame: &mut Frame<'_>, area: Rect, row: &mut u16) {
        line(frame, area, row, ui().setup_auth_title(), ACCENT);
        match self.stage {
            Stage::Settings => {
                line(frame, area, row, ui().setup_auth_name(), MUTED);
                field(frame, area, row, &mut self.name);
                line(frame, area, row, ui().setup_auth_next(), MUTED);
            }
            Stage::Preparing(..) => line(frame, area, row, ui().setup_auth_preparing(), MUTED),
            Stage::Authorizing { .. } => unreachable!("authorization uses the full terminal width"),
            Stage::Verifying(..) => line(frame, area, row, ui().setup_auth_check(), MUTED),
            Stage::Retry => line(
                frame,
                area,
                row,
                &format!("Enter · {}", ui().setup_retry()),
                MUTED,
            ),
            Stage::Registered(..) => line(frame, area, row, ui().setup_auth_save(), MUTED),
        }
    }
}

fn ready<T>(task: &mut JoinHandle<kuku::Result<T>>) -> Option<Result<T, String>> {
    task.now_or_never().map(|result| match result {
        Ok(result) => result.map_err(|err| err.to_string()),
        Err(_) => Err(ui().setup_auth_failed().into()),
    })
}

impl SetupState {
    pub(in crate::setup) fn open_subscription(&mut self, channel: SubscriptionChannel) {
        self.enrollment = Some(Enrollment::new(channel));
        self.step = SetupStep::Network;
    }

    pub(in crate::setup) fn subscription_input(&mut self, event: Event, settings: &Settings) {
        let Some(flow) = &mut self.enrollment else {
            return;
        };
        if let Event::Key(key) = &event {
            if key.kind == KeyEventKind::Release || flow.verifying() {
                return;
            }
            if key.code == KeyCode::Esc {
                if matches!(flow.stage, Stage::Settings) {
                    self.previous();
                } else {
                    flow.abort_pending();
                    flow.stage = Stage::Settings;
                    flow.next_poll = None;
                    flow.callback.set_text(String::new());
                    self.problem = None;
                }
                return;
            }
            if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
                self.finish = Some(Finish::Cancel);
                return;
            }
        }
        self.problem = match (&flow.stage, event) {
            (Stage::Settings | Stage::Retry, Event::Key(key)) if key.code == KeyCode::Enter => {
                flow.begin(settings, &self.proxy).err()
            }
            (Stage::Settings, Event::Key(key)) => {
                edit_field(&mut flow.name, key);
                None
            }
            (Stage::Settings, Event::Paste(text)) => {
                flow.name.insert(&text);
                None
            }
            (Stage::Authorizing { .. }, event) => flow.edit_callback(event).err(),
            (Stage::Registered(..), Event::Key(key)) if key.code == KeyCode::Enter => {
                flow.next_poll = Some(Instant::now());
                None
            }
            _ => self.problem.take(),
        };
    }

    pub(in crate::setup) fn subscription_deadline(&self) -> Option<Instant> {
        self.enrollment.as_ref()?.next_poll
    }

    // The future stays in the stage across redraws and keystrokes. Leaving the stage
    // drops it, so no late callback can submit an old attempt or race a pasted URL.
    pub(in crate::setup) async fn wait_for_callback(&mut self) {
        let Some(flow) = self.enrollment.as_mut() else {
            return std::future::pending().await;
        };
        let Stage::Authorizing {
            attempt, listener, ..
        } = &mut flow.stage
        else {
            return std::future::pending().await;
        };
        let result = match listener.as_mut() {
            Some(wait) => wait.await,
            None => Err(attempt.callback_expiration().await),
        };
        if matches!(result, Err(kuku::Error::Io(_))) {
            // Only the automatic path failed. Keep the same link and any text already pasted.
            *listener = None;
            return;
        }
        flow.callback.set_text(String::new());
        match result {
            Ok(url) => {
                self.problem = None;
                flow.submit(url);
            }
            Err(error) => {
                flow.stage = Stage::Retry;
                self.problem = Some(error.to_string());
            }
        }
    }

    pub(in crate::setup) fn poll_subscription(&mut self, settings: &mut Settings) -> bool {
        let Some(flow) = &mut self.enrollment else {
            return false;
        };
        if flow.next_poll.is_none_or(|at| at > Instant::now()) {
            return false;
        }
        match flow.poll() {
            None => {
                flow.next_poll = Some(Instant::now() + POLL_INTERVAL);
                return false;
            }
            Some(Err(error)) => {
                self.problem = Some(error);
                return true;
            }
            Some(Ok(())) => {}
        }
        let Stage::Registered(proxy, registration) = &flow.stage else {
            return true;
        };
        flow.next_poll = None;
        let published = settings
            .reload()
            .map_err(kuku::Error::from)
            .and_then(|latest| {
                let name = latest.save_subscription_connection(&registration.account, proxy)?;
                Ok((name, latest.reload()?))
            });
        let (name, updated) = match published {
            Ok(saved) => saved,
            Err(error) => {
                self.problem = Some(error.to_string());
                return true;
            }
        };
        let status = registration.info.status;
        self.enrollment = None;
        *settings = updated;
        self.choices = settings.connection_choices();
        let choice = ConnectionChoice::Existing(name);
        self.selected = self
            .choices
            .iter()
            .position(|item| *item == choice)
            .expect("saved account is selectable");
        self.load_selection(settings);
        if status == SubscriptionStatus::SignedIn {
            self.start_discovery(settings);
        } else {
            self.step = SetupStep::Connection;
            self.problem = Some(ui().setup_auth_usage().into());
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEvent;

    async fn authorizing_with_error(
        error: kuku::Error,
    ) -> (tempfile::TempDir, Settings, SetupState, String) {
        let root = tempfile::tempdir().unwrap();
        let settings = Settings::load(kuku_client::ConnectionOptions {
            workspace: Some(root.path().to_owned()),
            data_dir: Some(root.path().join("data")),
            ..Default::default()
        })
        .await
        .unwrap();
        let mut state = SetupState::new(&settings);
        let channel = SubscriptionChannel::ChatGpt;
        state.open_subscription(channel);
        state.step = SetupStep::SubscriptionSignIn;
        let attempt = SubscriptionLogin::start(
            settings.private_data_dir().unwrap(),
            channel,
            None,
            ProviderProxy::Direct,
        )
        .await
        .unwrap();
        let link = attempt.authorization_url().to_owned();
        state.enrollment.as_mut().unwrap().stage = Stage::Authorizing {
            proxy: ProviderProxy::Direct,
            attempt: Box::new(attempt),
            listener: Some(Box::pin(std::future::ready(Err(error)))),
        };
        (root, settings, state, link)
    }

    #[tokio::test]
    async fn listener_failure_preserves_the_hidden_paste_and_escape_cancels() {
        let error = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        let (_root, settings, mut state, link) = authorizing_with_error(error.into()).await;
        state.subscription_input(Event::Paste("private callback".into()), &settings);
        state.wait_for_callback().await;
        assert!(state.wait_for_callback().now_or_never().is_none());
        let flow = state.enrollment.as_ref().unwrap();
        assert!(matches!(&flow.stage,
            Stage::Authorizing { attempt, listener: None, .. } if attempt.authorization_url() == link
        ));
        assert_eq!(flow.callback.text(), "private callback");
        assert!(state.problem.is_none());
        state.subscription_input(
            Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            &settings,
        );
        let flow = state.enrollment.as_ref().unwrap();
        assert!(matches!(flow.stage, Stage::Settings));
        assert!(flow.callback.text().is_empty());
        assert!(!settings.config_path.exists());
    }

    #[tokio::test]
    async fn expired_authorization_keeps_late_paste_out_of_the_account_name() {
        use crate::setup::SetupMode;
        use ratatui::{Terminal, backend::TestBackend};

        let expired = kuku::Error::InvalidArgument("sign-in expired".into());
        let message = expired.to_string();
        let (_root, settings, mut state, _) = authorizing_with_error(expired).await;
        state
            .enrollment
            .as_mut()
            .unwrap()
            .name
            .set_text("work".into());
        state.subscription_input(Event::Paste("partial callback".into()), &settings);
        state.wait_for_callback().await;

        // The timer can win the select before the key or paste event reaches the old prompt.
        let key = |code| Event::Key(KeyEvent::new(code, KeyModifiers::NONE));
        let callback = "http://127.0.0.1:44001/auth/callback?code=late-secret";
        state.handle(
            Event::Paste(callback.into()),
            &settings,
            SetupMode::FirstRun,
        );
        state.handle(key(KeyCode::Char('x')), &settings, SetupMode::FirstRun);
        let flow = state.enrollment.as_ref().unwrap();
        assert!(matches!(flow.stage, Stage::Retry));
        assert!(flow.callback.text().is_empty());
        assert_eq!(flow.name.text(), "work");
        assert_eq!(state.problem.as_deref(), Some(message.as_str()));
        assert!(state.subscription_deadline().is_none());
        let mut terminal = Terminal::new(TestBackend::new(96, 32)).unwrap();
        terminal
            .draw(|frame| {
                crate::setup::ui::render(frame, &settings, &mut state, SetupMode::FirstRun)
            })
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("sign-in expired"));
        assert!(!screen.contains("late-secret"));
        assert!(!screen.contains("partial callback"));

        state.handle(key(KeyCode::Esc), &settings, SetupMode::FirstRun);
        let flow = state.enrollment.as_ref().unwrap();
        assert!(matches!(flow.stage, Stage::Settings));
        assert_eq!(flow.name.text(), "work");
        assert!(state.problem.is_none());
        assert!(!settings.config_path.exists());
    }
}
