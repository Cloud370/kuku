use std::time::{Duration, UNIX_EPOCH};

use kuku::{
    ForegroundWait, Input, InputOutcome, Observation, PermissionRequest, QuestionRequest, Receipt,
    Session,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Callback, Fault, INVALID, MAIN, Peer, Response, command_id, field};
use crate::updates::{Updates, tool_call_id};

pub(super) fn text(params: &Value) -> Result<String, Fault> {
    let mut result = String::new();
    for block in params["prompt"].as_array().ok_or(INVALID)? {
        let next = match field(block, "type")? {
            "text" => block["text"].as_str().ok_or(INVALID)?,
            // References are user-provided text. Never fetch or open a URI on receipt.
            "resource_link" => field(block, "uri")?,
            _ => {
                return Err(Fault(
                    -32602,
                    "Expected text or resource_link prompt blocks",
                ));
            }
        };
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(next);
    }
    if result.trim().is_empty() || result.len() > kuku::RuntimeLimits::default().max_input_bytes {
        return Err(Fault(-32602, "Prompt is empty or exceeds the input limit"));
    }
    Ok(result)
}

pub(super) struct Prompt {
    session: Session,
    peer: Peer,
    key: String,
    channel: String,
    forms: bool,
    reply: Callback,
}

impl Prompt {
    pub(super) fn new(
        session: Session,
        peer: Peer,
        key: String,
        channel: String,
        forms: bool,
        reply: Callback,
    ) -> Self {
        Self {
            session,
            peer,
            key,
            channel,
            forms,
            reply,
        }
    }

    pub(super) async fn run(mut self, text: String, mut cancel: oneshot::Receiver<()>) -> Response {
        let (_, cursor) = self.session.agent_with_cursor(MAIN)?;
        let mut observer = self.session.observe_agent(cursor, MAIN);
        let mut updates = Updates::default();
        let mut input = Input::new(&self.key, MAIN, text);
        input.channel = Some(self.channel.clone());
        if cancel.try_recv().is_ok() {
            return Ok(json!({"stopReason":"cancelled"}));
        }
        let receipt = self.session.send(input)?;
        let result = tokio::select! {
            biased;
            _ = &mut cancel => {
                self.stop(&receipt).await?;
                self.flush(&mut observer, &mut updates).await?;
                Ok(json!({"stopReason":"cancelled"}))
            }
            result = self.follow(&receipt, &mut observer, &mut updates) => result,
        };
        // A failed request must never leave a hidden command to run later.
        if result.is_err() && self.session.input_outcome(&receipt)? == InputOutcome::Queued {
            self.session
                .withdraw_input(&command_id(), MAIN, &receipt.command_id)?;
        }
        result
    }

    async fn stop(&self, receipt: &Receipt) -> Result<(), Fault> {
        if matches!(self.session.input_outcome(receipt)?, InputOutcome::Queued) {
            self.session
                .withdraw_input(&command_id(), MAIN, &receipt.command_id)?;
        }
        let snapshot = self.session.agent(MAIN)?;
        if let InputOutcome::Accepted { turn } | InputOutcome::Waiting { turn } =
            self.session.input_outcome(receipt)?
            && snapshot.turn == Some(turn)
            && let Some(execution_id) = snapshot.execution_id
        {
            self.cancel_execution(MAIN, execution_id).await?;
        }
        Ok(())
    }

