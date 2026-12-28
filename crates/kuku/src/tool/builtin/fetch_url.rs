use std::future::{Future, ready};
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::Notify;
use tokio_stream::StreamExt;

use crate::tool::ToolResultEnvelope;
use crate::{OutputReference, OutputStream};

use super::run_command::ModelOutputAccess;
use super::run_command::output::{MAX_FRAME_BYTES, OutputLimits, OutputWriter, framed_bytes};

const MAX_DOWNLOAD_BYTES: u64 = 50 * 1024 * 1024;
const MAX_URL_BYTES: usize = 8192;
const MAX_CONTENT_TYPE_CHARS: usize = 256;

pub(crate) struct FetchRetention<'a> {
    pub(crate) dir: &'a Path,
    pub(crate) id: &'a str,
    pub(crate) limits: OutputLimits,
    pub(crate) access: ModelOutputAccess,
}

pub(crate) async fn fetch_url(
    args: &Value,
    retained: FetchRetention<'_>,
    cancel: &Notify,
) -> ToolResultEnvelope {
    match fetch_url_request(args) {
        Ok(url) => download(url, retained, cancel)
            .await
            .unwrap_or_else(|error| error),
        Err(error) => error,
    }
}

fn validate_url(url: &str) -> Result<(), ToolResultEnvelope> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(ToolResultEnvelope::error(
            "failed: invalid url protocol",
            "url must start with http:// or https://",
        ));
    }
    if url.len() > MAX_URL_BYTES {
        return Err(ToolResultEnvelope::error(
            "failed: url too long",
            format!("url exceeds {MAX_URL_BYTES} bytes"),
        ));
    }
    let parsed = url::Url::parse(url).map_err(|error| {
        ToolResultEnvelope::error(
            "failed: invalid url",
            format!("failed to parse URL: {error}"),
        )
    })?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(ToolResultEnvelope::error(
            "failed: url contains credentials",
            "url must not contain a username or password",
        ));
    }
    Ok(())
}

fn fetch_url_request(args: &Value) -> Result<&str, ToolResultEnvelope> {
    let url = args.get("url").and_then(Value::as_str).ok_or_else(|| {
        ToolResultEnvelope::error("failed: missing url", "fetch_url requires url")
    })?;
    validate_url(url)?;
    Ok(url)
}

struct DownloadHeaders {
    status: u16,
    content_type: String,
    content_type_truncated: bool,
    filename: String,
}

struct DownloadDigest {
    size: u64,
    sha256: String,
}

async fn download(
    url: &str,
    retained: FetchRetention<'_>,
    cancel: &Notify,
) -> Result<ToolResultEnvelope, ToolResultEnvelope> {
    let client = crate::provider::http_client::fetch_client();
    let response = until_cancelled(cancel, client.get(url).send())
        .await?
        .map_err(|error| {
            ToolResultEnvelope::error(
                "failed: fetch error",
                format!("failed to fetch URL: {error}"),
            )
        })?;
    let quota = retained.limits.max_output_bytes;
    if let Some(size) = response.content_length() {
        check_size(size, quota)?;
    }
    let headers = download_headers(url, &response);
    let (writer, draft) = OutputWriter::create_staged(retained.dir, retained.id, retained.limits)
        .await
        .map_err(retained_write_error)?;
    let digest = match capture(response, writer, quota, cancel).await {
        Ok(digest) => digest,
        Err(error) => {
            draft.discard().map_err(retained_cleanup_error)?;
            return Err(error);
        }
    };
    draft.publish().map_err(retained_write_error)?;
    Ok(render_download(
        url,
        headers,
        digest,
        retained.id,
        retained.access,
    ))
}

async fn capture(
    response: wreq::Response,
    mut writer: OutputWriter,
    quota: u64,
    cancel: &Notify,
) -> Result<DownloadDigest, ToolResultEnvelope> {
    let sha256 = match transfer(response, &mut writer, quota, cancel).await {
        Ok(hash) => hash,
        Err(error) => {
            writer.close().await;
            return Err(error);
        }
    };
    let metadata = writer.finish(false).await.map_err(retained_write_error)?;
    // Finish pending file I/O before checking cancellation at the publication boundary.
    let digest = DownloadDigest {
        size: metadata.stored_bytes,
        sha256,
    };
    until_cancelled(cancel, ready(digest)).await
}

