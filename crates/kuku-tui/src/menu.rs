use crate::i18n::ui;
use std::ops::Range;

use kuku_client::{NamedValue, Target};
use ratatui::layout::{Position, Rect};

use crate::editor::Editor;
use crate::jobs::Selection;
use crate::transcript::{DetailKey, RewindGroupAction, SelectedMessage, ToolView};

mod commands;

pub(crate) use commands::{CommandInput, CommandMenu};

/// Match a short spelling from the first letter, e.g. "uf" or "ih".
/// Both names and queries are already lowercased by the picker.
pub(crate) fn abbreviated_by(name: &str, query: &str) -> bool {
    let mut letters = name.chars();
    let mut typed = query.chars();
    let Some(first) = typed.next() else {
        return false;
    };
    letters.next() == Some(first) && typed.all(|ch| letters.any(|letter| letter == ch))
}

#[derive(Debug, Clone)]
pub(crate) enum ChoiceKind {
    Command(CommandMenu),
    Skill(String),
    Path(String),
    Session {
        id: String,
        title: String,
        exists: bool,
    },
    Agent {
        target: Target,
        title: Option<String>,
    },
    CreateAgent,
    RenameAgent,
    AgentSetup(crate::app::agent_setup::AgentSetupAction),
    ModelRoute {
        model: Box<kuku_client::ModelSummary>,
        current: bool,
    },
    Remove(crate::setup::removal::Scope),
    ConfirmRemoval,
    CancelRemoval,
    Close,
    Reconnect,
    ConfirmModelDefault,
    CancelModelDefault,
    Thinking(Option<String>),
    Speed(crate::app::speed::SpeedAction),
    OpenHistoryBranches,
    HistoryJumpReview(kuku_client::HistoryDestination),
    InputDraft(std::sync::Arc<kuku_client::MessageDraft>),
    MessageEntry(SelectedMessage),
    MessageAction {
        message: SelectedMessage,
        action: MessageAction,
    },
    RewindSection,
    RewindGroup {
        selection: Selection,
        rewind_event_id: u64,
        action: RewindGroupAction,
    },
    Pending(String),
    PendingRetry(String),
    PendingCheck(String),
    PendingDiscard(String),
    PendingOpen {
        target: Target,
        exists: bool,
    },
    RestoreRejected(String),
    Detail {
        key: DetailKey,
        message: Option<SelectedMessage>,
    },
    Tool(ToolView),
    Value(NamedValue),
    AttachValue(NamedValue),
    ReadValue(NamedValue),
    ClearValues,
    SendImages {
        original: bool,
        timing: kuku_client::Timing,
        route: Option<Box<crate::app::send_route::RouteChange>>,
    },
    ConfirmRestart(Box<kuku_client::local::ServiceIdentity>),
}

