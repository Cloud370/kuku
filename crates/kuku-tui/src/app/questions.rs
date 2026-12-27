use std::collections::HashMap;
use std::time::Instant;

use kuku_client::{AgentStatus, IfUnanswered, QuestionRequest, Snapshot, Target};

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
    settled: HashMap<(String, String), u64>,
    pub(super) countdown_at: Option<Instant>,
}

impl Questions {
    pub(super) fn confirm(&mut self, snapshot: &Snapshot) {
        self.settled
            .retain(|(session, _), id| session != &snapshot.session_id || *id > snapshot.cursor);
    }

    pub(crate) fn schedule_countdown(&mut self, next: Option<Instant>) {
        self.countdown_at = next;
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
    owners
        .filter(|(_, status, _)| !matches!(status, AgentStatus::Stopped | AgentStatus::Interrupted))
        .flat_map(|(agent, _, requests)| {
            requests
                .iter()
                .filter(move |request| &request.agent == agent)
        })
}

impl App {
    pub(super) fn question_defaulted(&mut self, address: &Address, id: &str) {
        let target = self.target(address);
        let active = match &mut self.modal {
            Some(Modal::Prompt(prompt)) => Some(prompt.as_mut()),
            _ => None,
        };
        for prompt in self
            .questions
            .drafts
            .get_mut(&(target.clone(), id.to_owned()))
            .map(Box::as_mut)
            .into_iter()
            .chain(active)
        {
            if let PromptKind::Question {
                request,
                target: owner,
                defaulted,
                ..
            } = &mut prompt.kind
                && *owner == target
                && request.id == id
            {
                *defaulted = true;
            }
        }
    }

    pub(super) fn close_questions(
        &mut self,
        address: &Address,
        request_id: Option<&str>,
        cursor: u64,
    ) {
        if address.session != self.active.session {
            return;
        }
        let Some(snapshot) = self
            .panes
            .get(&self.active)
            .and_then(|pane| pane.snapshot.as_deref())
            .filter(|snapshot| snapshot.cursor < cursor)
        else {
            return;
        };
        for request in snapshot_questions(snapshot).filter(|request| {
            request.agent == address.agent && request_id.is_none_or(|id| id == request.id)
        }) {
            self.questions
                .settled
                .insert((address.session.clone(), request.id.clone()), cursor);
        }
    }

    pub(crate) fn open_questions(&self) -> impl Iterator<Item = &QuestionRequest> {
        self.pane()
            .snapshot
            .as_deref()
            .filter(|_| !self.pane().request_state_unconfirmed())
            .into_iter()
            .flat_map(snapshot_questions)
            .filter(|request| {
                (self.questions.settled.is_empty()
                    || !self
                        .questions
                        .settled
                        .contains_key(&(self.active.session.clone(), request.id.clone())))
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

    // Requested defaults have a short response window. Optional questions
    // and retained drafts never stand in the way of a new required choice.
    pub(crate) fn question_list(&self) -> Vec<&QuestionRequest> {
        let mut list: Vec<_> = self.open_questions().collect();
        list.sort_by_key(|request| match request.if_unanswered {
            IfUnanswered::UseFirst => (0, request.deadline_ms),
            IfUnanswered::Wait => (1, None),
            IfUnanswered::Skip => (2, None),
        });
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
