use std::io::{self, Write};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use serde_json::ser::{CompactFormatter, Formatter};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot, watch};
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
use crate::tool::run_js::{MAX_RECEIPT_PREVIEW_BYTES, MAX_SAFE_INTEGER, contains_unsafe_integer};
use crate::tool::{ToolFaults, ToolResultEnvelope};
use crate::{ModelRequest, Result};

use super::slots::RetainedOutputSpec;
use super::types::{ExecSlot, SlotEvent, ToolKind, TurnState, WorkspaceAccess};

const CANCELLED_BEFORE_EXECUTION: &str = "host tool cancelled before execution";
const STRUCTURED_HEADER: &[u8] = b"\n\nStructured result:\n";
const INTEGER_HINT: &str = "A JSON number exceeds JavaScript's safe integer range. If capture_complete, read the output_ref byte range as text. JSON.parse and .json() can round the value.";

pub(super) fn binding_matches(registered: &RegisteredTool) -> bool {
    if let Some(registration) = &registered.mcp {
        return registration.matches(&registered.spec);
    }
    registered.adapter.definition() == *registered.spec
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

// Poll only after the Session has recorded the dispatch.
type ModelDispatch<'a> = Pin<
    Box<
        dyn Future<
                Output = std::result::Result<crate::provider::ProviderChunkStream, ProviderFailure>,
            > + Send
            + 'a,
    >,
>;

/// Resolve the default HTTP transport only after the final request has been
/// selected. Host adapters own their credentials and bypass HTTP entirely.
pub(super) async fn prepare_model_dispatch<'a>(
    pending: &mut TurnState,
    request_id: &str,
    resolved: &'a ResolvedProvider,
    prepared: &'a PreparedProviderRequest,
    trace: Option<crate::provider::trace::ProviderTraceMetadata>,
) -> std::result::Result<ModelDispatch<'a>, ProviderFailure> {
    let Some(adapter) = &pending.session.inner.options.model_adapter else {
        let request = crate::provider::transport::prepare(resolved, prepared, trace, false).await?;
        return Ok(Box::pin(request.stream()));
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
    let adapter = Arc::clone(adapter);
    Ok(Box::pin(async move {
        let stream = adapter.stream(request).await.map_err(model_failure)?;
        let chunks: crate::provider::ProviderChunkStream = Box::pin(stream.map(|result| {
            result
                .map(|chunk| ReceivedChunk {
                    chunk,
                    received_at: Instant::now(),
                })
                .map_err(model_failure)
        }));
        Ok(chunks)
    }))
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
    let script = matches!(view, View::Script { .. });
    let inline_bytes = match view {
        View::Model => output.limits.max_preview_bytes / 2,
        View::Script { inline_bytes } => inline_bytes,
    };
    write_bytes(&mut writer, result.content.as_bytes()).await?;
    let mut json_preview = String::new();
    let captured = match result.data.take() {
        Some(data) => {
            // The direct model view only receives text. An MCP text prefix
            // (possibly just an omission notice) cannot stand in for the data.
            let retain_inline = !has_text || (!script && registered.mcp.is_some());
            capture_json(
                data,
                &mut writer,
                inline_bytes,
                has_text,
                script.then_some(&mut json_preview),
                retain_inline,
            )
            .await?
        }
        None => JsonCapture::default(),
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
    if script {
        let error = if result.status == ToolStatus::Ok {
            String::new()
        } else {
            result.content[..result
                .content
                .floor_char_boundary(MAX_RECEIPT_PREVIEW_BYTES)]
                .to_owned()
        };
        // The script consumes data or an output reference. Keep a separate
        // bounded display prefix even when the adapter supplied both text and
        // structured data, or the payload was too large to pass to the VM.
        let text_bytes = result.content.len();
        let mut preview = if has_text {
            result.content[..result
                .content
                .floor_char_boundary(MAX_RECEIPT_PREVIEW_BYTES)]
                .to_owned()
        } else {
            json_preview
        };
        truncate(&mut preview, output.limits.max_preview_bytes);
        if preview.len() < text_bytes || (preview.len() as u64) < metadata.stored_bytes {
            facts["model_content_truncated"] = true.into();
        }
        facts["model_content"] = preview.into();
        let data = captured.inline.or_else(|| {
            (!has_data
                && text_bytes <= inline_bytes
                && crate::util::json::write_bounded_json(&result.content, inline_bytes, io::sink())
                    .is_ok())
            .then_some(Value::String(result.content))
        });
        let truncated = !complete || data.is_none();
        if has_data && data.is_none() {
            facts["data_truncated"] = true.into();
        }
        if captured.unsafe_integer {
            facts["hint"] = INTEGER_HINT.into();
        }
        if let Some(data) = data {
            facts["data"] = data;
        } else if has_data && has_text {
            // Keep the whole capture for the receipt. Only streamed JSON after
            // a text prefix needs a separate byte range for the script.
            let offset =
                (text_bytes as u64 + STRUCTURED_HEADER.len() as u64).min(metadata.stored_bytes);
            facts["data_ref"] = json!({
                "id":output.id, "offset":offset, "bytes":metadata.stored_bytes - offset,
            });
        }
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
    // Chat and Responses deliver the text alone. Reserve space for the host's
    // status even if the entire untrusted preview needs to be omitted.
    let mut notice = match result.status {
        ToolStatus::Ok => String::new(),
        status => format!("Host tool status={}. ", status.as_str()),
    };
    if result.outcome_unknown {
        notice.push_str("External outcome unknown. ");
    }
    if !notice.is_empty() {
        notice.push_str("Verify effects before retrying.\n");
    }
    // A stop can still race capture. Only non-success results get a stop note.
    let limit = if result.status != ToolStatus::Ok {
        output
            .limits
            .max_preview_bytes
            .saturating_sub(ToolResultEnvelope::STOP_NOTE_BYTES)
    } else {
        output.limits.max_preview_bytes
    }
    .saturating_sub(notice.len());
    let preview_truncated = chunk.has_more || content.len() + reference_prefix.len() + 5 > limit;
    let reference = format!("{reference_prefix}{preview_truncated}");
    let truncated = preview_truncated || metadata.quota_truncated || metadata.cleanup_incomplete;
    truncate(&mut content, limit.saturating_sub(reference.len()));
    content.insert_str(0, &notice);
    content.push_str(&reference);
    facts["data"] = captured.inline.unwrap_or(Value::Null);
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

#[derive(Default)]
struct JsonCapture {
    inline: Option<Value>,
    unsafe_integer: bool,
}

// Observe numeric tokens during the existing streaming encode. Keep the
// original JSON bytes even when the VM cannot safely receive a Number.
struct CheckIntegers<'a>(&'a mut bool);

impl Formatter for CheckIntegers<'_> {
    fn write_i64<W: ?Sized + Write>(&mut self, writer: &mut W, value: i64) -> io::Result<()> {
        *self.0 |= value.unsigned_abs() > MAX_SAFE_INTEGER;
        CompactFormatter.write_i64(writer, value)
    }

    fn write_u64<W: ?Sized + Write>(&mut self, writer: &mut W, value: u64) -> io::Result<()> {
        *self.0 |= value > MAX_SAFE_INTEGER;
        CompactFormatter.write_u64(writer, value)
    }

    fn write_f64<W: ?Sized + Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        *self.0 |= value.abs() > MAX_SAFE_INTEGER as f64;
        CompactFormatter.write_f64(writer, value)
    }
}

