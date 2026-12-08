use super::centered_rect;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use crate::ui::styles;

pub fn render(frame: &mut Frame, area: Rect, message: &str) {
    let popup = centered_rect(70, 40, area);
    frame.render_widget(Clear, popup);

    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled("  ✗ Error", styles::error_style())),
        Line::from(""),
    ];

    for line in message.lines() {
        lines.push(Line::from(Span::styled(
            format!("  {line}"),
            styles::overlay_text_style(),
        )));
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "  Press any key to dismiss",
        styles::overlay_desc_style(),
    )));

    let block = styles::overlay_block("Error").border_style(styles::fg(styles::red()));

    let paragraph = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, popup);
}
