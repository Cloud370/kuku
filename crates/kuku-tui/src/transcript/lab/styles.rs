//! One selector for the offline footer and the live preview header.
//! Only the live host has its own toolbar. Samples inherit the offline layout.
use super::{Strip, Viewer, colors::Colors, layout::FOCUS_STYLE};
use crate::transcript::Transcript;
use crate::{
    app::{Address, App},
    i18n::ui,
    theme::{ACCENT, INPUT, MUTED, PANEL, Palette, WARNING, emphasis},
};
use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Position, Rect},
    style::Style,
    text::Line,
};

pub(super) fn control(event: &Event, buttons: &[(Rect, KeyCode)]) -> Option<KeyCode> {
    match event {
        Event::Key(k)
            if k.kind != KeyEventKind::Release
                && (k.modifiers.is_empty()
                    || k.modifiers == KeyModifiers::ALT
                    || k.code == KeyCode::BackTab) =>
        {
            Some(k.code)
        }
        Event::Mouse(m) if m.kind == MouseEventKind::Down(MouseButton::Left) => {
            let point = Position::new(m.column, m.row);
            buttons
                .iter()
                .find(|(area, _)| area.contains(point))
                .map(|(_, code)| *code)
        }
        _ => None,
    }
}

pub(super) fn names() -> [&'static str; 5] {
    let t = ui();
    [
        t.lab_original(),
        t.lab_flow(),
        t.lab_terminal(),
        t.lab_reader(),
        t.lab_focus(),
    ]
}

pub(super) fn chooser(bar: &mut Strip<'_, '_>, style: u8) {
    use KeyCode::*;
    let t = ui();
    let names = names();
    let description = match style {
        1 => t.lab_style_flow(),
        2 => t.lab_style_commands(),
        3 => t.lab_style_fold(),
        FOCUS_STYLE => t.lab_style_focus(),
        _ => t.lab_style_native(),
    };
    let selected = style as usize;
    let apply = format!(" Enter {} ", t.lab_style_apply());
    let cancel = format!(" Esc {} ", t.lab_style_cancel());
    let controls = Line::raw(&apply).width() + Line::raw(&cancel).width();
    let tabs = names
        .iter()
        .map(|name| Line::raw(*name).width() + 4)
        .sum::<usize>();
    let nav = format!("  ←→ {}   ", t.lab_style_preview());
    let width = usize::from(bar.space.width);
    let nav = if width >= tabs + controls + Line::raw(&nav).width() {
        nav
    } else {
        " ←→  ".to_owned()
    };
    if width >= tabs + controls + Line::raw(&nav).width() {
        bar.label(nav, MUTED);
        for i in (1..names.len()).chain([0]) {
            let mark = if i == selected { '›' } else { ' ' };
            bar.button(
                Char(char::from(b'0' + i as u8)),
                format!(" {mark} {} ", names[i]),
                selected == i,
            );
        }
        let hint = format!("    {description}  ");
        if usize::from(bar.space.width) >= controls + Line::raw(&hint).width() {
            bar.label(hint, MUTED);
        }
    } else {
        bar.button(Left, " ‹ ", false);
        bar.label(names[selected].to_owned(), ACCENT);
        bar.button(Right, " › ", false);
    }
    let gap = usize::from(bar.space.width).saturating_sub(controls);
    if gap > 0 {
        bar.label(" ".repeat(gap), MUTED);
    }
    if usize::from(bar.space.width) >= controls {
        bar.button(Enter, apply, false);
        bar.button(Esc, cancel, false);
    } else {
        bar.button(Enter, "  ↵  ", false);
        bar.button(Esc, "Esc", false);
    }
}

struct LiveBar {
    colors: Colors,
    buttons: Vec<(Rect, KeyCode)>,
}

pub(crate) struct WorkspaceView {
    pub(super) view: Viewer,
    pub(crate) editing: Option<bool>,
    address: Option<Address>,
    live: Option<LiveBar>,
}

// The replay borrows the real draft, caret and recipient hit test. Keep
// the activity strip outside the input surface and reserve only its prefix.
pub(crate) struct ReplayComposer {
    recipient: Line<'static>,
    status: Line<'static>,
}

impl ReplayComposer {
    pub(crate) fn prefix(&self) -> usize {
        self.recipient.width() + 2
    }

    pub(crate) fn draw(
        self,
        frame: &mut Frame<'_>,
        editor: Rect,
        heading: Rect,
        draft: &mut Rect,
    ) -> Rect {
        let prefix = self.prefix() as u16;
        // Move the top padding below the status without moving the draft.
        let heading = Rect {
            y: editor.y,
            ..heading
        };
        frame.render_widget(self.status, heading);
        let top = heading.bottom().saturating_add(1).min(draft.y);
        let surface = Rect::new(
            editor.x,
            top,
            editor.width,
            editor.bottom().saturating_sub(top),
        );
        frame
            .buffer_mut()
            .set_style(surface, Style::new().bg(INPUT));
        let target = Rect::new(draft.x, draft.y, self.recipient.width() as u16, 1);
        frame.render_widget(self.recipient, target);
        draft.x += prefix;
        draft.width -= prefix;
        target
    }
}

