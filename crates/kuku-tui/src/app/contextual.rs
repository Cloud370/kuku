use kuku_client::{Action, AgentStatus};

use crate::contextual::{ContextControl, PendingCommandIdentity, PendingCommandKind};

use super::{App, PendingStage, ServiceStatus};

impl App {
    /// A draft waiting for an explicit Tab owns the next forward Tab.
    pub(crate) fn guarded_draft(&self) -> bool {
        self.wait_for_enter_release && self.composer_focused() && self.has_composer_draft()
    }

    pub(crate) fn has_composer_draft(&self) -> bool {
        let pane = self.pane();
        !pane.draft.text().is_empty()
            || !pane.value_attachments.is_empty()
            || pane.draft.is_recalling()
            || pane.original_message().is_some()
    }

    pub(crate) fn cache_warning(&self) -> Option<&kuku::session::runtime::CacheWarning> {
        let pane = self.pane();
        let warning = pane.snapshot.as_ref()?.agent.cache_warning.as_ref()?;
        (pane.dismissed_cache_warning != Some(warning.since_turn)).then_some(warning)
    }

    pub(crate) fn contextual_controls(&self) -> Vec<ContextControl> {
        let mut controls = Vec::new();
        if let Some(request_id) = self.pane().pending_request_id()
            && !self.request_reply_pending(&self.active, request_id)
        {
            controls.push(ContextControl::Request {
                target: self.selection().target,
                request_id: request_id.to_owned(),
            });
        }
        // Tab reaches the question first unless an approval needs that slot.
        // In that case put the question last so Shift+Tab reaches it directly.
        let mut question = self
            .question_list()
            .first()
            .map(|request| ContextControl::Request {
                target: self.question_target(request),
                request_id: request.id.clone(),
            });
        if self.pane().permission().is_none() && self.approvals().is_empty() {
            controls.extend(question.take());
        }
        if let Some(request) = self.credential_failure() {
            controls.push(ContextControl::RepairCredentials { request });
        }
        if let Some(job_id) = self.job_needing_review() {
            controls.push(ContextControl::ReviewJobCleanup {
                target: self.selection().target,
                job_id: job_id.into(),
            });
        }
        let recovery = self.pending_recovery_control();
        let interrupt_recovery = recovery.as_ref().is_some_and(|control| {
            control.is_interrupt_recovery() && control.recovers_target(&self.selection().target)
        });
        let run = self.run_control();
        if interrupt_recovery && !matches!(run, Some(ContextControl::ReviewBlocked { .. })) {
            controls.extend(recovery);
            controls.extend(run);
        } else {
            controls.extend(run);
            controls.extend(recovery);
        }
        if !self.connecting
            && !self.restarting
            && matches!(
                self.service_status(),
                ServiceStatus::Offline
                    | ServiceStatus::UpdatesUnavailable
                    | ServiceStatus::Reconnecting
            )
        {
            controls.push(ContextControl::Reconnect {
                endpoint: self.endpoint.clone(),
            });
        }
        if let Some(warning) = self.cache_warning() {
            controls.push(ContextControl::CacheWarning {
                since_turn: warning.since_turn,
            });
        }
        controls.extend(question);
        controls
    }

    pub(crate) fn job_needing_review(&self) -> Option<&str> {
        self.pane().snapshot.as_ref()?.agent.job_needing_review()
    }

    pub(crate) fn run_control(&self) -> Option<ContextControl> {
        let pane = self.pane();
        let target = self.selection().target;
        if let Some(execution_id) = pane.running_execution() {
            return Some(ContextControl::Interrupt {
                target,
                execution_id,
            });
        }
        if pane.busy_or_waiting() {
            return None;
        }
        let snapshot = pane.snapshot.as_ref()?;
        if snapshot.cleaning_up || self.job_needing_review().is_some() {
            return None;
        }
        if snapshot.agent.resume_blocked {
            return Some(ContextControl::ReviewBlocked {
                target,
                turn: snapshot.agent.turn,
            });
        }
        None
    }

    pub(crate) fn can_continue(&self) -> bool {
        let pane = self.pane();
        let Some(snapshot) = pane.snapshot.as_ref() else {
            return false;
        };
        if !self.available()
            || pane.busy_or_waiting()
            || snapshot.cleaning_up
            || snapshot.agent.resume_blocked
            || snapshot.agent.job_needing_review().is_some()
            || self.continuation_pending()
        {
            return false;
        }
        match snapshot.agent.status {
            AgentStatus::Interrupted => true,
            AgentStatus::Idle | AgentStatus::Stopped => {
                snapshot.agent.pending_inputs > 0 && !snapshot.pending.is_empty()
            }
            AgentStatus::Running | AgentStatus::Waiting => false,
        }
    }

    pub(crate) fn continue_paused(&mut self) -> bool {
        if !self.can_continue() {
            return false;
        }
        self.focus_composer();
        self.issue(self.active.clone(), kuku_client::Action::Advance);
        true
    }

    fn continuation_pending(&self) -> bool {
        let target = self.selection().target;
        self.pending.values().any(|item| {
            item.command.target == target
                && !matches!(item.stage, crate::app::PendingStage::Rejected(_))
                && matches!(
                    item.command.action,
                    kuku_client::Action::Advance
                        | kuku_client::Action::Send { .. }
                        | kuku_client::Action::Interrupt { .. }
                        | kuku_client::Action::Cancel { .. }
                        | kuku_client::Action::RewindMessage { .. }
                        | kuku_client::Action::HistoryJump { .. }
                )
        })
    }

    fn pending_recovery_control(&self) -> Option<ContextControl> {
        let mut commands = self
            .pending
            .values()
            .filter(|item| item.stage.needs_recovery())
            .map(|item| PendingCommandIdentity {
                target: item.command.target.clone(),
                command_id: item.command.command_id.clone(),
                kind: match item.command.action {
                    Action::Send { .. } => PendingCommandKind::Send,
                    Action::Interrupt { .. } | Action::Cancel { .. }
                        if matches!(
                            item.stage,
                            PendingStage::Unknown(_) | PendingStage::Checking
                        ) =>
                    {
                        PendingCommandKind::Interrupt
                    }
                    _ => PendingCommandKind::Action,
                },
            })
            .collect::<Vec<_>>();
        commands.sort_by(|left, right| {
            (
                &left.target.workspace,
                &left.target.session_id,
                &left.target.agent,
                &left.command_id,
            )
                .cmp(&(
                    &right.target.workspace,
                    &right.target.session_id,
                    &right.target.agent,
                    &right.command_id,
                ))
        });
        (!commands.is_empty()).then_some(ContextControl::PendingRecovery { commands })
    }
}
