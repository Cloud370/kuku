use crate::i18n::ui;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind};
use kuku::util::search::Rank;
use kuku_client::Timing;

use crate::app::{App, Modal, Notice};
use crate::keys::Shortcut;
use crate::menu::{Choice, CommandInput, CommandMenu, PickerKind};

use super::is_text;

enum Invocation {
    Command(CommandMenu),
    RestoreContext,
    CancelJob(String),
    Speed(String),
    Permission(kuku_client::PermissionMode),
}

impl Invocation {
    fn parse(command: CommandMenu, arguments: &str) -> Result<Self, String> {
        let mut words = arguments.split_whitespace();
        let Some(operation) = words.next() else {
            return Ok(Self::Command(command));
        };
        if command == CommandMenu::Permissions {
            if let Some(mode) = crate::app::permissions::parse_mode(operation)
                && words.next().is_none()
            {
                return Ok(Self::Permission(mode));
            }
            return Err(ui().usage_permissions().into());
        }
        if command == CommandMenu::Speed {
            return if words.next().is_none() && crate::setup::service_tier::valid_tier(operation) {
                Ok(Self::Speed(operation.into()))
            } else {
                Err(ui().usage_speed().into())
            };
        }
        if command == CommandMenu::Compact {
            return match (operation, words.next()) {
                ("undo", None) => Ok(Self::RestoreContext),
                ("retry", None) => Ok(Self::Command(CommandMenu::Compact)),
                _ => Err(ui().usage_compact().into()),
            };
        }
        if command != CommandMenu::Jobs {
            return Err(ui().actions_use(command.name()));
        }
        match (operation, words.next(), words.next()) {
            ("cancel", Some(id), None) => Ok(Self::CancelJob(id.into())),
            _ => Err(ui().usage_jobs().into()),
        }
    }
}

impl App {
    pub(crate) fn command_menu(&mut self) {
        self.picker(PickerKind::Commands, Choice::commands())
            .query
            .set_text("/".into());
        self.search(true);
    }

    pub(super) fn submit_composer(&mut self, timing: Timing) {
        if self.pane().original_message().is_some() {
            self.send(timing);
            return;
        }
        if self.bare_exit_draft() {
            self.modal = Some(Modal::ExitConfirmation);
            return;
        }
        let text = self.pane().draft.text();
        let Some((input, command)) = CommandInput::draft(text)
            .and_then(|input| input.command().map(|command| (input, command)))
            .filter(|(input, command)| {
                matches!(
                    command,
                    CommandMenu::Jobs
                        | CommandMenu::Compact
                        | CommandMenu::Speed
                        | CommandMenu::Permissions
                ) || input.arguments.trim().is_empty()
            })
        else {
            self.send(timing);
            return;
        };
        match Invocation::parse(command, input.arguments) {
            Ok(invocation) => {
                let teach = input.name != command.name() && command != CommandMenu::Quit;
                let hint = teach.then(|| format!("/{} → /{}", input.name, command.name()));
                self.pane_mut().draft.take_text();
                if command == CommandMenu::Previous && self.previous_needs_guard() {
                    self.guard_agent_enter();
                }
                self.perform(invocation);
                if let Some(hint) = hint {
                    if self.taught_commands.insert(command) {
                        self.alias_hint = Some(Notice::confirmation(hint));
                    }
                }
            }
            Err(error) => self.problem(error),
        }
    }

    pub(super) fn bare_exit_draft(&self) -> bool {
        let pane = self.pane();
        pane.value_attachments.is_empty()
            && matches!(pane.draft.text().trim_matches(' '), "exit" | "quit")
    }

    pub(super) fn exit_confirmation_key(&mut self, key: KeyEvent) {
        if Shortcut::ENTER.matches(key)
            || key.kind == KeyEventKind::Press
                && matches!(key.code, KeyCode::Char('y' | 'Y'))
                && is_text(key)
        {
            self.modal = None;
            self.exit();
        }
    }

    // A failed switch can still expose a draft or attachments, but an empty
    // interrupted session must leave Enter available for Continue.
    pub(super) fn previous_needs_guard(&self) -> bool {
        self.previous_agent().is_some() || self.has_composer_draft()
    }

