use std::io::{self, Write};
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use tokio::sync::{Notify, mpsc, watch};
use tokio_stream::StreamExt;

use crate::adapter::{RegisteredTool, ToolCancellation, ToolOutput, ToolStatus};
use crate::permission::ToolAuthorization;
use crate::provider::chunk::ReceivedChunk;
use crate::provider::types::{
    PreparedProviderRequest, ProviderFailure, ProviderFailureKind, ResolvedProvider,
};
use crate::tool::builtin::run_command::output::{
    MAX_FRAME_BYTES, OutputRead, OutputStream, OutputWriter, read_output,
};
use crate::tool::{ToolFaults, ToolResultEnvelope};
use crate::{ModelRequest, Result};

use super::slots::RetainedOutputSpec;
use super::types::{ExecSlot, SlotEvent, ToolKind, TurnState, WorkspaceAccess};

const CANCELLED_BEFORE_EXECUTION: &str = "host tool cancelled before execution";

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
            execute_tool(registered, action, output, limits, slot_cancel)
                .await
                .unwrap_or_else(|error| {
                    ToolResultEnvelope::error("host tool failed", error.to_string())
                })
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

async fn execute_tool(
    registered: RegisteredTool,
    action: ToolAuthorization,
    mut output: RetainedOutputSpec,
    mut limits: crate::RuntimeLimits,
    cancel: Arc<Notify>,
) -> Result<ToolResultEnvelope> {
    output.limits.max_preview_bytes = output
        .limits
        .max_preview_bytes
        .min(registered.spec.max_result_bytes);
    limits.max_preview_bytes = output.limits.max_preview_bytes;
    limits.max_output_bytes = output.limits.max_output_bytes;
    let writer = OutputWriter::create(&output.dir, &output.id, output.limits).await?;
    let stopped = cancel.notified();
    tokio::pin!(stopped);
    let result = if stopped.as_mut().enable() {
        // Output creation can suspend after the capacity permit was acquired.
        Ok(None)
    } else {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let adapter = registered.adapter.clone();
        let mut execute = tokio::spawn(async move {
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
        // Once started, the adapter owns its outcome. The slot records the
        // original stop source separately when it commits the result.
        tokio::select! {
            biased;
            _ = &mut stopped => {
                let _ = cancel_tx.send(true);
                execute.await
            }
            result = &mut execute => result,
        }
    };
    let result = match result {
        Ok(None) => {
            writer.close().await;
            return Ok(ToolResultEnvelope::cancelled(CANCELLED_BEFORE_EXECUTION));
        }
        Ok(Some(result)) => result.unwrap_or_else(|error| ToolOutput {
            status: ToolStatus::Error,
            summary: "host tool failed".into(),
            content: error.to_string(),
            data: None,
            cleanup_incomplete: false,
        }),
        Err(error) => ToolOutput {
            status: ToolStatus::Error,
            summary: "host tool task failed".into(),
            content: error.to_string(),
            data: None,
            cleanup_incomplete: true,
        },
    };
    let cleanup_incomplete = result.cleanup_incomplete;
    Ok(capture_tool_result(registered, result, writer, output)
        .await
        .unwrap_or_else(|error| {
            ToolResultEnvelope::output_failure(
                "host tool output failed",
                error.to_string(),
                "host_tool_result",
                cleanup_incomplete,
            )
        }))
}

async fn capture_tool_result(
    registered: RegisteredTool,
    mut result: ToolOutput,
    mut writer: OutputWriter,
    mut output: RetainedOutputSpec,
) -> Result<ToolResultEnvelope> {
    write_bytes(&mut writer, result.content.as_bytes()).await?;
    let data = match result.data.take() {
        Some(data) => capture_json(data, &mut writer, output.limits.max_preview_bytes / 2).await?,
        None => None,
    };
    let metadata = writer.finish(result.cleanup_incomplete).await?;
    output.retention.keep();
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
    truncate(&mut result.summary, 1024);
    Ok(ToolResultEnvelope {
        status: result.status.as_str().into(),
        summary: result.summary,
        model_content: content,
        truncated,
        faults: ToolFaults {
            cleanup_incomplete: metadata.cleanup_incomplete,
            ..Default::default()
        },
        supplied_full_write: false,
        structured: Some(
            serde_json::json!({"kind":"host_tool_result","tool":registered.spec.name,"data":data,"output_id":output.id,
            "output_ref":{"id":output.id,"offset":0,"bytes":metadata.stored_bytes},"capture_complete":!metadata.quota_truncated && !metadata.cleanup_incomplete,
            "quota_truncated":metadata.quota_truncated,"cleanup_incomplete":metadata.cleanup_incomplete,"preview_truncated":preview_truncated}),
        ),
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
        if frames.streamed || frames.pending.len() > inline_bytes {
            frames.flush()?;
            Ok(None)
        } else {
            Ok(Some(data))
        }
    });
    let mut wrote_header = false;
    while let Some(frame) = receiver.recv().await {
        if !wrote_header {
            write_bytes(writer, b"\n\nStructured result:\n").await?;
            wrote_header = true;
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
