use std::io;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Child;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Duration, Instant as TokioInstant, sleep_until, timeout};

use crate::execution::{CommandTermination, command_program_label};
use crate::tool::ToolResultEnvelope;

use crate::util::ProcessTree;
use crate::util::bound_directory::BoundDirectory;
use output::{OutputLimits, OutputRead, OutputStream, OutputWriter, read_output};
use render::render_command_result;
use request::{CommandRequest, command_directory_changed, run_command_request};

pub(crate) use request::{
    changed_command_directory, command_permission_candidate, job_invocation, prepare_command_args,
    prepared_command_guard,
};

#[cfg(unix)]
mod directory;
pub(crate) mod encoding;
mod guard;
#[cfg(unix)]
mod native;
pub(crate) mod output;
mod render;
mod reports;
mod request;

use guard::blocked_command_reason;
mod summary;

#[cfg(all(test, windows))]
mod windows_tests;

const RUN_COMMAND_MAX_CHARS: usize = 80_000;
const READ_BUFFER_BYTES: usize = 8192;
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub(crate) enum CommandEvent {
    Stdout(String),
    Stderr(String),
}

#[derive(Default)]
struct CommandOutcome {
    exit_status: Option<ExitStatus>,
    started: bool,
    start_error: Option<(CommandTermination, String)>,
    timed_out: bool,
    cancelled: bool,
    cleanup_incomplete: bool,
    pipe_capture_incomplete: bool,
    dropped_events: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelOutputAccess {
    Unavailable,
    Read,
    Script { search: bool },
}

enum CommandView {
    Model(ModelOutputAccess),
    Script { host_bytes: usize },
}

pub(crate) struct CommandCapture<'a> {
    activity: Option<Arc<output::OutputActivity>>,
    dir: &'a Path,
    id: &'a str,
    limits: OutputLimits,
    view: CommandView,
    max_seconds: Option<NonZeroU32>,
    memory_bytes: Option<NonZeroU64>,
    on_started: Option<&'a (dyn Fn() + Sync)>,
    start_by: Option<TokioInstant>,
}

impl<'a> CommandCapture<'a> {
    pub(crate) fn model(
        dir: &'a Path,
        id: &'a str,
        limits: OutputLimits,
        access: ModelOutputAccess,
    ) -> Self {
        Self {
            dir,
            id,
            limits,
            view: CommandView::Model(access),
            max_seconds: None,
            memory_bytes: None,
            activity: None,
            on_started: None,
            start_by: None,
        }
    }

    pub(crate) fn script(
        dir: &'a Path,
        id: &'a str,
        limits: OutputLimits,
        host_bytes: usize,
    ) -> Self {
        Self {
            dir,
            id,
            limits,
            view: CommandView::Script { host_bytes },
            max_seconds: None,
            memory_bytes: None,
            activity: None,
            on_started: None,
            start_by: None,
        }
    }

    pub(crate) fn with_process_limits(
        mut self,
        max_seconds: Option<NonZeroU32>,
        memory_bytes: Option<NonZeroU64>,
    ) -> Self {
        self.max_seconds = max_seconds;
        self.memory_bytes = memory_bytes;
        self
    }

    pub(crate) fn with_admission(
        mut self,
        start_by: TokioInstant,
        on_started: &'a (dyn Fn() + Sync),
        activity: Arc<output::OutputActivity>,
    ) -> Self {
        self.activity = Some(activity);
        self.start_by = Some(start_by);
        self.on_started = Some(on_started);
        self
    }
}

#[cfg(test)]
async fn run_command(
    args: &Value,
    workspace: &Path,
    event_tx: Option<mpsc::Sender<CommandEvent>>,
    cancel: Option<Arc<Notify>>,
) -> ToolResultEnvelope {
    let output_id = uuid::Uuid::new_v4().to_string();
    run_command_with_output(
        args,
        workspace,
        event_tx,
        cancel,
        &workspace.join(".kuku").join("outputs"),
        &output_id,
        OutputLimits::default(),
    )
    .await
}

#[cfg(test)]
pub(crate) async fn run_command_with_output(
    args: &Value,
    workspace: &Path,
    event_tx: Option<mpsc::Sender<CommandEvent>>,
    cancel: Option<Arc<Notify>>,
    output_dir: &Path,
    output_id: &str,
    limits: OutputLimits,
) -> ToolResultEnvelope {
    let mut args = args.clone();
    let definition = crate::tool::registry::run_command_definition();
    if let Err(result) = prepare_command_args(&mut args, workspace, &definition) {
        return result;
    }
    run_command_to(
        &args,
        workspace,
        event_tx,
        cancel,
        CommandCapture::model(
            output_dir,
            output_id,
            limits,
            ModelOutputAccess::Unavailable,
        ),
    )
    .await
}

