use std::io;
use std::net::Ipv4Addr;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::timeout;

use super::{
    BrowserAuthorization, CALLBACK_PATH, LOGIN_TIMEOUT, MAX_AUTH_BYTES, SubscriptionLogin, expired,
    parse_callback,
};
use crate::{Error, Result};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);

impl SubscriptionLogin {
    /// Wait for this link to expire while accepting a manually pasted callback.
    /// Take the deadline after reserving the port, since a collision may replace the link.
    pub fn callback_expiration(&self) -> impl Future<Output = Error> + Send + Sync + use<> {
        let deadline = self.browser.started + LOGIN_TIMEOUT;
        async move {
            tokio::time::sleep_until(deadline.into()).await;
            expired()
        }
    }

    /// Reserve this attempt's loopback port before showing the authorization URL.
    /// A port collision may regenerate the link. Poll the future on Tokio with I/O and time enabled.
    /// On `None` or a listener I/O error, keep accepting paste until [Self::callback_expiration].
    /// Drop the returned future to stop accepting callbacks, including when paste wins.
    pub fn listen_for_callback(
        &mut self,
    ) -> Result<Option<impl Future<Output = Result<String>> + Send + Sync + use<>>> {
        for _ in 0..4 {
            let port = self
                .browser
                .redirect
                .port()
                .expect("loopback redirect port");
            let socket = match std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
                Ok(socket) => socket,
                Err(err) if err.kind() == io::ErrorKind::AddrInUse => {
                    self.browser = BrowserAuthorization::new(&self.host, &self.pending)?;
                    continue;
                }
                Err(_) => return Ok(None),
            };
            if socket.set_nonblocking(true).is_err() {
                return Ok(None);
            }
            let redirect = self.browser.redirect.clone();
            let state = self.browser.state.clone();
            let client = self.pending.client_id.clone();
            let expiration = self.callback_expiration();
            return Ok(Some(async move {
                let listener = TcpListener::from_std(socket)?;
                tokio::select! {
                    biased;
                    error = expiration => Err(error),
                    url = receive(listener, &redirect, &state, client.as_deref()) => url,
                }
            }));
        }
        Ok(None)
    }
}

async fn receive(
    listener: TcpListener,
    redirect: &url::Url,
    state: &str,
    client: Option<&str>,
) -> Result<String> {
    let mut requests = JoinSet::new();
    let authority = listener.local_addr()?.to_string();
    let mut failures = 0;
    let mut accept_error = None;
    // Browsers may preconnect without sending a request. Bound both concurrency and idle time.
    loop {
        if requests.is_empty()
            && let Some(error) = accept_error.take()
        {
            return Err(error);
        }
        tokio::select! {
            accepted = listener.accept(), if accept_error.is_none() && requests.len() < 4 => {
                let (stream, _) = match accepted {
                    Ok(connection) => connection,
                    Err(error) => {
                        failures += 1;
                        if failures >= 4 || !matches!(error.kind(),
                            io::ErrorKind::ConnectionAborted | io::ErrorKind::ConnectionReset
                                | io::ErrorKind::Interrupted
                        ) {
                            // Finish any already accepted callback before falling back to paste.
                            accept_error = Some(Error::Io(error));
                        }
                        continue;
                    }
                };
                failures = 0;
                let host = authority.clone();
                requests.spawn(async move {
                    timeout(REQUEST_TIMEOUT, read_request(stream, &host)).await.ok().flatten()
                });
            }
            result = requests.join_next(), if !requests.is_empty() => {
                let Some(Ok(Some((mut stream, query)))) = result else {
                    continue;
                };
                let url = format!("{redirect}?{query}");
                let valid = parse_callback(&url, redirect, state, client).is_ok();
                let _ = timeout(REQUEST_TIMEOUT, reply(&mut stream, valid)).await;
                if valid {
                    return Ok(url);
                }
            }
        }
    }
}

async fn read_request(mut stream: TcpStream, host: &str) -> Option<(TcpStream, String)> {
    let mut request = Vec::new();
    let mut buf = [0; 4096];
    loop {
        let start = request.len().saturating_sub(3);
        let n = stream.read(&mut buf).await.ok()?;
        if n == 0 || request.len() + n > MAX_AUTH_BYTES {
            return None;
        }
        request.extend_from_slice(&buf[..n]);
        if request[start..].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    if let Some(query) = callback_query(&request, host) {
        return Some((stream, query.to_owned()));
    }
    let _ = reply(&mut stream, false).await;
    None
}

fn callback_query<'a>(request: &'a [u8], host: &str) -> Option<&'a str> {
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut parsed = httparse::Request::new(&mut headers);
    if !parsed.parse(request).ok()?.is_complete() || parsed.method != Some("GET") {
        return None;
    }
    let mut hosts = parsed
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("host"));
    if hosts.next()?.value != host.as_bytes() || hosts.next().is_some() {
        return None;
    }
    parsed.path?.strip_prefix(CALLBACK_PATH)?.strip_prefix('?')
}

