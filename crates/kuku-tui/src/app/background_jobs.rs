use super::{App, Modal};
use crate::{
    feedback,
    i18n::ui,
    jobs::{
        Job, Selection,
        background::{Key, KnownOutput, Preview, Range, Request, Response, console},
    },
};
use kuku_client::{Action, Error, JobPage, JobSnapshot, JobStatus, OutputChunk};
use ratatui::{layout::Rect, text::Line};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    Cancel,
    Review,
}

#[derive(Debug)]
pub(crate) struct Confirmation {
    pub(crate) key: Key,
    pub(crate) action: Operation,
    pub(crate) selected: bool,
}

/// Browsing is scoped to a window attachment, independent of Agent input.
/// List refresh and detail selection each have at most one outstanding read.
#[derive(Default)]
pub(crate) struct Browser {
    binding: Option<Selection>,
    pub(crate) visible: bool,
    pub(crate) current_only: bool,
    pub(crate) page: Vec<JobSnapshot>,
    pub(crate) selected: Option<Key>,
    pub(crate) detail: Option<JobSnapshot>,
    pub(crate) list_ticket: Option<u64>,
    pub(crate) view_ticket: Option<u64>,
    pub(crate) next_before: Option<u64>,
    cursors: Vec<u64>,
    pub(crate) problem: Option<Error>,
    pub(crate) diagnostics: bool,
    pub(crate) zoom: bool,
    pub(crate) query: String,
    pub(crate) searching: bool,
    pub(crate) console: bool,
    pub(crate) confirm: Option<Confirmation>,
    pub(crate) cancelling: Option<Key>,
    pub(crate) chunk: Option<OutputChunk>,
    pub(crate) output_width: usize,
    pub(crate) rows: Vec<Line<'static>>,
    pub(crate) top: usize,
    pub(crate) height: usize,
    pub(crate) follow: bool,
    pub(crate) area: Rect,
    pub(crate) observed_at: Option<Instant>,
    pub(crate) fetched_at: Option<Instant>,
    pub(crate) deadline: Option<Instant>,
    pub(crate) hits: Vec<(Rect, Control)>,
    dirty: bool,
    ask_cancel: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Control {
    Move(isize),
    Scope,
    Expand,
    Close,
    Owner,
    Cancel,
    Review,
    Refresh,
    Details,
    Output,
    Scroll(isize),
    Tail,
    Search,
    Page(bool),
    Confirm(bool),
}

impl Browser {
    pub(crate) fn matching(&self) -> impl Iterator<Item = &JobSnapshot> {
        let query = self.query.to_lowercase();
        self.page.iter().filter(move |job| {
            query.is_empty()
                || [&job.id, &job.agent, &job.title, &job.summary, &job.tool]
                    .into_iter()
                    .any(|s| s.to_lowercase().contains(&query))
        })
    }

    pub(crate) fn selected(&self) -> Option<&JobSnapshot> {
        let key = self.selected.as_ref()?;
        self.detail
            .as_ref()
            .filter(|j| key.matches(j))
            .or_else(|| self.page.iter().find(|j| key.matches(j)))
    }

    pub(crate) fn previous(&self) -> bool {
        !self.cursors.is_empty()
    }

    fn confirmation_visible(&self) -> bool {
        self.hits
            .iter()
            .any(|(_, action)| *action == Control::Confirm(true))
    }

    pub(crate) fn can_cancel(&self) -> bool {
        self.detail
            .as_ref()
            .is_some_and(|job| job.status == JobStatus::Running)
            && self.page.iter().all(|job| {
                !self.selected.as_ref().is_some_and(|k| k.matches(job))
                    || job.status == JobStatus::Running
            })
    }

    fn clear_preview(&mut self) {
        self.view_ticket = None;
        self.detail = None;
        self.chunk = None;
        self.rows.clear();
        self.output_width = 0;
        self.top = 0;
        self.follow = true;
        self.console = false;
        self.confirm = None;
        self.ask_cancel = false;
        self.problem = None;
        self.diagnostics = false;
        self.hits.clear();
    }

