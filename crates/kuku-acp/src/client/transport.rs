use std::collections::HashSet;
use std::future::pending;
use std::io;
use std::time::Duration;

use kuku::ToolCancellation;
use kuku::util::ProcessTree;
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdin, ChildStdout};
use tokio::sync::{Mutex, mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout, timeout_at};

use super::tool::Output;
use super::{Callbacks, Decision, Error, Result};
use crate::wire::{read_frame, write_frame};

const GRACE: Duration = Duration::from_secs(2);

pub(super) struct Prompt {
    pub session_id: String,
    pub cancellation: Option<ToolCancellation>,
    pub limit: Option<usize>,
}

pub(super) enum SessionCall<'a> {
    Use(&'a watch::Sender<bool>, Option<Prompt>),
    Close(&'a watch::Sender<bool>),
}

// The caller owns the attempt while queued, then the driver owns it until
// the peer responds. Only an acknowledged close permanently retires clones.
struct Closing {
    closed: watch::Sender<bool>,
    released: bool,
}

impl Drop for Closing {
    fn drop(&mut self) {
        if !self.released {
            self.closed.send_replace(false);
        }
    }
}

type Reply = Result<(Value, Output)>;

pub(super) struct Connection {
    slots: Mutex<mpsc::Receiver<oneshot::Sender<Call>>>,
    shutdown: watch::Sender<()>,
    cleaned: watch::Receiver<Option<bool>>,
    timeout: Duration,
}

impl Connection {
    pub fn start(
        mut child: Child,
        mut tree: ProcessTree,
        callbacks: Callbacks,
        timeout: Duration,
    ) -> Self {
        let (ready, slots) = mpsc::channel(1);
        let (shutdown, mut closing) = watch::channel(());
        let (done, cleaned) = watch::channel(None);
        let mut driver = Driver {
            stdin: child.stdin.take().expect("ACP stdin was piped"),
            callbacks,
            id: 0,
            active: None,
            permission: None,
        };
        let stdout = child.stdout.take().expect("ACP stdout was piped");
        tokio::spawn(async move {
            let result = driver.serve(stdout, ready, &mut closing).await;
            let active = driver.active.take();
            drop(driver);
            let clean = reap(&mut child, &mut tree).await;
            done.send_replace(Some(clean));
            if let Some(call) = active {
                let error = if clean {
                    result.err().unwrap_or(Error::Disconnected)
                } else {
                    Error::Cleanup
                };
                call.complete(Err(error));
            }
        });
        Self {
            slots: Mutex::new(slots),
            shutdown,
            cleaned,
            timeout,
        }
    }

    // A slot is offered only when idle. Cancelling a queued call cannot affect
    // the active request or leave a message to be sent after its deadline.
    pub async fn request(
        &self,
        method: &'static str,
        params: Value,
        session: Option<SessionCall<'_>>,
    ) -> Reply {
        let (closed, prompt, closing) = match session {
            None => (None, None, None),
            Some(SessionCall::Use(signal, prompt)) => {
                if *signal.borrow() {
                    return Err(Error::Closed);
                }
                (Some(signal), prompt, None)
            }
            Some(SessionCall::Close(signal)) => {
                if signal.send_replace(true) {
                    return Err(Error::Closed);
                }
                let closing = Closing {
                    closed: signal.clone(),
                    released: false,
                };
                (None, None, Some(closing))
            }
        };
        let deadline = Instant::now() + self.timeout;
        let cancellation = prompt.as_ref().and_then(|p| p.cancellation.as_ref());
        let slot = tokio::select! {
            biased;
            _ = cancelled(cancellation) => return Err(Error::Cancelled),
            result = timeout_at(deadline, async { self.slots.lock().await.recv().await }) => {
                result.map_err(|_| Error::QueueTimeout)?.ok_or(Error::Closed)?
            }
        };
        let (reply, response) = oneshot::channel();
        // Subscribe at dispatch so an idle cancellation does not affect a
        // queued prompt. Closing the handle, however, retires queued calls too.
        let cancel = closed.map(watch::Sender::subscribe);
        if cancel.as_ref().is_some_and(|signal| *signal.borrow()) {
            return Err(Error::Closed);
        }
        let cancel = cancel.filter(|_| prompt.is_some());
        let output = Output::new(prompt.as_ref().and_then(|p| p.limit));
        slot.send(Call {
            method,
            params,
            deadline,
            prompt,
            cancel,
            closing,
            reply,
            output,
            stopping: false,
        })
        .map_err(|_| Error::Closed)?;
        timeout_at(deadline + GRACE * 3, response)
            .await
            .map_err(|_| Error::Cleanup)?
            .map_err(|_| Error::Cleanup)?
    }

    pub async fn close(&self) -> Result<()> {
        self.shutdown.send_replace(());
        let mut cleaned = self.cleaned.clone();
        match timeout(GRACE * 3, cleaned.wait_for(Option::is_some)).await {
            Ok(Ok(state)) if *state == Some(true) => Ok(()),
            _ => Err(Error::Cleanup),
        }
    }
}

async fn reap(child: &mut Child, tree: &mut ProcessTree) -> bool {
    let cleanup = async {
        if let Ok(status) = timeout(Duration::from_millis(300), tree.wait(child)).await {
            status?;
        } else {
            tree.request_stop(child)?;
            tree.wait(child).await?;
        }
        #[cfg(windows)]
        tree.wait_for_empty().await?;
        Ok::<_, io::Error>(())
    };
    matches!(timeout(GRACE, cleanup).await, Ok(Ok(())))
}

async fn cancelled(signal: Option<&ToolCancellation>) {
    match signal {
        Some(signal) => signal.cancelled().await,
        None => pending().await,
    }
}

struct Call {
    method: &'static str,
    params: Value,
    deadline: Instant,
    prompt: Option<Prompt>,
    cancel: Option<watch::Receiver<bool>>,
    closing: Option<Closing>,
    reply: oneshot::Sender<Reply>,
    output: Output,
    stopping: bool,
}

impl Call {
    fn complete(mut self, result: Result<Value>) {
        if let Some(mut closing) = self.closing.take() {
            closing.released = result.is_ok();
        }
        let _ = self.reply.send(result.map(|value| (value, self.output)));
    }

    fn session(&self) -> Option<&str> {
        self.prompt
            .as_ref()
            .map(|prompt| prompt.session_id.as_str())
    }

    async fn interrupt(&mut self) -> Result<()> {
        if self.stopping {
            sleep_until(self.deadline).await;
            return Err(Error::Timeout);
        }
        tokio::select! {
            _ = sleep_until(self.deadline) => Err(Error::Timeout),
            // A dispatched close must settle even if its caller stops waiting.
            _ = self.reply.closed(), if self.closing.is_none() => Ok(()),
            _ = cancelled(self.prompt.as_ref().and_then(|p| p.cancellation.as_ref())) => Ok(()),
            _ = async {
                if let Some(cancel) = &mut self.cancel {
                    let _ = cancel.changed().await;
                } else {
                    pending().await
                }
            } => Ok(()),
        }
    }
}

struct Permission {
    id: Value,
    options: HashSet<String>,
    decision: Decision,
}

fn permission_options(params: &Value) -> Option<HashSet<String>> {
    let mut ids = HashSet::new();
    for option in params["options"].as_array()? {
        let id = option["optionId"].as_str()?;
        if id.trim().is_empty()
            || option["name"].as_str()?.trim().is_empty()
            || !matches!(
                option["kind"].as_str()?,
                "allow_once" | "allow_always" | "reject_once" | "reject_always"
            )
            || !ids.insert(id.to_owned())
        {
            return None;
        }
    }
    (!ids.is_empty()).then_some(ids)
}

struct Driver {
    stdin: ChildStdin,
    callbacks: Callbacks,
    id: u64,
    active: Option<Call>,
    permission: Option<Permission>,
}

impl Driver {
    async fn serve(
        &mut self,
        stdout: ChildStdout,
        ready: mpsc::Sender<oneshot::Sender<Call>>,
        shutdown: &mut watch::Receiver<()>,
    ) -> Result<()> {
        let mut stdout = BufReader::new(stdout);
        let mut slot = None;
        let mut closing = false;
        loop {
            // read_frame owns its partial line. Keep the same future alive
            // across dispatch, permission decisions and cancellation.
            let frame = read_frame(&mut stdout);
            tokio::pin!(frame);
            loop {
                if self.active.is_none() && slot.is_none() {
                    if closing {
                        return Ok(());
                    }
                    let (send, receive) = oneshot::channel();
                    ready.try_send(send).map_err(|_| Error::Closed)?;
                    slot = Some(receive);
                }
                tokio::select! {
                    biased;
                    _ = shutdown.changed(), if !closing => {
                        closing = true;
                        if self.active.is_none() {
                            return Ok(());
                        }
                        self.cancel().await?;
                    }
                    stop = async { self.active.as_mut().unwrap().interrupt().await }, if self.active.is_some() => {
                        if let Err(error) = stop {
                            if self.active.as_ref().is_some_and(|call| call.prompt.is_some() && !call.stopping) {
                                self.cancel().await?;
                            }
                            return Err(error);
                        }
                        self.cancel().await?;
                    }
                    choice = async { self.permission.as_mut().unwrap().decision.as_mut().await }, if self.permission.is_some() => {
                        self.decide(choice).await?;
                    }
                    call = async { slot.as_mut().unwrap().await }, if slot.is_some() => {
                        slot = None;
                        if let Ok(call) = call {
                            self.dispatch(call).await?;
                        }
                    }
                    message = &mut frame => {
                        let message = message.map_err(|_| Error::Protocol("frame"))?.ok_or(Error::Disconnected)?;
                        self.handle(message).await?;
                        break;
                    }
                }
            }
        }
    }

    async fn send(&mut self, value: Value) -> Result<()> {
        let deadline = self
            .active
            .as_ref()
            .map_or(Instant::now() + GRACE, |call| call.deadline);
        timeout_at(
            deadline.min(Instant::now() + GRACE),
            write_frame(&mut self.stdin, &value),
        )
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(|error| match error.kind() {
            io::ErrorKind::InvalidInput => Error::Invalid("request (8 MiB frame limit)"),
            _ => Error::Disconnected,
        })
    }

    async fn dispatch(&mut self, mut call: Call) -> Result<()> {
        if call.reply.is_closed() && call.closing.is_none() {
            return Ok(());
        }
        if call
            .prompt
            .as_ref()
            .and_then(|p| p.cancellation.as_ref())
            .is_some_and(ToolCancellation::is_cancelled)
            || call
                .cancel
                .as_ref()
                .is_some_and(|rx| rx.has_changed().unwrap_or(true))
        {
            call.complete(Err(Error::Cancelled));
            return Ok(());
        }
        if Instant::now() >= call.deadline {
            call.complete(Err(Error::QueueTimeout));
            return Ok(());
        }
        self.id += 1;
        let mut message = json!({"jsonrpc":"2.0", "method":call.method, "id":self.id});
        message["params"] = call.params.take();
        self.active = Some(call);
        match self.send(message).await {
            Err(error @ Error::Invalid(_)) => {
                // The frame writer rejects oversized JSON before writing any bytes.
                let call = self.active.take().expect("dispatching request");
                call.complete(Err(error));
                Ok(())
            }
            result => result,
        }
    }

    async fn cancel(&mut self) -> Result<()> {
        let call = self.active.as_mut().expect("active request");
        let Some(session) = call.session().map(str::to_owned) else {
            return Err(Error::Disconnected);
        };
        if !call.stopping {
            call.stopping = true;
            call.deadline = Instant::now() + GRACE;
            self.send(
                json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}}),
            )
            .await?;
            if self.permission.is_some() {
                self.decide(None).await?;
            }
        }
        Ok(())
    }

    async fn handle(&mut self, mut message: Value) -> Result<()> {
        if message["jsonrpc"] != "2.0" {
            return Err(Error::Protocol("JSON-RPC version"));
        }
        if message.get("method").is_some() {
            if message.get("result").is_some() || message.get("error").is_some() {
                return Err(Error::Protocol("request"));
            }
            let id = message.get_mut("id").map(Value::take);
            let params = message
                .get_mut("params")
                .map(Value::take)
                .unwrap_or_default();
            let method = message["method"]
                .as_str()
                .ok_or(Error::Protocol("method"))?;
            return match id {
                Some(id) if id.is_string() || id.is_i64() || id.is_u64() => {
                    self.incoming(method, id, params).await
                }
                Some(_) => Err(Error::Protocol("request ID")),
                None if method == "session/update" => self.update(&params),
                None if method == "$/cancel_request"
                    && self
                        .permission
                        .as_ref()
                        .is_some_and(|p| p.id == params["requestId"]) =>
                {
                    self.decide(None).await
                }
                None => Ok(()),
            };
        }
        if self.active.is_none() || message["id"].as_u64() != Some(self.id) {
            return Err(Error::Protocol("response pairing"));
        }
        let result = match (message.get("result"), message.get("error")) {
            (Some(value), None) if value.is_object() => {
                if self
                    .active
                    .as_ref()
                    .is_some_and(|call| call.prompt.is_some())
                    && !value["stopReason"].is_string()
                {
                    return Err(Error::Protocol("prompt stop reason"));
                }
                Ok(message["result"].take())
            }
            (None, Some(error)) if error["message"].is_string() => Err(Error::Remote(
                error["code"]
                    .as_i64()
                    .ok_or(Error::Protocol("error code"))?,
            )),
            _ => return Err(Error::Protocol("response")),
        };
        // A peer can stop the prompt before the host finishes deciding.
        // Settle the reverse request before allowing another prompt through.
        if self.permission.is_some() {
            self.decide(None).await?;
        }
        self.active
            .take()
            .expect("paired response")
            .complete(result);
        Ok(())
    }

    fn update(&mut self, params: &Value) -> Result<()> {
        let id = params["sessionId"]
            .as_str()
            .ok_or(Error::Protocol("update session"))?;
        let update = &params["update"];
        if !update["sessionUpdate"].is_string() {
            return Err(Error::Protocol("session update"));
        }
        if let Some(callback) = &self.callbacks.update {
            callback(params);
        }
        if let Some(call) = &mut self.active
            && call.session() == Some(id)
        {
            call.output.push(update);
        }
        Ok(())
    }

    async fn incoming(&mut self, method: &str, id: Value, params: Value) -> Result<()> {
        if method != "session/request_permission" {
            return self.send(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})).await;
        }
        if self.permission.as_ref().is_some_and(|p| p.id == id) {
            return Err(Error::Protocol("duplicate permission ID"));
        }
        if let Some(callback) = &self.callbacks.permission
            && self.permission.is_none()
            && let Some(call) = &self.active
            && !call.stopping
            && let Some(session) = call.session()
            && params["sessionId"] == session
            && params["toolCall"]["toolCallId"]
                .as_str()
                .is_some_and(|id| !id.trim().is_empty())
            && let Some(options) = permission_options(&params)
        {
            self.permission = Some(Permission {
                id,
                options,
                decision: callback(params),
            });
            return Ok(());
        }
        self.answer(id, None).await
    }

    async fn decide(&mut self, choice: Option<String>) -> Result<()> {
        let permission = self.permission.take().expect("pending permission");
        let selected = choice.filter(|choice| permission.options.contains(choice));
        self.answer(permission.id, selected).await
    }

    async fn answer(&mut self, id: Value, choice: Option<String>) -> Result<()> {
        let outcome = match choice {
            Some(option) => json!({"outcome":"selected","optionId":option}),
            None => json!({"outcome":"cancelled"}),
        };
        self.send(json!({"jsonrpc":"2.0","id":id,"result":{"outcome":outcome}}))
            .await
    }
}
