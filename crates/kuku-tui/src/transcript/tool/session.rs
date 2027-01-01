use crate::i18n::ui;
use serde_json::Value;

use crate::text::{cap, shorten, single_line};

const MAX_LABEL_BYTES: usize = 200;
const MAX_AGENTS_SCANNED: usize = 256;
const MAX_AGENTS_SHOWN: usize = 3;
const MAX_EVENT_ROWS: usize = 128;

#[derive(Debug, Clone)]
pub(super) enum Observation {
    Agents {
        count: usize,
        attention: usize,
        shown: Vec<AgentFact>,
        participants: Vec<String>,
    },
    Query {
        count: usize,
        counts: [usize; EventKind::ALL.len()],
        truncated: bool,
    },
}

impl Observation {
    pub(super) fn from_result(structured: &Value, truncated: bool) -> Option<Self> {
        if let Some(events) = structured.get("items").and_then(Value::as_array) {
            let mut counts = [0; EventKind::ALL.len()];
            for event in events.iter().take(MAX_EVENT_ROWS) {
                if let Some(kind) = event
                    .get("kind")
                    .or_else(|| event.get("role"))
                    .and_then(Value::as_str)
                {
                    counts[EventKind::parse(kind) as usize] += 1;
                }
            }
            return Some(Self::Query {
                count: events.len(),
                counts,
                truncated,
            });
        }
        listing(structured)
    }

    pub(super) fn attention(&self) -> bool {
        match self {
            Self::Agents { attention, .. } => *attention > 0,
            Self::Query { counts, .. } => {
                counts[EventKind::Error as usize] + counts[EventKind::Retry as usize] > 0
            }
        }
    }

    pub(super) fn caption(&self) -> String {
        let t = ui();
        match self {
            Self::Agents {
                count, attention, ..
            } => {
                let label = if *count == 1 {
                    t.tool_single_agent().to_owned()
                } else {
                    t.tool_agents(*count)
                };
                if *attention == 0 {
                    return label;
                }
                let count = if *count > MAX_AGENTS_SCANNED {
                    format!("{attention}+")
                } else {
                    attention.to_string()
                };
                t.tool_agent_attention(label, count)
            }
            Self::Query {
                count,
                counts,
                truncated,
            } => {
                let mut label = if *count == 1 {
                    t.tool_event().to_owned()
                } else {
                    t.tool_query_count(*count)
                };
                if *truncated || counts.iter().sum::<usize>() != *count {
                    label.push_str(" · ");
                    label.push_str(t.tool_truncated());
                }
                label
            }
        }
    }

    pub(super) fn detail(&self) -> String {
        match self {
            Self::Agents { count, shown, .. } => {
                let mut detail = shown.iter().map(AgentFact::label).collect::<Vec<_>>();
                if *count > shown.len() {
                    detail.push(ui().service_more(count - shown.len()));
                }
                detail.join(" · ")
            }
            Self::Query { counts, .. } => EventKind::ALL
                .into_iter()
                .zip(*counts)
                .filter(|&(_, n)| n > 0)
                .map(|(kind, n)| format!("{n} {}", kind.label(n)))
                .collect::<Vec<_>>()
                .join(" · "),
        }
    }

    pub(super) fn checks_delegation(&self, sender: &str, recipient: &str) -> bool {
        matches!(self,Self::Agents{attention:0,participants,..} if participants.iter().any(|name|name==recipient) && participants.iter().all(|name|name==sender||name==recipient))
    }

    pub(super) fn single_agent(&self) -> Option<String> {
        matches!(self, Self::Agents { count: 1, .. }).then(|| self.detail())
    }

    pub(super) fn is_for(&self, tool: &str) -> bool {
        matches!(
            (self, tool),
            (Self::Agents { .. }, "list_agents") | (Self::Query { .. }, "query_session")
        )
    }
}

