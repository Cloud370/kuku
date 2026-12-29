use std::io;
use std::process::Stdio;
use std::sync::Weak;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, sleep_until, timeout};

use super::{Call, Client, ToolOutput, ToolStatus, failure, output, write_bounded_json};
use crate::util::ProcessTree;

const MAX_MESSAGE: usize = 1024 * 1024;
const MAX_INTERLEAVED: usize = 64;
const GRACE: Duration = Duration::from_millis(200);

pub(super) struct Connection {
    tree: ProcessTree,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    frame: Vec<u8>,
    id: u64,
    pending: bool,
    changed: bool,
}

pub(super) enum Reply {
    Success(Value),
    Error(i64),
}

impl Reply {
    pub(super) fn result(self) -> io::Result<Value> {
        match self {
            Self::Success(value) => Ok(value),
            Self::Error(code) => Err(io::Error::other(format!("MCP JSON-RPC error {code}"))),
        }
    }

    fn output(self) -> io::Result<ToolOutput> {
        match self {
            Self::Success(value) => output(value),
            Self::Error(code) => Ok(failure(
                ToolStatus::Error,
                &format!("MCP JSON-RPC error {code}"),
            )),
        }
    }
}

impl Connection {
    pub(super) fn spawn(command: &mut Command) -> io::Result<Self> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, tree) = ProcessTree::spawn(command, None)?;
        Ok(Self {
            tree,
            stdin: child.stdin.take().expect("MCP stdin was piped"),
            stdout: BufReader::new(child.stdout.take().expect("MCP stdout was piped")),
            child,
            frame: Vec::new(),
            id: 0,
            pending: false,
            changed: false,
        })
    }

    pub(super) async fn send(&mut self, message: &impl Serialize) -> io::Result<()> {
        let mut bytes = write_bounded_json(message, MAX_MESSAGE, Vec::new()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "MCP request exceeds message limit",
            )
        })?;
        bytes.push(b'\n');
        self.stdin.write_all(&bytes).await?;
        self.stdin.flush().await
    }

    // read_until is cancellation-safe. Keep the consumed prefix when a call
    // wins the idle select, and count that prefix against the next read.
    async fn read(&mut self) -> io::Result<Value> {
        let remaining = MAX_MESSAGE + 1 - self.frame.len();
        let n = (&mut self.stdout)
            .take(remaining as u64)
            .read_until(b'\n', &mut self.frame)
            .await?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "MCP server disconnected",
            ));
        }
        if self.frame.last() != Some(&b'\n') {
            return Err(io::Error::other("oversized or incomplete MCP message"));
        }
        let message: Value = serde_json::from_slice(&self.frame)
            .map_err(|_| io::Error::other("invalid MCP JSON"))?;
        self.frame.clear();
        if self.frame.capacity() > 64 * 1024 {
            self.frame = Vec::new();
        }
        if message["jsonrpc"] != "2.0" {
            return Err(io::Error::other("invalid MCP JSON-RPC version"));
        }
        Ok(message)
    }

    async fn handle_method(&mut self, message: Value) -> io::Result<()> {
        let Some(method) = message["method"].as_str() else {
            return Err(io::Error::other("unexpected MCP message"));
        };
        if message.get("result").is_some() || message.get("error").is_some() {
            return Err(io::Error::other("invalid MCP server request"));
        }
        if let Some(id) = message.get("id") {
            if !(id.is_string() || id.is_i64() || id.is_u64()) {
                return Err(io::Error::other("invalid MCP server request ID"));
            }
            let response = if method == "ping" {
                json!({"jsonrpc":"2.0", "id":id, "result":{}})
            } else {
                json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32601, "message":"Method not found"}})
            };
            self.send(&response).await?;
        } else if method == "notifications/tools/list_changed" {
            self.changed = true;
        }
        Ok(())
    }

    pub(super) async fn request(
        &mut self,
        method: &str,
        params: &impl Serialize,
    ) -> io::Result<Reply> {
        #[derive(Serialize)]
        struct Request<'a, T> {
            jsonrpc: &'static str,
            id: u64,
            method: &'a str,
            params: T,
        }
        self.id += 1;
        let id = self.id;
        self.send(&Request {
            jsonrpc: "2.0",
            id,
            method,
            params,
        })
        .await?;
        self.pending = true;
        for _ in 0..MAX_INTERLEAVED {
            let mut message = self.read().await?;
            if message.get("method").is_some() {
                self.handle_method(message).await?;
                if self.changed && method != "tools/call" {
                    return Err(io::Error::other("MCP catalog changed during discovery"));
                }
                continue;
            }
            if message["id"].as_u64() != Some(id) {
                return Err(io::Error::other("unexpected MCP response ID"));
            }
            self.pending = false;
            return match (message.get("result"), message.get("error")) {
                (Some(result), None) if result.is_object() => {
                    Ok(Reply::Success(message["result"].take()))
                }
                (None, Some(error)) if error["message"].is_string() && error["code"].is_i64() => {
                    // Error details can echo the server's private configuration.
                    Ok(Reply::Error(
                        error["code"].as_i64().expect("checked error code"),
                    ))
                }
                _ => Err(io::Error::other("invalid MCP response")),
            };
        }
        Err(io::Error::other("too many interleaved MCP messages"))
    }

    async fn next_call(
        &mut self,
        ready: &mpsc::Sender<oneshot::Sender<Call>>,
        client: &Weak<Client>,
    ) -> Option<Call> {
        let (slot, mut call) = oneshot::channel();
        ready.try_send(slot).ok()?;
        // Long-lived servers can ping indefinitely. The interleaving bound
        // protects a request awaiting its reply, not the connection's lifetime.
        loop {
            if std::mem::take(&mut self.changed) {
                let client = client.upgrade()?;
                if !client.list_changed
                    || !matches!(
                        timeout(client.timeout, client.refresh(self)).await,
                        Ok(Ok(()))
                    )
                {
                    // A caller can already own the idle slot. It has not been dispatched.
                    call.close();
                    if let Ok(queued) = call.try_recv() {
                        let _ = queued.reply.send(super::disconnected());
                    }
                    return None;
                }
            }
            let message = tokio::select! {
                // Honor an already buffered list change before accepting a queued call.
                biased;
                message = self.read() => message.ok()?,
                call = &mut call => return call.ok(),
            };
            timeout(GRACE, self.handle_method(message))
                .await
                .ok()?
                .ok()?;
        }
    }

    pub(super) async fn serve(
        mut self,
        ready: mpsc::Sender<oneshot::Sender<Call>>,
        client: Weak<Client>,
    ) {
        let retire = || {
            if let Some(client) = client.upgrade() {
                *client.tools.write().unwrap() = Default::default();
            }
        };
        #[derive(Serialize)]
        struct Params {
            name: String,
            arguments: Value,
        }
        while let Some(Call {
            expected,
            name,
            arguments,
            deadline,
            cancellation,
            mut reply,
        }) = self.next_call(&ready, &client).await
        {
            if reply.is_closed() {
                continue;
            }
            if cancellation.is_cancelled() || Instant::now() >= deadline {
                let failure = if cancellation.is_cancelled() {
                    failure(ToolStatus::Cancelled, "MCP call cancelled before dispatch")
                } else {
                    failure(ToolStatus::Error, "MCP call timed out before dispatch")
                };
                let _ = reply.send(failure);
                continue;
            }
            // This slot may have been offered before an idle list-change notification.
            if !client.upgrade().is_some_and(|c| {
                c.tools
                    .read()
                    .unwrap()
                    .iter()
                    .any(|tool| tool.spec == expected)
            }) {
                let _ = reply.send(failure(
                    ToolStatus::Blocked,
                    "MCP tool changed. Look up the current definition before retrying.",
                ));
                continue;
            }
            let params = Params { name, arguments };
            let outcome = tokio::select! {
                biased;
                _ = cancellation.cancelled() => Err(failure(ToolStatus::Cancelled, "MCP call cancelled. External outcome unknown.")),
                _ = reply.closed() => break,
                _ = sleep_until(deadline) => Err(failure(ToolStatus::Error, "MCP call timed out. External outcome unknown.")),
                response = self.request("tools/call", &params) => match response.and_then(Reply::output) {
                    Ok(output) => Ok(output),
                    Err(error) if !self.pending && error.kind() == io::ErrorKind::InvalidInput => Ok(failure(ToolStatus::Blocked, "MCP request exceeds message limit")),
                    Err(error) => Err(failure(ToolStatus::Error, &format!("MCP call failed ({error}). External outcome unknown."))),
                },
            };
            match outcome {
                Ok(output) => {
                    let _ = reply.send(output);
                }
                Err(mut output) => {
                    retire();
                    drop(ready);
                    output.outcome_unknown = true;
                    output.cleanup_incomplete = !self.close().await;
                    let _ = reply.send(output);
                    return;
                }
            }
        }
        retire();
        drop(ready);
        self.close().await;
    }

    pub(super) async fn close(mut self) -> bool {
        // MCP forbids cancellation of initialize (always request 1).
        if self.pending && self.id != 1 {
            let cancel = json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":self.id}});
            let _ = timeout(GRACE, self.send(&cancel)).await;
        }
        drop(self.stdin);
        drop(self.stdout);
        let reap = async {
            if let Ok(result) = timeout(GRACE, self.tree.wait(&mut self.child)).await {
                result?;
            } else {
                self.tree.request_stop(&mut self.child)?;
                self.tree.wait(&mut self.child).await?;
            }
            #[cfg(windows)]
            self.tree.wait_for_empty().await?;
            Ok::<_, io::Error>(())
        };
        matches!(timeout(Duration::from_secs(1), reap).await, Ok(Ok(())))
    }
}
