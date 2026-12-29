use std::io::{self, IsTerminal, Write};

use kuku::adapter::{
    SubscriptionLogin, SubscriptionLoginProgress, SubscriptionStatus, discover_models,
    sign_out_subscription, subscription_account_info,
};
use kuku::config::{
    ProviderConfig, ProviderProxy, ProxyAuth, SubscriptionAccount, SubscriptionChannel,
};
use kuku_tui::SubscriptionSettings;

use crate::cli_args::{ConnectionArgs, SubscriptionAuthCommand, SubscriptionProxyArgs};

use super::CliResult;

pub(super) async fn run(command: SubscriptionAuthCommand, target: &ConnectionArgs) -> CliResult {
    let settings = SubscriptionSettings::load(target.options()).await?;
    match command {
        SubscriptionAuthCommand::Login {
            channel,
            name,
            proxy,
        } => {
            login(
                &settings,
                channel.into(),
                name.as_deref(),
                proxy_settings(proxy),
            )
            .await
        }
        SubscriptionAuthCommand::List => {
            for (name, account, _) in settings.connections() {
                let info = subscription_account_info(account)?;
                let email = info.masked_email.as_deref().unwrap_or("—");
                println!(
                    "{}\t{}\t{}\t{}",
                    account.channel().as_str(),
                    name,
                    email,
                    status(info.status)
                );
            }
            Ok(())
        }
        SubscriptionAuthCommand::Logout { channel, name } => {
            let (_, account, connection) = saved_connection(&settings, channel.into(), &name)?;
            if !sign_out_subscription(account, &connection.options.proxy).await? {
                println!("Signed out locally. Remote revocation could not be confirmed.");
                println!("Manage usage: {}", account.channel().usage_url());
            } else {
                println!("Signed out of {name}.");
            }
            Ok(())
        }
        SubscriptionAuthCommand::Proxy {
            channel,
            name,
            proxy,
        } => {
            let (_, account, _) = saved_connection(&settings, channel.into(), &name)?;
            let proxy = proxy_settings(proxy)
                .ok_or("choose --proxy URL, --proxy-from-env, or --no-proxy")?;
            let name = settings.save_connection(account, &proxy)?;
            println!(
                "Saved network settings for {name}. The service uses them after reloading configuration."
            );
            Ok(())
        }
        SubscriptionAuthCommand::Models { channel, name } => {
            let (_, _, connection) = saved_connection(&settings, channel.into(), &name)?;
            for model in discover_models(connection).await? {
                if let Some(label) = model
                    .name
                    .filter(|label| !label.chars().any(char::is_control))
                {
                    println!("{}\t{label}", model.id);
                } else {
                    println!("{}", model.id);
                }
            }
            Ok(())
        }
    }
}

async fn login(
    settings: &SubscriptionSettings,
    channel: SubscriptionChannel,
    name: Option<&str>,
    proxy: Option<ProviderProxy>,
) -> CliResult {
    if !io::stdin().is_terminal() {
        return Err("subscription sign-in needs a terminal for hidden callback input".into());
    }
    let saved = name.and_then(|name| settings.connection(channel, name));
    let proxy = proxy
        .or_else(|| saved.map(|(_, _, connection)| connection.options.proxy.clone()))
        .unwrap_or_default();
    let name = match saved {
        Some((_, account, _)) => Some(account.name()?),
        None => name,
    };
    let mut attempt = Box::new(
        SubscriptionLogin::start(settings.private_data_dir()?, channel, name, proxy.clone())
            .await?,
    );
    let login = loop {
        let listener = attempt.listen_for_callback()?;
        print_authorization_link(attempt.authorization_url())?;
        if listener.is_some() {
            println!(
                "Sign-in on this device continues automatically. If using another device, paste the full callback URL."
            );
        } else {
            println!("After authorization, copy the full address even if the page cannot connect.");
        }
        let callback = wait_for_callback(
            listener,
            attempt.callback_expiration(),
            kuku_tui::read_hidden_line("Paste the callback URL: ", 64 * 1024),
        )
        .await?;
        match attempt.complete_or_retry(&callback).await? {
            SubscriptionLoginProgress::Completed(login) => break login,
            SubscriptionLoginProgress::Retry(new_attempt) => {
                println!("OpenAI rejected the code. Use the new authorization link below.");
                attempt = new_attempt;
            }
        }
    };
    let connection_name = settings.save_connection(&login.account, &proxy)?;
    if let Some(email) = login.info.masked_email.as_deref() {
        println!("{email}: {}", status(login.info.status));
    } else {
        println!("{connection_name}: {}", status(login.info.status));
    }
    println!("Model connection: {connection_name}");
    if login.info.status == SubscriptionStatus::SignedIn {
        println!("Start `kuku` and use `/model` to select the connection.");
    }
    println!("Manage usage: {}", channel.usage_url());
    Ok(())
}