    fn apply(&mut self, preview: Preview) {
        self.problem = None;
        self.observed_at = Some(Instant::now());
        let output_id = if self.console {
            console(&preview.job)
        } else {
            preview.job.output_id.as_deref()
        };
        // A tail read may already be in flight when the reader scrolls up.
        // Update the terminal state, but keep their page and line anchor.
        let held = matches!(preview.range, Range::Tail)
            && !self.follow
            && self
                .chunk
                .as_ref()
                .is_some_and(|c| Some(c.output_id.as_str()) == output_id);
        self.detail = Some(preview.job);
        if preview.unchanged {
            return;
        }
        if held || matches!(preview.range, Range::Measure) {
            match preview.output {
                Ok(Some(latest)) => {
                    if let Some(chunk) = &mut self.chunk {
                        chunk.total_bytes = latest.total_bytes;
                        chunk.complete = latest.complete;
                        chunk.has_more = latest.total_bytes > chunk.next_offset;
                        self.follow &= !chunk.has_more;
                    }
                }
                Err(error) => self.problem = Some(error),
                Ok(None) => {}
            }
            return;
        }
        self.chunk = match preview.output {
            Ok(value) => value,
            Err(e) => {
                self.problem = Some(e);
                None
            }
        };
        self.output_width = 0;
        self.rows.clear();
    }
}

impl App {
    pub(crate) fn open_jobs(&mut self) {
        if !self.require_service() {
            return;
        }
        self.modal = Some(Modal::Jobs);
        self.sync_jobs(true);
        if self.background.view_ticket.is_none() && self.background.selected.is_some() {
            self.preview(Range::Tail);
        }
    }

    pub(crate) fn inspect_background_job(&mut self, id: String) {
        if !self.require_service() {
            return;
        }
        self.modal = Some(Modal::Jobs);
        self.sync_jobs(true);
        self.select_job(Key {
            agent: self.active.agent.clone(),
            id,
        });
    }

    pub(crate) fn request_job_cancel(&mut self, id: String) {
        if !self.pane().exists {
            self.problem(ui().jobs_empty());
            return;
        }
        self.inspect_background_job(id);
        if matches!(self.modal, Some(Modal::Jobs)) {
            self.background.ask_cancel = true;
        }
    }

    pub(crate) fn sync_jobs(&mut self, visible: bool) {
        #[cfg(feature = "ui-lab")]
        if self.replay_time.is_some() {
            // Only recorded list replies can update an offline sidebar.
            return;
        }
        let focused = matches!(self.modal, Some(Modal::Jobs));
        let visible = visible || focused;
        if self.background.binding.as_ref().is_some_and(|s| {
            s.generation != self.generation
                || s.target.agent != self.active.agent
                || s.target.session_id != self.active.session
                || s.target.workspace != self.workspace
        }) {
            self.background = Browser {
                current_only: self.background.current_only,
                ..Browser::default()
            };
            self.effects.push(Job::StopBrowsing);
        }
        if !visible && self.background.visible {
            self.background.clear_preview();
            self.background.list_ticket = None;
            self.background.deadline = None;
            self.background.visible = false;
            self.effects.push(Job::StopBrowsing);
        }
        if !visible || !self.available() || !self.pane().exists {
            return;
        }
        if !self.background.visible {
            self.background.visible = true;
            self.background.binding = Some(self.selection());
            self.refresh_jobs();
        }
        if self.background.deadline.is_none()
            && (self
                .background
                .page
                .iter()
                .any(|job| job.status == JobStatus::Running)
                || self
                    .background
                    .selected()
                    .is_some_and(|job| job.status == JobStatus::Running))
        {
            self.background.deadline = Some(Instant::now() + Duration::from_secs(1));
        }
    }

    pub(super) fn tick_jobs(&mut self, now: Instant) -> bool {
        if !self.background.deadline.is_some_and(|d| d <= now) {
            return false;
        }
        self.background.deadline = None;
        if matches!(self.modal, Some(Modal::Jobs))
            && self.background.follow
            && self.background.view_ticket.is_none()
            && self.background.problem.is_none()
            && self
                .background
                .selected()
                .is_some_and(|j| j.status == JobStatus::Running)
        {
            self.preview(Range::Tail);
        }
        self.background.visible
    }

    pub(super) fn refresh_jobs(&mut self) {
        if !self.background.visible || !self.available() {
            return;
        }
        if self.background.list_ticket.is_some() {
            self.background.dirty = true;
            return;
        }
        let ticket = self.modal_id();
        self.background.list_ticket = Some(ticket);
        self.effects.push(Job::Browse(
            ticket,
            self.selection(),
            Request::List {
                current: self.background.current_only,
                before: self.background.cursors.last().copied(),
            },
        ));
    }

    fn preview(&mut self, range: Range) {
        let Some(key) = self.background.selected.clone() else {
            return;
        };
        let ticket = self.modal_id();
        self.background.view_ticket = Some(ticket);
        let known = self
            .background
            .chunk
            .as_ref()
            .filter(|chunk| {
                matches!(range, Range::Tail) && (!chunk.has_more || !self.background.follow)
            })
            .map(|chunk| KnownOutput {
                id: chunk.output_id.clone(),
                bytes: chunk.total_bytes,
                paused: !self.background.follow,
            });
        self.effects.push(Job::Browse(
            ticket,
            self.selection(),
            Request::Preview {
                key,
                console: self.background.console,
                range,
                known,
            },
        ));
    }

