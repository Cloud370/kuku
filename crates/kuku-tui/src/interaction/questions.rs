use crossterm::event::KeyEvent;
use kuku_client::{Action, IfUnanswered, Target};

use super::{Address, App, Modal, Prompt, PromptKind, Shortcut};

impl App {
    pub(super) fn save_question_draft(&mut self, mut prompt: Box<Prompt>) {
        let PromptKind::Question {
            target,
            request,
            choice,
            ..
        } = &mut prompt.kind
        else {
            return;
        };
        if !prompt.editor.text().is_empty() {
            *choice = None;
            prompt.instructions_top = 0;
            self.questions
                .drafts
                .insert((target.clone(), request.id.clone()), prompt);
        }
    }

    pub(crate) fn answer_question(&mut self, target: &Target, id: &str) -> bool {
        let Some(request) = self
            .question_list()
            .into_iter()
            .find(|request| request.id == id && self.question_target(request) == *target)
        else {
            self.problem("Question no longer available");
            return false;
        };
        let request = Box::new(request.clone());
        let prompt = self
            .questions
            .drafts
            .remove(&(target.clone(), id.to_owned()))
            .unwrap_or_else(|| {
                Box::new(Prompt {
                    title: format!("Question · {}", request.agent),
                    instructions: String::new(),
                    kind: PromptKind::Question {
                        request,
                        target: target.clone(),
                        choice: None,
                        extending: false,
                        defaulted: false,
                    },
                    instructions_top: 0,
                    editor: Default::default(),
                })
            });
        self.deactivate_context_focus();
        self.focus_composer();
        self.modal_selection.clear();
        self.modal = Some(Modal::Prompt(prompt));
        true
    }

    pub(super) fn first_question(&mut self) -> bool {
        let Some(request) = self.question_list().first().copied() else {
            return false;
        };
        let (target, id) = (self.question_target(request), request.id.clone());
        self.answer_question(&target, &id)
    }

    fn switch_question(&mut self, direction: isize) {
        let Some(Prompt {
            kind: PromptKind::Question { request, .. },
            ..
        }) = self.question_prompt()
        else {
            return;
        };
        let questions = self.question_list();
        let Some(index) = questions.iter().position(|item| item.id == request.id) else {
            return;
        };
        if questions.len() < 2 {
            return;
        }
        let next =
            questions[(index as isize + direction).rem_euclid(questions.len() as isize) as usize];
        let (target, id) = (self.question_target(next), next.id.clone());
        if let Some(Modal::Prompt(prompt)) = self.modal.take() {
            self.save_question_draft(prompt);
        }
        self.answer_question(&target, &id);
    }

    pub(super) fn question_edited(&mut self) {
        let Some(Modal::Prompt(prompt)) = &mut self.modal else {
            return;
        };
        let PromptKind::Question {
            request,
            target,
            choice,
            extending,
            ..
        } = &mut prompt.kind
        else {
            return;
        };
        *choice = None;
        if *extending
            || prompt.editor.text().is_empty()
            || request.if_unanswered != IfUnanswered::UseFirst
        {
            return;
        }
        let (target, id) = (target.clone(), request.id.clone());
        if !self.available() || !self.open_questions().any(|item| item.id == id
            && self.question_target(item) == target && !item.extended)
            || self.pending.values().any(|item| item.command.target == target && matches!(
                &item.command.action, Action::ExtendQuestion { request_id } if *request_id == id
            )) {
            return;
        }
        if let Some(Modal::Prompt(prompt)) = &mut self.modal
            && let PromptKind::Question { extending, .. } = &mut prompt.kind
        {
            *extending = true;
        }
        self.issue(
            Address::new(target.session_id, target.agent),
            Action::ExtendQuestion { request_id: id },
        );
    }

    pub(super) fn question_key(&mut self, key: KeyEvent) {
        // Optional questions can stay open indefinitely. Keep Stop, Messages
        // and the other F2 controls reachable without discarding a reply.
        if Shortcut::REPLY.matches(key) {
            if let Some(Modal::Prompt(prompt)) = self.modal.take() {
                self.save_question_draft(prompt);
            }
            self.contextual_key(key);
            return;
        }
        if let Some(direction) = Shortcut::tab_offset(key) {
            self.switch_question(direction);
            return;
        }
        let Some(Modal::Prompt(prompt)) = &mut self.modal else {
            return;
        };
        let PromptKind::Question {
            request, choice, ..
        } = &mut prompt.kind
        else {
            return;
        };
        if Shortcut::ENTER.matches(key) {
            self.submit_answer();
        } else if prompt.editor.text().is_empty()
            && (Shortcut::UP.matches(key) || Shortcut::DOWN.matches(key))
        {
            let count = request.options.len();
            let current = choice.map_or(0, |index| index + 1);
            let step = if Shortcut::DOWN.matches(key) {
                1
            } else {
                count
            };
            *choice = ((current + step) % (count + 1)).checked_sub(1);
            prompt.instructions_top = usize::MAX;
        } else if super::edit(&mut prompt.editor, key, self.modal_editor_width, true) {
            self.question_edited();
        }
    }

    fn submit_answer(&mut self) {
        let Some(prompt) = self.question_prompt() else {
            return;
        };
        let PromptKind::Question {
            target,
            request,
            choice,
            ..
        } = &prompt.kind
        else {
            return;
        };
        let content = choice.map_or_else(
            || prompt.editor.text(),
            |index| request.options[index].as_str(),
        );
        if content.trim().is_empty() {
            return;
        }
        let text = content.to_owned();
        let request_id = request.id.clone();
        let current = self
            .open_questions()
            .any(|item| item.id == request_id && self.question_target(item) == *target);
        let address = Address::new(target.session_id.clone(), target.agent.clone());
        if let Some(Modal::Prompt(prompt)) = self.modal.take() {
            self.save_question_draft(prompt);
        }
        self.pane_mut().contextual_focus.cursor = None;
        // Plain terminals can deliver a held Enter as repeated presses. The
        // next one must not submit the unrelated draft underneath this reply.
        self.wait_for_enter_release = true;
        if self.pane().request_state_unconfirmed() {
            self.problem("Request state is unconfirmed · answer draft kept · Ctrl+R to reconnect");
        } else if !current {
            self.problem("Question closed · no reply sent");
        } else {
            self.issue(address, Action::ReplyQuestion { request_id, text });
        }
    }
}
