use crate::i18n::ui;
use std::ops::Range;

use kuku::util::search::{Query, Rank};
use kuku_client::{NamedValue, Target};
use ratatui::layout::{Position, Rect};

use crate::editor::Editor;
use crate::jobs::Selection;
use crate::transcript::{DetailKey, RewindGroupAction, SelectedMessage, ToolView};

mod commands;

pub(crate) use commands::{CommandInput, CommandMenu};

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
    CopyLink(String),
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
                | Self::CopyLink(_)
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

    fn rank(&self, query: &Query) -> Option<Rank> {
        if query.is_empty() {
            return Some(Rank::Exact);
        }
        let name = match &self.kind {
            ChoiceKind::Agent { title, .. } => title.as_deref().and_then(|name| query.rank(name)),
            ChoiceKind::ModelRoute { model, .. } => query.rank(&model.model),
            ChoiceKind::Session { id, title, exists } => {
                let rank = query.rank(title).into_iter().chain(query.rank(id)).min();
                if *exists {
                    // Session status and timestamps are display-only on the server.
                    return rank;
                }
                rank
            }
            _ => query.rank(&self.label),
        };
        name.into_iter()
            .chain(query.rank_lowercase(&self.search))
            .min()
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
    Link { failed: bool },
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
            Self::Link { failed: true } => ui().service_browser(),
            Self::Link { failed: false } => ui().service_link(),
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
            Self::Server | Self::Link { .. } | Self::ModelDefault | Self::RemovalReview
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
    navigated: bool,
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
            navigated: false,
            shortcuts: Vec::new(),
            rows: None,
            row_revision: 0,
            top: 0,
        }
    }

    pub(crate) fn reset_search(&mut self) {
        self.invalidate_rows();
        self.loading = false;
        self.problem = None;
        self.remote.clear();
        self.selected = 0;
        self.navigated = false;
        self.ticket.revision = self.ticket.revision.wrapping_add(1);
    }

    pub(crate) fn begin_search(&mut self) -> Ticket {
        self.reset_search();
        self.loading = true;
        self.ticket
    }

    pub(crate) fn set_results(&mut self, items: Vec<Choice>, header: String) {
        // A stronger result may take the default selection. Keep a row the user
        // explicitly chose while the request was in flight, even at index zero.
        let keep = if self.navigated {
            self.visible_choices()
                .get(self.selected)
                .and_then(|selected| {
                    self.local
                        .iter()
                        .position(|row| std::ptr::eq(row, *selected))
                })
        } else {
            None
        };
        self.remote = items;
        self.loading = false;
        self.problem = None;
        self.clamp_selection();
        if keep.is_some() || self.kind == PickerKind::Models && self.query.text().is_empty() {
            if let Some(index) = self.visible_choices().iter().position(|choice| match keep {
                Some(index) => std::ptr::eq(*choice, &self.local[index]),
                None => matches!(choice.kind, ChoiceKind::ModelRoute { current: true, .. }),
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
        self.navigated |= self.selected != selected as usize;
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
        self.navigated |= self.selected != selectable[next];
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
        let text = self.query.text().trim();
        // Paths and Sessions without local drafts already have the server's order.
        // SpeedTarget also includes a custom tier action after the ranked options.
        if text.is_empty()
            || self.kind == PickerKind::Commands && text == "/"
            || matches!(self.kind, PickerKind::Speed | PickerKind::Paths(_))
            || self.kind == PickerKind::Sessions && self.local.is_empty()
        {
            return self.local.iter().chain(&self.remote)
                .filter(|choice| !matches!(choice.kind, ChoiceKind::Command(action) if !action.listed()))
                .collect();
        }
        if self.kind == PickerKind::Commands {
            return self.command_choices(text);
        }
        if self.kind == PickerKind::Agents
            && let Some(rest) = text.strip_prefix('@')
        {
            let (agent, terms) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let address = Query::new(agent);
            let details = Query::new(terms);
            return self.ranked_choices(|choice| {
                let ChoiceKind::Agent { target, .. } = &choice.kind else {
                    return None;
                };
                let rank = address.rank(&target.agent)?;
                details.rank_lowercase(&choice.search)?;
                Some((rank, false))
            });
        }
        let query = Query::new(text);
        self.ranked_choices(|choice| {
            if let ChoiceKind::Agent { target, .. } = &choice.kind {
                return query
                    .rank(&target.agent)
                    .map(|rank| (rank, false))
                    .into_iter()
                    .chain(choice.rank(&query).map(|rank| (rank, true)))
                    .min();
            }
            Some((choice.rank(&query)?, false))
        })
    }

    fn command_choices(&self, text: &str) -> Vec<&Choice> {
        let text = text.to_lowercase();
        let input = CommandInput::query(&text);
        let exact = input.command();
        let name = Query::new(input.name);
        let skill = Query::new(input.skill_query());
        self.ranked_choices(|choice| {
            if let ChoiceKind::Skill(id) = &choice.kind {
                // Keep description-only hits in server order behind names.
                return Some(
                    skill
                        .rank(id)
                        .map_or((Rank::Partial, true), |rank| (rank, false)),
                );
            }
            let ChoiceKind::Command(action) = choice.kind else {
                return None;
            };
            if let Some(exact) = exact {
                return (action == exact).then_some((Rank::Exact, false));
            }
            if !action.listed() {
                return None;
            }
            if let Some(rank) = action.rank(&name) {
                return Some((rank, false));
            }
            // Only names and aliases can be abbreviated. Description searches
            // retain literal terms, and cannot trigger an exit.
            (action != CommandMenu::Quit
                && input
                    .text()
                    .split_whitespace()
                    .all(|part| choice.search.contains(part)))
            .then_some((Rank::Partial, true))
        })
    }

    // A secondary field loses ties to a name or address. Otherwise keep list order.
    fn ranked_choices(&self, rank: impl Fn(&Choice) -> Option<(Rank, bool)>) -> Vec<&Choice> {
        let mut matches = self
            .local
            .iter()
            .chain(&self.remote)
            .filter_map(|choice| Some((rank(choice)?, choice)))
            .collect::<Vec<_>>();
        matches.sort_by_key(|(rank, _)| *rank);
        matches.into_iter().map(|(_, choice)| choice).collect()
    }

    pub(crate) fn selected_choice(&self) -> Option<ChoiceKind> {
        self.visible_choices()
            .get(self.selected)
            .filter(|choice| Self::selectable(choice))
            .map(|choice| choice.kind.clone())
    }

    // A default row can change as Skills arrive. Never infer intent to quit
    // from its rank, even after an empty or failed response.
    pub(crate) fn quit_selected(&self, weakest: Rank) -> bool {
        if self.navigated {
            return true;
        }
        let name = CommandInput::query(self.query.text()).name;
        !name.is_empty()
            && CommandMenu::Quit
                .rank(&Query::new(name))
                .is_some_and(|rank| rank <= weakest)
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
        self.navigated = true;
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
    use super::{Choice, ChoiceKind, CommandInput, Picker, PickerKind};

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
            "/service-tier",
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
            ("/svt", "/service-tier"),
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
    fn picker_search_merges_sessions_by_title_and_full_id_without_moving_a_chosen_draft() {
        let session = |id: &str, title: &str, exists| {
            Choice::new(
                if exists {
                    title.to_owned()
                } else {
                    format!("Draft · {title}")
                },
                "",
                ChoiceKind::Session {
                    id: id.into(),
                    title: title.into(),
                    exists,
                },
            )
        };
        let mut picker = Picker::new(
            PickerKind::Sessions,
            1,
            vec![
                session("first", "prepare review", false),
                session("second", "review plan", false),
            ],
        );
        picker.query.set_text("review".into());
        picker.begin_search();
        let results = || {
            vec![
                session("remote", "review", true),
                session("review-123", "another title", true),
            ]
        };
        picker.set_results(results(), String::new());
        let ids = picker
            .visible_choices()
            .into_iter()
            .map(|choice| {
                let ChoiceKind::Session { id, .. } = &choice.kind else {
                    unreachable!()
                };
                id.as_str()
            })
            .collect::<Vec<_>>();
        assert_eq!(ids, ["remote", "second", "review-123", "first"]);
        assert_eq!(picker.selected, 0);

        picker.begin_search();
        picker.cycle_by(1);
        picker.set_results(results(), String::new());
        assert!(
            matches!(picker.selected_choice(), Some(ChoiceKind::Session { id, .. }) if id == "first")
        );
    }

    #[test]
    fn picker_search_prioritizes_agent_addresses_and_filters_their_details() {
        let agent = |address: &str, title: &str, task: &str| {
            Choice::new(
                "Ready",
                task,
                ChoiceKind::Agent {
                    target: kuku_client::Target {
                        workspace: "workspace".into(),
                        session_id: "session".into(),
                        agent: address.into(),
                    },
                    title: Some(title.into()),
                },
            )
        };
        let mut picker = Picker::new(
            PickerKind::Agents,
            1,
            vec![
                agent("notes", "Review", "Inspect receipts"),
                agent("reviewer", "Audit", "Inspect receipts"),
                agent("review", "Check", "Read docs"),
            ],
        );
        for (query, expected) in [
            ("review", "review"),
            ("revi", "reviewer"),
            ("@reviewer receipts", "reviewer"),
            ("@rvw rcpts", "reviewer"),
            ("@rvw docs", "review"),
        ] {
            picker.query.set_text(query.into());
            assert!(
                matches!(picker.selected_choice(), Some(ChoiceKind::Agent { target, .. })
                if target.agent == expected),
                "{query}"
            );
        }
        picker.query.set_text("@notes docs".into());
        assert!(picker.visible_choices().is_empty());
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
            ("speed", "/service-tier"),
            ("tier", "/service-tier"),
            ("ultrfast", "/ultrafast"),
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
