use crate::i18n::ui;
use crate::keys::Shortcut;
use kuku::util::search::{Query, Rank};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum CommandMenu {
    New,
    Resume,
    Messages,
    InputHistory,
    Rewind,
    Tree,
    Agents,
    Previous,
    Rename,
    Sidebar,
    Jobs,
    Compact,
    Model,
    Thinking,
    Speed,
    Fast,
    Ultrafast,
    StatusLine,
    Language,
    Notifications,
    Permissions,
    Memory,
    Save,
    Values,
    Server,
    Restart,
    Help,
    Quit,
}

impl CommandMenu {
    pub(crate) const ALL: &[Self] = &[
        Self::New,
        Self::Resume,
        Self::Messages,
        Self::InputHistory,
        Self::Rewind,
        Self::Tree,
        Self::Agents,
        Self::Previous,
        Self::Rename,
        Self::Sidebar,
        Self::Jobs,
        Self::Compact,
        Self::Model,
        Self::Thinking,
        Self::Speed,
        Self::Fast,
        Self::Ultrafast,
        Self::StatusLine,
        Self::Language,
        Self::Notifications,
        Self::Permissions,
        Self::Memory,
        Self::Save,
        Self::Values,
        Self::Server,
        Self::Restart,
        Self::Help,
        Self::Quit,
    ];

    pub(crate) fn listed(self) -> bool {
        !matches!(self, Self::Rewind | Self::Tree)
    }

    pub(crate) fn name(self) -> &'static str {
        self.spec().0
    }

    pub(crate) fn description(self) -> String {
        let (_, _, description, shortcut) = self.spec();
        shortcut.map_or_else(
            || description.to_owned(),
            |shortcut| format!("{description} · {}", shortcut.label),
        )
    }

    pub(super) fn rank(self, query: &Query) -> Option<Rank> {
        self.names()
            .filter_map(|name| query.rank_lowercase(name))
            .min()
    }

    fn names(self) -> impl Iterator<Item = &'static str> {
        let (name, aliases, _, _) = self.spec();
        std::iter::once(name).chain(aliases.iter().copied())
    }

    fn spec(
        self,
    ) -> (
        &'static str,
        &'static [&'static str],
        &'static str,
        Option<Shortcut>,
    ) {
        match self {
            Self::New => ("new", &["new-session"], ui().cmd_new(), None),
            Self::Resume => ("resume", &["sessions"], ui().cmd_resume(), None),
            Self::InputHistory => ("input-history", &[], ui().cmd_input_history(), None),
            Self::Messages => ("messages", &[], ui().cmd_messages(), None),
            Self::Rewind => ("rewind", &["backtrack"], ui().cmd_rewind(), None),
            Self::Tree => ("tree", &["jump"], ui().cmd_tree(), None),
            Self::Agents => ("agents", &["agent", "subagents"], ui().cmd_agents(), None),
            Self::Previous => ("previous", &[], ui().cmd_previous(), None),
            Self::Rename => ("rename", &[], ui().cmd_rename(), None),
            Self::Sidebar => ("sidebar", &[], ui().cmd_sidebar(), None),
            Self::Jobs => ("jobs", &["job", "ps"], ui().jobs_title(), None),
            Self::Compact => (
                "compact",
                &["compress", "summarize"],
                ui().cmd_compact(),
                None,
            ),
            Self::Model => (
                "model",
                &["models"],
                ui().cmd_model(),
                Some(Shortcut::MODEL),
            ),
            Self::Thinking => (
                "thinking",
                &["think", "effort"],
                ui().cmd_thinking(),
                Some(Shortcut::CYCLE_THINKING),
            ),
            Self::Speed => ("service-tier", &["speed", "tier"], ui().cmd_speed(), None),
            Self::Fast => ("fast", &[], ui().cmd_fast(), None),
            Self::Ultrafast => (
                "ultrafast",
                &["ultra", "ultrfast"],
                ui().cmd_ultrafast(),
                None,
            ),
            Self::StatusLine => ("statusline", &["status-line"], ui().cmd_statusline(), None),
            Self::Language => (
                "language",
                &["语言"],
                "语言 / Language · 简体中文 · English",
                None,
            ),
            Self::Notifications => (
                "notifications",
                &["notify", "sound"],
                ui().cmd_notifications(),
                None,
            ),
            Self::Permissions => (
                "permissions",
                &["perm", "permission"],
                ui().cmd_permissions(),
                None,
            ),
            Self::Memory => ("memory", &[], ui().cmd_memory(), None),
            Self::Save => ("save", &["save-value"], ui().cmd_save(), None),
            Self::Values => (
                "values",
                &["value", "saved-values"],
                ui().cmd_values(),
                None,
            ),
            Self::Server => ("server", &["service"], ui().cmd_server(), None),
            Self::Restart => ("restart", &["restart-service"], ui().cmd_restart(), None),
            Self::Help => ("help", &["hotkeys"], ui().cmd_help(), None),
            Self::Quit => ("quit", &["exit", "q"], ui().cmd_quit(), None),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CommandInput<'a> {
    pub(crate) name: &'a str,
    pub(crate) arguments: &'a str,
    text: &'a str,
}

impl<'a> CommandInput<'a> {
    pub(crate) fn draft(text: &'a str) -> Option<Self> {
        if text.contains(['\r', '\n']) {
            return None;
        }
        let text = text.trim_start();
        text.starts_with('/').then(|| Self::query(text))
    }

    pub(crate) fn query(text: &'a str) -> Self {
        let text = text.trim_start();
        let text = text.strip_prefix('/').unwrap_or(text);
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        Self {
            name: &text[..end],
            arguments: &text[end..],
            text,
        }
    }

    pub(crate) fn text(self) -> &'a str {
        self.text
    }

    pub(crate) fn skill_query(self) -> &'a str {
        let text = self.text.trim_start_matches('/');
        match text.split_once(':') {
            Some((prefix, name)) if prefix.eq_ignore_ascii_case("skill") => name,
            _ => text,
        }
    }

    pub(crate) fn command(self) -> Option<CommandMenu> {
        CommandMenu::ALL
            .iter()
            .copied()
            .find(|command| command.names().any(|name| name == self.name))
    }

    pub(crate) fn complete(self, command: CommandMenu) -> String {
        format!(
            "/{}{args}",
            command.name(),
            args = self.arguments_for(command)
        )
    }

    pub(crate) fn arguments_for(self, command: CommandMenu) -> &'a str {
        if command.rank(&Query::new(self.name)).is_some() {
            self.arguments
        } else {
            ""
        }
    }
}
