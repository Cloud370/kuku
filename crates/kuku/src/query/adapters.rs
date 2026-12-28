use std::io::{self, Write};
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinSet;
use tokio_stream::StreamExt;

use crate::adapter::{RegisteredTool, ToolCancellation, ToolOutput, ToolStatus};
use crate::permission::ToolAuthorization;
use crate::provider::chunk::ReceivedChunk;
use crate::provider::types::{
    PreparedProviderRequest, ProviderFailure, ProviderFailureKind, ResolvedProvider,
};
use crate::tool::builtin::run_command::ModelOutputAccess;
use crate::tool::builtin::run_command::output::{
    MAX_FRAME_BYTES, OutputLimits, OutputRead, OutputStream, OutputWriter, read_output,
};
use crate::tool::{ToolFaults, ToolResultEnvelope};
use crate::{ModelRequest, Result};

use super::slots::RetainedOutputSpec;
use super::types::{ExecSlot, SlotEvent, ToolKind, TurnState, WorkspaceAccess};

const CANCELLED_BEFORE_EXECUTION: &str = "host tool cancelled before execution";
const STRUCTURED_HEADER: &[u8] = b"\n\nStructured result:\n";

pub(super) fn binding_matches(registered: &RegisteredTool) -> bool {
    registered.adapter.definition() == registered.spec
}

pub(super) fn reserve_output(
    session: &crate::Session,
    agent: &str,
    turn: u64,
    id: &str,
    access: ModelOutputAccess,
) -> Result<RetainedOutputSpec> {
    let retention = session.reserve_output(agent, turn, id)?;
    let limits = &session.inner.options.limits;
    Ok(RetainedOutputSpec {
        dir: session
            .events_path()
            .parent()
            .expect("session events has a parent")
            .join("outputs"),
        id: retention.id().into(),
        limits: OutputLimits {
            max_output_bytes: retention.max_bytes(),
            max_preview_bytes: limits.max_preview_bytes,
        },
        access,
        max_command_seconds: limits.max_command_seconds,
        max_command_memory_bytes: limits.max_command_memory_bytes,
        retention,
    })
}

pub(super) fn workspace_access(access: crate::ToolAccess) -> WorkspaceAccess {
    match access {
        crate::ToolAccess::Read => WorkspaceAccess::Independent,
        crate::ToolAccess::Write | crate::ToolAccess::Execute => WorkspaceAccess::Exclusive,
    }
}

pub(super) async fn model_stream(
    pending: &mut TurnState,
    request_id: &str,
    resolved: &ResolvedProvider,
    prepared: &PreparedProviderRequest,
    trace: Option<crate::provider::trace::ProviderTraceMetadata>,
) -> std::result::Result<crate::provider::ProviderChunkStream, ProviderFailure> {
    let Some(adapter) = &pending.session.inner.options.model_adapter else {
        return crate::provider::stream_prepared_provider(resolved, prepared, trace).await;
    };
    let request = ModelRequest {
        session_id: pending.session_id.clone(),
        agent: pending.conversation.as_str().into(),
        turn: pending.turn,
        request_id: request_id.into(),
        connection: prepared.connection_name.clone(),
        protocol: crate::adapter::protocol(prepared.kind),
        model: prepared.model.clone(),
        endpoint: prepared.url.clone(),
        body: prepared.body.as_json().clone(),
        settings: prepared.settings.clone(),
        correlation_id: prepared.correlation_id.clone(),
    };
    let stream = adapter.stream(request).await.map_err(model_failure)?;
    Ok(Box::pin(stream.map(|result| {
        result
            .map(|chunk| ReceivedChunk {
                chunk,
                received_at: Instant::now(),
            })
            .map_err(model_failure)
    })))
}

fn model_failure(error: crate::Error) -> ProviderFailure {
    let kind = match &error {
        crate::Error::Provider { kind, .. } => *kind,
        _ => ProviderFailureKind::Internal,
    };
    ProviderFailure {
        kind,
        message: error.to_string(),
        status: None,
        provider_request_id: None,
        retry_after: None,
        retryable: kind.is_retryable(),
    }
}

