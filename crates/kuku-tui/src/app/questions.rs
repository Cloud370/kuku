use std::collections::HashMap;

use kuku_client::{AgentStatus, QuestionRequest, Snapshot, Target};

use super::{Address, App, Modal};
use crate::menu::{Prompt, PromptKind};

#[derive(Default)]
pub(crate) struct Questions {
    // Visible rows relative to the reply panel. None denotes the free-text field.
    pub(crate) option_rows: Vec<(std::ops::Range<usize>, Option<usize>)>,
    // Keep unsent text in this client only, independent of the selected Agent.
    pub(crate) drafts: HashMap<(Target, String), Box<Prompt>>,
    // The receipt or stream may win the race against an older HTTP snapshot.
    // Another question from the same Agent can still be answered meanwhile.
    settled: HashMap<String, Settlements>,
}

#[derive(Default)]
struct Settlements {
    replies: HashMap<String, u64>,
    invalidated_agents: HashMap<String, u64>,
}

impl Settlements {
    fn closed(&self, request: &QuestionRequest) -> bool {
        self.replies.contains_key(&request.id)
            || self.invalidated_agents.contains_key(&request.agent)
    }
}

impl Questions {
    pub(super) fn reconcile(&mut self, snapshot: &mut Snapshot) {
        let Some(settled) = self.settled.get_mut(&snapshot.session_id) else {
            return;
        };
        settled.replies.retain(|_, id| *id > snapshot.cursor);
        settled
            .invalidated_agents
            .retain(|_, id| *id > snapshot.cursor);
        if settled.replies.is_empty() && settled.invalidated_agents.is_empty() {
            self.settled.remove(&snapshot.session_id);
            return;
        }
        // A late snapshot feeds the waiting indicator and Agent picker too.
        snapshot
            .agent
            .questions
            .retain(|request| !settled.closed(request));
        for agent in &mut snapshot.agents {
            agent.questions.retain(|request| !settled.closed(request));
        }
    }
}

fn snapshot_questions(snapshot: &Snapshot) -> impl Iterator<Item = &QuestionRequest> {
    let selected = &snapshot.agent;
    let owners = std::iter::once((&selected.address, selected.status, &selected.questions)).chain(
        snapshot
            .agents
            .iter()
            .filter(|agent| agent.address != selected.address)
            .map(|agent| (&agent.address, agent.status, &agent.questions)),
    );
    owners.flat_map(|(agent, status, requests)| {
        // A fresh snapshot can retain an earlier task's optional question.
        // Answering it queues a reply without resuming the stopped work.
        let paused = matches!(status, AgentStatus::Stopped | AgentStatus::Interrupted);
        requests
            .iter()
            .filter(move |request| &request.agent == agent && (!paused || !request.required))
    })
}

impl App {
    pub(super) fn close_questions(
        &mut self,
        address: &Address,
        request_id: Option<&str>,
        cursor: u64,
    ) {
        if address.session != self.active.session
            || self
                .pane()
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| snapshot.cursor >= cursor)
        {
            return;
        }
        // Both creation and settlement may arrive before the first snapshot
        // containing the question. Do not infer its identity from visible rows.
        let settled = self
            .questions
            .settled
            .entry(address.session.clone())
            .or_default();
        let through = match request_id {
            Some(id) => settled.replies.entry(id.to_owned()).or_default(),
            None => settled
                .invalidated_agents
                .entry(address.agent.clone())
                .or_default(),
        };
        *through = (*through).max(cursor);
    }

    pub(crate) fn open_questions(&self) -> impl Iterator<Item = &QuestionRequest> {
        let settled = self.questions.settled.get(&self.active.session);
        self.pane()
            .snapshot
            .as_deref()
            .filter(|_| !self.pane().request_state_unconfirmed())
            .into_iter()
            .flat_map(snapshot_questions)
            .filter(move |request| {
                !settled.is_some_and(|items| items.closed(request))
                    && (self.pending.is_empty()
                        || !self.request_reply_pending(
                            &Address::new(self.active.session.clone(), request.agent.clone()),
                            &request.id,
                        ))
            })
    }

    pub(crate) fn question_prompt(&self) -> Option<&Prompt> {
        match &self.modal {
            Some(Modal::Prompt(prompt)) if matches!(prompt.kind, PromptKind::Question { .. }) => {
                Some(prompt)
            }
            _ => None,
        }
    }

    // Keep required questions ahead of optional ones and closed drafts.
    pub(crate) fn question_list(&self) -> Vec<&QuestionRequest> {
        let mut list: Vec<_> = self.open_questions().collect();
        list.sort_by_key(|request| !request.required);
        let open = list.len();
        for prompt in self
            .questions
            .drafts
            .values()
            .map(Box::as_ref)
            .chain(self.question_prompt())
        {
            if let PromptKind::Question {
                target, request, ..
            } = &prompt.kind
                && target.session_id == self.active.session
                && target.workspace == self.workspace
                && !list[..open].iter().any(|item| item.id == request.id)
                && !self.request_reply_pending(&Address::from_target(target), &request.id)
            {
                list.push(request);
            }
        }
        list[open..].sort_by_key(|request| (&request.agent, request.turn, &request.id));
        list
    }

    pub(crate) fn question_target(&self, request: &QuestionRequest) -> Target {
        Target {
            session_id: self.active.session.clone(),
            workspace: self.workspace.clone(),
            agent: request.agent.clone(),
        }
    }
}