async fn transfer(
    response: wreq::Response,
    writer: &mut OutputWriter,
    quota: u64,
    cancel: &Notify,
) -> Result<String, ToolResultEnvelope> {
    let mut stream = response.bytes_stream();
    let mut size = 0;
    let mut digest = Sha256::new();
    // Pack network chunks into full frames so fragmentation cannot consume extra quota.
    let mut pending = Vec::with_capacity(MAX_FRAME_BYTES);
    while let Some(chunk) = until_cancelled(cancel, stream.next()).await? {
        let chunk = chunk.map_err(|error| {
            ToolResultEnvelope::error(
                "failed: download error",
                format!("failed to read response body: {error}"),
            )
        })?;
        size += chunk.len() as u64;
        check_size(size, quota)?;
        let mut bytes = &chunk[..];
        while !bytes.is_empty() {
            let (part, remaining) =
                bytes.split_at(bytes.len().min(MAX_FRAME_BYTES - pending.len()));
            pending.extend_from_slice(part);
            if pending.len() == MAX_FRAME_BYTES {
                write_frame(writer, &pending, cancel).await?;
                pending.clear();
            }
            bytes = remaining;
        }
        digest.update(&chunk);
    }
    if !pending.is_empty() {
        write_frame(writer, &pending, cancel).await?;
    }
    Ok(format!("{:x}", digest.finalize()))
}

async fn write_frame(
    writer: &mut OutputWriter,
    frame: &[u8],
    cancel: &Notify,
) -> Result<(), ToolResultEnvelope> {
    until_cancelled(cancel, writer.write(OutputStream::Stdout, frame))
        .await?
        .map_err(retained_write_error)?;
    if writer.quota_truncated() {
        return Err(quota_error());
    }
    Ok(())
}

fn check_size(size: u64, quota: u64) -> Result<(), ToolResultEnvelope> {
    if size > MAX_DOWNLOAD_BYTES {
        return Err(size_error(size));
    }
    if framed_bytes(size) > quota {
        return Err(quota_error());
    }
    Ok(())
}

fn download_headers(url: &str, response: &wreq::Response) -> DownloadHeaders {
    let source_content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("unknown");
    let content_type: String = source_content_type
        .chars()
        .take(MAX_CONTENT_TYPE_CHARS)
        .collect();
    DownloadHeaders {
        status: response.status().as_u16(),
        content_type_truncated: content_type.len() < source_content_type.len(),
        content_type,
        filename: extract_filename(url, response.headers()),
    }
}

fn render_download(
    url: &str,
    headers: DownloadHeaders,
    digest: DownloadDigest,
    output_id: &str,
    access: ModelOutputAccess,
) -> ToolResultEnvelope {
    let reference = OutputReference {
        id: output_id.into(),
        offset: 0,
        bytes: digest.size,
    };
    let facts = json!({
        "kind": "fetch_url", "url": url, "status": headers.status,
        "content_type": headers.content_type, "content_type_truncated": headers.content_type_truncated,
        "filename": headers.filename, "size": digest.size, "sha256": digest.sha256,
        "output_ref": reference, "capture_complete": true,
    });
    let suffix = if headers.content_type_truncated {
        "…"
    } else {
        ""
    };
    let retrieval = retained_body_hint(access, &headers, digest.size, output_id);
    let content = format!(
        "HTTP {} returned {} bytes with Content-Type {}{suffix}. SHA-256 {}. {retrieval}",
        headers.status, digest.size, headers.content_type, digest.sha256,
    );
    let summary = format!("downloaded {} bytes", digest.size);
    if headers.content_type_truncated {
        ToolResultEnvelope::ok_truncated(summary, content, facts)
    } else {
        ToolResultEnvelope::ok(summary, content, facts)
    }
}

fn retained_body_hint(
    access: ModelOutputAccess,
    headers: &DownloadHeaders,
    bytes: u64,
    output_id: &str,
) -> String {
    if access == ModelOutputAccess::Unavailable {
        return format!("The body is retained with output ID {output_id}.");
    }
    let selector = json!({"id": output_id});
    let raw = format!(
        "Read the body with read_output({selector}). Use next_offset while has_more. Optional search filters text by a literal. Segments include raw_bytes when display text differs."
    );
    if !matches!(access, ModelOutputAccess::Script { .. })
        || headers.content_type_truncated
        || bytes > crate::tool::run_js::MAX_OUTPUT_TEXT_BYTES as u64
    {
        return raw;
    }
    let media_type = headers
        .content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if media_type == "application/json"
        || (media_type.starts_with("application/") && media_type.ends_with("+json"))
    {
        return format!(
            "To extract fields in run_js, use await (await tools.read_output({selector})).json() and return the needed values. {raw}"
        );
    }
    if media_type.starts_with("text/") && bytes > MAX_FRAME_BYTES as u64 {
        return format!(
            "To process the text in run_js, use await (await tools.read_output({selector})).text() and return the needed excerpt. {raw}"
        );
    }
    raw
}