async fn capture_json(
    data: Value,
    writer: &mut OutputWriter,
    inline_bytes: usize,
    has_text: bool,
    mut script_preview: Option<&mut String>,
    retain_inline: bool,
) -> Result<JsonCapture> {
    let script = script_preview.is_some();
    // JSON-only results can be streamed. Reuse the encoder's first frame,
    // which may end in the middle of a UTF-8 character.
    let mut observe_prefix = |bytes: &[u8]| {
        if !has_text && let Some(preview) = script_preview.take() {
            let prefix = &bytes[..bytes.len().min(MAX_RECEIPT_PREVIEW_BYTES)];
            if let Some(chunk) = prefix.utf8_chunks().next() {
                preview.push_str(chunk.valid());
            }
        }
    };
    // A single frame can be delivered after the encoding task has returned,
    // even when the inline budget is smaller.
    let (data, bytes, unsafe_integer) = tokio::task::spawn_blocking(move || {
        let limit = inline_bytes.max(MAX_FRAME_BYTES);
        let bytes = crate::util::json::write_bounded_json(&data, limit, Vec::new()).ok();
        let unsafe_integer = bytes.is_some() && script && contains_unsafe_integer(&data);
        (data, bytes, unsafe_integer)
    })
    .await
    .map_err(io::Error::other)?;
    let inline = !unsafe_integer && bytes.as_ref().is_some_and(|b| b.len() <= inline_bytes);
    let retain = retain_inline || !inline;
    if has_text && retain {
        write_bytes(writer, STRUCTURED_HEADER).await?;
    }
    if let Some(bytes) = bytes {
        observe_prefix(&bytes);
        if retain {
            write_bytes(writer, &bytes).await?;
        }
        return Ok(JsonCapture {
            inline: inline.then_some(data),
            unsafe_integer,
        });
    }
    if writer.quota_truncated() {
        return Ok(JsonCapture::default());
    }

    // Only a streamed result needs a producer that can wait for disk I/O.
    // Never block a Tokio pool thread on a consumer that needs the same pool
    // for file writes. The enclosing host operation bounds producer concurrency.
    let (sender, mut receiver) = mpsc::channel(1);
    let (finish, encoded) = oneshot::channel();
    std::thread::Builder::new()
        .name("kuku-tool-json".into())
        .spawn(move || {
            let _ = finish.send(stream_json(data, sender));
        })?;
    while let Some(frame) = receiver.recv().await {
        observe_prefix(&frame);
        write_bytes(writer, &frame).await?;
        if writer.quota_truncated() {
            break;
        }
    }
    drop(receiver);
    match encoded.await.map_err(io::Error::other)? {
        Err(crate::Error::Json(error))
            if writer.quota_truncated()
                && error.io_error_kind() == Some(io::ErrorKind::BrokenPipe) =>
        {
            Ok(JsonCapture::default())
        }
        Err(crate::Error::Io(error))
            if writer.quota_truncated() && error.kind() == io::ErrorKind::BrokenPipe =>
        {
            Ok(JsonCapture::default())
        }
        result => result,
    }
}

fn stream_json(data: Value, sender: mpsc::Sender<Vec<u8>>) -> Result<JsonCapture> {
    let mut frames = JsonFrames {
        sender,
        pending: Vec::new(),
    };
    let mut unsafe_integer = false;
    data.serialize(&mut serde_json::Serializer::with_formatter(
        &mut frames,
        CheckIntegers(&mut unsafe_integer),
    ))?;
    frames.flush()?;
    Ok(JsonCapture {
        inline: None,
        unsafe_integer,
    })
}

struct JsonFrames {
    sender: mpsc::Sender<Vec<u8>>,
    pending: Vec<u8>,
}

impl Write for JsonFrames {
    fn write(&mut self, mut bytes: &[u8]) -> io::Result<usize> {
        let count = bytes.len();
        while !bytes.is_empty() {
            let take = bytes.len().min(MAX_FRAME_BYTES - self.pending.len());
            self.pending.extend_from_slice(&bytes[..take]);
            if self.pending.len() == MAX_FRAME_BYTES {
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
