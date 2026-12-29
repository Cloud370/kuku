use crate::i18n::ui;
use kuku_client::{HistoryEntry, HistoryKind, HistoryPage, TurnSummary};
use ratatui::text::Line;
use serde_json::Value;

use crate::markup::{LinkDestination, wrap_bounded};
use crate::text::cap;
use crate::theme::{ACCENT, MIN_TRANSCRIPT_INDENT_WIDTH, MUTED, TRANSCRIPT_INDENT, WARNING};

mod agent;
mod body;
mod compaction;
mod details;
mod history;
mod job;
mod message;
mod messages;
mod notes;
mod preview;
mod render;
mod retry;
mod rewind;
mod row;
use row::Row;
mod rewound;
mod stream;
mod timing;
mod tool;
mod turn_summary;
mod window;

use self::agent::AgentCards;
use self::body::{Body, NoticeKind};
pub(crate) use self::details::{DetailKey, InlineOutputEffect};
use self::details::{DetailRecord, Details, ScriptDetail};
use self::job::JobNotice;
use self::message::{render_assistant_source, render_user};
pub(crate) use self::messages::{MessageId, MessageInfo, MessageKind, SelectedMessage};
use self::rewound::RewindGroupState;
pub(crate) use self::rewound::{RewindGroupAction, RewindGroupChoice, RewindGroupRequest};
use self::timing::CardTiming;
use self::tool::Tool;
pub(crate) use self::tool::{ChangeId, RecordedChange, ToolView, render_invocation};
use self::window::{AutoActivity, Block, Layout, RenderCache, Window};

pub(crate) const HISTORY_PAGE: usize = 48;
pub(crate) const REWIND_GROUP_PAGE: usize = 12;
pub(crate) const MAX_RECORDS: usize = HISTORY_PAGE * 3;
const MAX_LIVE_RECORDS: usize = 32;
pub(crate) const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_VISUAL_ROWS: usize = 768;
fn limit_notice() -> String {
    format!("\n… {}", ui().tool_display_limit())
}