pub(super) fn spawn_tool(
    registered: RegisteredTool,
    action: ToolAuthorization,
    output: RetainedOutputSpec,
    limits: crate::RuntimeLimits,
    host: crate::WorkspaceExecutionHost,
    event_tx: mpsc::Sender<(String, SlotEvent)>,
) -> ExecSlot {
    let cancel = Arc::new(Notify::new());
    let slot_cancel = cancel.clone();
    let tool_call_id = action.tool_call_id.clone();
    let slot_tool_call_id = tool_call_id.clone();
    let conversation = crate::conversation::address::ConversationAddress::parse(&action.agent)
        .expect("session agent address was validated");
    let label = format!("{} (host tool)", registered.spec.name);
    let workspace_access = workspace_access(registered.spec.access);
    tokio::spawn(async move {
        let permit = tokio::select! {
            biased;
            _ = slot_cancel.notified() => None,
            permit = host.operations().acquire_owned() => permit.ok(),
        };
        let result = if let Some(_permit) = permit {
            match PreparedAdapter::new(&registered, output, limits).await {
                Ok(prepared) => {
                    prepared
                        .execute(action, slot_cancel.notified(), View::Model)
                        .await
                }
                Err(error) => ToolResultEnvelope::error("host tool failed", error.to_string()),
            }
        } else {
            ToolResultEnvelope::cancelled(CANCELLED_BEFORE_EXECUTION)
        };
        let _ = event_tx.send((tool_call_id, SlotEvent::Done(result))).await;
    });
    ExecSlot {
        tool_call_id: slot_tool_call_id,
        conversation,
        kind: ToolKind::Simple,
        workspace_access,
        label,
        cancel,
        stop_source: None,
        job: None,
    }
}

#[derive(Clone, Copy)]
pub(super) enum View {
    Model,
    Script { inline_bytes: usize },
}

/// Open the capture before the script's final, synchronous dispatch check.
pub(super) struct PreparedAdapter<'a> {
    registered: &'a RegisteredTool,
    writer: OutputWriter,
    output: RetainedOutputSpec,
    limits: crate::RuntimeLimits,
}

impl<'a> PreparedAdapter<'a> {
    pub(super) async fn new(
        registered: &'a RegisteredTool,
        mut output: RetainedOutputSpec,
        mut limits: crate::RuntimeLimits,
    ) -> Result<Self> {
        output.limits.max_preview_bytes = output
            .limits
            .max_preview_bytes
            .min(registered.spec.max_result_bytes);
        limits.max_preview_bytes = output.limits.max_preview_bytes;
        limits.max_output_bytes = output.limits.max_output_bytes;
        let writer = OutputWriter::create(&output.dir, &output.id, output.limits).await?;
        Ok(Self {
            registered,
            writer,
            output,
            limits,
        })
    }

    pub(super) async fn execute(
        self,
        action: ToolAuthorization,
        stopped: impl Future<Output = ()>,
        view: View,
    ) -> ToolResultEnvelope {
        let Self {
            registered,
            writer,
            output,
            limits,
        } = self;
        if action.binding != registered.spec.binding
            || action.tool.name != registered.spec.name
            || !binding_matches(registered)
        {
            writer.close().await;
            return ToolResultEnvelope::blocked(
                "host tool binding changed",
                "The registered tool or its account changed before execution.",
            );
        }
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let adapter = registered.adapter.clone();
        // If the enclosing script exhausts its cleanup allowance, dropping the
        // set aborts the adapter task instead of detaching it from its permit.
        let execute = async move {
            let mut task = JoinSet::new();
            task.spawn(async move {
                let cancellation = ToolCancellation(cancel_rx);
                if cancellation.is_cancelled() {
                    return None;
                }
                Some(
                    adapter
                        .execute_with_limits(action, cancellation, limits)
                        .await,
                )
            });
            task.join_next().await.expect("one host tool task")
        };
        tokio::pin!(execute);
        // Once started, the adapter owns its outcome. A stop request by itself
        // doesn't say whether an external effect happened.
        let result = tokio::select! {
            biased;
            _ = stopped => {
                let _ = cancel_tx.send(true);
                execute.await
            }
            result = &mut execute => result,
        };
        let result = match result {
            Ok(None) => {
                writer.close().await;
                return ToolResultEnvelope::cancelled(CANCELLED_BEFORE_EXECUTION);
            }
            Ok(Some(result)) => result.unwrap_or_else(|error| ToolOutput {
                status: ToolStatus::Error,
                summary: "host tool failed".into(),
                content: error.to_string(),
                data: None,
                cleanup_incomplete: false,
                outcome_unknown: false,
            }),
            Err(error) => ToolOutput {
                status: ToolStatus::Error,
                summary: "host tool task failed".into(),
                content: error.to_string(),
                data: None,
                cleanup_incomplete: true,
                outcome_unknown: true,
            },
        };
        let cleanup_incomplete = result.cleanup_incomplete;
        let unconfirmed = result.outcome_unknown;
        let mut result = capture_tool_result(registered, result, writer, output, view)
            .await
            .unwrap_or_else(|error| {
                ToolResultEnvelope::output_failure(
                    "host tool output failed",
                    error.to_string(),
                    "host_tool_result",
                    cleanup_incomplete,
                )
            });
        if unconfirmed && let Some(facts) = &mut result.structured {
            facts["outcome_unknown"] = true.into();
        }
        result
    }
}