async fn wait_for_callback(
    listener: Option<impl Future<Output = kuku::Result<String>>>,
    expiration: impl Future<Output = kuku::Error>,
    paste: impl Future<Output = io::Result<String>>,
) -> kuku::Result<String> {
    // Keep a single hidden input alive if the listener fails during a paste.
    tokio::select! {
        url = async {
            if let Some(listener) = listener {
                match listener.await {
                    Err(kuku::Error::Io(_)) => {
                        eprint!("\r\nAutomatic sign-in stopped. Paste the full callback URL and press Enter. ");
                    }
                    result => return result,
                }
            }
            Err(expiration.await)
        } => url,
        url = paste => Ok(url?),
    }
}

fn print_authorization_link(url: &str) -> io::Result<()> {
    println!("Open the authorization page in your browser.");
    if io::stdout().is_terminal() && std::env::var("TERM").as_deref() != Ok("dumb") {
        println!("\x1b]8;;{url}\x1b\\[Open authorization link]\x1b]8;;\x1b\\");
    }
    println!("\n---- Authorization URL ----\n\n{url}\n\n---- End authorization URL ----\n");
    io::stdout().flush()
}

fn saved_connection<'a>(
    settings: &'a SubscriptionSettings,
    channel: SubscriptionChannel,
    name: &str,
) -> Result<(&'a str, &'a SubscriptionAccount, &'a ProviderConfig), Box<dyn std::error::Error>> {
    settings
        .connection(channel, name)
        .ok_or_else(|| format!("unknown {} account; see `kuku auth list`", channel.as_str()).into())
}

fn proxy_settings(args: SubscriptionProxyArgs) -> Option<ProviderProxy> {
    if args.no_proxy {
        return Some(ProviderProxy::Direct);
    }
    if args.proxy_from_env {
        return Some(ProviderProxy::Environment);
    }
    let url = args.proxy?;
    let auth = args.proxy_user.map(|username| ProxyAuth {
        username,
        password_env: args.proxy_password_env,
        password_file: args.proxy_password_file,
    });
    Some(ProviderProxy::Explicit { url, auth })
}

fn status(status: SubscriptionStatus) -> &'static str {
    match status {
        SubscriptionStatus::SignedIn => "signed in",
        SubscriptionStatus::PlanDisabled => "plan usage permission needed",
        SubscriptionStatus::SignedOut => "signed out",
    }
}

#[cfg(test)]
mod tests {
    use std::future::{pending, ready};
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    #[tokio::test]
    async fn callback_wait_keeps_paste_alive_after_listener_failure() {
        let (started, editing) = tokio::sync::oneshot::channel();
        let (failed, resume) = tokio::sync::oneshot::channel();
        let listener = async {
            editing.await.unwrap();
            failed.send(()).unwrap();
            Err(io::Error::from(io::ErrorKind::ConnectionAborted).into())
        };
        let paste = async {
            started.send(()).unwrap();
            resume.await.unwrap();
            Ok("pasted".into())
        };
        let callback = timeout(
            Duration::from_secs(1),
            wait_for_callback(Some(listener), pending(), paste),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!("pasted", callback);
    }

    #[tokio::test]
    async fn callback_wait_drops_hidden_input_when_the_browser_finishes() {
        let (started, editing) = tokio::sync::oneshot::channel();
        let (guard, mut released) = tokio::sync::oneshot::channel::<()>();
        let paste = async move {
            let _guard = guard;
            started.send(()).unwrap();
            pending().await
        };
        let listener = async {
            editing.await.unwrap();
            Ok("automatic".into())
        };
        let callback = timeout(
            Duration::from_secs(1),
            wait_for_callback(Some(listener), pending(), paste),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!("automatic", callback);
        assert_eq!(
            released.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
    }

    #[tokio::test]
    async fn callback_wait_times_out_without_a_listener_and_respects_cancel() {
        let expiration = kuku::Error::InvalidArgument("expired".into());
        let error = wait_for_callback(
            None::<std::future::Pending<kuku::Result<String>>>,
            ready(expiration),
            pending(),
        )
        .await
        .unwrap_err();
        assert!(matches!(error, kuku::Error::InvalidArgument(reason) if reason == "expired"));

        let cancel = io::Error::from(io::ErrorKind::Interrupted);
        let error = wait_for_callback(Some(pending()), pending(), ready(Err(cancel)))
            .await
            .unwrap_err();
        assert!(
            matches!(error, kuku::Error::Io(error) if error.kind() == io::ErrorKind::Interrupted)
        );
    }
}
