use std::io::{self, Read};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::{PAGE_NOTICE_BYTES, PREVIEW_BYTES, PREVIEW_LINES, ReadBy, ReadRequest};
use crate::tool::builtin::common::{
    FILE_BUFFER_BYTES, FILE_SCAN_BYTES, FileCancellation, LimitedReader, StableFile, Utf8Reader,
    format_content_hash, invalid_utf8, valid_utf8_prefix,
};

const LINE_SAMPLE_BYTES: usize = 256;
const END_SAMPLE_BYTES: usize = 512;
const END_SAMPLE_LINES: usize = 4;
const TAIL_BLOCK_BYTES: usize = 8192;

pub(super) struct Tail {
    pub(super) text: String,
    pub(super) size: u64,
    pub(super) truncated: bool,
}

// No version or edit evidence for a log preview. Read backwards only until the
// requested boundary, with one extra byte to recognize a line at the byte cap.
pub(super) fn tail(
    path: &Path,
    mut lines: usize,
    max_bytes: usize,
    scan_bytes: u64,
    cancelled: &FileCancellation<'_>,
) -> io::Result<Tail> {
    let mut file = StableFile::open(path, cancelled)?;
    let size = file.size_bytes();
    let capacity = size.min(scan_bytes).min(max_bytes.saturating_add(1) as u64) as usize;
    // Accumulate newest bytes first, growing only when another block is needed.
    let mut bytes = Vec::new();
    while bytes.len() < capacity && lines > 0 {
        let previous = bytes.len();
        let next = (previous + TAIL_BLOCK_BYTES).min(capacity);
        bytes.resize(next, 0);
        file.read_at(size - next as u64, &mut bytes[previous..])?;
        bytes[previous..].reverse();
        for index in memchr::memchr_iter(b'\n', &bytes[previous..]) {
            if previous + index == 0 {
                continue;
            }
            lines -= 1;
            if lines == 0 {
                bytes.truncate(previous + index);
                break;
            }
        }
    }
    file.verify(path)?;
    bytes.reverse();
    let truncated = lines > 0 && (size > capacity as u64 || capacity > max_bytes);
    if truncated {
        // Prefer whole lines. For a single oversized last line use its UTF-8 suffix.
        let before_end = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
        let start = if let Some(newline) = memchr::memchr(b'\n', before_end) {
            newline + 1
        } else {
            let mut at = capacity.saturating_sub(max_bytes);
            while at < capacity && bytes[at] & 0xc0 == 0x80 {
                at += 1;
            }
            at
        };
        bytes.drain(..start);
    }
    let text = String::from_utf8(bytes).map_err(|_| invalid_utf8())?;
    Ok(Tail {
        text,
        size,
        truncated,
    })
}

pub(super) struct ReadView {
    pub(super) content_limit: usize,
    pub(super) content_hash: String,
    pub(super) raw_text: String,
    pub(super) model_content: String,
    pub(super) end_sample_start: Option<usize>,
    pub(super) prefix_bytes: usize,
    pub(super) start_byte: usize,
    pub(super) size_bytes: usize,
    pub(super) line_count: usize,
    pub(super) total_lines: usize,
    pub(super) truncated: bool,
}

pub(super) fn scan(
    path: &Path,
    request: &ReadRequest<'_>,
    read_by: ReadBy,
    max_bytes: usize,
    mut scan_bytes: u64,
    cancelled: &FileCancellation<'_>,
) -> io::Result<ReadView> {
    let mut file = StableFile::open(path, cancelled)?;
    file.check_size(scan_bytes, FILE_SCAN_BYTES)?;
    let size = file.size_bytes();
    let mut suffix = Vec::new();
    let page_bytes = if request.preview {
        max_bytes.min(PREVIEW_BYTES - PAGE_NOTICE_BYTES)
    } else {
        max_bytes
    };
    // Reserve space for a separate end sample only if the input is already
    // too large to fit. A small file still gets the entire preview budget.
    let head_bytes = if request.preview && size > PREVIEW_BYTES as u64 {
        page_bytes.min(PREVIEW_BYTES - PAGE_NOTICE_BYTES - END_SAMPLE_BYTES)
    } else {
        page_bytes
    };
    let mut reader = Utf8Reader::new(LimitedReader::new(
        &mut file,
        &mut scan_bytes,
        FILE_SCAN_BYTES,
    ));
    let mut buffer = [0; FILE_BUFFER_BYTES];
    let mut hash = Sha256::new();
    let mut builder = ViewBuilder::new(request, read_by, head_bytes);
    loop {
        let read = match reader.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
        builder.push(&buffer[..read])?;
        if request.preview && (builder.view.truncated || builder.view.total_lines > PREVIEW_LINES) {
            // Reuse the versioned scan, even across a buffer boundary.
            let remaining = size.saturating_sub(builder.view.size_bytes as u64);
            if remaining < END_SAMPLE_BYTES as u64 {
                let keep = END_SAMPLE_BYTES - remaining as usize - suffix.len();
                suffix.extend_from_slice(&buffer[read.saturating_sub(keep)..read]);
            }
        }
    }
    file.verify(path)?;
    let mut view = builder.finish(format_content_hash(hash))?;
    if request.preview && view.total_lines > view.line_count.max(1) + 1 {
        let available = (page_bytes - view.model_content.len()).min(END_SAMPLE_BYTES);
        append_end_sample(&suffix, &mut view, available)?;
    }
    Ok(view)
}