async fn capture_tool_result(
    registered: &RegisteredTool,
    mut result: ToolOutput,
    mut writer: OutputWriter,
    mut output: RetainedOutputSpec,
    view: View,
) -> Result<ToolResultEnvelope> {
    let has_data = result.data.is_some();
    let has_text = !result.content.is_empty();
    let inline_bytes = match view {
        View::Model => output.limits.max_preview_bytes / 2,
        View::Script { inline_bytes } => inline_bytes,
    };
    write_bytes(&mut writer, result.content.as_bytes()).await?;
    let data = match result.data.take() {
        Some(data) => capture_json(data, &mut writer, inline_bytes, has_text).await?,
        None => None,
    };
    let metadata = writer.finish(result.cleanup_incomplete).await?;
    output.retention.keep();
    truncate(&mut result.summary, 1024);
    let complete = !metadata.quota_truncated && !metadata.cleanup_incomplete;
    let mut facts = json!({
        "kind":"host_tool_result", "tool":registered.spec.name, "output_id":output.id,
        "output_ref":{"id":output.id, "offset":0, "bytes":metadata.stored_bytes},
        "capture_complete":complete, "quota_truncated":metadata.quota_truncated,
        "cleanup_incomplete":metadata.cleanup_incomplete,
    });
    if let Some(binding) = &registered.spec.binding {
        facts["binding"] = json!(binding);
    }
    let faults = ToolFaults {
        cleanup_incomplete: metadata.cleanup_incomplete,
        ..Default::default()
    };
    if matches!(view, View::Script { .. }) {
        // The VM sees the adapter's JSON (or plain text), independently of
        // the model preview. For a streamed value identify just its bytes.
        let error = if result.status == ToolStatus::Ok {
            String::new()
        } else {
            result.content[..result.content.floor_char_boundary(2048)].to_owned()
        };
        let offset = if has_data && has_text {
            (result.content.len() as u64 + STRUCTURED_HEADER.len() as u64)
                .min(metadata.stored_bytes)
        } else {
            0
        };
        let data = data.or_else(|| {
            (!has_data
                && result.content.len() <= inline_bytes
                && crate::util::json::write_bounded_json(&result.content, inline_bytes, io::sink())
                    .is_ok())
            .then_some(Value::String(result.content))
        });
        let truncated = !complete || data.is_none();
        facts["data"] = data.unwrap_or_else(|| json!({
            "output_ref":{"id":output.id, "offset":offset, "bytes":metadata.stored_bytes - offset},
            "capture_complete":complete,
        }));
        return Ok(ToolResultEnvelope {
            status: result.status.as_str().into(),
            summary: result.summary,
            model_content: error,
            truncated,
            faults,
            supplied_full_write: false,
            structured: Some(facts),
        });
    }
    let chunk = read_output(
        &output.dir,
        &output.id,
        OutputRead {
            offset: 0,
            limit: output.limits.max_preview_bytes,
            search: None,
        },
    )?;
    let mut content = chunk
        .segments
        .iter()
        .map(|segment| segment.text.as_str())
        .collect::<String>();
    let reference_prefix = format!(
        "\n\nOutput: {} ({} captured bytes; read by merged byte offset). capture_incomplete={}; preview_truncated=",
        output.id,
        metadata.stored_bytes,
        metadata.quota_truncated || metadata.cleanup_incomplete
    );
    // A stop can still race capture. Only non-success results get a text note.
    let limit = if result.status != ToolStatus::Ok {
        output
            .limits
            .max_preview_bytes
            .saturating_sub(ToolResultEnvelope::STOP_NOTE_BYTES)
    } else {
        output.limits.max_preview_bytes
    };
    let preview_truncated = chunk.has_more || content.len() + reference_prefix.len() + 5 > limit;
    let reference = format!("{reference_prefix}{preview_truncated}");
    let truncated = preview_truncated || metadata.quota_truncated || metadata.cleanup_incomplete;
    truncate(&mut content, limit.saturating_sub(reference.len()));
    content.push_str(&reference);
    facts["data"] = data.unwrap_or(Value::Null);
    facts["preview_truncated"] = preview_truncated.into();
    Ok(ToolResultEnvelope {
        status: result.status.as_str().into(),
        summary: result.summary,
        model_content: content,
        truncated,
        faults,
        supplied_full_write: false,
        structured: Some(facts),
    })
}

