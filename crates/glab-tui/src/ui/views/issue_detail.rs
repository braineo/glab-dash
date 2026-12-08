use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::binding_group;
use crate::ui::styles;
use crate::ui::views::DetailState;
use glab_core::domain::RelatedItem;
use glab_core::domain::{Issue, Item};

binding_group! {
    /// Ahead of the shared conversation group, which both details compose.
    pub ISSUE_LINK_GROUP: "Linked Issues" {
        ('L') => AddLink | "L" "Link an issue",
        ('d') => RemoveLink | "d" "Unlink (on a link row)",
        (key Enter) => OpenLink | "Enter" "Open the linked item",
    }
}

pub type IssueDetailState = DetailState<Issue>;

pub fn render(
    frame: &mut Frame,
    area: Rect,
    item: &Issue,
    related: &[RelatedItem],
    state: &mut IssueDetailState,
    ctx: &crate::ui::RenderCtx<'_>,
) {
    let chunks = Layout::vertical([Constraint::Length(2), Constraint::Min(1)]).split(area);
    render_header(frame, chunks[0], item, ctx);
    state.render_body(frame, chunks[1], item.description.as_deref(), related);
}

/// A field with nothing to say is left out rather than printed as "none".
fn render_header(frame: &mut Frame, area: Rect, item: &Issue, ctx: &crate::ui::RenderCtx<'_>) {
    let (icon, text, style) = if let Some(status) = item.status_name() {
        (
            styles::status_icon(status),
            status.to_string(),
            styles::status_style(status),
        )
    } else {
        let icon = styles::state_icon(&item.state);
        (icon, item.state.clone(), styles::state_style(&item.state))
    };

    let title = Line::from(vec![
        Span::styled(
            format!(" #{}  ", item.iid),
            styles::bold(styles::text_dim()),
        ),
        Span::styled(item.title.clone(), styles::bold(styles::text_bright())),
    ]);

    let mut meta = vec![
        Span::raw(" "),
        Span::styled(format!("{icon} {text}"), style),
    ];
    if let Some(author) = &item.author {
        meta.push(styles::chip_sep());
        meta.push(Span::styled(
            format!("@{}", author.username),
            styles::fg(styles::text()),
        ));
    }
    let assignees: Vec<&str> = item.assignees.iter().map(|a| a.username.as_str()).collect();
    if !assignees.is_empty() {
        meta.push(Span::styled(
            format!(" {} ", styles::ICON_ARROW),
            styles::help_desc_style(),
        ));
        meta.push(Span::styled(
            format!("@{}", assignees.join(" @")),
            styles::fg(styles::text_bright()),
        ));
    }
    meta.push(styles::chip_sep());
    meta.push(Span::styled(
        item.project_path().to_string(),
        styles::help_desc_style(),
    ));
    if !item.labels.is_empty() {
        meta.push(Span::raw(" "));
        for label in &item.labels {
            let color = ctx.label_colors.get(label.as_str()).map(String::as_str);
            meta.extend(styles::label_spans(label, color));
            meta.push(Span::raw(" "));
        }
    }

    frame.render_widget(
        Paragraph::new(vec![title, Line::from(meta)]).style(Style::default().bg(styles::surface())),
        area,
    );
}
