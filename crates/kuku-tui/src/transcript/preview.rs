use crate::i18n::ui;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use serde_json::Value;

use crate::text::shorten;
use crate::theme::{ASSISTANT, MUTED, emphasis};

use super::{
    Body, Key, MAX_BODY_BYTES, MAX_VISUAL_ROWS, RenderCache, Row, Transcript, append_bounded,
    limit_notice, render_rows,
};

#[derive(Debug)]
pub(super) struct ReplyPosition {
    pub(super) key: Key,
    pub(super) top: super::Anchor,
}

impl Transcript {
    pub(crate) fn live(
        &mut self,
        execution: u64,
        turn: Option<u64>,
        turn_number: Option<u64>,
        event: &Value,
    ) {
        if self.current_execution != Some(execution) {
            self.reply_position = None;
            self.clear_preview();
            self.current_execution = Some(execution);
        }
        let count = self.recent.records.len();
        match event["type"].as_str() {
            Some("text") => {
                if let Some(text) = event["content"].as_str() {
                    let key = Key::Preview(execution);
                    let record = self.recent.record_or_insert(key, turn, turn_number, || {
                        Body::Assistant(String::new())
                    });
                    if let Body::Assistant(body) = &mut record.body {
                        if !record.reply_truncated && !text.is_empty() {
                            let delta =
                                crate::text::cap(text, MAX_BODY_BYTES.saturating_sub(body.len()));
                            record.reply_truncated = delta.len() < text.len();
                            body.push_str(delta);
                            record.rendered.preview = None;
                            record.rendered.source = None;
                            self.mark_unseen();
                        }
                    }
                }
            }
            Some("thinking") => self.begin_thinking(execution, turn, turn_number),
            Some("reasoning_preview") => {
                if let Some(text) = event["content"].as_str() {
                    self.update_summary(execution, turn, turn_number, text);
                }
            }
            Some("reply_preview") => {
                if let Some(text) = event["content"].as_str() {
                    self.replace_reply_preview(
                        execution,
                        turn,
                        turn_number,
                        text.to_owned(),
                        event["truncated"].as_bool().unwrap_or_default(),
                    );
                }
                if event["phase"] == "thinking" {
                    self.begin_thinking(execution, turn, turn_number);
                }
                if let Some(text) = event["reasoning_preview"].as_str() {
                    self.replace_summary(
                        execution,
                        turn,
                        turn_number,
                        text,
                        event["reasoning_preview_truncated"] == true,
                    );
                }
            }
            Some("model_request" | "model_recovery") => {
                self.reply_position = None;
                self.clear_reply_preview();
            }
            Some("tool_start" | "tool_io" | "tool_output" | "tool_end") => {
                if let Some(id) = event["id"].as_str() {
                    let key = Key::Tool {
                        turn,
                        id: id.to_owned(),
                    };
                    if let Some(reading) = &mut self.reading {
                        if reading.window.contains(&key) {
                            reading
                                .window
                                .tool_live(key.clone(), turn, turn_number, event);
                        }
                    }
                    self.recent.tool_live(key, turn, turn_number, event);
                    self.mark_unseen();
                }
            }
            Some("done" | "cancelled" | "error") => self.clear_preview(),
            Some(_) | None => {}
        }
        if self.recent.records.len() > count {
            self.recent.limit_live();
        }
    }

    pub(super) fn settle_reply_position(&mut self, key: &Key, settled: Option<&super::Record>) {
        if let Some(position) = self.reply_position.as_mut().filter(|p| p.key == *key) {
            if let Some(record) = settled
                .filter(|r| matches!(&r.body, Body::Assistant(text) if !text.trim().is_empty()))
            {
                if position.top.key == *key {
                    position.top.key = record.key.clone();
                }
                position.key = record.key.clone();
            } else {
                self.reply_position = None;
            }
        }
    }