fn reply_text(text: &str, truncated: bool) -> std::borrow::Cow<'_, str> {
    if truncated {
        format!("{text}{}", limit_notice()).into()
    } else {
        text.into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Key {
    Event(u64),
    Compaction(String),
    Preview(u64),
    RewindGroup(u64),
    Tool { turn: Option<u64>, id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Anchor {
    key: Key,
    line: AnchorLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnchorLine {
    Gap,
    Turn,
    Note(usize),
    Group(usize),
    RewindEntry { event_id: u64, line: usize },
    Body(usize),
    CommandArguments,
    InlineOutput(details::OutputTarget),
    Script(ScriptDetail),
    Footer(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HistoryRequest {
    Recent,
    Older(u64),
    Newer(u64),
    Restore(u64),
}

impl HistoryRequest {
    #[cfg(test)]
    pub(crate) fn before(self) -> u64 {
        match self {
            Self::Recent | Self::Newer(_) => 0,
            Self::Older(before) | Self::Restore(before) => before,
        }
    }

    pub(crate) fn before_option(self) -> Option<u64> {
        match self {
            Self::Older(before) | Self::Restore(before) => Some(before),
            Self::Recent | Self::Newer(_) => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum ToolDetails {
    /// Keep active work visible and leave successful file contents and clocks on demand.
    #[default]
    Auto,
    Expanded,
    Collapsed,
    GroupMember,
    ActivityPreview(usize),
    CompactFile,
    ExpandedFile,
    Inspection,
    InspectionWithArguments,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum AssistantView {
    #[default]
    Preview,
    #[cfg(test)]
    Source,
    MessageSource(u64),
}

#[derive(Debug, Default)]
pub(crate) struct Transcript {
    recent: Window,
    reading: Option<Reading>,
    rewind_view: Option<rewind::RewindView>,
    restore: Option<(u64, Anchor, AutoActivity)>,
    details: ToolDetails,
    assistant_view: AssistantView,
    current_execution: Option<u64>,
    notes: Option<notes::ThinkingRead>,
    reply_position: Option<preview::ReplyPosition>,
    agent_cards: AgentCards,
    detail_items: Details,
    visible_links: Vec<(usize, LinkDestination)>,
    visible_rewind_actions: Vec<(usize, u64, RewindGroupAction)>,
    focused_rewind_group: Option<u64>,
    readonly_epoch: u64,
}

impl Transcript {
    pub(crate) fn contains_question(&self, request_id: &str) -> bool {
        self.reading
            .as_ref()
            .map_or(&self.recent, |reading| &reading.window)
            .records
            .iter()
            .any(|record| {
                matches!(&record.body, Body::Notice(NoticeKind::Question, text, _) if !text.trim().is_empty())
                    && record.question_id.as_deref() == Some(request_id)
                    || record
                        .tool()
                        .is_some_and(|tool| tool.matches_question(request_id))
            })
    }

    pub(crate) fn compacting(&self, turn: Option<u64>) -> bool {
        self.recent
            .records
            .iter()
            .rev()
            .find_map(|record| {
                if record.turn != turn {
                    return None;
                }
                match &record.body {
                    Body::Compaction(entry) => Some(entry.running()),
                    _ => None,
                }
            })
            .unwrap_or(false)
    }

    pub(crate) fn tool_activity(&self, id: &str) -> Option<(&str, &str)> {
        self.recent
            .records
            .iter()
            .rev()
            .find_map(|record| match &record.key {
                Key::Tool { id: call_id, .. } if id == call_id => record
                    .tool()
                    .map(|tool| (tool.name(), tool.activity_target())),
                _ => None,
            })
    }

    pub(crate) fn foreground_script_call(&self, turn: u64, id: &str) -> bool {
        // Call IDs belong to a Turn. An older detached Job may still emit
        // authorization events while a later request reuses the same ID.
        self.recent
            .records
            .iter()
            .rev()
            .find_map(|record| match &record.key {
                Key::Tool {
                    id: call_id,
                    turn: call_turn,
                } if id == call_id => Some(
                    *call_turn == Some(turn)
                        && record.tool().is_some_and(|tool| tool.name() == "run_js"),
                ),
                _ => None,
            })
            .unwrap_or(false)
    }

    pub(crate) fn turn_model_failed(&self, turn: Option<u64>) -> bool {
        turn.is_some()
            && self.recent.records.iter().rev().any(|record| {
                record.turn == turn && matches!(&record.body, Body::ModelError { .. })
            })
    }

    pub(crate) fn replace_recent(&mut self, page: HistoryPage) {
        self.readonly_epoch = self.readonly_epoch.wrapping_add(1);
        self.reset_pending_rewind_group_pages();
        self.focused_rewind_group = None;
        self.reply_position = None;
        if let Some(reading) = &mut self.reading {
            let previous = self
                .recent
                .records
                .iter()
                .filter_map(|record| record.position)
                .max();
            reading.unseen |= page
                .entries
                .last()
                .is_some_and(|entry| previous.is_some_and(|previous| entry.id > previous));
        }
        let next = Window::from_page(page);
        self.recent
            .preserve_group_identities(&mut self.detail_items, |record| next.contains(&record.key));
        self.recent = next;
        self.current_execution = None;
        self.detail_items.visible.clear();
        self.visible_rewind_actions.clear();
    }

    pub(crate) fn suspend(&mut self) {
        self.readonly_epoch = self.readonly_epoch.wrapping_add(1);
        self.reply_position = None;
        self.notes = None;
        self.focused_rewind_group = None;
        if let Some(reading) = self.reading.take() {
            self.restore = reading.restore_at(&mut self.detail_items);
        }
        self.recent = Window::default();
        self.current_execution = None;
        self.detail_items.visible.clear();
        self.visible_rewind_actions.clear();
    }

    pub(crate) fn restore_request(&self) -> Option<HistoryRequest> {
        self.restore
            .as_ref()
            .map(|(before, _, _)| HistoryRequest::Restore(*before))
    }

    pub(crate) fn apply(&mut self, entry: HistoryEntry, execution: Option<u64>) {
        let entry_turn = entry.turn;
        let error_position = (entry.kind == HistoryKind::Error).then_some((entry.id, entry_turn));
        let interrupted_execution = retry::interruption_execution(&entry);
        let previous_preview = if entry.kind == HistoryKind::Assistant
            || entry
                .details
                .get("partial_reply")
                .is_some_and(Value::is_string)
        {
            execution.or(self.current_execution)
        } else {
            interrupted_execution
        };
        let mut record = Record::from_entry(entry);
        if let (Some(record), Some(execution)) = (&mut record, execution) {
            record.execution_id.get_or_insert(execution);
        }
        self.recent
            .preserve_interrupted_reply(&mut record, interrupted_execution, entry_turn);
        if let (Some((event, turn)), Some(execution)) = (error_position, self.current_execution) {
            self.recent
                .position_preview_before(&Key::Preview(execution), event, turn);
        }
        if let Some(execution) = previous_preview {
            let key = Key::Preview(execution);
            self.settle_reply_position(&key, record.as_ref());
            if let (Some(notes), Some(record)) = (&mut self.notes, &record) {
                notes.key.settle(&key, &record.key);
            }
            self.recent.remove(&key);
            if let Some(reading) = &mut self.reading {
                reading.settle_preview(&key, record.as_ref());
            }
        }
        let Some(record) = record else { return };
        if let Some(reading) = &mut self.reading {
            reading.unseen = true;
            if matches!(record.key, Key::Tool { .. } | Key::Compaction(_))
                && reading.window.contains(&record.key)
            {
                reading.window.insert(record.clone());
            }
        }
        self.recent.insert(record);
        self.recent.trim_front(&mut self.detail_items);
    }

    pub(crate) fn clear_preview(&mut self) {
        self.recent.clear_preview();
        if let Some(reading) = &mut self.reading {
            if reading
                .window
                .records
                .iter()
                .any(|record| record.key == reading.anchor.key && record.position.is_none())
            {
                if let Some(key) = reading
                    .window
                    .records
                    .iter()
                    .rev()
                    .find(|record| record.position.is_some())
                    .map(|record| record.key.clone())
                {
                    reading.anchor = Anchor {
                        key,
                        line: AnchorLine::Body(0),
                    };
                }
            }
            reading.window.clear_preview();
        }
        self.current_execution = None;
    }

    pub(crate) fn show_latest(&mut self) {
        self.reply_position = None;
        self.focused_rewind_group = None;
        self.reading = None;
        self.restore = None;
    }

    #[cfg(test)]
    pub(crate) fn reading_anchor(&self) -> Option<&Anchor> {
        self.reading.as_ref().map(|reading| &reading.anchor)
    }

    pub(crate) fn set_focused_rewind_group(&mut self, rewind_event_id: Option<u64>) {
        self.focused_rewind_group = rewind_event_id;
    }

    pub(crate) fn focused_rewind_group(&self) -> Option<u64> {
        let rewind_event_id = self.focused_rewind_group?;
        self.rewind_group_choices()
            .iter()
            .any(|group| group.rewind_event_id == rewind_event_id && group.expanded)
            .then_some(rewind_event_id)
    }

    pub(crate) fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    pub(crate) fn history_hint(&self) -> Option<bool> {
        self.reading
            .as_ref()
            .filter(|reading| reading.manual)
            .map(|reading| reading.unseen)
    }

    fn mark_unseen(&mut self) {
        if let Some(reading) = &mut self.reading {
            reading.unseen = true;
        }
    }

    pub(crate) fn toggle_details(&mut self) -> bool {
        let expanded = self.details_can_expand();
        self.details = if expanded {
            ToolDetails::Expanded
        } else {
            ToolDetails::Collapsed
        };
        self.agent_cards
            .set_details(expanded, self.detail_items.agent_keys());
        self.toggle_group_details(expanded);
        expanded
    }

    pub(crate) fn scroll(
        &mut self,
        amount: isize,
        width: usize,
        height: usize,
    ) -> Option<HistoryRequest> {
        self.navigate(&mut ReadingTarget::Rows(amount), width, height)
    }

    pub(crate) fn navigate(
        &mut self,
        target: &mut ReadingTarget,
        width: usize,
        height: usize,
    ) -> Option<HistoryRequest> {
        self.link_recent_agent_cards();
        if let Some(notes) = &mut self.notes {
            notes.fit(width);
        }
        let layout = Layout {
            width,
            tools: self.details,
            assistant: self.assistant_view,
            agents: &self.agent_cards,
            items: &self.detail_items,
            notes: self.notes.as_ref(),
        };
        if self.reading.is_none() {
            if !matches!(*target, ReadingTarget::Rows(amount) if amount <= 0)
                || (self.recent.records.is_empty() && self.recent.rewind_groups.is_empty())
            {
                return None;
            }
            let mut window = self.recent.reading_copy();
            let blocks = window.blocks(layout);
            let anchor =
                Block::anchor_at(&blocks, Block::row_count(&blocks).saturating_sub(height))?;
            self.reading = Some(Reading {
                window,
                anchor,
                newer: None,
                rebase_after_page: false,
                visible_through: None,
                unseen: false,
                manual: true,
            });
        }
        if matches!(target, ReadingTarget::Rows(0)) {
            return None;
        }
        let reading = self.reading.as_mut().expect("read window");
        reading.manual = true;
        let blocks = reading.window.blocks(layout);
        if std::mem::take(&mut reading.rebase_after_page) {
            Block::rebase_anchor(&blocks, &mut reading.anchor);
        }
        let start = Block::position_of(&blocks, &reading.anchor);
        let bottom = Block::row_count(&blocks).saturating_sub(height);
        let (next, older, load_more) = match target {
            ReadingTarget::Rows(amount) => {
                let next = start.saturating_add_signed(*amount).min(bottom.max(start));
                let older = *amount < 0;
                let near_edge = if older {
                    next == 0
                } else {
                    next.saturating_add((height / 4).max(3)) >= bottom
                };
                (next, older, near_edge)
            }
            ReadingTarget::Turn(edge) => {
                let (row, load_more) = edge.resolve(&blocks, height)?;
                (row, !edge.bottom, load_more)
            }
        };
        if let Some(anchor) = Block::anchor_at(&blocks, next) {
            reading.anchor = anchor;
        }
        reading.visible_through = history::viewport(&blocks, next, height).through;
        drop(blocks);
        if !load_more {
            return None;
        }
        if older {
            return reading.window.older.map(HistoryRequest::Older);
        }
        reading.newer = reading.forward_cursor(&self.recent);
        if let Some(after) = reading.newer {
            return Some(HistoryRequest::Newer(after));
        }
        if next >= bottom && self.rewind_view.is_none() && matches!(target, ReadingTarget::Rows(_))
        {
            self.show_latest();
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TurnEdge {
    pub(crate) turn: u64,
    position: u64,
    bottom: bool,
    action: TurnAction,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnAction {
    Boundary,
    Adjacent,
    Limit,
}

impl TurnEdge {
    pub(crate) fn clickable(self) -> bool {
        self.action != TurnAction::Limit
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReadingTarget {
    Rows(isize),
    Turn(TurnEdge),
}

pub(crate) struct TranscriptView {
    pub(crate) edges: [Option<TurnEdge>; 2],
    pub(crate) thinking_row: Option<usize>,
    pub(crate) lines: Vec<Line<'static>>,
    pub(crate) row_insets: Vec<crate::selection::TextInsets>,
    pub(crate) turn_rows: Vec<std::ops::Range<usize>>,
    pub(crate) following: bool,
    pub(crate) tool_hint: Option<String>,
    pub(crate) visible_turn_summaries: Vec<u64>,
}

#[derive(Debug)]
struct Reading {
    window: Window,
    anchor: Anchor,
    newer: Option<u64>,
    rebase_after_page: bool,
    visible_through: Option<u64>,
    unseen: bool,
    manual: bool,
}

impl Reading {
    // Unseen changes also include live text and updates to existing cards.
    // Only a later durable position can extend this window by paging.
    fn forward_cursor(&self, recent: &Window) -> Option<u64> {
        if self.newer.is_some() || !self.unseen {
            return self.newer;
        }
        let after = self.window.last_position()?;
        (recent.last_position()? > after).then_some(after)
    }

    fn restore_at(self, items: &mut Details) -> Option<(u64, Anchor, AutoActivity)> {
        let mut activity = self.window.saved_activity();
        let positions = self.window.positions();
        let index = positions
            .iter()
            .position(|(_, key)| key == &self.anchor.key)?;
        let before = positions
            .iter()
            .skip(index)
            .take(HISTORY_PAGE / 2)
            .map(|(position, _)| *position)
            .next_back();
        if let Some(before) = before {
            // Cache eviction drops the full reading window, but restoration
            // loads only one bounded history page around the anchor. Keep
            // aliases on members nearest that anchor, not the former group
            // heading which may lie outside the page.
            let end = (index + HISTORY_PAGE / 2).min(positions.len());
            let first = positions[end.saturating_sub(HISTORY_PAGE)].0;
            let anchor_position = positions[index].0;
            for span in details::groups(&self.window.records) {
                let members = &self.window.records[span.range];
                let Some(survivor) = members
                    .iter()
                    .filter_map(|record| Some((record, record.position?)))
                    .filter(|(_, position)| (first..=before).contains(position))
                    .min_by_key(|(_, position)| position.abs_diff(anchor_position))
                    .map(|(record, _)| record)
                else {
                    continue;
                };
                items.preserve_group_choice(
                    members,
                    |record| record.key == survivor.key,
                    &survivor.key,
                );
                if let AutoActivity::Frozen {
                    key: Some(key),
                    expanded: true,
                } = &mut activity
                    && members.iter().any(|record| record.key == *key)
                {
                    *key = survivor.key.clone();
                }
            }
            Some((before.saturating_add(1), self.anchor, activity))
        } else {
            let (position, key) = positions[..index].last()?;
            Some((
                position.saturating_add(1),
                Anchor {
                    key: key.clone(),
                    line: AnchorLine::Body(0),
                },
                activity,
            ))
        }
    }

    fn settle_preview(&mut self, key: &Key, record: Option<&Record>) {
        let Some(index) = self.window.records.iter().position(|old| &old.key == key) else {
            return;
        };
        if let Some(record) = record {
            if self.anchor.key == *key {
                self.anchor.key = record.key.clone();
            }
            self.window.records[index] = record.clone();
        } else {
            self.window.records.remove(index);
            if self.anchor.key == *key {
                if let Some(previous) = self.window.records[..index]
                    .iter()
                    .rev()
                    .find(|old| old.position.is_some())
                {
                    self.anchor = Anchor {
                        key: previous.key.clone(),
                        line: AnchorLine::Body(0),
                    };
                }
            }
        }
    }
}

#[derive(Debug)]
struct Record {
    key: Key,
    turn: Option<u64>,
    turn_number: Option<u64>,
    owner: Option<String>,
    timing: CardTiming,
    execution_id: Option<u64>,
    position: Option<u64>,
    before_event: Option<u64>,
    body: Body,
    question_id: Option<String>,
    question_tool_call_id: Option<String>,
    question_origin: Option<Box<str>>,
    suppress_interruption: bool,
    // This is a property of the source, independent of translated display text.
    stop_source: Option<kuku_client::StopSource>,
    reply_truncated: bool,
    reasoning_preview: String,
    turn_summary: Option<TurnSummary>,
    rendered: RenderCache,
}

impl Clone for Record {
    fn clone(&self) -> Self {
        Self {
            key: self.key.clone(),
            turn: self.turn,
            turn_number: self.turn_number,
            timing: self.timing,
            owner: self.owner.clone(),
            execution_id: self.execution_id,
            position: self.position,
            before_event: self.before_event,
            body: self.body.clone(),
            question_id: self.question_id.clone(),
            question_tool_call_id: self.question_tool_call_id.clone(),
            question_origin: self.question_origin.clone(),
            suppress_interruption: self.suppress_interruption,
            stop_source: self.stop_source,
            reply_truncated: self.reply_truncated,
            reasoning_preview: self.reasoning_preview.clone(),
            turn_summary: self.turn_summary.clone(),
            rendered: RenderCache::default(),
        }
    }
}

fn catalog_changes(entry: &HistoryEntry) -> Option<String> {
    let kinds = entry.details.get("catalog_changes")?.as_array()?;
    match (
        kinds.iter().any(|k| k == "tools"),
        kinds.iter().any(|k| k == "skills"),
    ) {
        (true, true) => Some(format!("{} · Skills", ui().history_catalog_tools())),
        (true, false) => Some(ui().history_catalog_tools().into()),
        (false, true) => Some("Skills".into()),
        _ => None,
    }
}

impl Record {
    fn from_entry(mut entry: HistoryEntry) -> Option<Self> {
        let mut key = Key::Event(entry.id);
        let raw = entry.text.as_deref().unwrap_or_default();
        let reply = matches!(entry.kind, HistoryKind::Assistant)
            || retry::interruption_execution(&entry).is_some();
        let mut reply_truncated = reply
            && (raw.len() > MAX_BODY_BYTES
                || entry.details.get("truncated").and_then(Value::as_bool) == Some(true));
        let text = if reply {
            cap(raw, MAX_BODY_BYTES).to_owned()
        } else {
            capped(Some(raw), MAX_BODY_BYTES)
        };
        let reasoning_preview = capped(
            entry
                .details
                .get("reasoning_preview")
                .and_then(Value::as_str),
            MAX_BODY_BYTES,
        );
        let execution_id = entry.details.get("execution_id").and_then(Value::as_u64);
        let question_id = match entry.kind {
            HistoryKind::Question => entry
                .details
                .get("request")
                .and_then(|request| request["id"].as_str()),
            HistoryKind::QuestionReply => entry.details.get("request_id").and_then(Value::as_str),
            _ => None,
        }
        .map(str::to_owned);
        let question_tool_call_id = (entry.kind == HistoryKind::Question)
            .then(|| entry.details.get("request")?["tool_call_id"].as_str())
            .flatten()
            .map(str::to_owned);
        let timing = CardTiming::from_entry(&entry);
        let body = match entry.kind {
            HistoryKind::User => Body::User {
                steering: entry
                    .details
                    .get("steering")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                source: entry.source?,
                values: entry
                    .details
                    .remove("values")
                    .and_then(|values| serde_json::from_value(values).ok())
                    .unwrap_or_default(),
                text,
            },
            HistoryKind::Assistant if text.trim().is_empty() && reasoning_preview.is_empty() => {
                return None;
            }
            HistoryKind::Assistant => Body::Assistant(text),
            HistoryKind::ToolCall | HistoryKind::ToolResult => {
                if let Some(id) = entry.details.get("tool_call_id").and_then(Value::as_str) {
                    key = Key::Tool {
                        turn: entry.turn,
                        id: id.to_owned(),
                    };
                }
                Body::Tool(Box::new(Tool::from_entry(&entry)))
            }
            HistoryKind::JobFinished => Body::Job(JobNotice::from_entry(&entry)),
            HistoryKind::CatalogChanged => {
                Body::Notice(NoticeKind::Catalog, catalog_changes(&entry)?, MUTED)
            }
            HistoryKind::Question => Body::Notice(NoticeKind::Question, text, WARNING),
            HistoryKind::Permission => Body::Notice(NoticeKind::Permission, text, WARNING),
            HistoryKind::QuestionReply => Body::Notice(NoticeKind::Answer, text, ACCENT),
            HistoryKind::PermissionReply => {
                let allowed = entry.details.get("allow").and_then(Value::as_bool);
                Body::Notice(NoticeKind::Decision(allowed), String::new(), ACCENT)
            }
            HistoryKind::Status
                if entry
                    .details
                    .get("partial_reply")
                    .is_some_and(Value::is_string) =>
            {
                let partial = entry.details["partial_reply"].as_str().unwrap_or_default();
                reply_truncated = partial.len() > MAX_BODY_BYTES
                    || entry.details.get("truncated").and_then(Value::as_bool) == Some(true);
                Body::Interrupted(cap(partial, MAX_BODY_BYTES).to_owned())
            }
            HistoryKind::Status if retry::interruption_execution(&entry).is_some() => {
                Body::Interrupted(text)
            }
            HistoryKind::Status => {
                if entry.details.get("status").and_then(Value::as_str) == Some("interrupted") {
                    Body::Notice(NoticeKind::Interrupted, text, WARNING)
                } else {
                    Body::Notice(NoticeKind::Stopped, text, MUTED)
                }
            }
            HistoryKind::Error => retry::error_body(&entry, text),
            HistoryKind::Retry => retry::retry_body(&entry),
            HistoryKind::Compaction => {
                key = Key::Compaction(entry.details.get("request_id")?.as_str()?.to_owned());
                Body::Compaction(compaction::Compaction::from_entry(&entry)?)
            }
            HistoryKind::TurnSummary if entry.turn_summary.is_some() => Body::TurnSummary,
            HistoryKind::TurnSummary => return None,
            HistoryKind::Other => return None,
        };
        Some(Self {
            key,
            turn: entry.turn,
            turn_number: entry.details.get("turn_number").and_then(Value::as_u64),
            timing,
            owner: (!entry.agent.is_empty()).then_some(entry.agent),
            execution_id,
            position: Some(entry.id),
            before_event: None,
            body,
            question_id,
            question_tool_call_id,
            question_origin: entry
                .details
                .get("question_text")
                .and_then(Value::as_str)
                .map(|question| cap(question, 512).into()),
            suppress_interruption: false,
            stop_source: entry
                .details
                .get("stop_source")
                .and_then(|v| serde::Deserialize::deserialize(v).ok()),
            reply_truncated,
            reasoning_preview,
            turn_summary: entry.turn_summary,
            rendered: RenderCache::default(),
        })
    }

    fn merge(&mut self, record: Self) {
        self.turn_number = self.turn_number.or(record.turn_number);
        if self.owner.is_none() {
            self.owner = record.owner;
        }
        self.execution_id = self.execution_id.or(record.execution_id);
        self.timing.merge(record.timing);
        if self.turn_summary.is_none() && record.turn_summary.is_some() {
            self.turn_summary = record.turn_summary;
            self.rendered = RenderCache::default();
        }
        let earliest = self.position.into_iter().chain(record.position).min();
        self.position = match (&mut self.body, record.body) {
            (Body::Tool(tool), Body::Tool(incoming)) => {
                let position = if incoming.positioned_at_result() {
                    record.position.or(self.position)
                } else if tool.positioned_at_result() {
                    self.position
                } else {
                    earliest
                };
                tool.merge(*incoming);
                position
            }
            (Body::Compaction(current), Body::Compaction(incoming)) => {
                current.update(incoming);
                earliest
            }
            _ => return,
        };
        self.rendered = RenderCache::default();
    }

    fn has_reply(&self) -> bool {
        matches!(&self.body, Body::Assistant(text) | Body::Interrupted(text) if !text.trim().is_empty())
    }

    fn stop_title(&self, status: &str) -> String {
        match self.stop_source {
            Some(source) => format!("{status} · {}", ui().stop_source(source)),
            None => status.to_owned(),
        }
    }

    fn reasoning_only(&self) -> bool {
        matches!(&self.body, Body::Assistant(text) if text.trim().is_empty())
            && !self.reasoning_preview.is_empty()
            && self.turn_summary.is_none()
    }

    // Only the reply panel owns the current question while it has focus. Keep
    // history intact, including unrelated requests with the same wording.
    fn in_reply_panel(&self, question: Option<&kuku_client::QuestionRequest>) -> bool {
        let Some(q) = question else { return false };
        if self.turn != Some(q.turn) || self.owner.as_deref() != Some(&q.agent) {
            return false;
        }
        match (&self.body, &self.key) {
            (Body::Notice(NoticeKind::Question, ..), _) => {
                self.question_id.as_deref() == Some(&q.id)
            }
            (Body::Tool(tool), Key::Tool { id, .. }) => {
                *id == q.tool_call_id
                    && tool.name() == "ask_user"
                    && !tool.activity_needs_attention()
            }
            _ => false,
        }
    }

    fn visible(&self) -> bool {
        !self.suppress_interruption
            && (matches!((&self.key,&self.body), (Key::Preview(_), Body::Assistant(text)) if text.is_empty())
                || !matches!(&self.body, Body::Assistant(text) if text.trim().is_empty() && self.reasoning_preview.is_empty()))
    }

    fn tool(&self) -> Option<&Tool> {
        match &self.body {
            Body::Tool(tool) => Some(tool),
            Body::User { .. }
            | Body::Assistant(_)
            | Body::Interrupted(_)
            | Body::Notice(..)
            | Body::Job(_)
            | Body::ModelError { .. }
            | Body::Retry { .. }
            | Body::Compaction(_)
            | Body::TurnSummary => None,
        }
    }

    fn render(
        &mut self,
        layout: Layout<'_>,
        retry_heading: bool,
        retry_end: bool,
        grouped: bool,
        question_link: QuestionLink,
    ) -> (&Key, &[Row], Option<DetailRecord<'_>>) {
        let Layout {
            width,
            tools: details,
            assistant,
            agents,
            items,
            ..
        } = layout;
        let source_selected = match assistant {
            #[cfg(test)]
            AssistantView::Source => true,
            AssistantView::MessageSource(id) => self.key == Key::Event(id),
            AssistantView::Preview => false,
        };
        let source_body = match (source_selected, &self.body) {
            (true, Body::Assistant(text)) => Some((text, false)),
            (true, Body::Interrupted(text)) if !text.trim().is_empty() => Some((text, true)),
            _ => None,
        };
        if let Some((text, interrupted)) = source_body {
            let source = &mut self.rendered.source;
            if source
                .as_ref()
                .is_none_or(|(cached, _)| *cached != (width, ui()))
            {
                let rows = render_assistant_source(
                    &reply_text(text, self.reply_truncated),
                    width,
                    interrupted,
                );
                *source = Some(((width, ui()), rows));
            }
            return (
                &self.key,
                &source.as_ref().expect("rendered Markdown source").1,
                None,
            );
        }
        if let (Key::Preview(_), Body::Assistant(text)) = (&self.key, &self.body) {
            if !text.trim().is_empty() {
                let thinking = !self.reasoning_preview.is_empty();
                let stream = self.rendered.streaming.get_or_insert_with(Box::default);
                let rows = stream.render(&reply_text(text, self.reply_truncated), thinking, width);
                return (
                    &self.key,
                    rows,
                    thinking.then_some(DetailRecord::Reasoning(&self.reasoning_preview)),
                );
            }
        }
        let (card, mode, facts) = match &self.body {
            Body::Tool(tool) => {
                let card = tool.agent_card();
                let (mode, facts) = card.as_ref().map_or_else(
                    || (items.tool_mode(&self.key, details), None),
                    |card| agents.display(&self.key, self.position, card.address),
                );
                (card, mode, facts)
            }
            Body::Compaction(_) => (
                None,
                items.tool_mode(&self.key, ToolDetails::Expanded),
                None,
            ),
            Body::User { .. }
            | Body::Assistant(_)
            | Body::Interrupted(_)
            | Body::Notice(..)
            | Body::Job(_)
            | Body::ModelError { .. }
            | Body::Retry { .. }
            | Body::TurnSummary => (None, ToolDetails::Expanded, None),
        };
        let inline_output = items.inline_output(&self.key);
        let cache_key = PreviewLayout {
            locale: ui(),
            width,
            mode,
            in_timeline: grouped,
            agent_revision: facts.map_or(0, |facts| facts.paint_revision),
            script_detail: items.script_detail(&self.key),
            inline_output: inline_output.map(details::InlineOutput::revision),
            retry_heading,
            retry_end,
            question_link,
            elapsed_seconds: match &self.body {
                Body::Compaction(entry) => entry.elapsed_seconds(),
                _ => None,
            },
        };
        if self
            .rendered
            .preview
            .as_ref()
            .is_none_or(|(stored, _)| *stored != cache_key)
        {
            let mut lines = match &self.body {
                Body::User {
                    source,
                    text,
                    steering,
                    ..
                } => {
                    if source.is_user() && !steering {
                        render_user(text, width)
                    } else if message::from_agent(source) {
                        message::render_markdown_record(
                            crate::text::input_heading(source, ui().shell_you()),
                            text,
                            width,
                        )
                    } else {
                        let title = if *steering && source.is_user() {
                            self.turn_number.map_or_else(
                                || ui().history_you_steer().to_owned(),
                                |number| ui().history_steer_turn(number.to_string()),
                            )
                        } else {
                            crate::text::input_label(source, ui().shell_you())
                        };
                        message::render_activity_record(&title, crate::theme::USER, text, width)
                    }
                }
                Body::Assistant(_) if cache_key.in_timeline && self.reasoning_only() => {
                    render_rows(
                        vec![Line::styled(
                            ui().history_show_thinking(),
                            ratatui::style::Style::new().fg(crate::theme::MUTED),
                        )],
                        width,
                        1,
                        body_inset(width),
                    )
                    .collect()
                }
                Body::Assistant(text) => preview::render_assistant(
                    &reply_text(text, self.reply_truncated),
                    !self.reasoning_preview.is_empty(),
                    matches!(self.key, Key::Preview(_)),
                    width,
                ),
                Body::Interrupted(text) if text.trim().is_empty() => {
                    message::render_compact_status(
                        &self.stop_title(message::interruption_title(width, true)),
                        WARNING,
                        width,
                    )
                }
                Body::Interrupted(text) => message::render_markdown_record(
                    Line::styled(
                        self.stop_title(ui().activity_interrupted()),
                        crate::theme::emphasis(WARNING),
                    ),
                    &reply_text(text, self.reply_truncated),
                    width,
                ),
                Body::Notice(NoticeKind::Stopped, _, _) if self.stop_source.is_some() => {
                    message::render_compact_status(
                        &self.stop_title(ui().history_stopped()),
                        MUTED,
                        width,
                    )
                }
                Body::Notice(NoticeKind::Interrupted, text, _) => {
                    message::render_execution_interruption(text, WARNING, width)
                }
                Body::Notice(NoticeKind::Question, text, _) => {
                    let (state, color) = if question_link == QuestionLink::Answered {
                        (ui().history_resolved(), ACCENT)
                    } else {
                        (ui().history_question(), WARNING)
                    };
                    message::render_question(state, self.owner.as_deref(), text, color, width, None)
                }
                Body::Notice(NoticeKind::Answer, text, color) => {
                    let state = ui().history_answered();
                    let title = self.turn_number.map_or_else(
                        || state.to_owned(),
                        |turn| format!("{state} · {}", ui().shell_turn(turn)),
                    );
                    let context = if question_link == QuestionLink::Detached {
                        self.question_origin.as_deref()
                    } else {
                        None
                    };
                    message::render_question(
                        &title,
                        self.owner.as_deref(),
                        text,
                        *color,
                        width,
                        context,
                    )
                }
                Body::Notice(title, text, color) => message::render_activity_record(
                    title.title(),
                    *color,
                    title.content(text),
                    width,
                ),
                Body::Job(job) => message::render_activity_record(
                    ui().history_job(),
                    job.color,
                    &job.text(),
                    width,
                ),
                Body::ModelError { .. } | Body::Retry { .. } => {
                    retry::render(&self.body, width, retry_heading, retry_end)
                        .expect("retry history or error body")
                }
                Body::Compaction(entry) => entry.render(
                    width,
                    mode == ToolDetails::Inspection,
                    cache_key.elapsed_seconds,
                ),
                Body::TurnSummary => Vec::new(),
                Body::Tool(tool) => card.as_ref().map_or_else(
                    || {
                        tool.render_question(
                            width,
                            mode,
                            self.owner.as_deref(),
                            question_link == QuestionLink::Recorded,
                        )
                        .unwrap_or_else(|| {
                            tool.render(
                                width,
                                mode,
                                cache_key.in_timeline,
                                cache_key.script_detail,
                                inline_output,
                            )
                        })
                    },
                    |card| card.render(width, mode, facts, cache_key.in_timeline),
                ),
            };
            if let Some(summary) = &self.turn_summary {
                let frame = crate::theme::CardFrame::timeline(width);
                if self.has_reply() && frame.bordered() {
                    if lines.last().is_some_and(|last| last.line.spans.is_empty()) {
                        lines.pop();
                    }
                    lines.extend(turn_summary::footer(summary, self.turn_number, &frame));
                } else if matches!(&self.body, Body::Interrupted(text) if text.trim().is_empty())
                    || matches!(&self.body, Body::Notice(NoticeKind::Interrupted, ..))
                {
                    let inset = body_inset(width);
                    lines.push(
                        turn_summary::inline(
                            summary,
                            self.turn_number,
                            width.saturating_sub(usize::from(inset)),
                        )
                        .indented(inset),
                    );
                } else {
                    let metrics =
                        turn_summary::inline(summary, self.turn_number, frame.content_width());
                    lines.push(metrics.framed(&frame));
                    lines.push(Row::plain(Line::default()));
                }
            }
            self.rendered.preview = Some((cache_key, lines));
        }
        (
            &self.key,
            &self.rendered.preview.as_ref().expect("rendered record").1,
            card.map(DetailRecord::Agent)
                .or_else(|| self.tool().map(DetailRecord::Tool))
                .or_else(|| match &self.body {
                    Body::Compaction(entry) => entry.summary().map(|summary| {
                        DetailRecord::Compaction(summary, mode == ToolDetails::Inspection)
                    }),
                    _ => None,
                })
                .or_else(|| {
                    (!self.reasoning_preview.is_empty())
                        .then_some(DetailRecord::Reasoning(&self.reasoning_preview))
                }),
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreviewLayout {
    locale: crate::i18n::Locale,
    width: usize,
    mode: ToolDetails,
    in_timeline: bool,
    agent_revision: u64,
    script_detail: Option<ScriptDetail>,
    inline_output: Option<(u64, u64)>,
    retry_heading: bool,
    retry_end: bool,
    question_link: QuestionLink,
    elapsed_seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuestionLink {
    None,
    Recorded,
    Detached,
    Answered,
}

fn body_inset(width: usize) -> u16 {
    if width >= MIN_TRANSCRIPT_INDENT_WIDTH {
        TRANSCRIPT_INDENT
    } else {
        0
    }
}

fn render_rows(
    lines: Vec<Line<'static>>,
    width: usize,
    limit: usize,
    inset: u16,
) -> impl Iterator<Item = Row> {
    wrap_bounded(lines, width.saturating_sub(usize::from(inset)), limit)
        .into_iter()
        .map(move |line| Row::plain(line).indented(inset))
}

fn capped(text: Option<&str>, bytes: usize) -> String {
    let text = text.unwrap_or_default();
    let cut = cap(text, bytes);
    let mut result = cut.to_owned();
    if cut.len() < text.len() {
        result.push_str(&limit_notice());
    }
    result
}

fn append_bounded(out: &mut String, text: &str, limit: usize) -> bool {
    let remaining = limit.saturating_sub(out.len());
    if remaining == 0 || text.is_empty() {
        return false;
    }
    let prefix = cap(text, remaining);
    out.push_str(prefix);
    if prefix.len() < text.len() {
        out.push_str(&limit_notice());
    }
    true
}

#[cfg(test)]
mod retry_history_tests;
#[cfg(test)]
mod rewound_tests;
#[cfg(test)]
mod tests;
