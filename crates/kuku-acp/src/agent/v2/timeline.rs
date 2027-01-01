//! Version-specific presentation of the shared durable/live projection.
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use kuku::event::{EventPayload, StoredEvent};
use kuku::{AgentStatus, ForegroundWait, Session};
use serde_json::{Value, json};

use super::{Fault, MAIN, Peer, message_id};
use crate::agent::{INVALID, Response};

struct Job {
    call: String,
    terminal: bool,
}

#[derive(Default)]
pub(in crate::agent) struct Timeline {
    cwd: PathBuf,
    step: u64,
    state: &'static str,
    jobs: BTreeMap<String, Job>,
    children: HashSet<String>,
    dirty: bool,
}

impl Timeline {
    pub(in crate::agent) fn new(cwd: &Path) -> Self {
        Self {
            cwd: cwd.to_owned(),
            ..Default::default()
        }
    }

    pub(super) async fn replay(
        &self,
        history: &kuku::session::SessionHistory,
        session: &Session,
        peer: &Peer,
    ) -> Result<(), Fault> {
        let mut fresh = Self::new(&self.cwd);
        let mut updates = crate::updates::Updates::new(self.cwd.clone());
        updates.v2 = true;
        crate::agent::setup::replay_history(history, session, peer, &mut updates, Some(&mut fresh))
            .await?;
        peer.update(session.id(), json!({"sessionUpdate":"replay_complete"}))
            .await
    }

    pub(super) fn active(&self) -> bool {
        matches!(self.state, "running" | "requires_action")
    }

    pub(in crate::agent) async fn snapshot(
        &mut self,
        session: &Session,
        peer: &Peer,
    ) -> Result<(), Fault> {
        let state = match session.foreground_wait(MAIN)? {
            Some(ForegroundWait::Permission(_) | ForegroundWait::Question { .. }) => {
                "requires_action"
            }
            _ if matches!(
                session.agent(MAIN)?.status,
                AgentStatus::Running | AgentStatus::Waiting
            ) =>
            {
                "running"
            }
            _ => "idle",
        };
        self.dirty = true;
        self.state(session, peer, state, None).await
    }

    pub(super) async fn state(
        &mut self,
        session: &Session,
        peer: &Peer,
        state: &'static str,
        reason: Option<&str>,
    ) -> Result<(), Fault> {
        if self.state == state && !self.dirty {
            return Ok(());
        }
        let background: Vec<_> = self
            .jobs
            .values()
            .map(|job| {
                if job.terminal {
                    json!({"type":"terminal","terminalId":job.call})
                } else {
                    json!({"type":"tool_call","toolCallId":job.call})
                }
            })
            .collect();
        let mut update =
            json!({"sessionUpdate":"state_update","state":state,"background":background});
        if let Some(reason) = reason {
            update["stopReason"] = reason.into();
            if reason == "error" {
                update["error"] = json!({"code":-32603,"message":"Execution interrupted. Inspect the kuku session for details."});
            }
        }
        self.state = state;
        self.dirty = false;
        peer.update(session.id(), update).await
    }

    pub(super) async fn refresh(&mut self, session: &Session, peer: &Peer) -> Result<(), Fault> {
        if self.dirty {
            self.state(
                session,
                peer,
                if self.state.is_empty() {
                    "idle"
                } else {
                    self.state
                },
                None,
            )
            .await?;
        }
        Ok(())
    }

    pub(super) async fn cancel_job(&self, session: &Session, id: &str, terminal: bool) -> Response {
        let (job_id, _) = self
            .jobs
            .iter()
            .find(|(_, job)| job.call == id && terminal == job.terminal)
            .ok_or(INVALID)?;
        session
            .cancel_job(MAIN, job_id, kuku::StopRequester::User)
            .await?;
        Ok(json!({}))
    }