impl ChoiceKind {
    fn opens_on_click(&self) -> bool {
        matches!(
            self,
            Self::Command(
                CommandMenu::Resume
                    | CommandMenu::Messages
                    | CommandMenu::InputHistory
                    | CommandMenu::Rewind
                    | CommandMenu::Tree
                    | CommandMenu::Agents
                    | CommandMenu::Previous
                    | CommandMenu::Rename
                    | CommandMenu::Sidebar
                    | CommandMenu::Jobs
                    | CommandMenu::Model
                    | CommandMenu::Thinking
                    | CommandMenu::Speed
                    | CommandMenu::StatusLine
                    | CommandMenu::Memory
                    | CommandMenu::Save
                    | CommandMenu::Values
                    | CommandMenu::Server
                    | CommandMenu::Restart
                    | CommandMenu::Help
            ) | Self::Session { .. }
                | Self::Agent { .. }
                | Self::CreateAgent
                | Self::RenameAgent
                | Self::AgentSetup(_)
                | Self::ModelRoute { .. }
                | Self::Speed(_)
                | Self::Remove(_)
                | Self::CancelRemoval
                | Self::Close
                | Self::ConfirmRestart(_)
                | Self::ConfirmModelDefault
                | Self::CancelModelDefault
                | Self::OpenHistoryBranches
                | Self::InputDraft(_)
                | Self::MessageEntry(_)
                | Self::MessageAction { .. }
                | Self::RewindGroup { .. }
                | Self::Pending(_)
                | Self::PendingOpen { .. }
                | Self::Detail { .. }
                | Self::Tool(_)
                | Self::Value(_)
                | Self::AttachValue(_)
                | Self::ReadValue(_)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MessageAction {
    Edit,
    Rewind,
    Copy,
    Source,
    Thinking,
    Expand,
    FullOutput,
}

impl MessageAction {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Edit => ui().action_edit(),
            Self::Rewind => ui().action_rewind(),
            Self::Copy => ui().action_copy(),
            Self::Source => ui().action_source(),
            Self::Thinking => ui().activity_thinking(),
            Self::Expand => ui().action_expand(),
            Self::FullOutput => ui().action_full_output(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Choice {
    pub(crate) label: String,
    pub(crate) detail: String,
    pub(crate) kind: ChoiceKind,
    search: String,
}

impl Choice {
    pub(crate) fn new(
        label: impl Into<String>,
        detail: impl Into<String>,
        kind: ChoiceKind,
    ) -> Self {
        let label = label.into();
        let detail = detail.into();
        let search = match &kind {
            ChoiceKind::Agent { target, title } => {
                let name = title.as_deref().unwrap_or_default();
                format!("{name} @{} {label} {detail}", target.agent)
            }
            _ => format!("{label} {detail}"),
        }
        .to_lowercase();
        Self {
            label,
            detail,
            search,
            kind,
        }
    }

    pub(crate) fn input(draft: std::sync::Arc<kuku_client::MessageDraft>) -> Self {
        let preview = crate::text::shorten(&crate::text::single_line(&draft.text), 92);
        let label = if preview.is_empty() {
            ui().action_image().into()
        } else {
            preview
        };
        let detail = if draft.images.is_empty() {
            String::new()
        } else {
            ui().shell_images_count(draft.images.len())
        };
        let search = draft.text.to_lowercase();
        let mut choice = Self::new(label, detail, ChoiceKind::InputDraft(draft));
        choice.search = search;
        choice
    }

    pub(crate) fn commands() -> Vec<Self> {
        CommandMenu::ALL
            .iter()
            .map(|command| {
                Self::new(
                    format!("/{}", command.name()),
                    command.description(),
                    ChoiceKind::Command(*command),
                )
            })
            .collect()
    }

    fn matches(&self, query: &str) -> bool {
        query
            .split_whitespace()
            .all(|part| self.search.contains(part))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PickerKind {
    Commands,
    Paths(Range<usize>),
    Sessions,
    Agents,
    AgentSetup(crate::app::agent_setup::AgentSetupStep),
    Models,
    ModelDefault,
    RemovalScope,
    RemovalReview,
    ModelActions,
    Restart,
    Thinking,
    Speed,
    CustomSpeed,
    Pending,
    PendingItem,
    ResumeBlocked,
    Tools,
    Values,
    ValueActions,
    Images,
    Server,
    HistoryJump,
    InputHistory,
    Messages,
    MessageActions,
}

impl PickerKind {
    pub(crate) fn title(&self) -> &'static str {
        match self {
            Self::Commands => ui().menu_actions(),
            Self::Paths(_) => ui().menu_paths(),
            Self::Sessions => ui().menu_resume(),
            Self::Agents => ui().menu_agent(),
            Self::AgentSetup(step) => step.title(),
            Self::Models => ui().menu_model(),
            Self::RemovalScope => ui().models_scope(),
            Self::RemovalReview => ui().models_review(),
            Self::ModelDefault => ui().menu_default(),
            Self::ModelActions => ui().menu_model_settings(),
            Self::Restart => ui().menu_restart(),
            Self::Thinking => ui().activity_thinking(),
            Self::Speed => ui().menu_tier(),
            Self::CustomSpeed => ui().menu_custom_tier(),
            Self::Pending => ui().menu_unconfirmed(),
            Self::PendingItem => ui().menu_recover(),
            Self::ResumeBlocked => ui().menu_tool(),
            Self::Tools => ui().menu_outputs(),
            Self::Values => ui().menu_values(),
            Self::Images => ui().menu_image_quality(),
            Self::ValueActions => ui().menu_value(),
            Self::Server => ui().menu_service(),
            Self::HistoryJump => ui().menu_history(),
            Self::InputHistory => ui().menu_input_history(),
            Self::Messages => ui().menu_message(),
            Self::MessageActions => ui().menu_message_actions(),
        }
    }

    pub(crate) fn searchable(&self) -> bool {
        matches!(
            self,
            Self::Commands
                | Self::Paths(_)
                | Self::Sessions
                | Self::InputHistory
                | Self::Agents
                | Self::AgentSetup(crate::app::agent_setup::AgentSetupStep::Model)
                | Self::Models
                | Self::Speed
                | Self::Tools
                | Self::Values
        )
    }

    pub(crate) fn completes_text(&self) -> bool {
        matches!(self, Self::Commands | Self::Paths(_) | Self::Speed)
    }

    pub(crate) fn scrollable_header(&self) -> bool {
        matches!(
            self,
            Self::Server | Self::ModelDefault | Self::RemovalReview
        )
    }

    pub(crate) fn compact_list(&self) -> bool {
        matches!(
            self,
            Self::Commands
                | Self::Thinking
                | Self::Models
                | Self::ModelActions
                | Self::Images
                | Self::Speed
                | Self::CustomSpeed
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ticket {
    pub(crate) id: u64,
    revision: u64,
}

impl Ticket {
    pub(crate) fn initial(id: u64) -> Self {
        Self { id, revision: 0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PickerHit {
    id: u64,
    revision: u64,
    index: usize,
}

#[derive(Debug)]
struct PickerRows {
    area: Rect,
    indices: Range<usize>,
    row_height: u16,
}

#[derive(Debug)]
pub(crate) struct Picker {
    pub(crate) kind: PickerKind,
    pub(crate) image_auto_send: Option<crate::app::images::ImageAutoSend>,
    pub(crate) query: Editor,
    pub(crate) header: String,
    pub(crate) loading: bool,
    pub(crate) problem: Option<String>,
    pub(crate) selected: usize,
    pub(crate) header_top: usize,
    pub(crate) ticket: Ticket,
    pub(crate) rewind_history: Option<RewindHistory>,
    pub(crate) previous: Option<Box<Picker>>,
    pub(crate) removal: Option<(crate::jobs::Selection, Box<crate::setup::removal::Plan>)>,
    pub(crate) thinking: Option<Box<crate::app::ThinkingPicker>>,
    pub(crate) speed: Option<Box<crate::app::speed::SpeedTarget>>,
    pub(crate) agent_setup: Option<Box<crate::app::agent_setup::AgentSetup>>,
    local: Vec<Choice>,
    remote: Vec<Choice>,
    pub(crate) shortcuts: Vec<(Rect, crate::keys::Shortcut)>,
    rows: Option<PickerRows>,
    row_revision: u64,
    top: usize,
}

impl Picker {
    pub(crate) fn new(kind: PickerKind, id: u64, local: Vec<Choice>) -> Self {
        Self {
            kind,
            image_auto_send: None,
            query: Editor::default(),
            header: String::new(),
            loading: false,
            problem: None,
            selected: 0,
            header_top: 0,
            ticket: Ticket { id, revision: 0 },
            rewind_history: None,
            previous: None,
            removal: None,
            thinking: None,
            speed: None,
            agent_setup: None,
            local,
            remote: Vec::new(),
            shortcuts: Vec::new(),
            rows: None,
            row_revision: 0,
            top: 0,
        }
    }

    pub(crate) fn begin_search(&mut self) -> Ticket {
        self.invalidate_rows();
        self.loading = true;
        self.problem = None;
        self.remote.clear();
        self.selected = 0;
        self.ticket.revision = self.ticket.revision.wrapping_add(1);
        self.ticket
    }

    pub(crate) fn set_results(&mut self, items: Vec<Choice>, header: String) {
        self.remote = items;
        self.loading = false;
        self.problem = None;
        self.clamp_selection();
        if self.kind == PickerKind::Models && self.query.text().is_empty() {
            if let Some(index) = self.visible_choices().iter().position(|choice| {
                matches!(choice.kind, ChoiceKind::ModelRoute { current: true, .. })
            }) {
                self.selected = index;
            }
        }
        if !header.is_empty() {
            self.header = header;
        }
    }

    pub(crate) fn set_local(&mut self, choices: Vec<Choice>) {
        self.local = choices;
        self.clamp_selection();
    }

    pub(crate) fn set_older_choices(&mut self, choices: Vec<Choice>, anchor: usize) {
        self.top = self
            .top
            .saturating_add(anchor.saturating_sub(self.selected));
        self.set_local(choices);
        self.selected = anchor;
    }

    pub(crate) fn move_by(&mut self, amount: isize) {
        let choices = self.visible_choices();
        if choices.is_empty() {
            self.selected = 0;
            return;
        }
        let direction = amount.signum();
        let mut selected = self.selected.min(choices.len() - 1) as isize;
        for _ in 0..amount.unsigned_abs().min(choices.len()) {
            let mut candidate = selected.saturating_add(direction);
            while candidate >= 0 && candidate < choices.len() as isize {
                if Self::selectable(choices[candidate as usize]) {
                    selected = candidate;
                    break;
                }
                candidate = candidate.saturating_add(direction);
            }
        }
        self.selected = selected as usize;
        self.invalidate_rows();
    }

    pub(crate) fn cycle_by(&mut self, amount: isize) {
        let choices = self.visible_choices();
        let selectable: Vec<_> = choices
            .iter()
            .enumerate()
            .filter_map(|(index, choice)| Self::selectable(choice).then_some(index))
            .collect();
        if selectable.is_empty() {
            return;
        }
        let position = selectable
            .iter()
            .position(|index| *index == self.selected)
            .unwrap_or(0) as isize;
        let count = selectable.len() as isize;
        let next = (position + amount.rem_euclid(count)).rem_euclid(count) as usize;
        self.selected = selectable[next];
        self.invalidate_rows();
    }

    pub(crate) fn clamp_selection(&mut self) {
        self.invalidate_rows();
        let choices = self.visible_choices();
        if choices.is_empty() {
            self.selected = 0;
            return;
        }
        let selected = self.selected.min(choices.len() - 1);
        let selected = if !Self::selectable(choices[selected]) {
            (selected + 1..choices.len())
                .find(|index| Self::selectable(choices[*index]))
                .or_else(|| {
                    (0..selected)
                        .rev()
                        .find(|index| Self::selectable(choices[*index]))
                })
                .unwrap_or(0)
        } else {
            selected
        };
        drop(choices);
        self.selected = selected;
    }

    pub(crate) fn choice_count(&self) -> usize {
        self.local.len() + self.remote.len()
    }

    pub(crate) fn visible_choices(&self) -> Vec<&Choice> {
        let query = self.query.text().trim().to_lowercase();
        let command_query =
            (self.kind == PickerKind::Commands).then(|| CommandInput::query(&query));
        let query = command_query.map_or(query.as_str(), |input| input.text());
        let exact_command = command_query.and_then(CommandInput::command);
        let local = self
            .local
            .iter()
            .filter(|choice| match (&choice.kind, command_query) {
                (ChoiceKind::Command(command), Some(_)) if !command.listed() => {
                    exact_command == Some(*command)
                }
                (ChoiceKind::Command(command), Some(input)) => exact_command.map_or_else(
                    || command.matches_name(input.name) || choice.matches(query),
                    |exact| exact == *command,
                ),
                // SpeedTarget already filtered the list and added the custom tier action.
                (ChoiceKind::Speed(_), _) if self.kind == PickerKind::Speed => true,
                _ => choice.matches(query),
            });
        let remote = self.remote.iter().filter(|choice| {
            !matches!(self.kind, PickerKind::Models | PickerKind::Values) || choice.matches(query)
        });
        let mut choices: Vec<_> = local.chain(remote).collect();
        if matches!(self.kind, PickerKind::Commands | PickerKind::Agents) && !query.is_empty() {
            let address = query.strip_prefix('@').unwrap_or(query);
            choices.sort_by_key(|choice| match choice.kind {
                ChoiceKind::Command(command) if Some(command) == exact_command => 0,
                ChoiceKind::Command(command)
                    if command_query.is_some_and(|input| command.starts_with(input.name)) =>
                {
                    1
                }
                ChoiceKind::Command(command)
                    if command_query.is_some_and(|input| command.matches_name(input.name)) =>
                {
                    2
                }
                ChoiceKind::Agent { ref target, .. } if target.agent == address => 0,
                ChoiceKind::Agent { ref target, .. } if target.agent.starts_with(address) => 1,
                ChoiceKind::Agent { .. } if choice.search.starts_with(query) => 2,
                _ => 3,
            });
        }
        choices
    }

    pub(crate) fn selected_choice(&self) -> Option<ChoiceKind> {
        self.visible_choices()
            .get(self.selected)
            .filter(|choice| Self::selectable(choice))
            .map(|choice| choice.kind.clone())
    }

    fn selectable(choice: &Choice) -> bool {
        !matches!(&choice.kind, ChoiceKind::RewindSection)
    }

    pub(crate) fn set_rows(&mut self, area: Rect, indices: Range<usize>, row_height: u16) {
        self.rows = Some(PickerRows {
            area,
            indices,
            row_height,
        });
    }

    pub(crate) fn composer_rows(&mut self, count: usize, len: usize) -> Range<usize> {
        let selected = self.selected.min(len.saturating_sub(1));
        self.top = self
            .top
            .min(len.saturating_sub(count))
            .max(selected.saturating_add(1).saturating_sub(count))
            .min(selected);
        self.top..(self.top + count).min(len)
    }

    pub(crate) fn hit(&self, point: Position) -> Option<PickerHit> {
        let rows = self.rows.as_ref()?;
        if !rows.area.contains(point) {
            return None;
        }
        let index = rows.indices.start + usize::from((point.y - rows.area.y) / rows.row_height);
        rows.indices.contains(&index).then_some(PickerHit {
            id: self.ticket.id,
            revision: self.row_revision,
            index,
        })
    }

    pub(crate) fn click(&mut self, hit: PickerHit) -> Option<ChoiceKind> {
        if hit.id != self.ticket.id || hit.revision != self.row_revision {
            return None;
        }
        let choice = &self.visible_choices().get(hit.index)?.kind;
        if matches!(choice, ChoiceKind::RewindSection) {
            return None;
        }
        let opened = choice.opens_on_click().then(|| choice.clone());
        self.selected = hit.index;
        opened
    }

    fn invalidate_rows(&mut self) {
        self.shortcuts.clear();
        self.rows = None;
        self.row_revision = self.row_revision.wrapping_add(1);
    }
}

#[derive(Debug)]
pub(crate) struct RewindHistory {
    pub(crate) selection: Selection,
    pub(crate) next_before: Option<u64>,
    pub(crate) load: RewindLoad,
    pub(crate) window_limited: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RewindLoad {
    Idle,
    Page {
        before: Option<u64>,
        pending_up: usize,
    },
}

#[derive(Debug)]
pub(crate) enum PromptKind {
    Agent,
    AgentTitle {
        selection: Selection,
        setup: Option<Box<crate::app::agent_setup::AgentSetup>>,
    },
    Question {
        request: Box<kuku_client::QuestionRequest>,
        target: Target,
        choice: Option<usize>,
    },
    QueuedInput {
        input_command_id: String,
        images: Vec<kuku_client::ImageAttachment>,
    },
    WithdrawAgentInput {
        selection: crate::jobs::Selection,
        input_command_id: String,
    },
    HistoryJump(Box<crate::app::history_jump::HistoryJumpPrompt>),
    SavePaste,
    SaveValue {
        output_id: Option<String>,
        previous_output: Option<Box<crate::output::OutputViewer>>,
    },
}

impl PromptKind {
    pub(crate) fn multiline(&self) -> bool {
        matches!(
            self,
            Self::Question { .. } | Self::QueuedInput { .. } | Self::SavePaste
        )
    }
}

#[derive(Debug)]
pub(crate) struct Prompt {
    pub(crate) kind: PromptKind,
    pub(crate) title: String,
    pub(crate) instructions: String,
    pub(crate) instructions_top: usize,
    pub(crate) editor: Editor,
}

#[cfg(test)]
mod tests {
    use super::{Choice, CommandInput, Picker, PickerKind};

    #[test]
    fn action_picker_omits_contextual_and_inline_controls() {
        let picker = Picker::new(PickerKind::Commands, 1, Choice::commands());
        let choices = picker.visible_choices();
        let labels = choices
            .iter()
            .map(|choice| choice.label.as_str())
            .collect::<Vec<_>>();
        for omitted in [
            "/back",
            "/continue",
            "/interrupt",
            "/pending",
            "/reconnect",
            "/reload",
            "/queue",
            "/queued",
            "/withdraw",
            "/reply",
        ] {
            assert!(!labels.contains(&omitted));
        }
        for retained in [
            "/new",
            "/resume",
            "/messages",
            "/input-history",
            "/agents",
            "/previous",
            "/rename",
            "/sidebar",
            "/compact",
            "/speed",
            "/fast",
            "/ultrafast",
            "/notifications",
            "/permissions",
            "/server",
            "/restart",
            "/quit",
        ] {
            assert!(labels.contains(&retained));
        }
        assert!(!labels.contains(&"/rewind") && !labels.contains(&"/tree"));
    }

    #[test]
    fn command_abbreviations_rank_after_prefixes_and_only_complete_in_the_picker() {
        let mut picker = Picker::new(PickerKind::Commands, 1, Choice::commands());
        for (query, expected) in [
            ("/UF", "/ultrafast"),
            ("/ultrfast", "/ultrafast"),
            ("/ih", "/input-history"),
            ("/mdl", "/model"),
            ("/ntf", "/notifications"),
            ("/jb  cancel JOB-8", "/jobs  cancel JOB-8"),
        ] {
            picker.query.set_text(query.to_owned());
            let input = CommandInput::draft(query).unwrap();
            assert!(input.command().is_none(), "{query}");
            let Some(super::ChoiceKind::Command(command)) = picker.selected_choice() else {
                panic!("no match for {query}")
            };
            assert_eq!(input.complete(command), expected);
        }
        picker.query.set_text("/mo".into());
        let results = picker.visible_choices();
        assert_eq!(results[0].label, "/model");
        assert!(results.iter().any(|choice| choice.label == "/memory"));
        picker.query.set_text("/rw".into());
        assert!(
            !picker
                .visible_choices()
                .iter()
                .any(|choice| choice.label == "/rewind")
        );
    }

    #[test]
    fn aliases_find_exactly_one_canonical_action() {
        let mut picker = Picker::new(PickerKind::Commands, 1, Choice::commands());
        assert!(
            !picker
                .visible_choices()
                .iter()
                .any(|choice| choice.label == "/web")
        );
        for (alias, canonical) in [
            ("new-session", "/new"),
            ("sessions", "/resume"),
            ("backtrack", "/rewind"),
            ("agent", "/agents"),
            ("subagents", "/agents"),
            ("job", "/jobs"),
            ("ps", "/jobs"),
            ("models", "/model"),
            ("think", "/thinking"),
            ("effort", "/thinking"),
            ("status-line", "/statusline"),
            ("save-value", "/save"),
            ("value", "/values"),
            ("saved-values", "/values"),
            ("service", "/server"),
            ("restart-service", "/restart"),
            ("hotkeys", "/help"),
            ("exit", "/quit"),
            ("q", "/quit"),
        ] {
            let spelling = format!("/{alias}");
            picker.query.set_text(spelling.clone());
            let results = picker.visible_choices();
            assert_eq!(1, results.len(), "{alias}");
            assert_eq!(canonical, results[0].label);
            let input = CommandInput::draft(&spelling).unwrap();
            assert_eq!(canonical, input.complete(input.command().unwrap()));
        }
        assert!(CommandInput::draft("/reload").unwrap().command().is_none());
        assert!(CommandInput::draft("/web").unwrap().command().is_none());
    }
}
