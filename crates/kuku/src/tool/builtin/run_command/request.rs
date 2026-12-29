use std::ffi::OsStr;
use std::io;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};

use serde_json::Value;
use tokio::process::Command;

use crate::execution::CommandInvocation;
use crate::tool::registry::MAX_ACTION_TITLE_CHARS;
use crate::tool::{ToolDefinition, ToolResultEnvelope};

use crate::util::bound_directory::BoundDirectory;

pub(super) struct PreparedCommand {
    pub(super) command: Command,
    executable_paths: Vec<PathBuf>,
}

impl PreparedCommand {
    pub(super) fn executable_exists(&self, cwd: &Path) -> bool {
        self.executable_paths
            .iter()
            .any(|path| cwd.join(path).exists())
    }
}

pub(super) struct CommandRequest {
    pub(super) invocation: CommandInvocation,
    pub(super) cwd: PathBuf,
    pub(super) timeout_seconds: Option<u32>,
}

impl CommandRequest {
    pub(super) fn command(
        &self,
        directory: &BoundDirectory,
        memory_bytes: Option<NonZeroU64>,
    ) -> io::Result<PreparedCommand> {
        #[cfg(not(unix))]
        let _ = (directory, memory_bytes);
        let CommandInvocation { program, args } = &self.invocation;
        #[cfg(windows)]
        let program = if Path::new(program).file_name() == Some(OsStr::new(program)) {
            PathBuf::from(program)
        } else {
            self.cwd.join(program)
        };
        let mut command = Command::new(program);
        command.args(args);
        #[cfg(unix)]
        super::directory::configure(directory, &mut command)?;
        #[cfg(unix)]
        super::native::configure_memory(&mut command, memory_bytes)?;
        #[cfg(unix)]
        let executable_paths = super::native::configure(&mut command)?;
        #[cfg(not(unix))]
        let executable_paths = vec![PathBuf::from(command.as_std().get_program())];
        Ok(PreparedCommand {
            command,
            executable_paths,
        })
    }
}

pub(crate) fn prepare_command_args(
    args: &mut Value,
    workspace: &Path,
    definition: &ToolDefinition,
) -> Result<PathBuf, ToolResultEnvelope> {
    apply_command_defaults(args, definition)?;
    let request = run_command_request(args, workspace)?;
    let cwd = request
        .cwd
        .to_str()
        .ok_or_else(|| invalid("command cwd is not valid Unicode"))?;
    args["cwd"] = cwd.into();
    Ok(request.cwd)
}

pub(crate) fn changed_command_directory(args: &Value) -> Option<ToolResultEnvelope> {
    let cwd = Path::new(args["cwd"].as_str()?);
    (!cwd
        .canonicalize()
        .is_ok_and(|current| current == cwd && current.is_dir()))
    .then(command_directory_changed)
}

pub(super) fn command_directory_changed() -> ToolResultEnvelope {
    ToolResultEnvelope::blocked(
        "command directory changed after preparation",
        "choose the working directory again before requesting another command",
    )
}

fn apply_command_defaults(
    args: &mut Value,
    definition: &ToolDefinition,
) -> Result<(), ToolResultEnvelope> {
    let fields = args
        .as_object_mut()
        .ok_or_else(|| invalid("run_command expects an object"))?;
    let properties = &definition.input_schema["properties"];
    if fields.contains_key("background") && properties.get("background").is_none() {
        return Err(invalid(
            "Set background on the outer run_js call or a direct Session run_command call.",
        ));
    }
    if fields.contains_key("title") && properties.get("title").is_none() {
        return Err(invalid(
            "Set title on the outer run_js({title, code}) call or on a direct Session run_command call.",
        ));
    }
    for key in ["cwd", "args"] {
        if let Some(default) = properties[key].get("default") {
            fields.entry(key).or_insert_with(|| default.clone());
        }
    }
    Ok(())
}

pub(crate) fn command_permission_candidate(args: &Value) -> String {
    let (Some(cwd), Ok(invocation)) = (args["cwd"].as_str(), invocation(args)) else {
        return String::new();
    };
    serde_json::json!({"cwd": cwd, "invocation": invocation}).to_string()
}

