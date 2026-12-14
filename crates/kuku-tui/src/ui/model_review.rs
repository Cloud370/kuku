//! Keep the scope and explicit choices visible while longer details scroll.
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::Line,
    widgets::Paragraph,
};

use crate::{
    i18n::ui,
    markup::{render_literal, wrap},
    menu::{Choice, ChoiceKind, Picker, PickerKind},
    text::shorten,
    theme::{ACCENT, ERROR, MUTED, WARNING, emphasis, focused_row},
};

pub(super) fn render(
    frame: &mut Frame<'_>,
    inner: Rect,
    picker: &mut Picker,
) -> (usize, usize, usize) {
    let width = usize::from(inner.width).max(1);
    let t = ui();
    let remove = picker.kind == PickerKind::RemovalReview;
    let blocked = remove && picker.removal.is_none();
    let mut details = wrap(render_literal(&picker.header, Style::new()), width);
    if let Some(first) = details.first_mut() {
        first.style = emphasis(ACCENT);
    }
    let effect = if remove {
        picker.problem.as_deref().unwrap_or("")
    } else {
        ui().models_default_scope()
    };
    let mut impact = if effect.is_empty() {
        Vec::new()
    } else {
        wrap(
            render_literal(
                effect,
                Style::new().fg(if blocked { WARNING } else { MUTED }),
            ),
            width,
        )
    };
    // A clipped target or confirmation label must not become a blind action.
    let enough = inner.width >= 32
        && usize::from(inner.height)
            >= impact.len()
                + if blocked {
                    3
                } else if remove {
                    8
                } else {
                    6
                };
    let enabled = !blocked && enough;
    let cancel = if remove {
        ChoiceKind::CancelRemoval
    } else {
        ChoiceKind::CancelModelDefault
    };
    let count = 1 + usize::from(enabled);
    if picker.choice_count() != count {
        let mut choices = Vec::with_capacity(count);
        if enabled {
            choices.push(if remove {
                Choice::new(t.models_confirm(), "", ChoiceKind::ConfirmRemoval)
            } else {
                Choice::new(
                    ui().models_save_default(),
                    "",
                    ChoiceKind::ConfirmModelDefault,
                )
            });
        }
        choices.push(Choice::new(t.models_cancel(), "", cancel));
        picker.set_local(choices);
        picker.selected = count - 1;
    }
    if !enough && blocked {
        details = std::mem::take(&mut impact);
    } else if !enough {
        impact.clear();
        details = wrap(render_literal(t.models_small(), emphasis(ERROR)), width);
    }
    let [info, effect, list, footer] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(impact.len() as u16),
        Constraint::Length(count as u16),
        Constraint::Length(1),
    ])
    .areas(inner);
    let page = usize::from(info.height);
    let scroll = details.len() > page;
    picker.header_top = picker.header_top.min(details.len().saturating_sub(page));
    frame.render_widget(
        Paragraph::new(
            details
                .into_iter()
                .skip(picker.header_top)
                .take(page)
                .collect::<Vec<_>>(),
        ),
        info,
    );
    frame.render_widget(Paragraph::new(impact), effect);
    for (index, c) in picker
        .visible_choices()
        .iter()
        .enumerate()
        .take(list.height.into())
    {
        let selected = index == picker.selected;
        let rect = Rect::new(list.x, list.y + index as u16, list.width, 1);
        let style = if selected {
            focused_row()
        } else {
            Style::new()
        };
        let style = if remove && index == 0 && enabled {
            style.fg(WARNING)
        } else {
            style
        };
        frame.render_widget(
            Paragraph::new(format!("{} {}", if selected { "›" } else { " " }, c.label))
                .style(style),
            rect,
        );
    }
    picker.set_rows(list, 0..count, 1);
    let mut hint = if enabled {
        t.models_decision()
    } else {
        t.models_blocked()
    }
    .to_owned();
    if scroll && enough {
        hint = format!("{}   {hint}", t.models_page());
    }
    frame.render_widget(
        Line::styled(shorten(&hint, width), Style::new().fg(MUTED)),
        footer,
    );
    (width, count, page)
}
