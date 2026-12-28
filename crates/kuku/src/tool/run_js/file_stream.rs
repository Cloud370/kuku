use std::fs::Metadata;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use super::WorkspaceScriptLimits;
use crate::tool::ToolResultEnvelope;
use crate::tool::builtin::common::{
    FILE_SCAN_BYTES, FileCancellation, IoLimit, StableFile, file_read_error, invalid_utf8,
    valid_utf8_prefix,
};

const MAX_PAGE_BYTES: usize = 512 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request<'a> {
    path: &'a str,
    stream: bool,
    #[serde(default)]
    byte_offset: u64,
    stream_version: Option<&'a str>,
}

pub(crate) fn requested(args: &Value) -> bool {
    !matches!(args.get("stream"), None | Some(Value::Bool(false)))
        || args.get("byte_offset").is_some()
        || args.get("stream_version").is_some()
}

pub(crate) fn validate(args: &Value) -> crate::Result<()> {
    parse(args).map(drop)
}

fn parse(args: &Value) -> crate::Result<Request<'_>> {
    let request = Request::deserialize(args).map_err(|_| {
        crate::Error::InvalidArgument(
            "Use read_file({path, stream:true}) without line ranges, tail or reread.".into(),
        )
    })?;
    if !request.stream
        || request.path.is_empty()
        || (request.byte_offset > 0) != request.stream_version.is_some()
    {
        return Err(crate::Error::InvalidArgument(
            "Start with read_file({path, stream:true}) and iterate the returned file's .lines()."
                .into(),
        ));
    }
    Ok(request)
}

// Each page is a separately prepared and authorized read_file. The cursor
// grants no access, holds no descriptor and supplies no edit evidence.
pub(super) fn read(
    args: &Value,
    workspace: &Path,
    limits: &WorkspaceScriptLimits,
    scan_bytes: u64,
    cancelled: &FileCancellation<'_>,
) -> ToolResultEnvelope {
    let request = match parse(args) {
        Ok(request) => request,
        Err(error) => {
            return ToolResultEnvelope::error("invalid read_file stream", error.to_string());
        }
    };
    let path = workspace.join(request.path);
    match page(&request, &path, limits, scan_bytes, cancelled) {
        Ok(result) => result,
        Err(error) => file_read_error(Path::new(request.path), error),
    }
}

fn page(
    request: &Request<'_>,
    path: &Path,
    limits: &WorkspaceScriptLimits,
    scan_bytes: u64,
    cancelled: &FileCancellation<'_>,
) -> io::Result<ToolResultEnvelope> {
    let mut file = StableFile::open(path, cancelled)?;
    let version = stream_version(path, file.opened_metadata());
    if request
        .stream_version
        .is_some_and(|expected| expected != version)
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "file changed while it was being streamed",
        ));
    }
    file.check_size(scan_bytes, FILE_SCAN_BYTES)?;
    let size = file.size_bytes();
    let start = request.byte_offset;
    if start != 0 && start >= size {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "read_file stream offset is outside the file",
        ));
    }

    // Include the reply header, path and worst-case JSON escape (\u0000).
    let path_bytes = serde_json::to_string(request.path)?.len();
    let host_limit = limits.host_bytes.saturating_sub(384 + path_bytes) / 6;
    let capacity = limits.file_bytes.min(host_limit).min(MAX_PAGE_BYTES);
    let remaining = size - start;
    let length = usize::try_from(remaining.min(capacity as u64)).expect("bounded file page");
    let mut bytes = vec![0; length];
    file.read_at(start, &mut bytes)?;
    file.verify(path)?;

    // Reread at most three trailing bytes on the next page. An incomplete
    // character at EOF is invalid, as is any malformed interior sequence.
    let prefix = valid_utf8_prefix(&bytes)?;
    if prefix < length && length as u64 == remaining {
        return Err(invalid_utf8());
    }
    if prefix == 0 && remaining != 0 {
        return Err(io::Error::other(IoLimit(
            "read_file stream page cannot hold a complete UTF-8 character",
        )));
    }
    bytes.truncate(prefix);
    let text = String::from_utf8(bytes).map_err(|_| invalid_utf8())?;
    let end = start + prefix as u64;
    let summary = format!("read {} bytes {start}..{end} of {size}", request.path);
    let mut result = json!({
        "kind":"file_stream", "path":request.path, "read_by":"executor",
        "stream_version":version, "start_byte":start, "end_byte":end, "size_bytes":size,
        "has_more":end < size, "is_full_file_snapshot":false,
    });
    result["raw_text"] = Value::String(text);
    Ok(ToolResultEnvelope::ok(summary.clone(), summary, result))
}

// Match StableFile's version markers across opens. This is an ephemeral
// change detector, never a content hash or an authorization token.
fn stream_version(path: &Path, metadata: &Metadata) -> String {
    let mut marker = DefaultHasher::new();
    path.hash(&mut marker);
    metadata.len().hash(&mut marker);
    metadata.modified().ok().hash(&mut marker);
    metadata.created().ok().hash(&mut marker);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (
            metadata.dev(),
            metadata.ino(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        )
            .hash(&mut marker);
    }
    format!("{:016x}", marker.finish())
}
