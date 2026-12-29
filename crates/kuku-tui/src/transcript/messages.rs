use crate::i18n::ui;
use crate::jobs::Selection;
use crate::text::{shorten, single_line};

use super::{Anchor, AnchorLine, AssistantView, Body, DetailKey, Reading, ToolView, Transcript};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum MessageId {
    Event(u64),
    Tool { turn: Option<u64>, call_id: String },
}

impl MessageId {
    fn from_key(key: &super::Key) -> Option<Self> {
        match key {
            super::Key::Event(id) => Some(Self::Event(*id)),
            super::Key::Tool { turn, id } => Some(Self::Tool {
                turn: *turn,
                call_id: id.clone(),
            }),
            super::Key::Preview(_) | super::Key::RewindGroup(_) | super::Key::Compaction(_) => None,
        }
    }

    fn key(&self) -> super::Key {
        match self {
            Self::Event(id) => super::Key::Event(*id),
            Self::Tool { turn, call_id } => super::Key::Tool {
                turn: *turn,
                id: call_id.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SelectedMessage {
    pub(crate) kind: MessageKind,
    pub(crate) selection: Selection,
    pub(crate) id: MessageId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MessageKind {
    User,
    Assistant,
    Agent,
    Tool,
}

impl MessageKind {
    fn input(source: &kuku_client::InputSource) -> Self {
        if super::message::from_agent(source) {
            Self::Agent
        } else {
            Self::User
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MessageEntry {
    pub(crate) kind: MessageKind,
    pub(crate) id: MessageId,
    pub(crate) label: String,
    pub(crate) detail: String,
}

#[derive(Debug, Clone)]
pub(crate) struct MessageInfo {
    pub(crate) kind: MessageKind,
    pub(crate) copy_text: String,
    pub(crate) fetch_source: bool,
    pub(crate) editable_event: Option<u64>,
    pub(crate) thinking: Option<DetailKey>,
    pub(crate) expandable: Option<DetailKey>,
    pub(crate) outputs: Vec<ToolView>,
}

impl Transcript {
    pub(crate) fn message_entries<'a>(
        &'a self,
        agent: &'a str,
    ) -> impl Iterator<Item = MessageEntry> + 'a {
        let window = self
            .reading
            .as_ref()
            .map_or(&self.recent, |reading| &reading.window);
        window.records.iter().rev().filter_map(move |record| {
            if record.owner.as_deref() != Some(agent) || !record.visible() {
                return None;
            }
            let id = MessageId::from_key(&record.key)?;
            let (kind, label, detail) = match &record.body {
                Body::User {
                    source,
                    text,
                    steering,
                    ..
                } => {
                    use kuku_client::InputSource;
                    let label = match source {
                        InputSource::Result { agent, .. } => format!(
                            "@{} · {}",
                            single_line(agent),
                            ui().history_delegation_result()
                        ),
                        InputSource::Delegation { agent, .. } => {
                            format!("@{} · {}", single_line(agent), ui().history_task())
                        }
                        InputSource::Agent(agent) => format!("@{}", single_line(agent)),
                        _ => crate::text::input_label(
                            source,
                            if *steering {
                                ui().history_steer()
                            } else {
                                ui().history_user()
                            },
                        ),
                    };
                    let kind = MessageKind::input(source);
                    let detail = if kind == MessageKind::Agent {
                        crate::markup::excerpt(text)
                    } else {
                        single_line(crate::text::cap(text, 768))
                    };
                    (kind, label, detail)
                }
                Body::Interrupted(text) if text.trim().is_empty() => return None,
                Body::Assistant(text) | Body::Interrupted(text) => {
                    let detail = if text.is_empty() {
                        ui().history_thinking_available().to_owned()
                    } else {
                        crate::markup::excerpt(text)
                    };
                    (
                        MessageKind::Assistant,
                        ui().history_assistant().into(),
                        detail,
                    )
                }
                Body::Tool(tool) => {
                    let label = if tool.name().is_empty() {
                        ui().actions_tool().to_owned()
                    } else {
                        ui().history_tool_name(tool.name())
                    };
                    let detail = if let Some(card) = tool.agent_card() {
                        format!("@{}  {}", single_line(card.address), card.choice_summary())
                    } else {
                        tool.choice_summary()
                    };
                    (MessageKind::Tool, label, detail)
                }
                Body::Job(job) => (MessageKind::Tool, job.label(), job.text()),
                Body::Notice(..)
                | Body::ModelError { .. }
                | Body::Retry { .. }
                | Body::Compaction(_)
                | Body::TurnSummary => return None,
            };
            let turn = record
                .turn_number
                .or(record.turn)
                .map_or_else(String::new, |turn| format!(" · {}", ui().shell_turn(turn)));
            let label = format!("{label}{turn}");
            let detail = shorten(&single_line(&detail), 96);
            Some(MessageEntry {
                id,
                kind,
                label,
                detail,
            })
        })
    }

    pub(crate) fn message_info(&self, id: &MessageId, agent: &str) -> Option<MessageInfo> {
        let key = id.key();
        let window = self
            .reading
            .as_ref()
            .map_or(&self.recent, |reading| &reading.window);
        let record = window.records.iter().find(|record| {
            record.key == key && record.owner.as_deref() == Some(agent) && record.visible()
        })?;
        let (kind, copy_text, outputs, fetch_source) = match &record.body {
            Body::User {
                text,
                source,
                values,
                ..
            } => {
                let outputs = values
                    .iter()
                    .map(|value| ToolView {
                        name: value.id.clone(),
                        summary: ui().history_bytes(value.bytes),
                        output_id: Some(value.id.clone()),
                        output_range: Some(value.offset..value.offset.saturating_add(value.bytes)),
                        ..ToolView::default()
                    })
                    .collect();
                (MessageKind::input(source), text.clone(), outputs, false)
            }
            Body::Assistant(text) => (
                MessageKind::Assistant,
                text.clone(),
                Vec::new(),
                record.reply_truncated,
            ),
            Body::Interrupted(text) if text.trim().is_empty() => return None,
            Body::Interrupted(text) => (MessageKind::Assistant, text.clone(), Vec::new(), false),
            Body::Tool(tool) => {
                let view = tool.view();
                let text = if view.details.is_empty() {
                    view.summary.clone()
                } else {
                    view.details.clone()
                };
                let mut outputs = tool.output_views();
                let duplicate = view.output_id.is_some()
                    && outputs.iter().any(|output| {
                        output.output_id == view.output_id
                            && output.output_range == view.output_range
                    });
                if view.has_full_output() && !duplicate {
                    outputs.insert(0, tool.format_output(view));
                }
                (MessageKind::Tool, text, outputs, false)
            }
            Body::Job(job) => (
                MessageKind::Tool,
                format!("{}\n{}", job.label(), job.evidence()),
                job.output().into_iter().collect(),
                false,
            ),
            Body::Notice(..)
            | Body::ModelError { .. }
            | Body::Retry { .. }
            | Body::Compaction(_)
            | Body::TurnSummary => return None,
        };
        let (thinking, expandable) = self.message_action_keys(record);
        Some(MessageInfo {
            kind,
            editable_event: record.editable_user_event(),
            fetch_source,
            copy_text,
            thinking,
            expandable,
            outputs,
        })
    }

    pub(crate) fn reveal_message(&mut self, id: &MessageId, agent: &str) -> bool {
        let key = id.key();
        if self.message_info(id, agent).is_none() {
            return false;
        }
        if let Some(reading) = &mut self.reading {
            reading.anchor = Anchor {
                key,
                line: AnchorLine::Body(0),
            };
            reading.manual = true;
            return true;
        }
        self.reading = Some(Reading {
            window: self.recent.reading_copy(),
            anchor: Anchor {
                key,
                line: AnchorLine::Body(0),
            },
            newer: None,
            rebase_after_page: false,
            visible_through: None,
            unseen: false,
            manual: true,
        });
        true
    }

    pub(crate) fn has_assistant_message(&self, id: u64, agent: &str) -> bool {
        let key = super::Key::Event(id);
        let window = self
            .reading
            .as_ref()
            .map_or(&self.recent, |reading| &reading.window);
        window.records.iter().any(|record| {
            record.key == key
                && record.owner.as_deref() == Some(agent)
                && matches!(&record.body, Body::Assistant(_))
        })
    }

    pub(crate) fn toggle_message_source(&mut self, id: &MessageId, agent: &str) -> Option<bool> {
        let MessageId::Event(event_id) = id else {
            return None;
        };
        if !self
            .message_info(id, agent)
            .is_some_and(|message| message.kind == MessageKind::Assistant)
        {
            return None;
        }
        self.assistant_view = if self.assistant_view == AssistantView::MessageSource(*event_id) {
            AssistantView::Preview
        } else {
            AssistantView::MessageSource(*event_id)
        };
        Some(self.assistant_view == AssistantView::MessageSource(*event_id))
    }

    pub(crate) fn show_message_preview(&mut self, id: &MessageId) {
        let MessageId::Event(event_id) = id else {
            return;
        };
        if self.assistant_view == AssistantView::MessageSource(*event_id) {
            self.assistant_view = AssistantView::Preview;
        }
    }

    #[cfg(test)]
    pub(crate) fn toggle_source(&mut self) -> bool {
        self.assistant_view = match self.assistant_view {
            AssistantView::Preview => AssistantView::Source,
            AssistantView::Source => AssistantView::Preview,
            AssistantView::MessageSource(_) => AssistantView::Source,
        };
        self.assistant_view == AssistantView::Source
    }

    #[cfg(test)]
    pub(crate) fn tools(&self) -> Vec<ToolView> {
        let window = self
            .reading
            .as_ref()
            .map_or(&self.recent, |reading| &reading.window);
        window
            .records
            .iter()
            .rev()
            .filter_map(|record| match &record.body {
                Body::Tool(tool) => Some(tool.view()),
                Body::User { .. }
                | Body::Assistant(_)
                | Body::Interrupted(_)
                | Body::Notice(..)
                | Body::Job(_)
                | Body::ModelError { .. }
                | Body::Retry { .. }
                | Body::Compaction(_)
                | Body::TurnSummary => None,
            })
            .collect()
    }
}
