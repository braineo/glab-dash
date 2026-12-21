use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::binding_group;
use crate::ui::styles;
use crate::ui::views::DetailState;
use glab_core::domain::{MergeRequest, RelatedItem};

binding_group! {
    /// An issue is named in the description, which nothing here can drop; a
    /// dependency on another merge request is stored and can be.
    pub MR_LINK_GROUP: "Linked Items" {
        ('L') => AddLink | "L" "Link an issue or merge request",
        ('d') => RemoveLink | "d" "Remove a dependency (on its row)",
        (key Enter) => OpenLink | "Enter" "Open the linked item",
    }
}

pub type MrDetailState = DetailState<MergeRequest>;

pub fn render(
    frame: &mut Frame,
    area: Rect,
    item: &MergeRequest,
    related: &[RelatedItem],
    state: &mut MrDetailState,
    ctx: &crate::ui::RenderCtx<'_>,
) {
    let chunks = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).split(area);
    render_header(frame, chunks[0], item, ctx);
    state.render_body(frame, chunks[1], item.description.as_deref(), related);
}

fn render_header(
    frame: &mut Frame,
    area: Rect,
    item: &MergeRequest,
    ctx: &crate::ui::RenderCtx<'_>,
) {
    let pipeline = item.pipeline_status().unwrap_or("none");
    let pipeline_icon = styles::pipeline_icon(pipeline);
    let state_icon = styles::state_icon(&item.state);

    let mut title = vec![Span::styled(
        format!(" !{}  ", item.iid),
        styles::bold(styles::text_dim()),
    )];
    if item.draft {
        title.push(Span::styled(
            format!("{} DRAFT ", styles::ICON_DRAFT),
            styles::draft_style(),
        ));
    }
    title.push(Span::styled(
        item.title.clone(),
        if item.draft {
            styles::draft_style()
        } else {
            styles::bold(styles::text_bright())
        },
    ));

    let mut status = vec![
        Span::raw(" "),
        Span::styled(
            format!("{state_icon} {}", item.state),
            styles::state_style(&item.state),
        ),
        styles::chip_sep(),
        Span::styled(
            format!("{pipeline_icon} {pipeline}"),
            styles::pipeline_style(pipeline),
        ),
        styles::chip_sep(),
        Span::styled(item.source_branch.clone(), styles::fg(styles::teal())),
        Span::styled(
            format!(" {} ", styles::ICON_ARROW),
            styles::help_desc_style(),
        ),
        Span::styled(item.target_branch.clone(), styles::fg(styles::teal())),
    ];
    let approved: Vec<&str> = item
        .approved_by
        .iter()
        .map(|a| a.username.as_str())
        .collect();
    if !approved.is_empty() {
        status.push(styles::chip_sep());
        status.push(Span::styled(
            format!("{} @{}", styles::ICON_CHECK, approved.join(" @")),
            styles::source_tracking_style(),
        ));
    }

    let mut people = vec![Span::raw(" ")];
    let assignees: Vec<&str> = item.assignees.iter().map(|a| a.username.as_str()).collect();
    let reviewers: Vec<&str> = item.reviewers.iter().map(|r| r.username.as_str()).collect();
    if assignees.is_empty() && reviewers.is_empty() {
        people.push(Span::styled("unassigned", styles::help_desc_style()));
    } else {
        if !assignees.is_empty() {
            people.push(Span::styled(
                format!("@{}", assignees.join(" @")),
                styles::fg(styles::text_bright()),
            ));
        }
        if !reviewers.is_empty() {
            if !assignees.is_empty() {
                people.push(styles::chip_sep());
            }
            people.push(Span::styled("review ", styles::help_desc_style()));
            people.push(Span::styled(
                format!("@{}", reviewers.join(" @")),
                styles::fg(styles::text_bright()),
            ));
        }
    }
    if !item.labels.is_empty() {
        people.push(Span::raw("  "));
        for label in &item.labels {
            let color = ctx.label_colors.get(label.as_str()).map(String::as_str);
            people.extend(styles::label_spans(label, color));
            people.push(Span::raw(" "));
        }
    }

    frame.render_widget(
        Paragraph::new(vec![
            Line::from(title),
            Line::from(status),
            Line::from(people),
        ])
        .style(Style::default().bg(styles::surface())),
        area,
    );
}