    async fn cancel_execution(&self, agent: &str, execution_id: u64) -> Result<(), Fault> {
        match self
            .session
            .cancel_execution(
                &command_id(),
                agent,
                execution_id,
                kuku::StopRequester::User,
            )
            .await
        {
            Ok(_) | Err(kuku::Error::ExecutionNotActive(_)) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    // Drain the durable tail before answering a completed or cancelled prompt.
    async fn flush(
        &self,
        observer: &mut kuku::SessionObserver,
        updates: &mut Updates,
    ) -> Result<(), Fault> {
        let (_, through) = self.session.agent_with_cursor(MAIN)?;
        while observer.cursor() < through {
            let event = observer
                .next()
                .await?
                .ok_or(Fault(-32603, "Session closed"))?;
            self.emit(updates, &event).await?;
        }
        Ok(())
    }

    async fn follow(
        &mut self,
        receipt: &Receipt,
        observer: &mut kuku::SessionObserver,
        updates: &mut Updates,
    ) -> Response {
        // A reopened approval can block admission of this prompt. Handle it
        // even while this input is still queued behind the previous request.
        let mut waiting = false;
        let mut queued = self.session.input_outcome(receipt)? == InputOutcome::Queued;
        if queued {
            self.resolve_waits().await?;
        }
        loop {
            tokio::select! {
                biased;
                outcome = self.session.wait_for_input(receipt), if !waiting => {
                    let outcome = outcome?;
                    queued = false;
                    self.flush(observer, updates).await?;
                    match outcome {
                        InputOutcome::Completed { .. } => return Ok(json!({"stopReason":"end_turn"})),
                        InputOutcome::Stopped { .. } | InputOutcome::Withdrawn => {
                            return Ok(json!({"stopReason":"cancelled"}));
                        }
                        InputOutcome::Waiting { .. } => waiting = !self.resolve_waits().await?,
                        _ => return Err(Fault(-32603, "Prompt interrupted. Inspect the kuku Session for details.")),
                    }
                }
                event = observer.next() => {
                    let event = event?.ok_or(Fault(-32603, "Session closed"))?;
                    self.emit(updates, &event).await?;
                    if matches!(event, Observation::Committed(_)) {
                        waiting = false;
                        if queued {
                            queued = self.session.input_outcome(receipt)? == InputOutcome::Queued;
                            if queued {
                                self.resolve_waits().await?;
                            }
                        }
                    }
                }
            }
        }
    }

    async fn emit(&self, updates: &mut Updates, event: &Observation) -> Result<(), Fault> {
        for update in updates.live(event) {
            self.peer.update(self.session.id(), update).await?;
        }
        Ok(())
    }

    async fn resolve_waits(&mut self) -> Result<bool, Fault> {
        match self.session.foreground_wait(MAIN)? {
            Some(ForegroundWait::Wake(wake)) => Ok(self.session.wake_input(&wake)?),
            Some(ForegroundWait::Permission(request)) => {
                self.permission(*request).await?;
                Ok(true)
            }
            Some(ForegroundWait::Question {
                request,
                execution_id,
            }) => {
                self.question(request, execution_id).await?;
                Ok(true)
            }
            Some(ForegroundWait::Blocked) => Err(Fault(
                -32603,
                "Resolve the blocked work in kuku before continuing this session",
            )),
            None => Ok(false),
        }
    }

    async fn request(&self, method: &str, params: Value) -> Response {
        let id = command_id();
        let response = self.reply.register(&id);
        self.peer
            .send(json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}))
            .await?;
        let mut reply = response
            .await
            .map_err(|_| Fault(-32603, "Connection closed"))?;
        Ok(if reply.get("error").is_none() {
            reply["result"].take()
        } else {
            Value::Null
        })
    }

    async fn permission(&self, request: PermissionRequest) -> Result<(), Fault> {
        let agent = request.conversation.as_str();
        let id = tool_call_id(request.turn, &request.tool_call_id);
        let mut title = format!("[{agent}] {}: {}", request.tool, request.summary);
        if let Some(binding) = &request.binding {
            title.push_str(&format!(
                " ({}.{}, {})",
                binding.server, binding.tool, binding.scope
            ));
        }
        if let Some(cwd) = &request.workspace {
            title.push_str(&format!(" in {}", cwd.display()));
        }
        let response = self
            .request(
                "session/request_permission",
                json!({
                    "sessionId":self.session.id(),
                    "toolCall":{"toolCallId":id,"title":title,"status":"pending",
                        "rawInput":request.arguments},
                    "options":[
                        {"optionId":"allow_once","name":"Allow once","kind":"allow_once"},
                        {"optionId":"reject_once","name":"Reject once","kind":"reject_once"}
                    ]
                }),
            )
            .await?;
        let decision = &response["outcome"];
        let allow = decision["outcome"] == "selected" && decision["optionId"] == "allow_once";
        self.session
            .reply_permission(&command_id(), agent, &request.id, allow)?;
        Ok(())
    }

    async fn question(&mut self, q: QuestionRequest, execution_id: u64) -> Result<(), Fault> {
        if !self.forms {
            return Err(Fault(
                -32603,
                "The Session needs an answer from a client with form support",
            ));
        }
        let params = json!({
            "sessionId":self.session.id(),"mode":"form","message":q.text,
            "requestedSchema":{"type":"object","required":["answer"],
                "properties":{"answer":{"type":"string","title":"Answer","description":q.options.join(" / ")}}}
        });
        let deadline = q.deadline_ms.map(|ms| {
            Duration::from_millis(ms).saturating_sub(UNIX_EPOCH.elapsed().unwrap_or_default())
        });
        let reply = if let Some(delay) = deadline {
            match tokio::time::timeout(delay, self.request("elicitation/create", params)).await {
                Ok(reply) => reply?,
                Err(_) => {
                    self.session.expire_question(
                        &q.agent,
                        &q.id,
                        UNIX_EPOCH.elapsed().unwrap_or_default().as_millis() as u64,
                    )?;
                    return Ok(());
                }
            }
        } else {
            self.request("elicitation/create", params).await?
        };
        let Some(answer) = reply["content"]["answer"]
            .as_str()
            .filter(|s| reply["action"] == "accept" && !s.trim().is_empty())
        else {
            // A late decline must never cancel an execution that replaced the one shown.
            if matches!(self.session.foreground_wait(MAIN)?,
                Some(ForegroundWait::Question { request, .. }) if request.id == q.id)
            {
                self.cancel_execution(&q.agent, execution_id).await?;
            }
            return Ok(());
        };
        self.session.reply_question_with_channel(
            &command_id(),
            &q.agent,
            &q.id,
            answer,
            Some(&self.channel),
        )?;
        Ok(())
    }
}
