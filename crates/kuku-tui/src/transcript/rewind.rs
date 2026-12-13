use super::{Anchor, AnchorLine, Body, HistoryRequest, Key, Reading, Record, Transcript, Window};

#[derive(Debug)]
pub(super) struct RewindView {
    previous: Option<Reading>,
    selected: Option<u64>,
    drafting: bool,
    advance_after_page: Option<bool>,
}

impl Transcript {
    pub(crate) fn browsing_edits(&self) -> bool {
        self.rewind_view.as_ref().is_some_and(|view| !view.drafting)
    }

    pub(crate) fn selected_edit(&self) -> Option<u64> {
        self.rewind_view.as_ref()?.selected
    }

    pub(crate) fn begin_edit_browsing(&mut self, selected: Option<u64>) {
        let previous = self.reading.take();
        if let Some(event_id) = selected {
            let window = previous
                .as_ref()
                .map_or(&self.recent, |reading| &reading.window);
            self.reading = Some(edit_reading(window, edit_anchor(event_id)));
        }
        self.rewind_view = Some(RewindView {
            previous,
            selected,
            drafting: false,
            advance_after_page: None,
        });
    }

    pub(crate) fn show_edit_draft(&mut self, event_id: u64) {
        let Some(view) = &mut self.rewind_view else {
            return;
        };
        view.drafting = true;
        view.advance_after_page = None;
        if let Some(reading) = &mut self.reading {
            reading.anchor = edit_anchor(event_id);
        }
    }

    pub(crate) fn finish_edit_view(&mut self) {
        if let Some(view) = self.rewind_view.take() {
            self.reading = view.previous;
        }
    }

    pub(crate) fn move_edit_selection(
        &mut self,
        agent: &str,
        older: bool,
    ) -> Option<HistoryRequest> {
        let view = self.rewind_view.as_mut()?;
        let window = self
            .reading
            .as_ref()
            .map_or(&self.recent, |reading| &reading.window);
        let mut messages = window
            .records
            .iter()
            .filter(|record| record.owner.as_deref() == Some(agent))
            .filter_map(Record::editable_user_event);
        let target = match (view.selected, older) {
            (None, _) => messages.next_back(),
            (Some(id), true) => messages.rev().find(|candidate| *candidate < id),
            (Some(id), false) => messages.find(|candidate| *candidate > id),
        };
        if let Some(id) = target {
            view.selected = Some(id);
            let anchor = edit_anchor(id);
            let reading = self
                .reading
                .get_or_insert_with(|| edit_reading(&self.recent, anchor.clone()));
            reading.anchor = anchor;
            None
        } else if older {
            let before = window.older?;
            let key = window
                .records
                .first()
                .map_or(Key::Event(before), |record| record.key.clone());
            self.reading.get_or_insert_with(|| {
                edit_reading(
                    &self.recent,
                    Anchor {
                        key,
                        line: AnchorLine::Body(0),
                    },
                )
            });
            view.advance_after_page = Some(true);
            Some(HistoryRequest::Older(before))
        } else {
            let after = self.reading.as_ref()?.newer?;
            view.advance_after_page = Some(false);
            Some(HistoryRequest::Newer(after))
        }
    }

    pub(crate) fn edit_page_direction(&mut self) -> Option<bool> {
        let view = self.rewind_view.as_mut().filter(|view| !view.drafting)?;
        view.advance_after_page
            .take()
            .or_else(|| view.selected.is_none().then_some(true))
    }

    pub(crate) fn invalidate_after_rewind(&mut self) {
        self.readonly_epoch = self.readonly_epoch.wrapping_add(1);
        self.reset_pending_rewind_group_pages();
        self.reply_position = None;
        self.reading = None;
        self.rewind_view = None;
        self.restore = None;
        self.recent = Window::default();
        self.current_execution = None;
        self.detail_items.visible.clear();
        self.visible_rewind_actions.clear();
        self.focused_rewind_group = None;
    }

    #[cfg(test)]
    pub(crate) fn rewind_messages(&self, agent: &str) -> Vec<(u64, u64, String)> {
        self.recent
            .records
            .iter()
            .rev()
            .filter_map(|record| {
                if record.owner.as_deref() != Some(agent) {
                    return None;
                }
                let id = record.editable_user_event()?;
                let Body::User { text, .. } = &record.body else {
                    return None;
                };
                Some((id, record.turn_number.or(record.turn)?, text.clone()))
            })
            .collect()
    }
}

fn edit_anchor(event_id: u64) -> Anchor {
    Anchor {
        key: Key::Event(event_id),
        line: AnchorLine::Body(0),
    }
}

impl Record {
    pub(super) fn editable_user_event(&self) -> Option<u64> {
        match (&self.key, &self.body) {
            (
                Key::Event(id),
                Body::User {
                    source: kuku_client::InputSource::User,
                    ..
                },
            ) if self.visible() => Some(*id),
            _ => None,
        }
    }
}

fn edit_reading(window: &Window, anchor: Anchor) -> Reading {
    Reading {
        window: window.reading_copy(),
        anchor,
        newer: None,
        rebase_after_page: false,
        visible_through: None,
        unseen: false,
        manual: true,
    }
}
