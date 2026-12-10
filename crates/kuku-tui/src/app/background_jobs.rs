use kuku_client::{Action, JobSnapshot};

use crate::jobs::{Job, Search, job_actions};
use crate::menu::{Choice, ChoiceKind, PickerKind};

use super::App;

impl App {
    pub(crate) fn open_jobs(&mut self) {
        if !self.require_service() {
            return;
        }
        let exists = self.pane().exists;
        let picker = self.picker(PickerKind::Jobs, Vec::new());
        if !exists {
            picker.header = "No background jobs for this Agent".into();
            return;
        }
        let ticket = picker.begin_search();
        self.effects
            .push(Job::Find(ticket, Search::Jobs(self.selection().target)));
    }

    pub(crate) fn open_background_job(&mut self, job: JobSnapshot) {
        let running = job.status == kuku_client::JobStatus::Running;
        let review = self.job_needing_review() == Some(job.id.as_str());
        let (choices, header) = job_actions(job, review);
        self.picker(PickerKind::JobActions, Vec::new())
            .set_results(choices, header);
        if running {
            self.refresh_jobs();
        }
    }

    pub(crate) fn inspect_background_job(&mut self, id: String) {
        if self.require_service() {
            self.effects
                .push(Job::InspectBackground(self.selection(), id));
        }
    }

    pub(crate) fn confirm_job_cleanup_review(&mut self, id: String) {
        if self.job_needing_review() != Some(id.as_str()) {
            self.problem("This Job is no longer waiting for cleanup review");
            return;
        }
        self.picker(
            PickerKind::JobActions,
            vec![
                Choice::new(
                    "Keep paused",
                    "Leave queued messages saved",
                    ChoiceKind::Close,
                ),
                Choice::new(
                    "Continue after review",
                    &id,
                    ChoiceKind::AcceptJobCleanup(id.clone()),
                ),
            ],
        )
        .header = format!(
            "{id} cleanup is unconfirmed. Continue only after checking its processes and effects."
        );
    }

    pub(crate) fn accept_job_cleanup_review(&mut self, id: String) {
        if self.job_needing_review() == Some(id.as_str()) {
            self.issue(self.active.clone(), Action::ReviewJobCleanup { job_id: id });
        } else {
            self.problem("This Job is no longer waiting for cleanup review");
        }
    }

    pub(super) fn refresh_jobs(&mut self) {
        let target = self.selection().target;
        let review_id = self.job_needing_review().map(str::to_owned);
        let Some(super::Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        let search =
            match picker.kind {
                PickerKind::Jobs => Search::Jobs(target),
                PickerKind::JobActions => {
                    let Some(id) = picker.visible_choices().into_iter().find_map(|choice| {
                        match &choice.kind {
                            ChoiceKind::CancelBackground(id) => Some(id.clone()),
                            _ => None,
                        }
                    }) else {
                        return;
                    };
                    let review = review_id.as_ref() == Some(&id);
                    Search::JobDetail { target, id, review }
                }
                _ => return,
            };
        self.effects.push(Job::Find(picker.begin_search(), search));
    }

    pub(crate) fn cancel_background_job(&mut self, id: String) {
        if !self.require_service() {
            return;
        }
        if !self.pane().exists {
            self.problem("No background jobs for this Agent");
            return;
        }
        self.message(format!("Cancelling {id}…"));
        self.effects
            .push(Job::CancelBackground(self.selection(), id));
    }
}