pub(crate) async fn run_command_to(
    args: &Value,
    workspace: &Path,
    event_tx: Option<mpsc::Sender<CommandEvent>>,
    cancel: Option<Arc<Notify>>,
    output: CommandCapture<'_>,
) -> ToolResultEnvelope {
    let cancel = cancel.unwrap_or_else(|| Arc::new(Notify::new()));
    let cancelled = cancel.notified();
    tokio::pin!(cancelled);
    cancelled.as_mut().enable();
    let mut request = match run_command_request(args, workspace) {
        Ok(request) => request,
        Err(result) => return result,
    };
    if args["cwd"].as_str().map(Path::new) != Some(request.cwd.as_path()) {
        return command_directory_changed();
    }
    if let Some(seconds) = output.max_seconds.map(NonZeroU32::get) {
        request.timeout_seconds = Some(
            request
                .timeout_seconds
                .map_or(seconds, |limit| limit.min(seconds)),
        );
    }
    if let Some(reason) = blocked_command_reason(&request.invocation) {
        return ToolResultEnvelope::blocked(
            format!("blocked by command hard guard: {reason}"),
            format!("blocked by command hard guard: {reason}"),
        );
    }
    let started = Instant::now();
    let collector = match output.view {
        CommandView::Model(ModelOutputAccess::Read | ModelOutputAccess::Script { .. }) => {
            summary::Collector::new(&request.invocation)
        }
        _ => None,
    };
    let mut writer = match OutputWriter::create_command(
        output.dir,
        output.id,
        output.limits,
        collector,
    )
    .await
    {
        Ok(writer) => writer,
        Err(error) => {
            return ToolResultEnvelope::error(
                format!("failed: output create: {error}"),
                format!(
                    "command output create failed: {error}; no output reference was acknowledged"
                ),
            );
        }
    };
    writer.activity.clone_from(&output.activity);
    let already_cancelled = tokio::select! {
        biased;
        _ = cancelled.as_mut() => true,
        _ = std::future::ready(()) => false,
    };
    let outcome = if already_cancelled {
        CommandOutcome {
            cancelled: true,
            ..CommandOutcome::default()
        }
    } else {
        if output
            .start_by
            .is_some_and(|deadline| TokioInstant::now() >= deadline)
        {
            return ToolResultEnvelope::admission_timeout();
        }
        match execute_command(
            &request,
            &mut writer,
            event_tx,
            cancelled.as_mut(),
            output.memory_bytes,
            output.on_started,
            output.start_by,
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(result) => return result,
        }
    };
    let exit_code = if outcome.cancelled || outcome.timed_out {
        None
    } else {
        outcome.exit_status.and_then(|status| status.code())
    };
    let capture = match writer
        .finish_command(outcome.pipe_capture_incomplete, exit_code)
        .await
    {
        Ok(result) => result,
        Err(error) => {
            return outcome.annotate_failure(
                &request,
                output_error("sync", error, outcome.cleanup_incomplete),
            );
        }
    };
    let memory_bytes = output.memory_bytes;
    let mut result = render_command_result(&request, outcome, capture, started.elapsed(), output);
    if let (Some(bytes), Some(facts)) = (memory_bytes, &mut result.structured) {
        facts["memory_limit_bytes"] = serde_json::json!(bytes.get());
    }
    result
}

