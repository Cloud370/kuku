use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use crate::theme::transcript_background;

pub(crate) fn render(
    frame: &mut Frame<'_>,
    body: Rect,
    lines: Vec<Line<'static>>,
    turn_rows: Vec<std::ops::Range<usize>>,
) {
    frame
        .buffer_mut()
        .set_style(body, Style::new().bg(Color::Reset));
    for rows in turn_rows {
        let area = Rect::new(
            body.x,
            body.y + rows.start as u16,
            body.width,
            rows.len() as u16,
        );
        frame.buffer_mut().set_style(area, transcript_background());
    }
    frame.render_widget(Paragraph::new(lines), body);
}
