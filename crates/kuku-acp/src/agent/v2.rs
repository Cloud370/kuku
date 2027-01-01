//! ACP 2 owns a subscription for the lifetime of the session. Prompt RPCs
//! end at insertion. No RPC owns the worker, its decisions or its Jobs.
mod timeline;

use std::collections::HashMap;

use kuku::event::EventPayload;
use kuku::{AgentStatus, ApprovalKind, ForegroundWait, InputStatus, Observation, Session};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use super::{
    Agent, Callback, Fault, Host, INVALID, MAIN, Peer, Updates, approval, command_id, content,
    field, prompt::Prompt,
};
pub(super) use timeline::Timeline;

const CANCELLED: Fault = Fault(-32800, "Prompt cancelled before insertion");
const CLOSED: Fault = Fault(-32603, "Session worker stopped");

pub(super) fn initialize(agent: &Agent) -> Value {
    let mut caps = json!({"options":{},"systemPrompt":{},"prompt":{"embeddedContext":{}}});
    if content::capabilities(&agent.config)["image"] == true {
        caps["prompt"]["image"] = json!({});
    }
    if agent.allow_mcp {
        caps["mcp"] = json!({"stdio":{}});
    }
    json!({"protocolVersion":2,"info":{"name":"kuku","title":"kuku","version":kuku::BUILD_VERSION},
        "capabilities":{"session":caps}})
}

enum Command {
    Prompt(Value, Value),
    Decision(Value),
    Synchronize(Value, Value, bool),
    StopJob(Value, String, bool),
    Cancel(Option<Value>),
    Close,
}

pub(super) struct Handle {
    tx: mpsc::Sender<Command>,
    task: JoinHandle<()>,
    pub(super) reply: Callback,
    pub(super) binding: String,
    pub(super) ready: Option<oneshot::Sender<()>>,
}

impl Handle {
    pub(super) fn start(
        host: &Host,
        session: Session,
        scripts: approval::Scripts,
        updates: Box<Updates>,
        timeline: Timeline,
        binding: String,
    ) -> Self {
        let (tx, rx) = mpsc::channel(16);
        let reply = Callback::default();
        let channel = host.channel.clone().expect("initialized");
        let prompt = Prompt::new(
            session.clone(),
            host.peer.clone(),
            command_id(),
            channel.clone(),
            host.forms,
            reply.clone(),
            scripts.clone(),
        );
        let mut worker = Worker {
            session,
            peer: host.peer.clone(),
            scripts,
            updates,
            timeline,
            channel,
            held: HashMap::new(),
        };
        let callback = reply.clone();
        // A reopened decision may already be waiting. Do not emit its new
        // callback until the connection can route the peer's reply.
        let (ready, activated) = oneshot::channel();
        let task = tokio::spawn(async move {
            if activated.await.is_err() {
                return;
            }
            if let Err(err) = worker.run(rx, &prompt, &callback).await {
                let _ = worker.reject_all(err).await;
                let _ = worker
                    .timeline
                    .state(&worker.session, &worker.peer, "idle", Some("error"))
                    .await;
            }
        });
        Self {
            tx,
            task,
            reply,
            binding,
            ready: Some(ready),
        }
    }

    pub(super) async fn request(
        &self,
        method: &str,
        params: &Value,
        id: &Value,
    ) -> Result<(), Fault> {
        let cmd = match method {
            "terminal/cancel" => {
                Command::StopJob(id.clone(), field(params, "terminalId")?.to_owned(), true)
            }
            "tool_call/cancel" => {
                Command::StopJob(id.clone(), field(params, "toolCallId")?.to_owned(), false)
            }
            _ => Command::Prompt(id.clone(), params.clone()),
        };
        self.tx.send(cmd).await.map_err(|_| CLOSED)
    }

    pub(super) async fn synchronize(
        &self,
        id: &Value,
        config: Value,
        replay: bool,
    ) -> Result<(), Fault> {
        self.tx
            .send(Command::Synchronize(id.clone(), config, replay))
            .await
            .map_err(|_| CLOSED)
    }

    pub(super) async fn decision(&self, frame: Value) -> Result<(), Fault> {
        self.tx
            .send(Command::Decision(frame))
            .await
            .map_err(|_| CLOSED)
    }

    pub(super) async fn cancel(&self, request: Option<Value>) {
        let _ = self.tx.send(Command::Cancel(request)).await;
    }

    pub(super) async fn close(self) {
        let _ = self.tx.send(Command::Close).await;
        let _ = self.task.await;
    }

