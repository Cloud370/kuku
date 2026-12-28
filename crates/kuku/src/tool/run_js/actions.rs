use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use super::{ScriptExecution, ScriptOperation};
use crate::session::runtime::OutputReservation;
use crate::tool::ToolResultEnvelope;
use crate::tool::builtin;
use crate::tool::builtin::common::{FileScope, ReadBy};
use crate::tool::builtin::run_command::output::{MAX_FRAME_BYTES, OutputLimits, OutputWriter};
use crate::{Error, OutputReference, OutputStream, Result, Session};

pub(crate) struct WorkspaceActions {
    pub(crate) session: Session,
    pub(crate) agent: String,
    pub(crate) original_turn: u64,
    pub(crate) tool_call_id: String,
    pub(crate) workspace: PathBuf,
    pub(crate) io_limits: crate::WorkspaceIoLimits,
}

impl WorkspaceActions {
    pub(super) fn reserve_output(&self) -> Result<OutputReservation> {
        self.session
            .reserve_output(&self.agent, self.original_turn, &self.tool_call_id)
    }

    pub(crate) async fn retain_script_return(&self, json: String) -> Result<OutputReference> {
        let mut reservation = self.reserve_output()?;
        let id = reservation.id().to_owned();
        if json.len() as u64 > reservation.max_bytes() {
            return Err(Error::InvalidArgument(
                "the complete JSON exceeds available retained output capacity".into(),
            ));
        }
        let dir = self
            .session
            .events_path()
            .parent()
            .expect("session parent")
            .join("outputs");
        let mut writer = OutputWriter::create(
            &dir,
            &id,
            OutputLimits {
                max_output_bytes: reservation.max_bytes(),
                max_preview_bytes: 0,
            },
        )
        .await?;
        for frame in json.as_bytes().chunks(MAX_FRAME_BYTES) {
            writer.write(OutputStream::Stdout, frame).await?;
        }
        let metadata = writer.finish(false).await?;
        if !metadata.complete || metadata.stored_bytes != json.len() as u64 {
            return Err(Error::InvalidArgument(
                "the complete JSON could not be retained".into(),
            ));
        }
        reservation.keep();
        Ok(OutputReference {
            id,
            offset: 0,
            bytes: metadata.stored_bytes,
        })
    }

    pub(crate) async fn derived_output(
        &self,
        op: &ScriptOperation,
        args: &Value,
        execution: &ScriptExecution,
    ) -> Result<ToolResultEnvelope> {
        let value = execution.outputs.apply(op.clone(), self, args).await?;
        Ok(ToolResultEnvelope::ok(
            op.tool_name(),
            serde_json::to_string(&value)?,
            value,
        ))
    }

    pub(crate) fn file_operation(
        &self,
        op: ScriptOperation,
        local_id: String,
        args: Value,
        execution: Arc<ScriptExecution>,
    ) -> impl FnOnce(&(dyn Fn() -> bool + Sync)) -> ToolResultEnvelope + Send + use<> {
        use ScriptOperation as Op;
        let workspace = self.workspace.clone();
        let limits = self.io_limits;
        move |stopped| {
            let cancelled = || stopped() || execution.is_cancelled();
            if cancelled() {
                return ToolResultEnvelope::cancelled("script stopped before file operation");
            }
            let scope = FileScope::Prepared(&workspace);
            match op {
                Op::FindFiles => {
                    builtin::find_files(&args, scope, ReadBy::Executor, limits, &cancelled)
                }
                Op::SearchText => {
                    builtin::search_text_for_executor(&args, scope, limits, &cancelled)
                }
                Op::StatFile => builtin::stat_file(&args, scope, limits.scan_bytes, &cancelled),
                Op::ReadFile if super::file_stream::requested(&args) => super::file_stream::read(
                    &args,
                    &workspace,
                    &execution.limits,
                    limits.scan_bytes,
                    &cancelled,
                ),
                Op::ReadFile => {
                    let (result, read) = builtin::read_file_for_executor(
                        &args,
                        scope,
                        execution.limits.file_bytes,
                        limits.scan_bytes,
                        &cancelled,
                    );
                    if let Some(read) = read {
                        execution.stage_observation(&local_id, read);
                    }
                    result
                }
                Op::EditFile => builtin::edit_file_for_executor(
                    &args,
                    scope,
                    &execution.observations(),
                    limits.text_bytes,
                    &cancelled,
                ),
                Op::WriteFile => builtin::write_file_for_executor(
                    &args,
                    scope,
                    &execution.observations(),
                    limits,
                    &cancelled,
                ),
                Op::RemoveFile => builtin::remove_file_for_executor(
                    &args,
                    scope,
                    &execution.observations(),
                    limits.scan_bytes,
                    &cancelled,
                ),
                _ => unreachable!("only file operations reach the blocking executor"),
            }
        }
    }
}