async fn until_cancelled<T>(
    cancel: &Notify,
    operation: impl Future<Output = T>,
) -> Result<T, ToolResultEnvelope> {
    tokio::select! {
        biased;
        _ = cancel.notified() => Err(ToolResultEnvelope::cancelled("download cancelled")),
        result = operation => Ok(result),
    }
}

fn retained_write_error(error: std::io::Error) -> ToolResultEnvelope {
    ToolResultEnvelope::output_failure(
        "download output failed",
        error.to_string(),
        "fetch_url",
        false,
    )
}

fn retained_cleanup_error(error: std::io::Error) -> ToolResultEnvelope {
    ToolResultEnvelope::output_failure(
        "download output cleanup failed",
        error.to_string(),
        "fetch_url",
        true,
    )
}

fn size_error(size: u64) -> ToolResultEnvelope {
    ToolResultEnvelope::error_with_reason(
        "failed: file too large",
        format!("download exceeds 50 MiB limit ({size} bytes)"),
        crate::tool::ToolErrorReason::ResourceLimit,
    )
}

fn quota_error() -> ToolResultEnvelope {
    ToolResultEnvelope::error_with_reason(
        "failed: download exceeds output quota",
        "The response body does not fit the retained output quota.",
        crate::tool::ToolErrorReason::ResourceLimit,
    )
}

fn extract_filename(url: &str, headers: &wreq::header::HeaderMap) -> String {
    if let Some(cd) = headers
        .get("content-disposition")
        .and_then(|v| v.to_str().ok())
    {
        if let Some(name) = cd.split("filename=").nth(1) {
            let name = name.trim_matches('"').trim();
            if !name.is_empty() {
                return sanitize_filename(name);
            }
        }
    }
    if let Some(path) = url.split('?').next() {
        if let Some(segment) = path.rsplit('/').next() {
            if !segment.is_empty() && segment.contains('.') {
                return sanitize_filename(segment);
            }
        }
    }
    let hash = format!("{:x}", Sha256::digest(url.as_bytes()));
    format!("fetch_{}", &hash[..12])
}

fn sanitize_filename(name: &str) -> String {
    let filtered: String = name
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
        .take(255)
        .collect();
    if filtered.is_empty() || filtered == ".." || filtered == "." {
        String::from("download")
    } else {
        filtered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_url_rejects_non_http() {
        assert_eq!(
            validate_url("ftp://example.com").unwrap_err().status,
            "error"
        );
        assert_eq!(
            validate_url("file:///etc/passwd").unwrap_err().status,
            "error"
        );
    }

    #[test]
    fn validate_url_accepts_http_and_https() {
        assert!(validate_url("http://example.com").is_ok());
        assert!(validate_url("https://example.com/path").is_ok());
        assert!(validate_url("https://example.com?info=user@example.com:x").is_ok());
    }

    #[test]
    fn validate_url_rejects_too_long() {
        let long_url = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert_eq!("error", validate_url(&long_url).unwrap_err().status);
    }

    #[test]
    fn validate_url_rejects_credentials() {
        for url in ["https://user:pass@example.com", "https://user@example.com"] {
            assert_eq!("error", validate_url(url).unwrap_err().status);
        }
    }

    #[test]
    fn extract_filename_from_content_disposition() {
        let mut headers = wreq::header::HeaderMap::new();
        headers.insert(
            "content-disposition",
            "attachment; filename=\"report.pdf\"".parse().unwrap(),
        );
        assert_eq!(extract_filename("https://x.com/", &headers), "report.pdf");
    }

    #[test]
    fn extract_filename_from_url_path() {
        let headers = wreq::header::HeaderMap::new();
        assert_eq!(
            extract_filename("https://example.com/files/data.json", &headers),
            "data.json"
        );
    }

    #[test]
    fn extract_filename_fallback_to_hash() {
        let headers = wreq::header::HeaderMap::new();
        let name = extract_filename("https://example.com/", &headers);
        assert!(name.starts_with("fetch_"));
    }

    #[test]
    fn sanitize_filename_dot_dot_returns_download() {
        assert_eq!(sanitize_filename(".."), "download");
    }

    #[test]
    fn sanitize_filename_dot_returns_download() {
        assert_eq!(sanitize_filename("."), "download");
    }

    #[test]
    fn sanitize_filename_normal() {
        assert_eq!(sanitize_filename("normal.txt"), "normal.txt");
    }

    #[test]
    fn sanitize_filename_strips_slashes() {
        assert_eq!(sanitize_filename("../etc/passwd"), "..etcpasswd");
    }

    #[test]
    fn sanitize_filename_strips_angle_brackets() {
        assert_eq!(sanitize_filename("file<1>.txt"), "file1.txt");
    }
}