pub(super) fn run_command_request(
    args: &Value,
    workspace: &Path,
) -> Result<CommandRequest, ToolResultEnvelope> {
    let fields = args
        .as_object()
        .ok_or_else(|| invalid("run_command expects an object"))?;
    if let Some(field) = fields.keys().find(|field| {
        !matches!(
            field.as_str(),
            "program" | "args" | "cwd" | "timeout" | "background" | "title"
        )
    }) {
        return Err(invalid(format!(
            "run_command does not accept {field:?}. Pass program and literal args. For variable assignments or shell syntax, use an interpreter as program."
        )));
    }
    if let Some(title) = fields.get("title")
        && title
            .as_str()
            .is_none_or(|title| title.chars().nth(MAX_ACTION_TITLE_CHARS).is_some())
    {
        return Err(invalid(format!(
            "title must be a string of at most {MAX_ACTION_TITLE_CHARS} characters"
        )));
    }
    let invocation = invocation(args)?;
    let cwd = args
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty())
        .ok_or_else(|| {
            invalid("run_command requires an explicit cwd (use '.' for the workspace)")
        })?;
    let cwd = workspace.join(cwd).canonicalize().map_err(|error| {
        invalid(format!(
            "command cwd {cwd:?} could not be resolved: {error}"
        ))
    })?;
    if !cwd.is_dir() {
        return Err(invalid(format!(
            "command cwd is not a directory: {}",
            cwd.display()
        )));
    }
    let timeout_seconds = args
        .get("timeout")
        .map(|value| {
            value
                .as_u64()
                .and_then(|seconds| u32::try_from(seconds).ok())
                .filter(|seconds| *seconds > 0)
                .ok_or_else(|| invalid("timeout must be a positive 32-bit integer in seconds"))
        })
        .transpose()?;
    if args
        .get("background")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(invalid("background must be a boolean"));
    }
    Ok(CommandRequest {
        invocation,
        cwd,
        timeout_seconds,
    })
}

/// Keep the original argument boundaries for host inspection. Do not duplicate
/// large scripts or arbitrary tool input in the Job index.
pub(crate) fn job_invocation(args: &Value) -> Option<CommandInvocation> {
    const LIMIT: usize = 2048;
    let mut remaining = LIMIT;
    for value in
        std::iter::once(&args["program"]).chain(args["args"].as_array().into_iter().flatten())
    {
        remaining = remaining.checked_sub(value.as_str()?.len() + 1)?;
    }
    invocation(args).ok()
}

fn invocation(args: &Value) -> Result<CommandInvocation, ToolResultEnvelope> {
    let program = args
        .get("program")
        .and_then(Value::as_str)
        .filter(|program| !program.trim().is_empty())
        .ok_or_else(|| invalid("run_command requires program and literal args"))?;
    let args = args
        .get("args")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            invalid("run_command requires a literal args array (use [] for no arguments)")
        })?
        .iter()
        .map(|arg| {
            arg.as_str()
                .map(ToString::to_string)
                .ok_or_else(|| invalid("every command argument must be a string"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if cfg!(windows) && is_batch_file(program) {
        return Err(invalid(
            "Windows batch files require an explicit cmd.exe invocation with /D /C before the batch file and its arguments",
        ));
    }
    Ok(CommandInvocation {
        program: program.to_string(),
        args,
    })
}

fn is_batch_file(program: &str) -> bool {
    let Some(name) = Path::new(program).file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let name = name.trim_end_matches([' ', '.']);
    Path::new(name).extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("bat") || extension.eq_ignore_ascii_case("cmd")
    })
}

fn invalid(message: impl Into<String>) -> ToolResultEnvelope {
    let message = message.into();
    ToolResultEnvelope::error(format!("failed: {message}"), message)
}

pub(crate) fn prepared_command_guard(args: &Value) -> Option<&'static str> {
    super::guard::blocked_command_reason(&invocation(args).ok()?)
}
