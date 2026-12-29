use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::buffer::{Buffer, CellWidth};
use ratatui::layout::{Position, Rect};

use crate::app::permissions::ApprovalAction;
use crate::contextual::ContextControl;
use crate::keys::Shortcut;
use crate::menu::PickerHit;
use crate::theme;
use crate::transcript::{DetailKey, RewindGroupAction};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RequestAction {
    Open,
    Review,
    Permission(bool),
    Inline(Shortcut, Option<bool>),
    Approval(ApprovalAction),
    AnswerChoice(Option<usize>),
    AnswerField(Rect),
    Question(Shortcut, Option<usize>, u64),
}

#[derive(PartialEq, Eq)]
pub(crate) enum ClickTarget {
    Detail(DetailKey),
    RewindGroup {
        id: u64,
        action: RewindGroupAction,
    },
    Agent(kuku_client::Target),
    Link(String),
    InspectLink(String),
    Picker(PickerHit),
    Shortcut(crate::menu::Ticket, usize, crate::keys::Shortcut),
    QueueInput(String),
    Contextual(ContextControl),
    Request {
        target: kuku_client::Target,
        request_id: String,
        action: RequestAction,
    },
    Transcript,
    Composer,
    Recipient,
    CloseRecipients(crate::menu::Ticket),
    JumpLatest,
    Turn(crate::transcript::TurnEdge),
    Memory,
    MemoryEntry(usize),
    Messages,
}

pub(crate) enum MouseAction {
    Copy(String),
    Click(ClickTarget),
}

#[derive(Clone, Copy, Default)]
pub(crate) struct TextInsets {
    pub(crate) left: u16,
    pub(crate) right: u16,
}

#[derive(Default)]
pub(crate) struct TextSelection {
    areas: Vec<Rect>,
    transcript_insets: Option<(Rect, Vec<TextInsets>)>,
    messages_area: Option<Rect>,
    pub(crate) turn_hits: [Option<(Rect, crate::transcript::TurnEdge)>; 2],
    pub(crate) request_hits: Vec<(Rect, RequestAction)>,
    // The approval banner or dialog can address a different Agent from
    // the inline question. Keep its rendered identity until the next frame.
    pub(crate) approval_hit: Option<(kuku_client::Target, String)>,
    drag: Option<Drag>,
}

impl TextSelection {
    pub(crate) fn render(
        &mut self,
        buffer: &mut Buffer,
        areas: &[Rect],
        transcript_insets: Option<(Rect, Vec<TextInsets>)>,
    ) {
        self.areas.clear();
        self.areas.extend_from_slice(areas);
        self.transcript_insets = transcript_insets;
        let Some(drag) = &self.drag else { return };
        if !areas.contains(&drag.area) {
            self.drag = None;
            return;
        }
        if drag.anchor == drag.end && drag.click.is_some() {
            return;
        }
        let (text, highlights) =
            drag.project(buffer, insets_for(&self.transcript_insets, drag.area));
        if text != drag.text {
            self.drag = None;
        } else if drag.anchor != drag.end {
            for row in highlights {
                buffer.set_style(row, theme::selection());
            }
        }
    }

    pub(crate) fn transcript_cell(&self, mouse: MouseEvent) -> Option<(usize, usize)> {
        let (area, _) = self.transcript_insets.as_ref()?;
        let point = Position::new(mouse.column, mouse.row);
        if !area.contains(point) {
            return None;
        }
        Some((
            usize::from(mouse.row - area.y),
            usize::from(mouse.column - area.x),
        ))
    }