    pub(super) async fn abort(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

struct Worker {
    session: Session,
    channel: String,
    peer: Peer,
    scripts: approval::Scripts,
    updates: Box<Updates>,
    timeline: Timeline,
    // A retry can be waiting on the same insertion as its original RPC.
    held: HashMap<String, Vec<Value>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        for key in self.held.keys() {
            if matches!(
                self.session.input_status(MAIN, key),
                Ok(InputStatus::Queued)
            ) {
                let _ = self.session.withdraw_input(&command_id(), MAIN, key);
            }
        }
    }
}

fn message_id(key: &str) -> String {
    format!(
        "input-{}",
        kuku::util::fingerprint(&key).expect("string serializes")
    )
}

impl Worker {
    async fn submit(&mut self, id: &Value, params: &Value) -> Result<(), Fault> {
        let content = content::parse(params)?;
        let mut key = if params["idempotencyKey"].is_null() {
            command_id()
        } else {
            let token = field(params, "idempotencyKey")?;
            if token.chars().count() > 255 {
                return Err(INVALID);
            }
            format!(
                "acp-{}",
                kuku::util::fingerprint(&(self.session.id(), token))?
            )
        };
        // Reuse the journal's command index across reconnects. A withdrawn
        // attempt never acquired a message position, so a retry may insert.
        loop {
            if let Some(ids) = self.held.get_mut(&key) {
                if ids.len() >= 16 {
                    return Err(Fault(-32603, "Too many pending retries"));
                }
                ids.push(id.clone());
                return Ok(());
            }
            let Some(receipt) = self.session.receipt(&key)? else {
                break;
            };
            match self.session.input_status(MAIN, &key)? {
                InputStatus::Accepted => {
                    return self
                        .peer
                        .respond(id, Ok(json!({"messageId":message_id(&key)})))
                        .await;
                }
                InputStatus::Queued => {
                    self.held.insert(key, vec![id.clone()]);
                    return Ok(());
                }
                InputStatus::Withdrawn => {
                    key = format!(
                        "acp-{}",
                        kuku::util::fingerprint(&(&key, receipt.event_id))?
                    )
                }
            }
        }
        let mut input = content.into_input(&self.session, &key).await?;
        input.channel = Some(self.channel.clone());
        self.session.send(input).map_err(content::input_error)?;
        self.held.insert(key, vec![id.clone()]);
        Ok(())
    }

    async fn acknowledge(&mut self, key: &str) -> Result<(), Fault> {
        if let Some(ids) = self.held.remove(key) {
            let result = json!({"messageId":message_id(key)});
            for id in ids {
                self.peer.respond(&id, Ok(result.clone())).await?;
            }
        }
        Ok(())
    }

    async fn reject_all(&mut self, err: Fault) -> Result<(), Fault> {
        self.withdraw(None, err).await
    }

    async fn withdraw(&mut self, request: Option<&Value>, err: Fault) -> Result<(), Fault> {
        let keys: Vec<_> = self
            .held
            .iter()
            .filter(|(_, ids)| request.is_none_or(|id| ids.contains(id)))
            .map(|(key, _)| key.clone())
            .collect();
        for key in keys {
            if self.session.input_status(MAIN, &key)? == InputStatus::Queued
                && self
                    .session
                    .withdraw_input(&command_id(), MAIN, &key)?
                    .status
                    == InputStatus::Withdrawn
            {
                for id in self.held.remove(&key).unwrap_or_default() {
                    self.peer.respond(&id, Err(err)).await?;
                }
            }
        }
        Ok(())
    }

    async fn run(
        &mut self,
        mut rx: mpsc::Receiver<Command>,
        prompt: &Prompt,
        callback: &Callback,
    ) -> Result<(), Fault> {
        let mut observer = self.session.observe_agent(self.updates.cursor, MAIN);
        let mut answer = None;
        let mut closing = false;
        let mut reconcile = true;
        loop {
            // Never report an idle snapshot ahead of its final message, or
            // open a form before the corresponding tool update was sent.
            if reconcile && answer.is_none() {
                let (agent, through) = self.session.agent_with_cursor(MAIN)?;
                if observer.cursor() >= through {
                    if closing {
                        return Ok(());
                    }
                    if self.reconcile(&agent).await? {
                        answer = Some(Box::pin(prompt.answer_wait(true)));
                    }
                }
            }
            reconcile = false;
            tokio::select! {
                command = rx.recv(), if !closing => {
                    match command {
                        None => return Ok(()),
                        Some(Command::Decision(frame)) => {
                            if let Some(tx) = callback.take(&frame["id"]) {
                                let _ = tx.send(frame);
                            } else if let Some(id) = frame["id"].as_str() {
                                self.scripts.reply(&self.session, id, &frame, false)?;
                            }
                        }
                        Some(Command::Synchronize(id, config, replay)) => {
                            let result = self.synchronize(&mut observer, replay).await.map(|()| config);
                            self.peer.respond(&id, result).await?;
                            reconcile = true;
                        }
                        Some(Command::Prompt(id, params)) => {
                            if let Err(err) = self.submit(&id, &params).await {
                                self.peer.respond(&id, Err(err)).await?;
                            }
                        }
                        Some(Command::StopJob(id, key, terminal)) => {
                            let result = self.timeline.cancel_job(&self.session, &key, terminal).await;
                            self.peer.respond(&id, result).await?;
                        }
                        Some(Command::Cancel(Some(id))) => self.withdraw(Some(&id), CANCELLED).await?,
                        Some(cmd @ (Command::Cancel(None) | Command::Close)) => {
                            closing = matches!(cmd, Command::Close);
                            self.reject_all(CANCELLED).await?;
                            answer = None;
                            let cancelled = callback.0.lock().unwrap().take();
                            if let Some((id, _)) = cancelled {
                                self.peer.send(approval::cancel(&id)).await?;
                            }
                            if let Some(execution) = self.session.agent(MAIN)?.execution_id {
                                prompt.cancel_execution(MAIN, execution).await?;
                            }
                            reconcile = true;
                        }
                    }
                }
                result = async { answer.as_mut().expect("guarded decision").await }, if answer.is_some() => {
                    answer = None;
                    result?;
                    reconcile = true;
                }
                event = observer.next() => {
                    let event = event?.ok_or(CLOSED)?;
                    reconcile = matches!(event, Observation::Committed(_));
                    self.emit(&event).await?;
                    // Drain a bounded batch before inspecting the current
                    // snapshot. Keep cancellations responsive on busy streams.
                    if !reconcile { continue }
                    for _ in 1..32 {
                        let Some(event) = observer.try_next()? else { break };
                        reconcile |= matches!(event, Observation::Committed(_));
                        self.emit(&event).await?;
                    }
                }
            }
        }
    }