// A sample is for orientation only. Keep the numbered page contiguous for
// next_start_line and edit evidence. Skip the potentially partial first line.
fn append_end_sample(bytes: &[u8], view: &mut ReadView, available: usize) -> io::Result<()> {
    const HEADER: &str = "\n[End sample. Use start_line to read these lines before editing.]";
    let Some(first) = memchr::memchr(b'\n', bytes) else {
        return Ok(());
    };
    let text = std::str::from_utf8(&bytes[first + 1..]).map_err(|_| invalid_utf8())?;
    let max_lines = END_SAMPLE_LINES.min(view.total_lines - view.line_count - 1);
    let mut sample = String::new();
    let mut start = view.size_bytes;
    for (index, raw) in text.split_inclusive('\n').rev().take(max_lines).enumerate() {
        let line = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(raw);
        let number = view.total_lines - index;
        let row = format!("\n{number}\t{line}");
        if HEADER.len() + row.len() + sample.len() > available {
            break;
        }
        sample.insert_str(0, &row);
        start -= raw.len();
    }
    if !sample.is_empty() {
        view.end_sample_start = Some(start);
        view.model_content.push_str(HEADER);
        view.model_content.push_str(&sample);
    }
    Ok(())
}

struct ViewBuilder {
    read_by: ReadBy,
    start_line: usize,
    limit: usize,
    line_start: usize,
    line: Vec<u8>,
    view: ReadView,
}

impl ViewBuilder {
    fn new(request: &ReadRequest<'_>, read_by: ReadBy, max_bytes: usize) -> Self {
        Self {
            read_by,
            start_line: request.start_line,
            limit: if request.preview {
                PREVIEW_LINES
            } else {
                request.limit.unwrap_or(usize::MAX)
            },
            line_start: 0,
            line: Vec::new(),
            view: ReadView {
                content_limit: max_bytes,
                content_hash: String::new(),
                raw_text: String::new(),
                model_content: String::new(),
                end_sample_start: None,
                prefix_bytes: 0,
                start_byte: 0,
                size_bytes: 0,
                line_count: 0,
                total_lines: 0,
                truncated: false,
            },
        }
    }

    fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut start = 0;
        for end in memchr::memchr_iter(b'\n', bytes)
            .map(|newline| newline + 1)
            .chain(std::iter::once(bytes.len()))
        {
            if start == end {
                break;
            }
            let part = &bytes[start..end];
            start = end;
            if self.selects_current_line() && !self.view.truncated {
                let buffer_limit = self.view.content_limit.saturating_add(2);
                if self.line.len().saturating_add(part.len()) > buffer_limit {
                    self.view.truncated = true;
                    if matches!(self.read_by, ReadBy::Model)
                        && self.view.total_lines + 1 == self.start_line
                    {
                        let sample_bytes = self.view.content_limit.min(LINE_SAMPLE_BYTES);
                        self.line.truncate(sample_bytes);
                        let remaining = sample_bytes - self.line.len();
                        self.line
                            .extend_from_slice(&part[..part.len().min(remaining)]);
                    }
                } else {
                    self.line.extend_from_slice(part);
                }
            }
            self.view.size_bytes += part.len();
            if part.ends_with(b"\n") {
                self.finish_line()?;
            }
        }
        Ok(())
    }

    fn selects_current_line(&self) -> bool {
        (self.view.total_lines + 1)
            .checked_sub(self.start_line)
            .is_some_and(|index| index < self.limit)
    }

    fn finish_line(&mut self) -> io::Result<()> {
        if self.selects_current_line() {
            if self.view.total_lines + 1 == self.start_line {
                self.view.start_byte = self.line_start;
            }
            if !self.view.truncated {
                self.append_line()?;
            }
            if self.view.truncated
                && self.view.total_lines + 1 == self.start_line
                && matches!(self.read_by, ReadBy::Model)
            {
                self.sample_line()?;
            }
        }
        self.view.total_lines += 1;
        self.line_start = self.view.size_bytes;
        self.line.clear();
        Ok(())
    }

    fn sample_line(&mut self) -> io::Result<()> {
        use std::fmt::Write;

        let number = self.start_line.to_string();
        let max_prefix = (self.view.content_limit - number.len() - 1).min(LINE_SAMPLE_BYTES);
        let bytes = &self.line[..self.line.len().min(max_prefix)];
        let prefix = &bytes[..valid_utf8_prefix(bytes)?];
        let line = std::str::from_utf8(prefix).map_err(|_| invalid_utf8())?;
        self.view.prefix_bytes = prefix.len();
        let _ = write!(self.view.model_content, "{number}\t{line}");
        Ok(())
    }

    fn append_line(&mut self) -> io::Result<()> {
        let raw = std::str::from_utf8(&self.line).map_err(|_| invalid_utf8())?;
        let line = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(raw);
        match self.read_by {
            ReadBy::Executor
                if self.view.raw_text.len().saturating_add(raw.len()) > self.view.content_limit =>
            {
                self.view.truncated = true;
                return Ok(());
            }
            ReadBy::Executor => {}
            ReadBy::Model => {
                let number = (self.view.total_lines + 1).to_string();
                let content = &mut self.view.model_content;
                let separator = usize::from(!content.is_empty());
                if content.len() + separator + number.len() + 1 + line.len()
                    > self.view.content_limit
                {
                    self.view.truncated = true;
                    return Ok(());
                }
                if separator == 1 {
                    content.push('\n');
                }
                content.push_str(&number);
                content.push('\t');
                content.push_str(line);
            }
        }
        self.view.raw_text.push_str(raw);
        self.view.line_count += 1;
        Ok(())
    }

    fn finish(mut self, hash: String) -> io::Result<ReadView> {
        if self.line_start < self.view.size_bytes {
            self.finish_line()?;
        }
        if self.start_line > self.view.total_lines {
            self.view.start_byte = self.view.size_bytes;
        }
        self.view.content_hash = hash;
        Ok(self.view)
    }
}