impl App {
    pub(crate) fn focus_layout(&self) -> bool {
        self.lab.as_ref().is_some_and(|lab| {
            lab.view.style == FOCUS_STYLE && (lab.editing.is_some() || lab.live.is_some())
        })
    }
}

impl WorkspaceView {
    pub(crate) fn replay_composer(
        &self,
        app: &crate::app::App,
        width: usize,
    ) -> Option<ReplayComposer> {
        let focus = self.editing.is_some() && app.focus_layout();
        let status = match &self.view.motion {
            Some(preview) if !preview.single => preview.status(focus),
            _ if focus => {
                let phase = app.pane().composer_activity();
                if phase.executing() {
                    Line::styled(phase.label(), Style::new().fg(MUTED))
                } else {
                    Line::default()
                }
            }
            _ => return None,
        };
        let mut recipient = Line::styled(format!("@{}", app.active.agent), emphasis(ACCENT));
        if focus {
            recipient.push_span(ratatui::text::Span::styled("  ›", Style::new().fg(MUTED)));
        }
        let composer = ReplayComposer { recipient, status };
        (width > composer.prefix() + 4).then_some(composer)
    }

    pub(crate) fn live(style: u8) -> Box<Self> {
        Box::new(Self {
            view: Viewer::new(style),
            editing: None,
            address: None,
            live: Some(LiveBar {
                colors: Colors::initial(style),
                buttons: Vec::new(),
            }),
        })
    }

    pub(super) fn embedded(style: u8) -> Box<Self> {
        Box::new(Self {
            view: Viewer::new(style),
            editing: None,
            address: None,
            live: None,
        })
    }

    pub(crate) fn workspace_area(&self, area: Rect) -> Rect {
        if self.editing.is_some() || self.live.is_some() && self.view.style == FOCUS_STYLE {
            super::layout::column(area, self.view.style)
        } else {
            area
        }
    }

    pub(crate) fn live_palette(&self) -> Option<&Palette> {
        self.live.as_ref()?.colors.preview.as_ref()
    }

    pub(crate) fn live_input(&mut self, event: &Event) -> bool {
        if let Some(bar) = &mut self.live {
            let key = control(event, &bar.buttons);
            if self.view.compare(key) {
                return true;
            }
            if matches!(event, Event::Mouse(_))
                || matches!(event, Event::Key(k) if k.modifiers == KeyModifiers::ALT)
            {
                match key {
                    Some(KeyCode::Char('c')) => {
                        bar.colors.cycle();
                        return true;
                    }
                    Some(KeyCode::Char('t')) => {
                        bar.colors.switch_light();
                        return true;
                    }
                    Some(KeyCode::Char('o')) if self.view.style != 0 => {
                        self.view.toggle_details();
                        return true;
                    }
                    _ => {}
                }
            }
        }
        matches!(event, Event::Mouse(m) if self.view.style != 0 && self.view.live_mouse(m))
    }

    pub(crate) fn live_header(&mut self, frame: &mut Frame<'_>, area: Rect) -> Rect {
        let Some(live) = &mut self.live else {
            return area;
        };
        let [bar, body] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
        let t = ui();
        live.buttons.clear();
        let mut row = Strip::new(frame, bar, &mut live.buttons, PANEL);
        if self.view.comparing() {
            chooser(&mut row, self.view.style);
            return body;
        }
        row.label(format!(" UI LAB  ·  {}   ", t.lab_live()), WARNING);
        row.button(KeyCode::F(9), format!(" F9 {}  ", t.lab_style()), false);
        row.label(
            format!("   {}    ", names()[self.view.style as usize]),
            ACCENT,
        );
        let palette = if live.colors.preview.is_some() {
            live.colors.name()
        } else {
            t.lab_palette()
        };
        let mode = if live.colors.light {
            t.lab_light()
        } else {
            t.lab_dark()
        };
        for (c, description) in [('c', palette), ('t', mode), ('o', self.view.all_label())] {
            if c == 'o' && self.view.style == 0 {
                break;
            }
            let label = format!(" Alt+{} {description}  ", c.to_ascii_uppercase());
            if Line::raw(&label).width() > usize::from(row.space.width) {
                break;
            }
            row.button(KeyCode::Char(c), label, false);
        }
        body
    }

    pub(crate) fn draw_live(
        &mut self,
        frame: &mut Frame<'_>,
        body: Rect,
        transcript: &mut Transcript,
        active: &Address,
    ) -> bool {
        if self.address.as_ref() != Some(active) {
            if self.address.is_some() {
                self.view.reset();
            }
            self.address = Some(active.clone());
        }
        if self.view.style == 0 || transcript.recent.records.is_empty() {
            return false;
        }
        self.view.draw(frame, body, transcript);
        true
    }
}