pub(super) fn is_session_read(tool: &str) -> bool {
    matches!(tool, "list_agents" | "query_session")
}

fn listing(page: &Value) -> Option<Observation> {
    let agents = page.get("agents")?.as_array()?;
    let mut shown = Vec::new();
    let mut attention = 0;
    for entry in agents.iter().take(MAX_AGENTS_SCANNED) {
        let address = entry["address"]
            .as_str()
            .filter(|address| !address.is_empty())?;
        let state = AgentState::at_check(entry);
        let needs_reply = entry["needs_reply"] == true;
        attention += usize::from(needs_reply || state.needs_attention());
        let priority = state.priority(needs_reply);
        let rank = shown.partition_point(|agent: &AgentFact| {
            agent.state.priority(agent.needs_reply) <= priority
        });
        if rank < MAX_AGENTS_SHOWN {
            shown.insert(
                rank,
                AgentFact {
                    address: clip(address, 22),
                    state,
                    needs_reply,
                    queued: entry["pending_inputs"].as_u64().unwrap_or_default(),
                },
            );
            shown.truncate(MAX_AGENTS_SHOWN);
        }
    }
    Some(Observation::Agents {
        count: agents.len(),
        attention,
        shown,
        participants: if agents.len() <= 2 && page["has_more"] == false {
            agents
                .iter()
                .filter_map(|agent| agent["address"].as_str().map(str::to_owned))
                .collect()
        } else {
            Vec::new()
        },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AgentState {
    Approval,
    Waiting,
    Interrupted,
    Stopped,
    Failed,
    Running,
    Idle,
    Unknown,
}

impl AgentState {
    fn at_check(value: &Value) -> Self {
        if value["needs_approval"] == true {
            return Self::Approval;
        }
        match value["status"].as_str() {
            Some("waiting") => Self::Waiting,
            Some("interrupted") => Self::Interrupted,
            Some("stopped") => Self::Stopped,
            Some("running") => Self::Running,
            Some("idle") if has_text(&value["last_error"]) => Self::Failed,
            Some("idle") => Self::Idle,
            _ => Self::Unknown,
        }
    }

    // Keep approvals and questions visible in the bounded preview, even
    // when the Agent is still working on an independent step.
    fn priority(self, needs_reply: bool) -> (bool, bool, Self) {
        (self != Self::Approval, !needs_reply, self)
    }

    fn needs_attention(self) -> bool {
        matches!(
            self,
            Self::Approval | Self::Waiting | Self::Interrupted | Self::Stopped | Self::Failed
        )
    }

    fn label(self) -> &'static str {
        match self {
            Self::Approval => ui().shell_waiting_approval(),
            Self::Waiting => ui().activity_waiting(),
            Self::Interrupted => ui().activity_interrupted(),
            Self::Stopped => ui().activity_stopped(),
            Self::Failed => ui().tool_failed(),
            Self::Running => ui().activity_running(),
            Self::Idle => ui().tool_idle(),
            Self::Unknown => ui().tool_unknown(),
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct AgentFact {
    address: String,
    state: AgentState,
    needs_reply: bool,
    queued: u64,
}

impl AgentFact {
    fn label(&self) -> String {
        let mut facts = match (self.state, self.needs_reply) {
            (AgentState::Waiting, true) => ui().tool_reply().to_owned(),
            (AgentState::Approval, _) | (_, false) => self.state.label().to_owned(),
            (_, true) => format!("{}, {}", self.state.label(), ui().service_question()),
        };
        if self.queued > 0 {
            facts.push_str(&format!(", {}", ui().shell_queue(self.queued)));
        }
        format!("{} ({facts})", self.address)
    }
}

fn has_text(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.is_empty())
}

impl EventKind {
    fn parse(kind: &str) -> Self {
        match kind {
            "model.recovery" | "runtime.model_retry" => EventKind::Retry,
            "model.error" => EventKind::Error,
            "user" | "agent" => EventKind::Message,
            "assistant" => EventKind::Model,
            "tool_call" | "tool_result" => EventKind::Tool,
            value if value.starts_with("message.") => EventKind::Message,
            value if value.starts_with("model.") => EventKind::Model,
            value if value.starts_with("tool.") => EventKind::Tool,
            value if value.starts_with("permission.") => EventKind::Permission,
            value if value.starts_with("turn.") => EventKind::Turn,
            _ => EventKind::Other,
        }
    }
}

#[derive(Clone, Copy)]
enum EventKind {
    Error,
    Retry,
    Message,
    Model,
    Tool,
    Permission,
    Turn,
    Other,
}

impl EventKind {
    const ALL: [Self; 8] = [
        Self::Error,
        Self::Retry,
        Self::Message,
        Self::Model,
        Self::Tool,
        Self::Permission,
        Self::Turn,
        Self::Other,
    ];

    fn label(self, count: usize) -> &'static str {
        match (self, count == 1) {
            (Self::Error, true) => ui().tool_model_error(),
            (Self::Error, false) => ui().tool_model_errors(),
            (Self::Retry, true) => ui().tool_retry(),
            (Self::Retry, false) => ui().tool_retries(),
            (Self::Message, true) => ui().tool_message(),
            (Self::Message, false) => ui().tool_messages(),
            (Self::Model, true) => ui().tool_model_event(),
            (Self::Model, false) => ui().tool_model_events(),
            (Self::Tool, true) => ui().tool_tool_event(),
            (Self::Tool, false) => ui().tool_tool_events(),
            (Self::Permission, true) => ui().tool_permission_event(),
            (Self::Permission, false) => ui().tool_permission_events(),
            (Self::Turn, true) => ui().tool_turn_event(),
            (Self::Turn, false) => ui().tool_turn_events(),
            (Self::Other, _) => ui().tool_other(),
        }
    }
}

pub(super) fn query_target(args: &Value) -> String {
    let mut terms = Vec::new();
    if let Some(address) = args["conversation"]
        .as_str()
        .filter(|value| !value.is_empty())
    {
        terms.push(format!("Agent {}", clip(address, 22)));
    }
    if let Some(id) = args["event_id"].as_u64() {
        terms.push(format!("#{id}"));
    }
    if let Some(view) = args["view"].as_str() {
        terms.push(match view {
            "user" => ui().tool_user().to_owned(),
            "assistant" => ui().tool_assistant().to_owned(),
            "tools" => ui().tool_tool_events().to_owned(),
            other => clip(other, 22),
        });
    }
    if let Some(kind) = args["kind"].as_str().filter(|value| !value.is_empty()) {
        let label = match kind {
            "message.user" => ui().tool_messages().to_owned(),
            "tool.call" => ui().tool_calls().to_owned(),
            "tool.result" => ui().tool_results().to_owned(),
            "model.response" => ui().tool_replies().to_owned(),
            "model.error" => ui().tool_errors().to_owned(),
            other => ui().tool_kind(clip(other, 22)),
        };
        terms.push(label);
    }
    if let Some(term) = args["search"].as_str().filter(|value| !value.is_empty()) {
        terms.push(ui().tool_search_term(clip(term, 26)));
    }
    if let Some(search) = args["search"].as_array() {
        let phrase = search
            .iter()
            .take(8)
            .filter_map(Value::as_str)
            .map(|term| clip(term, 26))
            .collect::<Vec<_>>()
            .join(" · ");
        terms.push(ui().tool_search_term(clip(&phrase, 64)));
    }
    if let Some(after) = args["after"].as_u64().filter(|&after| after > 0) {
        terms.push(ui().tool_after(after.to_string()));
    }
    terms.join(" · ")
}

fn clip(text: &str, cells: usize) -> String {
    shorten(&single_line(cap(text, MAX_LABEL_BYTES)), cells)
}