    pub(crate) fn select_job(&mut self, key: Key) {
        self.modal = Some(Modal::Jobs);
        self.background.clear_preview();
        self.background.selected = Some(key);
        self.preview(Range::Tail);
    }

    pub(super) fn browsed(&mut self, ticket: u64, result: Result<Response, Error>) {
        if self.background.list_ticket == Some(ticket) {
            self.background.list_ticket = None;
            match result {
                Ok(Response::List(page)) => self.jobs_listed(page),
                Err(e) => self.background.problem = Some(e),
                _ => return,
            }
            if std::mem::take(&mut self.background.dirty) {
                self.refresh_jobs();
            }
        } else if self.background.view_ticket == Some(ticket)
            && matches!(self.modal, Some(Modal::Jobs))
        {
            self.background.view_ticket = None;
            match result {
                Ok(Response::Preview(data))
                    if self
                        .background
                        .selected
                        .as_ref()
                        .is_some_and(|k| k.matches(&data.job)) =>
                {
                    let changed = self.background.page.iter().any(|j| {
                        j.id == data.job.id
                            && j.agent == data.job.agent
                            && j.finished_at != data.job.finished_at
                    });
                    let running = data.job.status == JobStatus::Running;
                    self.background.apply(*data);
                    if !running
                        && self
                            .background
                            .confirm
                            .as_ref()
                            .is_some_and(|c| c.action == Operation::Cancel)
                    {
                        self.background.confirm = None;
                    }
                    if std::mem::take(&mut self.background.ask_cancel) && running {
                        self.job_control(Control::Cancel);
                    }
                    if changed {
                        self.refresh_jobs();
                    }
                }
                Err(error) => {
                    self.background.clear_preview();
                    self.background.problem = Some(error);
                }
                _ => {}
            }
        }
    }

    pub(crate) fn jobs_listed(&mut self, page: JobPage) {
        let focused = matches!(self.modal, Some(Modal::Jobs));
        let b = &mut self.background;
        b.page = page.jobs;
        b.fetched_at = Some(Instant::now());
        b.next_before = page.next_before;
        if let Some(selected) = &b.selected {
            if let Some(job) = b.page.iter().find(|job| selected.matches(job)) {
                if job.status != JobStatus::Running
                    && b.confirm
                        .as_ref()
                        .is_some_and(|c| c.action == Operation::Cancel)
                {
                    b.confirm = None;
                }
                if focused
                    && b.view_ticket.is_none()
                    && b.detail.as_ref().is_none_or(|j| {
                        j.finished_at != job.finished_at || j.output_id != job.output_id
                    })
                {
                    self.preview(Range::Tail);
                }
            }
            // A deep link (e.g. cleanup review) can be outside the displayed page.
            return;
        }
        let first = b.matching().next().map(Key::of);
        if let Some(key) = first {
            if focused {
                self.select_job(key);
            } else {
                b.clear_preview();
                b.selected = Some(key);
            }
        }
    }

    pub(crate) fn filter_jobs(&mut self) {
        let match_key = self.background.matching().next().map(Key::of);
        if match_key != self.background.selected {
            if let Some(key) = match_key {
                self.select_job(key);
            } else {
                self.background.selected = None;
                self.background.clear_preview();
            }
        }
    }