    pub(super) fn run_picker_command(&mut self, command: CommandMenu) {
        let Some(Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        if command == CommandMenu::Quit && !picker.quit_selected(Rank::Exact) {
            if !picker.loading && picker.problem.is_none() {
                picker.problem = Some(ui().actions_use(command.name()));
            }
            return;
        }
        let input = CommandInput::query(picker.query.text());
        match Invocation::parse(command, input.arguments_for(command)) {
            Ok(invocation) => {
                self.close_picker();
                self.perform(invocation);
            }
            Err(error) => picker.problem = Some(error),
        }
    }

    pub(super) fn complete_command(&mut self, command: CommandMenu) {
        let insert_in_draft = self.pane().draft.text().is_empty();
        let Some(Modal::Picker(picker)) = &mut self.modal else {
            return;
        };
        // Keep immediate /qui completion without expanding a weak match
        // while an exact Skill may still be missing.
        if command == CommandMenu::Quit
            && (picker.loading || picker.problem.is_some())
            && !picker.quit_selected(Rank::Prefix)
        {
            return;
        }
        let completed = CommandInput::query(picker.query.text()).complete(command);
        if insert_in_draft {
            self.pane_mut().draft.set_text(completed);
            self.close_picker();
            self.focus_composer();
        } else if picker.query.text() != completed {
            picker.query.set_text(completed);
            picker.selected = 0;
            self.search(false);
        }
    }

    fn perform(&mut self, invocation: Invocation) {
        let command = match invocation {
            Invocation::Command(command) => command,
            Invocation::Speed(tier) => return self.open_speed(Some(tier)),
            Invocation::Permission(mode) => return self.set_permission_mode(mode),
            Invocation::CancelJob(id) => return self.request_job_cancel(id),
            Invocation::RestoreContext => {
                if self.pane().exists {
                    self.issue(self.active.clone(), kuku_client::Action::RestoreContext);
                } else {
                    self.problem(ui().restore_needs_session());
                }
                return;
            }
        };
        match command {
            CommandMenu::New => {
                self.new_draft();
                self.refresh_input_history();
            }
            CommandMenu::Resume => {
                self.picker(PickerKind::Sessions, self.unsent_drafts());
                self.search(true);
            }
            CommandMenu::Messages => self.open_messages_picker(),
            CommandMenu::InputHistory => self.open_input_history(),
            CommandMenu::Rewind => self.browse_message_edits(None),
            CommandMenu::Tree => self.open_history_jump(),
            CommandMenu::Agents => self.open_agents(),
            CommandMenu::Previous => self.select_previous_agent(),
            CommandMenu::Rename => self.rename_agent(),
            CommandMenu::Sidebar => self.toggle_sidebar(),
            CommandMenu::Jobs => self.open_jobs(),
            CommandMenu::Compact => {
                if self.pane().exists {
                    self.issue(self.active.clone(), kuku_client::Action::Compact);
                } else {
                    self.problem(ui().compact_needs_session());
                }
            }
            CommandMenu::Model => self.open_models(),
            CommandMenu::Thinking => self.open_thinking(),
            CommandMenu::Speed => self.open_speed(None),
            CommandMenu::Fast => self.open_speed(Some("fast".into())),
            CommandMenu::Ultrafast => self.open_speed(Some("ultrafast".into())),
            CommandMenu::StatusLine => self.open_statusline(),
            CommandMenu::Language => self.open_language(false),
            CommandMenu::Notifications => self.open_notifications(),
            CommandMenu::Permissions => self.open_permissions(),
            CommandMenu::Memory => self.open_memory(),
            CommandMenu::Save => self.open_value_save(),
            CommandMenu::Values => self.open_values(),
            CommandMenu::Server => self.open_server(),
            CommandMenu::Restart => self.open_restart(),
            CommandMenu::Help => self.show_shortcut_help(),
            CommandMenu::Quit => self.exit(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandInput, CommandMenu, Invocation};

    #[test]
    fn compaction_aliases_share_retry_and_undo() {
        for alias in ["/compact", "/compress", "/summarize"] {
            let input = CommandInput::draft(alias).unwrap();
            assert_eq!(Some(CommandMenu::Compact), input.command());
            assert!(matches!(
                Invocation::parse(CommandMenu::Compact, " retry"),
                Ok(Invocation::Command(CommandMenu::Compact))
            ));
            assert!(matches!(
                Invocation::parse(CommandMenu::Compact, " undo"),
                Ok(Invocation::RestoreContext)
            ));
        }
        assert!(Invocation::parse(CommandMenu::Compact, " undo extra").is_err());
    }
}