    pub(in crate::agent) fn project(
        &mut self,
        session: &str,
        event: Option<&StoredEvent>,
        batch: Vec<Value>,
        replay: bool,
    ) -> Vec<Value> {
        let mut out = Vec::new();
        let mut user = None;
        if let Some(event) = event {
            if event.payload.agent_address() == Some(MAIN) {
                match &event.payload {
                    EventPayload::TurnStarted { .. } => self.step = event.id,
                    EventPayload::MessageUser { delivery, .. } => {
                        user = Some(message_id(&delivery.command_id))
                    }
                    EventPayload::Unknown(v) => match v["kind"].as_str() {
                        Some("runtime.step_prepared") => self.step = event.id,
                        Some("runtime.compaction_started" | "runtime.compaction_finished") => {
                            let status = if v["kind"] == "runtime.compaction_started" {
                                "in_progress"
                            } else if v["status"] == "completed" {
                                "completed"
                            } else if v["status"] == "cancelled" {
                                "cancelled"
                            } else {
                                "failed"
                            };
                            if let Some(id) = v["request_id"].as_str() {
                                out.push(json!({"sessionUpdate":"compaction_update","compactionId":id,"status":status}));
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            } else if let Some(update) = self.child(session, event) {
                out.push(update);
            }
        }
        for mut update in batch {
            match update["sessionUpdate"].as_str() {
                Some(
                    kind @ ("user_message_chunk" | "agent_message_chunk" | "agent_thought_chunk"),
                ) => {
                    let kind = kind.trim_end_matches("_chunk").to_owned();
                    let id = if kind == "user_message" {
                        user.clone().unwrap_or_default()
                    } else {
                        format!("{kind}-{}", self.step)
                    };
                    if replay || kind == "user_message" {
                        let block = update["content"].take();
                        if let Some(last) = out.last_mut()
                            && last["messageId"] == id
                            && let Some(content) = last["content"].as_array_mut()
                        {
                            content.push(block);
                        } else {
                            out.push(
                                json!({"sessionUpdate":kind,"messageId":id,"content":[block]}),
                            );
                        }
                        continue;
                    }
                    update["messageId"] = id.into();
                }
                Some("tool_call" | "tool_call_update") => self.tool(&mut update, &mut out),
                _ => {}
            }
            out.push(update);
        }
        out
    }

    // Only announce a direct assignment from main. An unrelated Agent sharing
    // the same journal is not a child of this ACP session.
    fn child(&mut self, session: &str, event: &StoredEvent) -> Option<Value> {
        let address = event.payload.agent_address()?;
        let state = match &event.payload {
            EventPayload::MessageUser {
                source: kuku::InputSource::Delegation { agent, .. },
                ..
            } if agent == MAIN => {
                self.children.insert(address.to_owned());
                json!({"state":"running"})
            }
            _ if !self.children.contains(address) => return None,
            EventPayload::TurnCancelled { .. } => json!({"state":"idle","stopReason":"cancelled"}),
            EventPayload::TurnInterrupted { .. } => json!({"state":"idle","stopReason":"error"}),
            _ if event.payload.completed_turn().is_some() => {
                json!({"state":"idle","stopReason":"end_turn"})
            }
            _ => return None,
        };
        if state["state"] == "idle" {
            self.children.remove(address);
        }
        let id = kuku::util::fingerprint(&(session, address)).ok()?;
        Some(
            json!({"sessionUpdate":"subagent_update","sessionId":format!("child-{id}"),"title":address,"state":state}),
        )
    }

    fn tool(&mut self, update: &mut Value, out: &mut Vec<Value>) {
        update["sessionUpdate"] = "tool_call_update".into();
        if let Some(content) = update["content"].as_array_mut() {
            for block in content.iter_mut().filter(|b| b["type"] == "diff") {
                *block = diff(&self.cwd, block);
            }
        }
        let facts = &update["rawOutput"]["structured"];
        if let Some(key) = update["rawOutput"]["jobId"].as_str()
            && let Some(job) = self.jobs.remove(key)
        {
            self.dirty = true;
            let cancelled =
                facts["cancelled"] == true || update["rawOutput"]["status"] == "cancelled";
            if job.terminal {
                let mut exit = json!({});
                if let Some(code) = facts["exit_code"].as_i64() {
                    exit["exitCode"] = code.into();
                }
                if let Some(signal) = facts["signal"].as_i64() {
                    exit["signal"] = signal.to_string().into();
                }
                let output = update["rawOutput"]["output"]
                    .as_str()
                    .or_else(|| facts["output_preview"].as_str())
                    .unwrap_or_default();
                out.push(
                    json!({"sessionUpdate":"terminal_update","terminalId":job.call,
                    "output":{"data":STANDARD.encode(output)},"exitStatus":exit,"capabilities":{}}),
                );
                attach_terminal(update, &job.call);
            } else {
                update["capabilities"] = json!({});
            }
            if cancelled {
                update["status"] = "cancelled".into();
            }
        } else if update["status"] == "in_progress"
            && facts["kind"] == "job"
            && let Some(key) = facts["job_id"].as_str()
            && let Some(call) = update["toolCallId"].as_str()
        {
            let terminal = facts["tool"] == "run_command";
            let call = call.to_owned();
            self.jobs.insert(
                key.to_owned(),
                Job {
                    call: call.clone(),
                    terminal,
                },
            );
            self.dirty = true;
            if terminal {
                let mut terminal = json!({"sessionUpdate":"terminal_update","terminalId":call,"capabilities":{"cancel":{}}});
                if let Some(command) =
                    crate::updates::command_line(&facts["command"], cfg!(windows))
                {
                    terminal["command"] = command.into();
                }
                out.push(terminal);
                attach_terminal(update, &call);
            } else {
                update["capabilities"] = json!({"cancel":{}});
            }
        }
    }
}

fn attach_terminal(update: &mut Value, call: &str) {
    if let Some(content) = update["content"].as_array_mut() {
        content.push(json!({"type":"terminal","terminalId":call}));
    }
}

// Use the verified pair of complete file versions from the shared projection.
// Outside the workspace, keep the absolute change and omit a relative patch.
fn diff(root: &Path, block: &Value) -> Value {
    let before = block["oldText"].as_str();
    let new = block["newText"].as_str().unwrap_or_default();
    let op = if before.is_some() { "modify" } else { "add" };
    let mut result = json!({"type":"diff","changes":[{"operation":op,"path":block["path"]}]});
    let path = Path::new(block["path"].as_str().unwrap_or_default());
    let Ok(relative) = path.strip_prefix(root) else {
        return result;
    };
    if !relative
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return result;
    }
    let path = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    if path.contains(['\r', '\n', '\t', '"', '\\']) {
        return result;
    }
    let mut patch = format!("diff --git a/{path} b/{path}\n");
    if before.is_some() {
        patch.push_str(&format!("--- a/{path}\n"))
    } else {
        patch.push_str("new file mode 100644\n--- /dev/null\n")
    }
    let old = before.unwrap_or_default();
    let a = old.lines().count();
    let b = new.lines().count();
    if a + b > 0 {
        patch.push_str(&format!(
            "+++ b/{path}\n@@ -{},{a} +{},{b} @@\n",
            usize::from(a != 0),
            usize::from(b != 0)
        ));
        for (prefix, text) in [('-', old), ('+', new)] {
            for line in text.split_inclusive('\n') {
                patch.push(prefix);
                patch.push_str(line);
                if !line.ends_with('\n') {
                    patch.push_str("\n\\ No newline at end of file\n");
                }
            }
        }
    }
    result["patch"] = json!({"format":"git_patch","text":patch});
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_and_direct_delegations_only_expose_progress() {
        let mut timeline = Timeline::default();
        let mut project = |event: Value| {
            let event: StoredEvent = serde_json::from_value(event).unwrap();
            timeline.project("session", Some(&event), Vec::new(), false)
        };
        for (kind, status) in [
            ("runtime.compaction_started", "in_progress"),
            ("runtime.compaction_finished", "completed"),
        ] {
            let batch = project(
                json!({"kind":kind,"agent":"main","id":2,"request_id":"summary","summary":"private","status":"completed"}),
            );
            assert_eq!(
                batch,
                [
                    json!({"sessionUpdate":"compaction_update","compactionId":"summary","status":status})
                ]
            );
        }
        let delegation = |sender: &str| {
            json!({
                "id":3,"ts":"t","turn":1,"kind":"message.user","conversation":"child",
                "source":kuku::InputSource::Delegation{agent:sender.into(),request:"q".into()},
                "text":"private","delivery":{"command_id":"private","channel":"private","steering":false}
            })
        };
        assert!(project(delegation("other")).is_empty());
        let child = project(delegation("main"));
        assert_eq!(child[0]["sessionUpdate"], "subagent_update");
        assert_eq!(child[0]["state"]["state"], "running");
        let result = project(json!({"id":4,"kind":"runtime.operation","record":{
            "operation":"turn_settled","address":"child","turn":1,"status":"idle","output":"private"
        }}));
        assert_eq!(result[0]["sessionId"], child[0]["sessionId"]);
        assert_eq!(result[0]["state"]["state"], "idle");
        assert!(!format!("{child:?} {result:?}").contains("private"));
    }
}
