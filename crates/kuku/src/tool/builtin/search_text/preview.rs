use std::fmt::Write;
use std::io;
use std::path::Path;

use super::{
    FileSearch, SEARCH_MATCH_BYTES, SearchMatch, line_row_bytes, page_path, trim_search_line,
};
use crate::tool::builtin::common::{StableFile, WorkspaceFiles, is_cancellation};

struct ContextRow {
    before_match: usize,
    line: SearchMatch,
    structured_bytes: usize,
}

pub(super) struct ContextPreview {
    rows: Vec<ContextRow>,
    remaining: usize,
    remaining_structured: usize,
    truncated: bool,
}

impl ContextPreview {
    pub(super) fn new(bytes: usize) -> Self {
        Self {
            rows: Vec::new(),
            remaining: bytes,
            remaining_structured: SEARCH_MATCH_BYTES,
            truncated: false,
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the window takes explicit match coordinates, content, and output bounds"
    )]
    pub(super) fn extend(
        &mut self,
        relative: &str,
        path: &Path,
        source: &WorkspaceFiles<'_>,
        input: &mut StableFile<'_>,
        reader: &mut FileSearch,
        bytes_left: &mut u64,
        matches: &[SearchMatch],
        first_match: usize,
        context: usize,
    ) -> io::Result<()> {
        if matches.is_empty() || self.truncated {
            return Ok(());
        }
        let start = matches[0].line_number.saturating_sub(context).max(1);
        let end = matches[matches.len() - 1]
            .line_number
            .saturating_add(context);
        let mut upcoming = matches.iter().map(|hit| hit.line_number).peekable();
        let mut before_match = first_match;
        let mut preceding = None;
        let previous_rows = self.rows.len();
        input.rewind()?;
        let read = reader.scan(input, bytes_left, |number, line| {
            if number > end {
                return false;
            }
            if number < start {
                return true;
            }
            if upcoming.peek() == Some(&number) {
                preceding = upcoming.next();
                before_match += 1;
                return true;
            }
            let close = upcoming.peek().is_some_and(|next| next - number <= context)
                || preceding.is_some_and(|prior| number - prior <= context);
            if !close {
                return true;
            }
            let nearby = trim_search_line(line, usize::MAX);
            let body_bytes = line_row_bytes(relative, number) + nearby.len();
            let line = SearchMatch {
                path: relative.to_owned(),
                line_number: number,
                line_truncated: nearby != line,
                line: nearby,
            };
            let structured_bytes = line.structured_bytes();
            if body_bytes > self.remaining || structured_bytes > self.remaining_structured {
                self.truncated = true;
                return false;
            }
            self.remaining -= body_bytes;
            self.remaining_structured -= structured_bytes;
            self.rows.push(ContextRow {
                before_match,
                line,
                structured_bytes,
            });
            true
        });
        if let Err(error) = read.and_then(|()| source.verify(path, input)) {
            if is_cancellation(&error) {
                return Err(error);
            }
            self.rows.truncate(previous_rows);
            self.truncated = true;
        }
        Ok(())
    }

    // Matches have priority. The model and script receive the same context rows.
    pub(super) fn render(
        self,
        primary: &[SearchMatch],
        mut available: usize,
        mut structured: usize,
    ) -> (String, bool, Vec<SearchMatch>) {
        let mut truncated = self.truncated;
        let mut context = self
            .rows
            .into_iter()
            .take_while(|row| {
                let line = &row.line;
                let cost = line_row_bytes(&line.path, line.line_number) + line.line.len();
                if cost > available || row.structured_bytes > structured {
                    truncated = true;
                    return false;
                }
                available -= cost;
                structured -= row.structured_bytes;
                truncated |= line.line_truncated;
                true
            })
            .peekable();
        let mut text = String::new();
        let mut visible = Vec::new();
        for index in 0..=primary.len() {
            while context.peek().is_some_and(|row| row.before_match == index) {
                let line = context.next().expect("peeked context row").line;
                let _ = writeln!(
                    text,
                    "{}:{}- {}",
                    page_path(&line.path),
                    line.line_number,
                    line.line
                );
                visible.push(line);
            }
            if let Some(hit) = primary.get(index) {
                let _ = writeln!(
                    text,
                    "{}:{}: {}",
                    page_path(&hit.path),
                    hit.line_number,
                    hit.line
                );
            }
        }
        text.pop();
        (text, truncated, visible)
    }
}
