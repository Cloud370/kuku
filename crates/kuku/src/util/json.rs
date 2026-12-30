use std::io::{self, Write};

use serde::Serialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};

/// Digest the serialized JSON bytes of an ordered value.
pub fn fingerprint(value: &impl Serialize) -> crate::Result<String> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}

/// Detect integer literals that serde_json::Value would round or reject.
/// Callers still validate the enclosing JSON with serde_json.
pub(crate) fn has_out_of_range_integer(mut json: &[u8]) -> bool {
    // Even the first negative underflow needs 19 consecutive digits.
    if !json
        .split(|b| !b.is_ascii_digit())
        .any(|digits| digits.len() >= 19)
    {
        return false;
    }
    // Borrow complete scalars so serde_json handles escapes and numeric syntax.
    while let Some(start) = json
        .iter()
        .position(|b| matches!(b, b'"' | b'-' | b'0'..=b'9'))
    {
        let mut tokens =
            serde_json::Deserializer::from_slice(&json[start..]).into_iter::<&RawValue>();
        let Some(Ok(raw)) = tokens.next() else {
            return false;
        };
        let token = raw.get();
        if !token.starts_with('"')
            && !token.contains(['.', 'e', 'E'])
            && token.parse::<u64>().is_err()
            && token.parse::<i64>().is_err()
        {
            return true;
        }
        json = &json[start + token.len()..];
    }
    false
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