    pub(crate) fn mouse(
        &mut self,
        mouse: MouseEvent,
        buffer: &Buffer,
        click: Option<ClickTarget>,
    ) -> Option<MouseAction> {
        if mouse.modifiers.contains(KeyModifiers::SHIFT) {
            self.drag = None;
            return None;
        }
        let point = Position::new(mouse.column, mouse.row);
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.drag = self
                    .areas
                    .iter()
                    .find(|area| area.contains(point))
                    .map(|area| {
                        let mut drag = Drag::new(
                            *area,
                            point,
                            buffer,
                            insets_for(&self.transcript_insets, *area),
                        );
                        if mouse.modifiers.is_empty() {
                            drag.click = click;
                        }
                        drag
                    });
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(drag) = &mut self.drag {
                    // Terminals can report a drag in the same cell, or clamp
                    // motion at the edge. Neither may activate a button.
                    drag.click = None;
                    drag.move_to(
                        point,
                        buffer,
                        insets_for(&self.transcript_insets, drag.area),
                    );
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let mut drag = self.drag.take()?;
                drag.move_to(
                    point,
                    buffer,
                    insets_for(&self.transcript_insets, drag.area),
                );
                if mouse.modifiers.is_empty() && drag.click == click && drag.click.is_some() {
                    return drag.click.map(MouseAction::Click);
                }
                return (drag.anchor != drag.end && !drag.text.trim().is_empty())
                    .then_some(MouseAction::Copy(drag.text));
            }
            MouseEventKind::Moved
            | MouseEventKind::Down(MouseButton::Middle | MouseButton::Right)
            | MouseEventKind::Drag(MouseButton::Middle | MouseButton::Right)
            | MouseEventKind::Up(MouseButton::Middle | MouseButton::Right)
            | MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => self.drag = None,
        }
        None
    }

    pub(crate) fn cancel_drag(&mut self) {
        self.drag = None;
    }

    pub(crate) fn is_selecting(&self) -> bool {
        self.drag
            .as_ref()
            .is_some_and(|drag| drag.anchor != drag.end)
    }

    pub(crate) fn set_messages_area(&mut self, area: Option<Rect>) {
        self.messages_area = area;
    }

    pub(crate) fn messages_area(&self) -> Option<Rect> {
        self.messages_area
    }

    pub(crate) fn clear(&mut self) {
        self.areas.clear();
        self.request_hits.clear();
        self.approval_hit = None;
        self.transcript_insets = None;
        self.messages_area = None;
        self.turn_hits = [None; 2];
        self.cancel_drag();
    }
}

fn insets_for(transcript: &Option<(Rect, Vec<TextInsets>)>, area: Rect) -> &[TextInsets] {
    transcript
        .as_ref()
        .filter(|(rect, _)| *rect == area)
        .map_or(&[], |(_, insets)| insets)
}

struct Drag {
    area: Rect,
    anchor: Position,
    click: Option<ClickTarget>,
    end: Position,
    text: String,
}

impl Drag {
    fn new(area: Rect, anchor: Position, buffer: &Buffer, insets: &[TextInsets]) -> Self {
        let mut drag = Self {
            area,
            anchor,
            click: None,
            end: anchor,
            text: String::new(),
        };
        drag.text = drag.project(buffer, insets).0;
        drag
    }

    fn move_to(&mut self, point: Position, buffer: &Buffer, insets: &[TextInsets]) {
        let end = Position::new(
            point.x.clamp(self.area.left(), self.area.right() - 1),
            point.y.clamp(self.area.top(), self.area.bottom() - 1),
        );
        if self.end != end {
            self.click = None;
            self.end = end;
            self.text = self.project(buffer, insets).0;
        }
    }