async fn execute_command(
    request: &CommandRequest,
    output: &mut OutputWriter,
    event_tx: Option<mpsc::Sender<CommandEvent>>,
    cancelled: std::pin::Pin<&mut tokio::sync::futures::Notified<'_>>,
    memory_bytes: Option<NonZeroU64>,
    on_started: Option<&(dyn Fn() + Sync)>,
    start_by: Option<TokioInstant>,
) -> Result<CommandOutcome, ToolResultEnvelope> {
    let directory = BoundDirectory::open(&request.cwd).map_err(|error| {
        ToolResultEnvelope::blocked(
            format!("failed to bind prepared command directory: {error}"),
            "choose the working directory again before requesting another command",
        )
    })?;
    let mut prepared = match request.command(&directory, memory_bytes) {
        Ok(command) => command,
        Err(error) => {
            let termination = if error.kind() == io::ErrorKind::NotFound {
                CommandTermination::ProgramMissing
            } else {
                CommandTermination::StartFailed
            };
            return Ok(CommandOutcome {
                start_error: Some((termination, error.to_string())),
                ..CommandOutcome::default()
            });
        }
    };
    #[cfg(windows)]
    prepared.command.current_dir(&request.cwd);
    prepared
        .command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if start_by.is_some_and(|deadline| TokioInstant::now() >= deadline) {
        return Err(ToolResultEnvelope::admission_timeout());
    }
    let (mut child, mut tree) = match ProcessTree::spawn(&mut prepared.command, memory_bytes) {
        Ok(process) => process,
        Err(error) => {
            let termination = if error.kind() == io::ErrorKind::NotFound
                && request.cwd.is_dir()
                && !prepared.executable_exists(&request.cwd)
            {
                CommandTermination::ProgramMissing
            } else {
                CommandTermination::StartFailed
            };
            return Ok(CommandOutcome {
                start_error: Some((termination, error.to_string())),
                ..CommandOutcome::default()
            });
        }
    };
    if let Some(on_started) = on_started {
        on_started();
    }
    drop(directory);
    let mut outcome = CommandOutcome {
        started: true,
        ..CommandOutcome::default()
    };
    let mut capture = capture_command(
        &mut child,
        &mut tree,
        request,
        output,
        &event_tx,
        cancelled,
        &mut outcome,
    )
    .await;
    if child.id().is_some() {
        let stop = tree.request_stop(&mut child);
        let waited = timeout(CLEANUP_TIMEOUT, tree.wait(&mut child))
            .await
            .unwrap_or_else(|_| {
                Err(io::Error::other(
                    "command process did not exit during cleanup",
                ))
            });
        match waited {
            Ok(status) => outcome.exit_status = Some(status),
            Err(error) => {
                outcome.cleanup_incomplete = true;
                if capture.is_ok() {
                    capture = Err(cleanup_error(error));
                }
            }
        }
        if let Err(error) = stop {
            outcome.cleanup_incomplete = true;
            if capture.is_ok() {
                capture = Err(cleanup_error(error));
            }
        }
    }
    #[cfg(windows)]
    {
        if outcome.exit_status.is_none() {
            // A failed Job Object operation may follow a successful child wait.
            outcome.exit_status = child.try_wait().ok().flatten();
        }
        let cleanup_confirmed = timeout(CLEANUP_TIMEOUT, tree.wait_for_empty())
            .await
            .is_ok_and(|result| result.is_ok());
        outcome.cleanup_incomplete = !cleanup_confirmed || outcome.exit_status.is_none();
    }
    match capture {
        Ok(()) => Ok(outcome),
        Err(mut result) => {
            #[cfg(unix)]
            {
                outcome.cleanup_incomplete |= result.faults.cleanup_incomplete;
            }
            result.faults.cleanup_incomplete = outcome.cleanup_incomplete;
            if let Some(data) = result.structured.as_mut() {
                data["cleanup_incomplete"] = serde_json::json!(outcome.cleanup_incomplete);
            }
            Err(outcome.annotate_failure(request, result))
        }
    }
}

impl CommandOutcome {
    fn termination(&self) -> Option<CommandTermination> {
        if self.cancelled {
            Some(CommandTermination::Cancelled)
        } else if self.timed_out {
            Some(CommandTermination::TimedOut)
        } else if let Some((termination, _)) = &self.start_error {
            Some(*termination)
        } else {
            self.exit_status.map(|_| CommandTermination::Exited)
        }
    }

    fn annotate_failure(
        &self,
        request: &CommandRequest,
        result: ToolResultEnvelope,
    ) -> ToolResultEnvelope {
        annotate_command_failure(
            result,
            &request.invocation.program,
            self.started,
            self.termination(),
            self.exit_status.and_then(|status| status.code()),
            render::exit_signal(self.exit_status),
        )
    }
}

fn annotate_command_failure(
    mut result: ToolResultEnvelope,
    program: &str,
    started: bool,
    termination: Option<CommandTermination>,
    exit_code: Option<i32>,
    signal: Option<i32>,
) -> ToolResultEnvelope {
    if let Some(data) = result.structured.as_mut() {
        data["program"] = command_program_label(program).into();
        data["started"] = serde_json::json!(started);
        if let Some(termination) = termination {
            data["termination"] = serde_json::json!(termination);
        }
        data["exit_code"] = serde_json::json!(exit_code);
        data["signal"] = serde_json::json!(signal);
        data["cancelled"] = (termination == Some(CommandTermination::Cancelled)).into();
        data["timed_out"] = (termination == Some(CommandTermination::TimedOut)).into();
        // A failed capture does not undo the process or acknowledge an output ID.
        result
            .model_content
            .insert_str(0, &format!("Observed command facts\n{data}\n"));
    }
    result
}

