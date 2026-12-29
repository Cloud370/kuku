use std::ops::Range;

use pulldown_cmark::{Event, Parser, Tag};
use serde::{Deserialize, Serialize};

use crate::Result;
use crate::memory::MemoryEdit;

use super::invalid;

#[derive(Serialize, Deserialize)]
pub(super) struct Patch {
    start: usize,
    removed: String,
    inserted: String,
}

impl Patch {
    fn new(raw: &str, range: Range<usize>, inserted: String) -> Self {
        Self {
            start: range.start,
            removed: raw[range].to_owned(),
            inserted,
        }
    }

    pub(super) fn reverse(self) -> Self {
        Self {
            start: self.start,
            removed: self.inserted,
            inserted: self.removed,
        }
    }

    pub(super) fn apply(&self, raw: &str) -> Result<String> {
        let end = self.start.saturating_add(self.removed.len());
        if raw.get(self.start..end) != Some(&self.removed) {
            return Err(invalid("memory edit no longer matches the original bytes"));
        }
        let mut updated = raw.to_owned();
        updated.replace_range(self.start..end, &self.inserted);
        Ok(updated)
    }
}

pub(super) struct Bullet<'a> {
    pub text: &'a str,
    pub heading: Option<&'a str>,
    pub body: Range<usize>,
    line: Range<usize>,
    multiline: bool,
}

pub(super) struct Markdown<'a> {
    raw: &'a str,
    pub bullets: Vec<Bullet<'a>>,
    headings: Vec<(&'a str, usize)>,
}

// CommonMark permits bare CR as well as LF and CRLF. Keep every range inside
// the parser span, even when the following line uses another terminator.
fn first_line(block: &str) -> (&str, usize) {
    let end = block.find(['\r', '\n']).unwrap_or(block.len());
    let ending = match &block.as_bytes()[end..] {
        [b'\r', b'\n', ..] => 2,
        [] => 0,
        _ => 1,
    };
    (&block[..end], end + ending)
}

fn line_start(prefix: &str) -> usize {
    prefix.rfind(['\r', '\n']).map_or(0, |i| i + 1)
}

impl<'a> Markdown<'a> {
    pub fn parse(raw: &'a str) -> Self {
        // Parser spans locate real list items. Never regenerate Markdown from the event stream.
        let mut bullets = Vec::new();
        let mut headings = Vec::new();
        let mut depth = 0;
        for (event, span) in Parser::new(raw).into_offset_iter() {
            let tag = match event {
                Event::Start(tag) => tag,
                Event::End(_) => {
                    depth -= 1;
                    continue;
                }
                _ => continue,
            };
            depth += 1;
            match tag {
                Tag::Heading { .. } if depth == 1 => {
                    let (line, _) = first_line(&raw[span.clone()]);
                    let title = line.trim_start().trim_start_matches('#').trim();
                    let title = title
                        .trim_end_matches('#')
                        .strip_suffix([' ', '\t'])
                        .unwrap_or(title);
                    headings.push((title.trim(), span.start));
                }
                Tag::Item => {
                    // Retain the first line of a parent item for source checks, but never
                    // delete or replace a parent independently of its nested content.
                    let block = &raw[span.clone()];
                    let (line, line_len) = first_line(block);
                    let item = line.trim_end_matches([' ', '\t']);
                    let Some(rest) = item
                        .trim_start_matches([' ', '\t'])
                        .strip_prefix(['-', '+', '*'])
                    else {
                        continue;
                    };
                    let text = rest.trim_start_matches([' ', '\t']);
                    let start = line_start(&raw[..span.start]);
                    if text.is_empty()
                        || rest == text
                        || !raw[start..span.start].trim_matches([' ', '\t']).is_empty()
                    {
                        continue;
                    }
                    let end = span.start + item.len();
                    bullets.push(Bullet {
                        text,
                        heading: headings.last().map(|&(title, _)| title),
                        body: end - text.len()..end,
                        line: start..span.start + line_len,
                        multiline: !block[line_len..]
                            .trim_matches([' ', '\t', '\r', '\n'])
                            .is_empty(),
                    });
                }
                _ => {}
            }
        }
        Self {
            raw,
            bullets,
            headings,
        }
    }

    pub fn edit(&self, edit: &MemoryEdit) -> Result<Option<Patch>> {
        for part in [&edit.before, &edit.after, &edit.heading]
            .into_iter()
            .flatten()
        {
            if part.is_empty() || part.trim() != part || part.contains(['\r', '\n', '\0']) {
                return Err(invalid(
                    "memory entries and headings must be nonempty, trimmed single lines",
                ));
            }
        }
        if let Some(before) = &edit.before {
            let mut matches = self.bullets.iter().filter(|bullet| bullet.text == before);
            let Some(bullet) = matches.next() else {
                return Err(invalid("no matching single-line memory item"));
            };
            if bullet.multiline
                || matches.next().is_some()
                || edit
                    .heading
                    .as_deref()
                    .is_some_and(|h| Some(h) != bullet.heading)
            {
                return Err(invalid(
                    "memory item is ambiguous or under a different heading",
                ));
            }
            return match &edit.after {
                None => Ok(Some(Patch::new(
                    self.raw,
                    bullet.line.clone(),
                    String::new(),
                ))),
                Some(after) if after == before => Ok(None),
                Some(after) if self.bullets.iter().any(|b| b.text == after) => Err(invalid(
                    "replacement would duplicate an existing memory item",
                )),
                Some(after) => Ok(Some(Patch::new(
                    self.raw,
                    bullet.body.clone(),
                    after.clone(),
                ))),
            };
        }
        let Some(after) = &edit.after else {
            return Err(invalid("memory edit requires a before or after entry"));
        };
        if self.bullets.iter().any(|b| b.text == after) {
            return Ok(None);
        }

        let mut at = self.raw.len();
        let mut new_heading = None;
        if let Some(heading) = &edit.heading {
            let mut matches = self
                .headings
                .iter()
                .enumerate()
                .filter(|(_, (name, _))| name == heading);
            if let Some((index, _)) = matches.next() {
                if matches.next().is_some() {
                    return Err(invalid("more than one memory heading matches"));
                }
                if let Some((_, next)) = self.headings.get(index + 1) {
                    at = line_start(&self.raw[..*next]);
                    if let Some(last) = self.bullets.iter().rev().find(|b| b.line.end <= at)
                        && self.raw[last.line.end..at].trim().is_empty()
                    {
                        at = last.line.end;
                    }
                }
            } else {
                new_heading = Some(heading);
            }
        }
        let prefix = &self.raw[..at];
        let preceding_line = &prefix[..line_start(prefix)];
        let newline = if preceding_line.ends_with("\r\n") {
            "\r\n"
        } else if preceding_line.ends_with('\r') {
            "\r"
        } else {
            "\n"
        };
        let mut inserted = String::new();
        if at != 0 && !prefix.ends_with(['\r', '\n']) {
            inserted.push_str(newline);
        }
        if let Some(heading) = new_heading {
            if at != 0 && !self.raw[..at].ends_with(&format!("{newline}{newline}")) {
                inserted.push_str(newline);
            }
            inserted.push_str(&format!("## {heading}{newline}{newline}"));
        }
        inserted.push_str(&format!("- {after}{newline}"));
        Ok(Some(Patch::new(self.raw, at..at, inserted)))
    }
}
