use std::io::{self, Write};

use serde::Serialize;
use sha2::{Digest, Sha256};

/// Digest the serialized JSON bytes of an ordered value.
pub fn fingerprint(value: &impl Serialize) -> crate::Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

/// Serialize directly into a byte-limited writer, failing on overflow.
pub fn write_bounded_json<W: Write>(
    value: &impl Serialize,
    bytes: usize,
    output: W,
) -> serde_json::Result<W> {
    let mut writer = BoundedWriter { output, bytes };
    serde_json::to_writer(&mut writer, value)?;
    Ok(writer.output)
}

struct BoundedWriter<W> {
    output: W,
    bytes: usize,
}

impl<W: Write> Write for BoundedWriter<W> {
    fn write(&mut self, input: &[u8]) -> io::Result<usize> {
        if input.len() > self.bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "serialized JSON exceeds byte limit",
            ));
        }
        let count = self.output.write(input)?;
        self.bytes -= count;
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}