    fn project(&self, buffer: &Buffer, insets: &[TextInsets]) -> (String, Vec<Rect>) {
        let (start, end) = if (self.anchor.y, self.anchor.x) <= (self.end.y, self.end.x) {
            (self.anchor, self.end)
        } else {
            (self.end, self.anchor)
        };
        let mut text = String::new();
        let mut highlights = Vec::new();
        for row in start.y..=end.y {
            let inset = insets
                .get(usize::from(row - self.area.top()))
                .copied()
                .unwrap_or_default();
            if inset.left + inset.right >= self.area.width {
                continue;
            }
            if !highlights.is_empty() {
                text.push('\n');
            }
            let line_start = self.area.left() + inset.left;
            let from = if row == start.y {
                start.x.max(line_start)
            } else {
                line_start
            };
            let to = if row == end.y {
                end.x + 1
            } else {
                self.area.right()
            };
            let line_end = (line_start..self.area.right() - inset.right)
                .rev()
                .find(|&x| buffer[(x, row)].symbol() != " ")
                .map_or(line_start, |x| x + buffer[(x, row)].cell_width());
            let mut left = from;
            let mut width = 0;
            let mut x = line_start;
            while x < to.min(line_end) {
                let cell = &buffer[(x, row)];
                let next = x + cell.cell_width().max(1);
                if next > from {
                    text.push_str(cell.symbol());
                    left = left.min(x);
                    width += next - x;
                }
                x = next;
            }
            highlights.push(Rect::new(left, row, width, 1));
        }
        (text, highlights)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use crossterm::event::{Event, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use kuku_client::{HistoryEntry, HistoryKind};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Modifier;

    use crate::app::App;
    use crate::jobs::Job;
    use crate::ui::render;

    #[test]
    fn mouse_drag_skips_message_insets_and_preserves_literal_indentation() {
        let mut app = App::new(PathBuf::from("/workspace"), None);
        app.effects.clear();
        let messages = [
            (HistoryKind::User, "before 中\n  de\u{301}tail\n👩‍💻! after"),
            (HistoryKind::Assistant, "✓"),
        ];
        for (index, (kind, text)) in messages.into_iter().enumerate() {
            app.pane_mut().transcript.apply(
                HistoryEntry {
                    id: index as u64 + 1,
                    agent: "main".into(),
                    turn: Some(1),
                    kind,
                    text: Some(text.into()),
                    source: (kind == HistoryKind::User).then_some(kuku_client::InputSource::User),
                    turn_summary: None,
                    details: Default::default(),
                },
                None,
            );
        }
        app.pane_mut().draft.insert("Draft stays here");
        let mut terminal = Terminal::new(TestBackend::new(40, 24)).unwrap();
        let buffer = terminal
            .draw(|frame| render(frame, &mut app))
            .unwrap()
            .buffer;
        let (x, y) = cell(buffer, "中");
        let end = cell(buffer, "✓");
        let emoji = cell(buffer, "👩‍💻");
        let left = MouseButton::Left;
        app.event(mouse(MouseEventKind::Down(left), (x + 1, y)), buffer);
        app.event(mouse(MouseEventKind::Drag(left), end), buffer);
        let buffer = terminal
            .draw(|frame| render(frame, &mut app))
            .unwrap()
            .buffer;
        assert!(buffer[emoji].modifier.contains(Modifier::REVERSED));
        assert!(
            !buffer[(emoji.0 - 1, emoji.1)]
                .modifier
                .contains(Modifier::REVERSED)
        );
        app.event(mouse(MouseEventKind::Up(left), end), buffer);
        assert!(
            matches!(app.effects.as_slice(), [Job::Copy(text)] if text == "中\n  de\u{301}tail\n👩‍💻! after\n\n✓")
        );
        assert_eq!("Draft stays here", app.pane().draft.text());
    }

    #[test]
    fn held_click_survives_a_live_cell_update_only_over_the_same_target() {
        use super::{ClickTarget, MouseAction, TextSelection};
        use ratatui::layout::Rect;

        let area = Rect::new(0, 0, 12, 2);
        let mut buffer = Buffer::empty(area);
        let mut selection = TextSelection::default();
        selection.render(&mut buffer, &[area], None);
        let press = |kind| MouseEvent {
            kind,
            column: 1,
            row: 0,
            modifiers: KeyModifiers::NONE,
        };
        for same_target in [true, false] {
            selection.mouse(
                press(MouseEventKind::Down(MouseButton::Left)),
                &buffer,
                Some(ClickTarget::QueueInput("queue-1".into())),
            );
            buffer[(1, 0)].set_symbol(if same_target { "x" } else { "y" });
            selection.render(&mut buffer, &[area], None);
            let target = if same_target {
                ClickTarget::QueueInput("queue-1".into())
            } else {
                ClickTarget::Transcript
            };
            let released = selection.mouse(
                press(MouseEventKind::Up(MouseButton::Left)),
                &buffer,
                Some(target),
            );
            assert_eq!(
                same_target,
                matches!(released, Some(MouseAction::Click(ClickTarget::QueueInput(id))) if id == "queue-1")
            );
        }
    }

    fn cell(buffer: &Buffer, symbol: &str) -> (u16, u16) {
        let index = buffer
            .content
            .iter()
            .position(|cell| cell.symbol() == symbol)
            .unwrap_or_else(|| panic!("missing screen symbol {symbol:?}"));
        buffer.pos_of(index)
    }

    fn mouse(kind: MouseEventKind, (column, row): (u16, u16)) -> Event {
        Event::Mouse(MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    }
}