    pub(super) fn keep_first_reply_line(&mut self, width: usize, height: usize) {
        if self.reading.is_some() {
            self.reply_position = None;
            return;
        }
        let Some(position) = &self.reply_position else {
            return;
        };
        let Some(reply) = self.recent.records.iter().find(|r| {
            r.key == position.key && matches!(&r.body, Body::Assistant(t) if !t.trim().is_empty())
        }) else {
            return;
        };
        let first_body_row = assistant_header(
            !reply.reasoning_preview.is_empty(),
            true,
            matches!(reply.key, Key::Preview(_)),
            width,
        )
        .len();
        let position = self
            .reply_position
            .take()
            .expect("visible thinking position");
        let layout = super::Layout {
            width,
            tools: self.details,
            assistant: self.assistant_view,
            agents: &self.agent_cards,
            items: &self.detail_items,
            notes: self.notes.as_ref(),
        };
        let answer = super::Anchor {
            key: position.key,
            line: super::AnchorLine::Body(first_body_row),
        };
        let blocks = self.recent.blocks(layout);
        let answer_row = super::Block::position_of(&blocks, &answer);
        if super::Block::row_count(&blocks).saturating_sub(height) > answer_row {
            let original_row = super::Block::position_of(&blocks, &position.top);
            // The reply may have replaced an automatically expanded activity
            // group. Its old member anchor now points to the collapsed group
            // heading; ensure the first reply line still fits on this screen.
            let top_row = original_row.clamp(
                answer_row.saturating_sub(height.saturating_sub(1)),
                answer_row,
            );
            let anchor = if top_row == original_row {
                position.top
            } else {
                super::Block::anchor_at(&blocks, top_row).unwrap_or(answer)
            };
            drop(blocks);
            self.reading = Some(super::Reading {
                window: self.recent.reading_copy(),
                anchor,
                newer: Default::default(),
                rebase_after_page: false,
                visible_through: None,
                unseen: true,
                manual: false,
            });
        }
    }

    pub(crate) fn live_thinking(&self) -> Option<&str> {
        let id = self.current_execution?;
        let record = self
            .recent
            .records
            .iter()
            .rev()
            .find(|r| r.key == Key::Preview(id))?;
        (!record.reasoning_preview.is_empty()).then_some(record.reasoning_preview.as_str())
    }

    pub(crate) fn begin_thinking(
        &mut self,
        execution: u64,
        turn: Option<u64>,
        number: Option<u64>,
    ) {
        self.recent
            .record_or_insert(Key::Preview(execution), turn, number, || {
                Body::Assistant(String::new())
            });
    }

    pub(crate) fn replace_reply_preview(
        &mut self,
        execution: u64,
        turn: Option<u64>,
        turn_number: Option<u64>,
        mut text: String,
        truncated: bool,
    ) {
        if self.current_execution != Some(execution) {
            self.clear_preview();
            self.current_execution = Some(execution);
        }
        if text.is_empty() {
            self.clear_reply_preview();
            return;
        }
        let truncated = truncated || text.len() > MAX_BODY_BYTES;
        text.truncate(text.floor_char_boundary(MAX_BODY_BYTES.min(text.len())));
        let key = Key::Preview(execution);
        let record = self
            .recent
            .record_or_insert(key, turn, turn_number, || Body::Assistant(String::new()));
        if record.reply_truncated != truncated
            || !matches!(&record.body, Body::Assistant(previous) if previous == &text)
        {
            record.reply_truncated = truncated;
            record.body = Body::Assistant(text);
            record.rendered = RenderCache::default();
            self.mark_unseen();
        }
    }

    pub(crate) fn clear_reply_preview(&mut self) {
        if let Some(execution) = self.current_execution {
            self.recent.remove(&Key::Preview(execution));
        }
    }

    pub(crate) fn replace_summary(
        &mut self,
        execution: u64,
        turn: Option<u64>,
        number: Option<u64>,
        text: &str,
        truncated: bool,
    ) {
        let mut prefix = super::capped(Some(text), MAX_BODY_BYTES);
        if truncated && text.len() <= MAX_BODY_BYTES {
            prefix.push_str(&limit_notice());
        }
        if prefix.is_empty() && !self.recent.contains(&Key::Preview(execution)) {
            return;
        }
        let record = self
            .recent
            .record_or_insert(Key::Preview(execution), turn, number, || {
                Body::Assistant(String::new())
            });
        if record.reasoning_preview != prefix {
            let visibility_changed = record.reasoning_preview.is_empty() != prefix.is_empty();
            record.reasoning_preview = prefix;
            if visibility_changed {
                record.rendered = RenderCache::default();
                self.mark_unseen();
            }
        }
    }