    // A true result starts the one foreground decision future. Detached
    // script decisions keep flowing through the journal independently.
    async fn reconcile(&mut self, agent: &kuku::AgentSnapshot) -> Result<bool, Fault> {
        let wait = self.session.foreground_wait(MAIN)?;
        let script =
            matches!(&wait, Some(ForegroundWait::Permission(a)) if a.kind == ApprovalKind::Script);
        match wait {
            Some(ForegroundWait::Permission(_) | ForegroundWait::Question { .. }) => {
                self.timeline
                    .state(&self.session, &self.peer, "requires_action", None)
                    .await?;
                return Ok(!script);
            }
            Some(ForegroundWait::Wake(receipt)) => {
                self.session.wake_input(&receipt)?;
            }
            Some(ForegroundWait::Blocked) => {
                self.reject_all(Fault(
                    -32603,
                    "Resolve the blocked work in kuku before continuing",
                ))
                .await?;
                self.timeline
                    .state(&self.session, &self.peer, "idle", Some("error"))
                    .await?;
            }
            None if matches!(agent.status, AgentStatus::Running | AgentStatus::Waiting) => {
                self.timeline
                    .state(&self.session, &self.peer, "running", None)
                    .await?;
            }
            None => {
                if matches!(
                    agent.status,
                    AgentStatus::Interrupted | AgentStatus::Stopped
                ) || agent.last_error.is_some()
                {
                    self.reject_all(Fault(
                        -32603,
                        "Previous work stopped before this prompt could start",
                    ))
                    .await?;
                }
                if self.timeline.active() && self.held.is_empty() {
                    let reason = match agent.status {
                        AgentStatus::Stopped => "cancelled",
                        _ if agent.turn.is_some_and(|t| self.updates.hit_token_limit(t)) => {
                            "max_tokens"
                        }
                        AgentStatus::Interrupted => "error",
                        _ if agent.last_error.is_some() => "error",
                        _ => "end_turn",
                    };
                    self.timeline
                        .state(&self.session, &self.peer, "idle", Some(reason))
                        .await?;
                }
            }
        }
        Ok(false)
    }

    async fn synchronize(
        &mut self,
        observer: &mut kuku::SessionObserver,
        replay: bool,
    ) -> Result<(), Fault> {
        // Finish live delivery through the replay boundary before holding
        // further events. Keep the observer's partial stream and callbacks.
        if replay {
            let (history, _) = self.session.history_snapshot()?;
            while observer.cursor() < history.cursor() {
                self.emit(&observer.next().await?.ok_or(CLOSED)?).await?;
            }
            self.timeline
                .replay(&history, &self.session, &self.peer)
                .await?;
        }
        self.timeline.snapshot(&self.session, &self.peer).await
    }

    async fn emit(&mut self, event: &Observation) -> Result<(), Fault> {
        let committed = if let Observation::Committed(e) = event {
            Some(&**e)
        } else {
            None
        };
        let mut input = None;
        if let Some(event) = committed
            && event.payload.agent_address() == Some(MAIN)
        {
            match &event.payload {
                EventPayload::TurnStarted { .. } => {
                    self.timeline
                        .state(&self.session, &self.peer, "running", None)
                        .await?
                }
                EventPayload::MessageUser {
                    source, delivery, ..
                } if source.is_user() => {
                    input = Some(delivery.command_id.as_str());
                }
                _ => {}
            }
        }
        let batch = if let Some(event) = committed
            && input.is_some()
        {
            self.updates.replay(event, &self.session).await
        } else if let Some(frames) = self.scripts.control(&self.session, event, true) {
            for frame in frames {
                self.peer.send(frame).await?;
            }
            Vec::new()
        } else {
            self.updates.live(event)
        };
        for update in self
            .timeline
            .project(self.session.id(), committed, batch, false)
        {
            self.peer.update(self.session.id(), update).await?;
        }
        if let Some(key) = input {
            self.acknowledge(key).await?;
        }
        self.timeline.refresh(&self.session, &self.peer).await
    }
}