async fn write_bytes(writer: &mut OutputWriter, bytes: &[u8]) -> io::Result<()> {
    for chunk in bytes.chunks(MAX_FRAME_BYTES) {
        if writer.quota_truncated() {
            break;
        }
        writer.write(OutputStream::Stdout, chunk).await?;
    }
    Ok(())
}

async fn capture_json(
    data: Value,
    writer: &mut OutputWriter,
    inline_bytes: usize,
    has_text: bool,
) -> Result<Option<Value>> {
    let (sender, mut receiver) = mpsc::channel(1);
    let encode = tokio::task::spawn_blocking(move || -> Result<Option<Value>> {
        let mut frames = JsonFrames {
            sender,
            pending: Vec::new(),
            frame_bytes: MAX_FRAME_BYTES.max(inline_bytes + 1),
            streamed: false,
        };
        serde_json::to_writer(&mut frames, &data)?;
        let inline = !frames.streamed && frames.pending.len() <= inline_bytes;
        // With no text body the JSON is the output itself, including when
        // small enough to deliver the original value alongside the reference.
        if !has_text || !inline {
            frames.flush()?;
        }
        Ok(inline.then_some(data))
    });
    let mut needs_header = has_text;
    while let Some(frame) = receiver.recv().await {
        if needs_header {
            write_bytes(writer, STRUCTURED_HEADER).await?;
            needs_header = false;
        }
        write_bytes(writer, &frame).await?;
        if writer.quota_truncated() {
            break;
        }
    }
    drop(receiver);
    let encoded = encode.await.map_err(io::Error::other)?;
    match encoded {
        Err(crate::Error::Json(error))
            if writer.quota_truncated()
                && error.io_error_kind() == Some(io::ErrorKind::BrokenPipe) =>
        {
            Ok(None)
        }
        Err(crate::Error::Io(error))
            if writer.quota_truncated() && error.kind() == io::ErrorKind::BrokenPipe =>
        {
            Ok(None)
        }
        result => result,
    }
}

struct JsonFrames {
    sender: mpsc::Sender<Vec<u8>>,
    pending: Vec<u8>,
    frame_bytes: usize,
    streamed: bool,
}

impl Write for JsonFrames {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let count = bytes.len();
        while !bytes.is_empty() {
            let take = bytes.len().min(self.frame_bytes - self.pending.len());
            self.pending.extend_from_slice(&bytes[..take]);
            if self.pending.len() == self.frame_bytes {
                self.flush()?;
            }
            bytes = &bytes[take..];
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.pending.is_empty() {
            self.sender
                .blocking_send(std::mem::take(&mut self.pending))
                .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
            self.frame_bytes = MAX_FRAME_BYTES;
            self.streamed = true;
        }
        Ok(())
    }
}

fn truncate(text: &mut String, limit: usize) {
    if text.len() > limit {
        let mut boundary = limit;
        while !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        text.truncate(boundary);
    }
}
