pub(super) mod content;

use kuku::{
    AgentStatus, ApprovalKind, ForegroundWait, InputOutcome, InputStatus, Observation,
    QuestionRequest, Receipt, Session,
};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Callback, Fault, MAIN, Peer, Response, approval, command_id};
use crate::updates::Updates;

pub(super) struct Prompt {
    session: Session,
    peer: Peer,
    key: String,
    channel: String,
    forms: bool,
    reply: Callback,
    scripts: approval::Scripts,
}

impl Prompt {
    pub(super) fn new(
        session: Session,
        peer: Peer,
        key: String,
        channel: String,
        forms: bool,
        reply: Callback,
        scripts: approval::Scripts,
    ) -> Self {
        Self {
            session,
            peer,
            key,
            channel,
            forms,
            reply,
            scripts,
        }
    }

    pub(super) async fn run(
        self,
        content: content::Content,
        updates: &mut Updates,
        mut cancel: oneshot::Receiver<()>,
    ) -> Response {
        let mut input = tokio::select! {
            biased;
            _ = &mut cancel => return Ok(json!({"stopReason":"cancelled"})),
            input = content.into_input(&self.session, &self.key) => input?,
        };
        input.channel = Some(self.channel.clone());
        updates.begin_prompt(&self.key);
        let mut observer = self.session.observe_agent(updates.cursor, MAIN);
        if !matches!(cancel.try_recv(), Err(oneshot::error::TryRecvError::Empty)) {
            return Ok(json!({"stopReason":"cancelled"}));
        }
        let receipt = self.session.send(input).map_err(content::input_error)?;
        let mut result = tokio::select! {
            biased;
            _ = &mut cancel => {
                self.stop(&receipt).await?;
                self.flush(&mut observer, updates).await?;
                Ok(json!({"stopReason":"cancelled"}))
            }
            result = self.follow(&receipt, &mut observer, updates) => result,
        };
        updates.cursor = observer.cursor();
        // A failed request must never leave a hidden command to run later.
        if result.is_err() && self.queued(&receipt)? {
            self.session
                .withdraw_input(&command_id(), MAIN, &receipt.command_id)?;
        }
        if let Ok(response) = &mut result
            && let Some(usage) = updates.usage.response()
        {
            response["usage"] = usage;
        }
        result
    }

    fn queued(&self, receipt: &Receipt) -> Result<bool, Fault> {
        Ok(self.session.input_status(MAIN, &receipt.command_id)? == InputStatus::Queued)
    }

