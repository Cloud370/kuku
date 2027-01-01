use std::io;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAME: usize = 8 * 1024 * 1024;

/// One newline-delimited JSON value. Do not allocate in proportion to an
/// unterminated line, or execute a partial request after the peer has left.
pub(crate) async fn read_frame(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> io::Result<Option<Value>> {
    let mut bytes = Vec::new();
    let mut oversized = false;
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            if oversized {
                break;
            }
            return if bytes.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::from(io::ErrorKind::UnexpectedEof))
            };
        }
        let end = buffer.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(buffer.len());
        oversized |= bytes.len() + n > MAX_FRAME;
        if !oversized {
            bytes.extend_from_slice(&buffer[..n]);
        }
        reader.consume(n + usize::from(end.is_some()));
        if end.is_some() {
            break;
        }
    }
    if oversized {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ACP frame exceeds 8 MiB",
        ));
    }
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub(crate) async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &Value,
) -> io::Result<()> {
    let mut bytes = match kuku::util::write_bounded_json(frame, MAX_FRAME, Vec::new()) {
        Ok(bytes) => bytes,
        Err(_) => {
            let too_large =
                || io::Error::new(io::ErrorKind::InvalidInput, "ACP response exceeds 8 MiB");
            let compact = compact_activity(frame).ok_or_else(too_large)?;
            kuku::util::write_bounded_json(&compact, MAX_FRAME, Vec::new())
                .map_err(|_| too_large())?
        }
    };
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

// A file body can occur in both the tool reply and the diff. Keep the call
// lifecycle intact if the combined notification exceeds the wire limit.
// Never shorten a permission request, or a request made as an ACP client.
fn compact_activity(frame: &Value) -> Option<Value> {
    let params = &frame["params"];
    let update = &params["update"];
    if frame["method"] != "session/update"
        || frame.get("id").is_some()
        || !matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        )
    {
        return None;
    }
    let mut small = json!({
        "_meta":{"kuku.dev/truncated":true},
        "content":[{"type":"content","content":{"type":"text",
            "text":"Tool details exceed the ACP frame limit. See the kuku Session."}}]
    });
    for key in [
        "sessionUpdate",
        "toolCallId",
        "status",
        "kind",
        "name",
        "title",
        "locations",
    ] {
        if let Some(value) = update.get(key) {
            small[key] = value.clone();
        }
    }
    if let Some(code) = update["rawOutput"]["exitCode"].as_i64() {
        small["rawOutput"] = json!({"exitCode":code,"truncated":true});
    }
    Some(json!({"jsonrpc":"2.0","method":"session/update",
        "params":{"sessionId":params["sessionId"],"update":small}}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn oversized_activity_keeps_the_connection_and_never_shortens_approvals() {
        let mut frame = json!({"jsonrpc":"2.0","method":"session/update",
            "params":{"sessionId":"s","update":{"sessionUpdate":"tool_call_update",
                "toolCallId":"child","status":"completed","rawOutput":{"exitCode":7}}}});
        frame["params"]["update"]["rawOutput"]["output"] = "\n".repeat(MAX_FRAME / 2).into();
        let mut bytes = Vec::new();
        write_frame(&mut bytes, &frame).await.unwrap();
        assert!(bytes.len() < 1024);
        let compact = read_frame(&mut bytes.as_slice()).await.unwrap().unwrap();
        let update = &compact["params"]["update"];
        assert_eq!(update["toolCallId"], "child");
        assert_eq!(update["rawOutput"]["exitCode"], 7);
        assert_eq!(update["_meta"]["kuku.dev/truncated"], true);
        frame["method"] = "session/request_permission".into();
        assert!(compact_activity(&frame).is_none());
    }

    #[tokio::test]
    async fn frames_are_bounded_and_complete() {
        let mut reader = &b"{}\r\n[]\n{}"[..];
        assert_eq!(
            read_frame(&mut reader).await.unwrap(),
            Some(serde_json::json!({}))
        );
        assert_eq!(
            read_frame(&mut reader).await.unwrap(),
            Some(serde_json::json!([]))
        );
        assert_eq!(
            read_frame(&mut reader).await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        let mut big = vec![b' '; MAX_FRAME + 1];
        big.extend_from_slice(b"{}\n[]\n");
        let mut reader = big.as_slice();
        assert_eq!(
            read_frame(&mut reader).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(read_frame(&mut reader).await.unwrap(), Some(json!([])));
    }
}
