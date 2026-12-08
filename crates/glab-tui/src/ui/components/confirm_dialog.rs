use super::centered_rect;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use crate::ui::styles;

pub fn render(frame: &mut Frame, area: Rect, title: &str, message: &str) {
    let popup = centered_rect(50, 20, area);
    frame.render_widget(Clear, popup);

    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            format!("  {message}"),
            styles::overlay_text_style(),
        )),
        Line::from(""),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("y", styles::overlay_key_style()),
            Span::styled(": confirm  ", styles::overlay_desc_style()),
            Span::styled("n/Esc", styles::overlay_key_style()),
            Span::styled(": cancel", styles::overlay_desc_style()),
        ]),
    ];

    let block = styles::overlay_block(title).border_style(styles::fg(styles::orange()));

    let paragraph = Paragraph::new(lines).block(block);
    frame.render_widget(paragraph, popup);
}
