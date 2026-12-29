use std::io;

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

const MAX_FRAME: usize = 8 * 1024 * 1024;

/// One newline-delimited JSON value. Do not allocate in proportion to an
/// unterminated line, or execute a partial request after the peer has left.
pub(crate) async fn read_frame(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> io::Result<Option<Value>> {
    let mut bytes = Vec::new();
    loop {
        let buffer = reader.fill_buf().await?;
        if buffer.is_empty() {
            return if bytes.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::from(io::ErrorKind::UnexpectedEof))
            };
        }
        let end = buffer.iter().position(|b| *b == b'\n');
        let n = end.unwrap_or(buffer.len());
        if bytes.len() + n > MAX_FRAME {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "ACP frame exceeds 8 MiB",
            ));
        }
        bytes.extend_from_slice(&buffer[..n]);
        reader.consume(n + usize::from(end.is_some()));
        if end.is_some() {
            return serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
        }
    }
}

pub(crate) async fn write_frame(
    writer: &mut (impl AsyncWrite + Unpin),
    frame: &Value,
) -> io::Result<()> {
    let mut bytes = kuku::util::write_bounded_json(frame, MAX_FRAME, Vec::new())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "ACP response exceeds 8 MiB"))?;
    bytes.push(b'\n');
    writer.write_all(&bytes).await?;
    writer.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let big = vec![b' '; MAX_FRAME + 1];
        assert_eq!(
            read_frame(&mut big.as_slice()).await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