async fn capture_command(
    child: &mut Child,
    tree: &mut ProcessTree,
    request: &CommandRequest,
    output: &mut OutputWriter,
    event_tx: &Option<mpsc::Sender<CommandEvent>>,
    mut cancelled: std::pin::Pin<&mut tokio::sync::futures::Notified<'_>>,
    outcome: &mut CommandOutcome,
) -> Result<(), ToolResultEnvelope> {
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut stdout_buf = [0; READ_BUFFER_BYTES];
    let mut stderr_buf = [0; READ_BUFFER_BYTES];
    let mut exited = false;
    let mut stopping = false;
    let deadline = request
        .timeout_seconds
        .map(|seconds| TokioInstant::now() + Duration::from_secs(u64::from(seconds)));
    let mut cleanup_deadline = None;
    while !exited || stdout.is_some() || stderr.is_some() {
        tokio::select! {
            _ = cancelled.as_mut(), if !stopping && !exited => {
                outcome.cancelled = true;
                stopping = true;
                tree.request_stop(child).map_err(cleanup_error)?;
                cleanup_deadline = Some(TokioInstant::now() + CLEANUP_TIMEOUT);
            }
            _ = wait_deadline(deadline), if !stopping && !exited => {
                outcome.timed_out = true;
                stopping = true;
                tree.request_stop(child).map_err(cleanup_error)?;
                cleanup_deadline = Some(TokioInstant::now() + CLEANUP_TIMEOUT);
            }
            status = tree.wait(child), if !exited => {
                outcome.exit_status = Some(status.map_err(cleanup_error)?);
                exited = true;
                cleanup_deadline = Some(TokioInstant::now() + CLEANUP_TIMEOUT);
            }
            read = read_stream(&mut stdout, &mut stdout_buf), if stdout.is_some() => {
                let bytes = read.map_err(capture_error)?;
                if bytes == 0 { stdout = None; } else {
                    output.write(OutputStream::Stdout, &stdout_buf[..bytes]).await.map_err(capture_error)?;
                    outcome.dropped_events += emit_event(event_tx, OutputStream::Stdout, &stdout_buf[..bytes]);
                }
            }
            read = read_stream(&mut stderr, &mut stderr_buf), if stderr.is_some() => {
                let bytes = read.map_err(capture_error)?;
                if bytes == 0 { stderr = None; } else {
                    output.write(OutputStream::Stderr, &stderr_buf[..bytes]).await.map_err(capture_error)?;
                    outcome.dropped_events += emit_event(event_tx, OutputStream::Stderr, &stderr_buf[..bytes]);
                }
            }
            _ = wait_deadline(cleanup_deadline), if cleanup_deadline.is_some() => {
                if !exited {
                    if let Some(status) = tree.try_wait(child).map_err(cleanup_error)? {
                        outcome.exit_status = Some(status);
                        exited = true;
                        cleanup_deadline = Some(TokioInstant::now() + CLEANUP_TIMEOUT);
                        continue;
                    }
                }
                outcome.pipe_capture_incomplete = stdout.is_some() || stderr.is_some();
                outcome.cleanup_incomplete = !exited;
                #[cfg(unix)]
                {
                    // A pipe held beyond the process-group sweep is evidence
                    // that a holder outside our confirmed cleanup may remain.
                    outcome.cleanup_incomplete |= outcome.pipe_capture_incomplete;
                }
                break;
            }
        }
    }
    Ok(())
}

async fn read_stream<P: AsyncRead + Unpin>(
    pipe: &mut Option<P>,
    buffer: &mut [u8],
) -> io::Result<usize> {
    match pipe {
        Some(pipe) => pipe.read(buffer).await,
        None => std::future::pending().await,
    }
}

async fn wait_deadline(deadline: Option<TokioInstant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => std::future::pending().await,
    }
}

fn emit_event(tx: &Option<mpsc::Sender<CommandEvent>>, stream: OutputStream, bytes: &[u8]) -> u64 {
    let Some(tx) = tx else {
        return 0;
    };
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    let shortened = text.len() > READ_BUFFER_BYTES;
    let mut keep = READ_BUFFER_BYTES.min(text.len());
    while !text.is_char_boundary(keep) {
        keep -= 1;
    }
    text.truncate(keep);
    let event = match stream {
        OutputStream::Stdout => CommandEvent::Stdout(text),
        OutputStream::Stderr => CommandEvent::Stderr(text),
    };
    u64::from(tx.try_send(event).is_err() || shortened)
}

fn capture_error(error: io::Error) -> ToolResultEnvelope {
    output_error("capture", error, false)
}

fn cleanup_error(error: io::Error) -> ToolResultEnvelope {
    let detail = format!("command process cleanup could not be confirmed: {error}");
    let mut result = ToolResultEnvelope::error(&detail, &detail);
    result.faults.cleanup_incomplete = true;
    result.structured = Some(serde_json::json!({"kind":"error","cleanup_incomplete":true}));
    result
}

fn output_error(operation: &str, error: io::Error, cleanup_incomplete: bool) -> ToolResultEnvelope {
    ToolResultEnvelope::output_failure(
        format!("failed: output {operation}: {error}"),
        format!("command output {operation} failed: {error}; no output reference was acknowledged"),
        "error",
        cleanup_incomplete,
    )
}

#[cfg(test)]
mod tests;
