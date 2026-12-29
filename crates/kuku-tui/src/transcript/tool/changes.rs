//! Index only durable file results. Script return values, progress and raw
//! output are data, even if they look exactly like an operation receipt.
use kuku_client::{
    FileCommitState, FileMutationKind, WorkspaceScriptActionFacts, WorkspaceScriptActionStatus,
};

use super::{FileChange, State, ToolView, script};
use crate::i18n::ui;
use crate::text::single_line;
use crate::transcript::{Transcript, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ChangeId {
    pub(crate) event: u64,
    pub(crate) action: Option<usize>,
}

pub(crate) struct RecordedChange<'a> {
    pub(crate) id: ChangeId,
    pub(crate) path: &'a str,
    pub(crate) tool: &'static str,
    turn: Option<u64>,
    source: Source<'a>,
}

enum Source<'a> {
    Native(&'a FileChange),
    Script(&'a WorkspaceScriptActionFacts),
}

impl<'a> RecordedChange<'a> {
    fn script(
        event: u64,
        turn: Option<u64>,
        index: usize,
        action: &'a WorkspaceScriptActionFacts,
    ) -> Option<Self> {
        // A later exception or cancellation cannot undo an earlier committed
        // host action. Check each action independently.
        if action.status != WorkspaceScriptActionStatus::Ok {
            return None;
        }
        let facts = script::changed_file(action)?;
        let tool = match facts.kind {
            FileMutationKind::FileWrite => "write_file",
            FileMutationKind::FileEdit => "edit_file",
            FileMutationKind::FileRemove => "remove_file",
        };
        if facts.commit_state != FileCommitState::Committed
            || facts.path.is_empty()
            || tool != action.tool.name()
        {
            return None;
        }
        Some(Self {
            id: ChangeId {
                event,
                action: Some(index),
            },
            path: action.result["path"].as_str()?,
            tool,
            turn,
            source: Source::Script(action),
        })
    }

    pub(crate) fn view(self, agent: &str) -> Option<ToolView> {
        let (mut view, source) = match self.source {
            Source::Native(change) => (change.clone().view(self.path), self.tool.to_owned()),
            Source::Script(action) => (
                script::file_change_view(action)?,
                format!("run_js · {} · {}", single_line(&action.id), self.tool),
            ),
        };
        let turn = self
            .turn
            .map_or_else(String::new, |turn| format!(" · {}", ui().shell_turn(turn)));
        view.evidence = format!(
            "@{}{turn} · {source} · #{}",
            single_line(agent),
            self.id.event
        );
        Some(view)
    }
}

impl Transcript {
    fn older_changes(&self) -> Option<&Window> {
        let window = &self.reading.as_ref()?.window;
        (window.history_revision != self.recent.history_revision).then_some(window)
    }

    pub(crate) fn change_revision(&self) -> [u64; 2] {
        [
            self.recent.history_revision,
            self.older_changes()
                .map_or(0, |window| window.history_revision),
        ]
    }

    pub(crate) fn recorded_changes<'a>(
        &'a self,
        agent: &'a str,
        event: Option<u64>,
    ) -> impl Iterator<Item = RecordedChange<'a>> {
        self.recent
            .records
            .iter()
            .chain(
                self.older_changes()
                    .into_iter()
                    .flat_map(|window| &window.records),
            )
            .filter(move |record| {
                record.owner.as_deref() == Some(agent)
                    && event.is_none_or(|id| record.position == Some(id))
            })
            .filter_map(|record| {
                let tool = record.tool()?;
                let State::Recorded(result) = &tool.state else {
                    return None;
                };
                Some((
                    record.position?,
                    record.turn_number.or(record.turn),
                    tool,
                    result,
                ))
            })
            .flat_map(|(event, turn, tool, result)| {
                let native = tool
                    .file_change()
                    .filter(|change| {
                        result.status == "ok"
                            && change.commit_state == Some(FileCommitState::Committed)
                            && !result.invocation.is_empty()
                    })
                    .map(|change| RecordedChange {
                        id: ChangeId {
                            event,
                            action: None,
                        },
                        path: result.invocation.as_str(),
                        tool: change.tool(),
                        turn,
                        source: Source::Native(change),
                    });
                let actions = result
                    .script
                    .as_ref()
                    .filter(|_| tool.name() == "run_js")
                    .into_iter()
                    .flat_map(|script| script.facts.actions.iter().enumerate())
                    .filter_map(move |(index, action)| {
                        RecordedChange::script(event, turn, index, action)
                    });
                native.into_iter().chain(actions)
            })
    }
}
