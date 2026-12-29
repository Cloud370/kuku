//! Full-screen terminal client for kuku's Session service.

use std::io::{self, IsTerminal};

use kuku_client::ConnectionOptions;

mod app;
mod browser;
mod clipboard;
mod config;
mod contextual;
mod editor;
mod feedback;
mod i18n;
mod interaction;
mod jobs;
mod keys;
mod local_settings;
mod markup;
mod menu;
mod model_default;
mod notifications;
mod onboarding;
mod output;
#[cfg(feature = "ui-lab")]
mod recording;
mod retry_notice;
mod selection;
mod setup;
mod statusline;
mod terminal;
mod text;
mod theme;
mod transcript;
mod ui;

pub use setup::SubscriptionSettings;
pub use terminal::read_hidden_line;

/// Run the interactive Session client using the supplied connection and workspace selection.
pub async fn run(options: ConnectionOptions, build: &'static str) -> io::Result<()> {
    require_terminal()?;
    terminal::run(
        options,
        build,
        #[cfg(feature = "ui-lab")]
        None,
    )
    .await
}

#[cfg(feature = "ui-lab")]
/// Run the regular client, saving observed Session data in a new local file.
pub async fn record(
    options: ConnectionOptions,
    build: &'static str,
    path: &std::path::Path,
) -> io::Result<()> {
    require_terminal()?;
    terminal::run(options, build, Some(recording::Recorder::create(path)?)).await
}

#[cfg(feature = "ui-lab")]
/// Render a Session recording locally without starting a service or submitting input.
pub fn replay(path: &std::path::Path) -> io::Result<()> {
    require_terminal()?;
    terminal::replay(path)
}

fn require_terminal() -> io::Result<()> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Interactive kuku needs a terminal. Use `kuku run` for scripts.",
        ));
    }
    Ok(())
}

/// Open an HTTP or HTTPS URL in the user's browser.
fn open_browser(url: &str) -> io::Result<()> {
    browser::open_with(url, |url| open::that_detached(url))
}
