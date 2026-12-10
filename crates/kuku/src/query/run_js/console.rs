use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use tokio::runtime::Handle;
use tokio::sync::Mutex;
use tokio::time::timeout;

use crate::session::runtime::OutputReservation;
use crate::tool::ToolResultEnvelope;
use crate::tool::builtin::run_command::output::{
    MAX_FRAME_BYTES, OutputActivity, OutputLimits, OutputWriter,
};
use crate::tool::run_js::WorkspaceActions;
use crate::{Error, OutputStream, Result};

pub(super) struct ScriptConsole {
    runtime: Handle,
    capacity: u64,
    id: Arc<OnceLock<String>>,
    activity: Arc<OutputActivity>,
    truncated: AtomicBool,
    failed: AtomicBool,
    capture: Mutex<Option<(OutputWriter, OutputReservation)>>,
}

impl ScriptConsole {
    pub(super) fn new(
        id: Arc<OnceLock<String>>,
        activity: Arc<OutputActivity>,
        limit: usize,
    ) -> Self {
        // The VM bounds logged UTF-16 units to one sixth of its JSON
        // budget. Include frame headers even for many one-character logs.
        let capacity =
            crate::tool::builtin::run_command::output::framed_bytes(0) + 2 * limit as u64;
        Self {
            runtime: Handle::current(),
            capacity,
            id,
            activity,
            truncated: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            capture: Mutex::new(None),
        }
    }

    // console.log is synchronous in JS. Only its dedicated VM thread waits for
    // the bounded write, so the Session and model remain free to handle input.
    pub(super) fn append(
        &self,
        actions: &WorkspaceActions,
        text: String,
        truncated: bool,
    ) -> Result<()> {
        let limit = Duration::from_millis(actions.io_limits.output_timeout_ms.get());
        if self.failed.load(Ordering::Acquire) {
            return Err(Error::InvalidArgument(
                "script console capture failed earlier".into(),
            ));
        }
        self.truncated.store(truncated, Ordering::Release);
        let result = self.runtime.block_on(async {
            timeout(limit, self.write(actions, &text))
                .await
                .map_err(|_| {
                    Error::InvalidArgument("script console output write timed out".into())
                })?
        });
        if result.is_err() {
            self.failed.store(true, Ordering::Release);
        }
        result
    }

    async fn write(&self, actions: &WorkspaceActions, text: &str) -> Result<()> {
        let mut capture = self.capture.lock().await;
        if capture.is_none() {
            let reservation = actions.session.reserve_bounded_output(
                &actions.agent,
                actions.original_turn,
                &actions.tool_call_id,
                self.capacity,
            )?;
            let dir = actions
                .session
                .events_path()
                .parent()
                .expect("Session parent")
                .join("outputs");
            let mut writer = OutputWriter::create(
                &dir,
                reservation.id(),
                OutputLimits {
                    max_output_bytes: reservation.max_bytes(),
                    max_preview_bytes: 0,
                },
            )
            .await?;
            writer.activity = Some(self.activity.clone());
            *capture = Some((writer, reservation));
        }
        let (writer, reservation) = capture.as_mut().expect("console capture exists");
        for frame in text.as_bytes().chunks(MAX_FRAME_BYTES) {
            writer.write(OutputStream::Stdout, frame).await?;
        }
        if self.id.get().is_none() {
            actions.session.publish_script_output(
                &actions.agent,
                actions.original_turn,
                &actions.tool_call_id,
                &self.id,
                reservation.id(),
            )?;
            reservation.keep();
        }
        Ok(())
    }

    pub(super) async fn finish(&self, outcome: &mut ToolResultEnvelope) {
        let failed = self.failed.load(Ordering::Acquire);
        if failed {
            outcome.status = "error".into();
            outcome.faults.output_persistence_failed = true;
            outcome.summary = "Script console capture failed".into();
        }
        let Some((writer, reservation)) = self.capture.lock().await.take() else {
            return;
        };
        match writer
            .finish(failed || outcome.faults.cleanup_incomplete)
            .await
        {
            Ok(metadata) => {
                if let Some(facts) = &mut outcome.structured {
                    facts["console_output_ref"] = serde_json::json!({"id":reservation.id(), "offset":0, "bytes":metadata.stored_bytes});
                    facts["console_capture_truncated"] =
                        (metadata.quota_truncated || self.truncated.load(Ordering::Acquire)).into();
                }
            }
            Err(error) => {
                outcome.faults.output_persistence_failed = true;
                outcome.status = "error".into();
                outcome
                    .model_content
                    .push_str(&format!("\nScript console could not be finalized: {error}"));
            }
        }
    }
}
