//! Borrow tool identities from the journal without copying arguments or definitions.
//! Submission, preparation and dispatch are separate evidence. Only a result
//! confirms completion.

use serde_json::Value;

pub(crate) const SUBMITTED: &str = "runtime.tool_batch_submitted";
pub(crate) const PREPARED: &str = "runtime.tool_prepared";
pub(crate) const DISPATCHED: &str = "runtime.tool_dispatched";

pub(crate) struct ToolFact<'a> {
    pub agent: &'a str,
    pub turn: u64,
    pub phase: ToolPhase<'a>,
}

pub(crate) enum ToolPhase<'a> {
    Submitted,
    Prepared { id: &'a str },
    Dispatched { id: &'a str, tool: &'a str },
}

impl<'a> ToolFact<'a> {
    pub(crate) fn call_id(&self) -> Option<&'a str> {
        match self.phase {
            ToolPhase::Prepared { id } | ToolPhase::Dispatched { id, .. } => Some(id),
            ToolPhase::Submitted => None,
        }
    }

    pub(crate) fn read(value: &'a Value) -> Option<Self> {
        let name = |key: &str| value[key].as_str().filter(|s| !s.is_empty());
        let phase = match value["kind"].as_str()? {
            SUBMITTED => ToolPhase::Submitted,
            PREPARED => ToolPhase::Prepared {
                id: name("tool_call_id")?,
            },
            DISPATCHED => ToolPhase::Dispatched {
                id: name("tool_call_id")?,
                tool: name("tool")?,
            },
            _ => return None,
        };
        Some(Self {
            agent: name("agent")?,
            turn: value["turn"].as_u64().filter(|turn| *turn != 0)?,
            phase,
        })
    }
}