async fn reply(stream: &mut TcpStream, received: bool) -> io::Result<()> {
    let (status, text) = if received {
        (
            "200 OK",
            "Callback received. Return to kuku to finish signing in.",
        )
    } else {
        (
            "400 Bad Request",
            "Invalid callback. Open the current sign-in link in kuku.",
        )
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{text}",
        text.len()
    );
    stream.write_all(response.as_bytes()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProviderProxy, SubscriptionChannel};

    #[tokio::test]
    async fn only_the_current_browser_attempt_can_finish_the_listener() {
        let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = socket.local_addr().unwrap();
        let redirect = url::Url::parse(&format!("http://{address}{CALLBACK_PATH}")).unwrap();
        let browser = async {
            let _preconnect = TcpStream::connect(address).await.unwrap();
            let query = "state=current&code=private&client_id=oaiapp_sample";
            for (request, ok) in [
                (
                    format!("POST {CALLBACK_PATH}?{query} HTTP/1.1\r\nHost: {address}"),
                    false,
                ),
                (
                    format!("GET /other?{query} HTTP/1.1\r\nHost: {address}"),
                    false,
                ),
                (
                    format!("GET {CALLBACK_PATH}?{query} HTTP/1.1\r\nHost: example.invalid"),
                    false,
                ),
                (
                    format!(
                        "GET {CALLBACK_PATH}?{query} HTTP/1.1\r\nHost: {address}\r\nHost: {address}"
                    ),
                    false,
                ),
                (
                    format!(
                        "GET {CALLBACK_PATH}?state=old&error=denied HTTP/1.1\r\nHost: {address}"
                    ),
                    false,
                ),
                (
                    format!(
                        "GET {CALLBACK_PATH}?{query}&state=current HTTP/1.1\r\nHost: {address}"
                    ),
                    false,
                ),
                (
                    format!("GET {CALLBACK_PATH}?{query}2 HTTP/1.1\r\nHost: {address}"),
                    false,
                ),
                (
                    format!("GET {CALLBACK_PATH}?{query} HTTP/1.1\r\nHost: {address}"),
                    true,
                ),
            ] {
                let mut client = TcpStream::connect(address).await.unwrap();
                client
                    .write_all(format!("{request}\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
                let mut response = String::new();
                client.read_to_string(&mut response).await.unwrap();
                assert!(response.starts_with(if ok { "HTTP/1.1 200" } else { "HTTP/1.1 400" }));
                assert!(!response.contains("private"));
            }
        };
        let listen = receive(socket, &redirect, "current", Some("oaiapp_sample"));
        let (received, ()) = timeout(Duration::from_secs(2), async {
            tokio::join!(listen, browser)
        })
        .await
        .unwrap();
        assert_eq!(
            received.unwrap(),
            format!("{redirect}?state=current&code=private&client_id=oaiapp_sample")
        );
    }

    #[test]
    fn a_collision_renews_the_link_and_dropping_the_wait_releases_the_port() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut login = runtime
            .block_on(SubscriptionLogin::start(
                dir.path(),
                SubscriptionChannel::ChatGpt,
                None,
                ProviderProxy::Direct,
            ))
            .unwrap();
        let occupied = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let old_port = occupied.local_addr().unwrap().port();
        login.browser.redirect.set_port(Some(old_port)).unwrap();
        let original = login.authorization_url().to_owned();
        // An SDK host may reserve the port between calls to block_on.
        let mut wait = Box::pin(login.listen_for_callback().unwrap().unwrap());
        let address = (Ipv4Addr::LOCALHOST, login.browser.redirect.port().unwrap());
        assert_ne!(address.1, old_port);
        assert_ne!(login.authorization_url(), original);
        assert!(std::net::TcpListener::bind(address).is_err());
        runtime.block_on(async {
            tokio::select! {
                biased;
                _ = &mut wait => panic!("callback should still be pending"),
                () = std::future::ready(()) => {}
            }
        });
        drop(wait);
        std::net::TcpListener::bind(address).unwrap();
    }

    #[tokio::test]
    async fn manual_and_automatic_callbacks_share_the_original_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let mut login = SubscriptionLogin::start(
            dir.path(),
            SubscriptionChannel::ChatGpt,
            None,
            ProviderProxy::Direct,
        )
        .await
        .unwrap();
        let listener = login.listen_for_callback().unwrap().unwrap();
        let address = (Ipv4Addr::LOCALHOST, login.browser.redirect.port().unwrap());
        tokio::time::pause();
        tokio::time::advance(LOGIN_TIMEOUT - Duration::from_secs(2)).await;
        // Falling back to manual input near the deadline must not start a new timeout.
        let (error, manual) = timeout(Duration::from_secs(3), async {
            tokio::join!(listener, login.callback_expiration())
        })
        .await
        .unwrap();
        assert_eq!(expired().to_string(), error.unwrap_err().to_string());
        assert_eq!(expired().to_string(), manual.to_string());
        std::net::TcpListener::bind(address).unwrap();
    }
}
