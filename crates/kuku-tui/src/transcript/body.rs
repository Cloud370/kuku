use crate::i18n::ui;
use kuku_client::RetryMetadata;
use ratatui::style::Color;

use super::compaction::Compaction;
use super::job::JobNotice;
use super::tool::Tool;

#[derive(Debug, Clone)]
pub(super) enum Body {
    User {
        source: kuku_client::InputSource,
        values: Vec<kuku_client::OutputReference>,
        steering: bool,
        text: String,
    },
    Assistant(String),
    Interrupted(String),
    Notice(NoticeKind, String, Color),
    Job(JobNotice),
    ModelError {
        code: Option<String>,
        diagnostic: String,
        retry_message: Option<String>,
        request_id: Option<String>,
        reply_interrupted: bool,
    },
    Retry {
        metadata: RetryMetadata,
        include_detail: bool,
    },
    Compaction(Compaction),
    TurnSummary,
    Tool(Box<Tool>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoticeKind {
    Catalog,
    Question,
    Answer,
    Permission,
    Decision(Option<bool>),
    Interrupted,
    Stopped,
}

impl NoticeKind {
    pub(super) fn title(self) -> &'static str {
        let t = ui();
        match self {
            Self::Catalog => t.history_catalog_changed(),
            Self::Question => t.history_question(),
            Self::Answer => t.history_answered(),
            Self::Permission => t.history_permission(),
            Self::Decision(_) => t.history_decision(),
            Self::Interrupted => t.history_interrupted(),
            Self::Stopped => t.history_stopped(),
        }
    }

    pub(super) fn content(self, text: &str) -> &str {
        let t = ui();
        match self {
            Self::Decision(Some(true)) => t.history_allowed(),
            Self::Decision(Some(false)) => t.history_denied(),
            Self::Decision(None) => t.history_recorded(),
            _ => text,
        }
    }
}