    pub(super) fn update_summary(
        &mut self,
        execution: u64,
        turn: Option<u64>,
        number: Option<u64>,
        text: &str,
    ) {
        if text.is_empty() {
            return;
        }
        let record = self
            .recent
            .record_or_insert(Key::Preview(execution), turn, number, || {
                Body::Assistant(String::new())
            });
        let was_empty = record.reasoning_preview.is_empty();
        if append_bounded(&mut record.reasoning_preview, text, MAX_BODY_BYTES) && was_empty {
            record.rendered = RenderCache::default();
            self.mark_unseen();
        }
    }
}

pub(super) fn render_assistant(
    text: &str,
    has_thinking: bool,
    live: bool,
    width: usize,
) -> Vec<Row> {
    let has_reply = !text.trim().is_empty();
    let mut rows = assistant_header(has_thinking, has_reply, live, width);
    if has_reply {
        let (mut lines, links) =
            crate::markup::linked_markdown(text, assistant_width(width), MAX_VISUAL_ROWS);
        trim_assistant_end(&mut lines);
        rows.extend(assistant_body(lines, &links, width, MAX_VISUAL_ROWS, true));
        rows.push(Row::plain(Line::default()));
    }
    rows
}

pub(super) fn trim_assistant_end(lines: &mut Vec<Line<'static>>) {
    while lines.last().is_some_and(|line| line.spans.is_empty()) {
        lines.pop();
    }
}

pub(super) fn assistant_width(width: usize) -> usize {
    crate::theme::CardFrame::timeline(width).content_width()
}

pub(super) fn assistant_body<'a>(
    lines: Vec<Line<'static>>,
    links: &'a crate::markup::LinkLayout,
    width: usize,
    limit: usize,
    first: bool,
) -> impl Iterator<Item = Row> + 'a {
    let frame = crate::theme::CardFrame::timeline(width);
    render_rows(lines, frame.content_width(), limit, 0)
        .enumerate()
        .map(move |(i, mut row)| {
            row.links = links.resolve(&mut row.line);
            if i == 0 && first {
                row.marked(&frame, "✦ ")
            } else {
                row.framed(&frame)
            }
        })
}

pub(super) fn assistant_header(
    has_thinking: bool,
    has_reply: bool,
    live: bool,
    width: usize,
) -> Vec<Row> {
    let frame = crate::theme::CardFrame::timeline(width);
    let width = frame.content_width();
    let mut rows = Vec::new();
    let role = if width >= 9 {
        ui().history_assistant()
    } else {
        "AI"
    };
    let placeholder = live && !has_reply;
    let joined = has_thinking && (has_reply || live) && width >= 27;
    if has_thinking {
        let mut title = Line::default();
        if joined {
            title.push_span(Span::styled(format!("{role}   "), emphasis(ASSISTANT)));
        }
        title.push_span(Span::styled(
            shorten(
                ui().history_show_thinking(),
                width.saturating_sub(title.width()),
            ),
            Style::new().fg(MUTED),
        ));
        rows.push(Row::plain(title));
    }
    if placeholder {
        rows.push(Row::plain(Line::styled(
            ui().activity_thinking(),
            Style::new().fg(MUTED),
        )));
    } else if has_reply && !joined && frame.content_inset() == 0 {
        let title = Line::styled(role, emphasis(ASSISTANT));
        rows.extend(render_rows(vec![title], width, MAX_VISUAL_ROWS, 0));
    }
    let mut rows: Vec<_> = rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            if index == 0 {
                row.framed_title(&frame)
            } else {
                row.framed(&frame)
            }
        })
        .collect();
    if placeholder || (has_thinking && !has_reply) {
        rows.push(Row::plain(Line::default()));
    }
    rows
}