    pub(crate) fn job_control(&mut self, control: Control) {
        let key = self.background.selected.clone();
        match control {
            Control::Close => {
                self.modal = None;
                self.background.clear_preview();
                self.background.zoom = false;
                self.background.searching = false;
                self.background.query.clear();
            }
            Control::Scope | Control::Page(_) => {
                let b = &mut self.background;
                match control {
                    Control::Scope => {
                        b.current_only = !b.current_only;
                        b.cursors.clear();
                    }
                    Control::Page(true) => {
                        if let Some(cursor) = b.next_before {
                            b.cursors.push(cursor);
                        } else {
                            return;
                        }
                    }
                    Control::Page(false) => {
                        if b.cursors.pop().is_none() {
                            return;
                        }
                    }
                    _ => unreachable!(),
                }
                b.clear_preview();
                b.selected = None;
                b.page.clear();
                b.list_ticket = None;
                b.next_before = None;
                self.refresh_jobs();
            }
            Control::Move(by) => {
                let mut rows = self.background.matching();
                let index = rows
                    .position(|j| key.as_ref().is_some_and(|k| k.matches(j)))
                    .unwrap_or_default();
                drop(rows);
                let next = self
                    .background
                    .matching()
                    .nth(index.saturating_add_signed(by))
                    .map(Key::of);
                if let Some(next) = next
                    && key.as_ref() != Some(&next)
                {
                    self.select_job(next);
                }
            }
            Control::Expand => self.background.zoom = !self.background.zoom,
            Control::Scroll(by) => self.scroll_job(by),
            Control::Tail => {
                self.background.follow = true;
                self.preview(Range::Tail);
            }
            Control::Refresh => {
                self.background.problem = None;
                self.refresh_jobs();
                self.preview(Range::Tail);
            }
            Control::Search => self.background.searching = true,
            Control::Details => self.background.diagnostics = !self.background.diagnostics,
            Control::Output => {
                self.background.console = !self.background.console;
                self.background.chunk = None;
                self.background.rows.clear();
                self.background.follow = true;
                self.preview(Range::Tail);
            }
            Control::Owner => {
                if let Some(key) = key
                    && key.agent != self.active.agent
                {
                    let target = self.target(&Address::new(
                        self.active.session.clone(),
                        key.agent.clone(),
                    ));
                    self.select_agent(target);
                    self.inspect_background_job(key.id);
                }
            }
            Control::Cancel | Control::Review => {
                let Some(key) = key.filter(|k| k.agent == self.active.agent) else {
                    return;
                };
                let action = if matches!(control, Control::Review)
                    && self.job_needing_review() == Some(&key.id)
                {
                    Operation::Review
                } else if matches!(control, Control::Cancel)
                    && self.background.cancelling.is_none()
                    && self.background.can_cancel()
                {
                    Operation::Cancel
                } else {
                    return;
                };
                self.background.hits.clear();
                self.background.confirm = Some(Confirmation {
                    key,
                    action,
                    selected: false,
                });
            }
            Control::Confirm(yes) => {
                let visible = self.background.confirmation_visible();
                if let Some(c) = self.background.confirm.as_mut() {
                    c.selected = yes && visible;
                }
            }
        }
    }

    pub(crate) fn confirm_job_action(&mut self) {
        let Some(c) = self.background.confirm.take() else {
            return;
        };
        if !c.selected || !self.background.confirmation_visible() {
            return;
        }
        if self.background.binding.as_ref() != Some(&self.selection())
            || self.background.selected.as_ref() != Some(&c.key)
            || c.key.agent != self.active.agent
            || !self.available()
        {
            self.problem(ui().job_changed());
            return;
        }
        match c.action {
            Operation::Review if self.job_needing_review() == Some(&c.key.id) => {
                self.modal = None;
                self.issue(
                    self.active.clone(),
                    Action::ReviewJobCleanup { job_id: c.key.id },
                );
            }
            Operation::Cancel
                if self.background.cancelling.is_none() && self.background.can_cancel() =>
            {
                self.effects
                    .push(Job::CancelBackground(self.selection(), c.key.id.clone()));
                self.background.cancelling = Some(c.key);
                self.background.deadline = None;
            }
            _ => self.problem(ui().job_changed()),
        }
    }

    pub(super) fn job_cancelled(&mut self, id: String, result: Result<JobSnapshot, Error>) {
        let key = Key {
            agent: self.active.agent.clone(),
            id,
        };
        if self.background.cancelling.as_ref() == Some(&key) {
            self.background.cancelling = None;
        }
        match result {
            Ok(job) if key.matches(&job) => {
                let label = crate::ui::background::status(job.status).0;
                self.confirmation(format!("{} · {label}", job.id));
                if self.background.selected.as_ref() == Some(&key) {
                    self.background.view_ticket = None;
                    self.background.detail = Some(job);
                    if matches!(self.modal, Some(Modal::Jobs)) {
                        self.preview(Range::Tail);
                    }
                }
                self.refresh_jobs();
                self.refresh();
            }
            Ok(_) => self.problem(ui().job_response_changed()),
            Err(error) => {
                self.problem(feedback::explanation(&error));
                if self.background.selected.as_ref() == Some(&key) {
                    self.background.problem = Some(error);
                }
            }
        }
    }

    fn scroll_job(&mut self, amount: isize) {
        let b = &mut self.background;
        let bottom = b.rows.len().saturating_sub(b.height);
        if b.view_ticket.is_none()
            && let Some(chunk) = &b.chunk
        {
            if amount < 0 && b.top == 0 && chunk.offset > 0 {
                let end = chunk.offset;
                b.follow = false;
                b.top = usize::MAX;
                self.preview(Range::Before(end));
                return;
            }
            if amount > 0 && b.top == bottom && chunk.has_more {
                let next = chunk.next_offset;
                b.top = 0;
                self.preview(Range::From(next));
                return;
            }
        }
        b.top = b.top.saturating_add_signed(amount).min(bottom);
        b.follow = b.top == bottom && b.chunk.as_ref().is_none_or(|c| !c.has_more);
    }
}

use super::Address;