    async fn stop(&self, receipt: &Receipt) -> Result<(), Fault> {
        if self.queued(receipt)?
            && self
                .session
                .withdraw_input(&command_id(), MAIN, &receipt.command_id)?
                .status
                == InputStatus::Withdrawn
        {
            return Ok(());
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

    pub(super) async fn cancel_execution(
        &self,
        agent: &str,
        execution_id: u64,
    ) -> Result<(), Fault> {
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
        self.drain(updates).await?;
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
        &self,
        receipt: &Receipt,
        observer: &mut kuku::SessionObserver,
        updates: &mut Updates,
    ) -> Response {
        // A reopened approval can block admission of this prompt. Handle it
        // even while this input is still queued behind the previous request.
        let mut waiting = false;
        let mut queued = self.follow_queue(receipt, observer, updates).await?;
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
                        InputOutcome::Waiting { .. } => waiting = !self.resolve_waits(observer, updates).await?,
                        InputOutcome::Interrupted { turn, .. } if updates.hit_token_limit(turn) => {
                            return Ok(json!({"stopReason":"max_tokens"}));
                        }
                        _ => return Err(Fault(-32603, "Prompt interrupted. Inspect the kuku Session for details.")),
                    }
                }
                event = observer.next() => {
                    let event = event?.ok_or(Fault(-32603, "Session closed"))?;
                    self.emit(updates, &event).await?;
                    if matches!(event, Observation::Committed(_)) {
                        waiting = false;
                        if queued {
                            queued = self.follow_queue(receipt, observer, updates).await?;
                        }
                    }
                }
            }
        }
    }

    async fn follow_queue(
        &self,
        receipt: &Receipt,
        observer: &mut kuku::SessionObserver,
        updates: &mut Updates,
    ) -> Result<bool, Fault> {
        if !self.queued(receipt)? {
            return Ok(false);
        }
        // Delivery can restart an older Turn. If it fails again before admission,
        // this receipt has no worker to wake it. Recheck after reading the state
        // so a racing admission still follows its own outcome.
        if !self.resolve_waits(observer, updates).await? {
            let agent = self.session.agent(MAIN)?;
            let blocked = matches!(
                agent.status,
                AgentStatus::Interrupted | AgentStatus::Stopped
            ) || agent.status == AgentStatus::Idle && agent.last_error.is_some();
            if blocked && self.queued(receipt)? {
                return Err(Fault(
                    -32603,
                    "Previous work stopped before this prompt could start",
                ));
            }
        }
        Ok(true)
    }

    async fn emit(&self, updates: &mut Updates, event: &Observation) -> Result<(), Fault> {
        updates.unsent = self
            .scripts
            .frames(&self.session, updates, event)
            .into_iter();
        self.drain(updates).await
    }

    // Cancellation can interrupt a large batch of script receipts. Reserve
    // queue space before advancing so flush can resume at the first unsent item.
    async fn drain(&self, updates: &mut Updates) -> Result<(), Fault> {
        while updates.unsent.len() != 0 {
            let slot = self
                .peer
                .0
                .reserve()
                .await
                .map_err(|_| Fault(-32603, "Connection closed"))?;
            slot.send(updates.unsent.next().expect("nonempty batch"));
        }
        updates.unsent = Default::default();
        Ok(())
    }

    // Keep serving background approvals and expirations while the user
    // considers a foreground permission request or form.
    async fn resolve_waits(
        &self,
        observer: &mut kuku::SessionObserver,
        updates: &mut Updates,
    ) -> Result<bool, Fault> {
        let answer = self.answer_wait(false);
        tokio::pin!(answer);
        loop {
            tokio::select! {
                biased;
                result = &mut answer => return result,
                event = observer.next() => {
                    let event = event?.ok_or(Fault(-32603, "Session closed"))?;
                    self.emit(updates, &event).await?;
                }
            }
        }
    }

    pub(super) async fn answer_wait(&self, v2: bool) -> Result<bool, Fault> {
        match self.session.foreground_wait(MAIN)? {
            Some(ForegroundWait::Wake(wake)) => Ok(self.session.wake_input(&wake)?),
            Some(ForegroundWait::Permission(approval)) => {
                // Script approvals are driven by the live journal across prompt
                // boundaries. Wait for a committed reply, promotion or expiry.
                if approval.kind == ApprovalKind::Script {
                    return Ok(false);
                }
                let response = self
                    .request(
                        "session/request_permission",
                        approval::params(&self.session, &approval, v2),
                    )
                    .await?;
                let request = approval.request;
                self.session.reply_permission(
                    &command_id(),
                    request.conversation.as_str(),
                    &request.id,
                    approval::decision(&response),
                )?;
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

    async fn question(&self, q: QuestionRequest, execution_id: u64) -> Result<(), Fault> {
        if !self.forms {
            return Err(Fault(
                -32603,
                "The Session needs an answer from a client with form support",
            ));
        }
        // A form can offer both a choice and free text. Neither field alone
        // is required. Keep the first occurrence of each suggested answer.
        let mut choices = Vec::new();
        for option in q.options.iter().map(String::as_str) {
            if !choices.contains(&option) {
                choices.push(option);
            }
        }
        let params = json!({
            "sessionId": self.session.id(), "mode": "form", "message": q.text,
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "answer": {"type":"string", "title":"Answer", "enum":choices},
                    "answer_other": {"type":"string", "title":"Other answer"}
                }
            }
        });
        let reply = self.request("elicitation/create", params).await?;
        let content = &reply["content"];
        // Some clients preselect the first option when rendering a dropdown.
        let answer = content["answer_other"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| content["answer"].as_str().filter(|s| choices.contains(s)));
        let Some(answer) = answer.filter(|_| reply["action"] == "accept") else {
            // A late decline must never cancel an execution that replaced the one shown.
            if matches!(self.session.foreground_wait(MAIN)?,
                Some(ForegroundWait::Question { request, .. })
                    if request.agent == q.agent && request.id == q.id)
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
