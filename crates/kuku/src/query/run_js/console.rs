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

    pub(super) async fn finish(&self, outcome: &mut ToolResultEnvelope, can_read: bool) {
        let failed = self.failed.load(Ordering::Acquire);
        if failed {
            outcome.status = "error".into();
            outcome.faults.output_persistence_failed = true;
            outcome.summary = "Script console capture failed".into();
        }
        let Some((writer, reservation)) = self.capture.lock().await.take() else {
            return;
        };
        // A first write can time out between frames or fail to publish. The
        // reservation will reclaim that file, even if some bytes made it to disk.
        if self.id.get().map(String::as_str) != Some(reservation.id()) {
            writer.close().await;
            return;
        }
        match writer
            .finish(failed || outcome.faults.cleanup_incomplete)
            .await
        {
            Ok(metadata) => {
                if outcome.status != "ok" && metadata.stored_bytes > 0 {
                    let id = reservation.id();
                    let reference = if can_read {
                        format!("read_output({{id:\"{id}\"}})")
                    } else {
                        id.to_string()
                    };
                    outcome
                        .model_content
                        .push_str(&format!("\nConsole output: {reference}"));
                }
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

#[cfg(test)]
#[tokio::test]
async fn failed_console_capture_only_reports_published_frames() {
    let root = tempfile::tempdir().unwrap();
    let session = crate::Session::open(crate::SessionOptions::new(
        root.path(),
        root.path().join("data"),
        crate::config::test_config(),
    ))
    .await
    .unwrap();
    session
        .create_agent("create", "main", Default::default())
        .unwrap();
    let dir = session.events_path().parent().unwrap().join("outputs");
    for published in [false, true] {
        let console = ScriptConsole::new(Default::default(), Default::default(), 65_536);
        let mut reservation = session
            .reserve_bounded_output("main", 1, "script", console.capacity)
            .unwrap();
        let id = reservation.id().to_owned();
        let mut writer = OutputWriter::create(
            &dir,
            &id,
            OutputLimits {
                max_output_bytes: reservation.max_bytes(),
                max_preview_bytes: 0,
            },
        )
        .await
        .unwrap();
        // Stop after one frame, either during the first log or a later append.
        writer
            .write(OutputStream::Stdout, b"partial")
            .await
            .unwrap();
        if published {
            session
                .publish_script_output("main", 1, "script", &console.id, &id)
                .unwrap();
            reservation.keep();
        }
        *console.capture.lock().await = Some((writer, reservation));
        console.failed.store(true, Ordering::Release);
        let mut outcome = ToolResultEnvelope::error("run_js failed", "write timed out");
        console.finish(&mut outcome, true).await;

        assert!(outcome.faults.output_persistence_failed);
        let output = session.read_output(&id, &Default::default());
        let facts = outcome.structured.unwrap();
        if published {
            assert_eq!(output.unwrap().segments[0].text, "partial");
            assert_eq!(facts["console_output_ref"]["id"], id);
            assert_eq!(facts["console_output_ref"]["bytes"], 7);
            assert!(
                outcome
                    .model_content
                    .contains(&format!("read_output({{id:\"{id}\"}})"))
            );
        } else {
            assert!(output.is_err());
            assert!(facts.get("console_output_ref").is_none());
            assert_eq!(outcome.model_content, "write timed out");
        }
    }
    session.close().await.unwrap();
}
