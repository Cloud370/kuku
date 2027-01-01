use crate::query::types::{TurnWorker, WorkerPhase, WorkspaceAccess};

fn ready_after(barrier: &mut WorkspaceAccess, access: WorkspaceAccess) -> bool {
    if barrier.conflicts_with(access) {
        *barrier = (*barrier).max(access);
        return false;
    }
    true
}

impl TurnWorker {
    fn active_workspace_access(&self) -> WorkspaceAccess {
        if self.job_wait_required() {
            return WorkspaceAccess::Exclusive;
        }
        self.batch
            .slots
            .values()
            .map(|slot| slot.workspace_access)
            .max()
            .unwrap_or(WorkspaceAccess::Independent)
    }

    pub(super) fn prepare_queued_call(&mut self) -> bool {
        let mut barrier = self.active_workspace_access();
        let WorkerPhase::Ready = self.phase else {
            return false;
        };
        let pending = &mut self.work;
        if self.batch.slots.len() >= pending.session.inner.options.limits.max_tools_per_agent
            || !self.batch.slots.is_empty()
                && self.batch.queue.iter().any(|call| call.approval.is_some())
        {
            return false;
        }
        let index = self.batch.queue.iter().position(|queued| {
            let access =
                crate::query::runtime_tools::workspace_access(pending, &queued.tool_call.name);
            ready_after(&mut barrier, access)
        });
        let Some(index) = index else { return false };
        if index > 0 {
            let queued = self
                .batch
                .queue
                .remove(index)
                .expect("selected queue index");
            self.batch.queue.push_front(queued);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::run::tests::Fixture;
    use crate::query::types::{PermissionRequest, QueuedToolCall, ToolCall};

    #[tokio::test]
    async fn active_ordered_slot_does_not_bypass_to_later_resumed_permission() {
        let mut fixture = Fixture::new().await;
        let turn = fixture.run.work.turn;
        let queue = &mut fixture.run.batch.queue;
        queue.push_back(QueuedToolCall {
            history_before: None,
            wrapped: false,
            origin: Default::default(),
            tool_call: ToolCall {
                id: "tool_ordered_read".to_string(),
                name: "read_file".to_string(),
                args: serde_json::json!({"path": "visible.txt"}),
                index: 0,
            },
            display_summary: "read visible.txt".to_string(),
            reviewed_definition: None,
            preparation: None,
            approval: None,
        });
        queue.push_back(QueuedToolCall {
            history_before: None,
            wrapped: false,
            origin: Default::default(),
            tool_call: ToolCall {
                id: "tool_resumed_find".to_string(),
                name: "find_files".to_string(),
                args: serde_json::json!({}),
                index: 1,
            },
            display_summary: "find files".to_string(),
            reviewed_definition: None,
            preparation: None,
            approval: None,
        });
        queue[1].approval = Some(Box::new(PermissionRequest {
            binding: None,
            id: "request_resumed_find".to_string(),
            conversation: crate::conversation::address::ConversationAddress::MAIN,
            turn,
            tool_call_id: "tool_resumed_find".to_string(),
            tool: "find_files".to_string(),
            risk: "read".to_string(),
            summary: "find files".to_string(),
            candidate: "find_files".to_string(),
            source: "resume".to_string(),
            workspace: None,
            arguments: None,
        }));

        fixture.add_slot("tool_active_command", WorkspaceAccess::Exclusive);
        assert!(!fixture.run.prepare_queued_call());
        assert!(matches!(fixture.run.phase, WorkerPhase::Ready));
        let queue = &fixture.run.batch.queue;
        assert!(
            queue.len() == 2
                && queue.front().unwrap().tool_call.id == "tool_ordered_read"
                && queue[1].approval.as_ref().unwrap().tool_call_id == "tool_resumed_find"
        );
    }
}
