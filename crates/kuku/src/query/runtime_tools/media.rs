use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::sync::{Notify, mpsc};

use crate::Session;
use crate::query::types::{
    ExecSlot, QueuedToolCall, SlotEvent, ToolKind, TurnState, WorkspaceAccess,
};
use crate::tool::{ToolResultEnvelope, builtin::read_image};

pub(super) fn spawn(
    session: Session,
    pending: &TurnState,
    queued: &QueuedToolCall,
    event_tx: mpsc::Sender<(String, SlotEvent)>,
) -> ExecSlot {
    let cancel = Arc::new(Notify::new());
    let stop = cancel.clone();
    let id = queued.tool_call.id.clone();
    let args = queued.tool_call.args.clone();
    let agent = pending.conversation.as_str().to_owned();
    let turn = pending.turn;
    let workspace = pending.workspace.clone();
    tokio::spawn(async move {
        let path = args["path"].as_str().unwrap_or_default().to_owned();
        let host = session.workspace_execution_host();
        let result = async {
            let capacity = tokio::select! {
                biased;
                _ = stop.notified() => return Err(cancelled()),
                permits = host.acquire_image() => permits.map_err(|err| {
                    ToolResultEnvelope::error("workspace capacity unavailable", err.to_string())
                })?,
            };
            let stopped = Arc::new(AtomicBool::new(false));
            let check = stopped.clone();
            let mut read = tokio::task::spawn_blocking(move || {
                let _capacity = capacity;
                read_image(&args, &workspace, &|| check.load(Ordering::Acquire))
            });
            let view = tokio::select! {
                biased;
                _ = stop.notified() => {
                    stopped.store(true, Ordering::Release);
                    let _ = read.await;
                    return Err(cancelled());
                }
                result = &mut read => result.map_err(|err| {
                    ToolResultEnvelope::error("image reader failed", err.to_string())
                })??,
            };
            let image = session
                .retain_model_image(&agent, turn, &view)
                .await
                .map_err(|err| {
                    ToolResultEnvelope::error("image could not be retained", err.to_string())
                })?;
            Ok(view.result(&path, image))
        }
        .await
        .unwrap_or_else(|result| result);
        let _ = event_tx.send((id, SlotEvent::Done(result))).await;
    });
    ExecSlot {
        tool_call_id: queued.tool_call.id.clone(),
        conversation: pending.conversation.clone(),
        kind: ToolKind::Simple,
        workspace_access: WorkspaceAccess::Read,
        label: queued.display_summary.clone(),
        cancel,
        stop_source: None,
        job: None,
    }
}

fn cancelled() -> ToolResultEnvelope {
    ToolResultEnvelope::cancelled("image inspection cancelled")
}
