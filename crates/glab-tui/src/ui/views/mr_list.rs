use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table};
use std::sync::Arc;

use crate::cmd::{Effects, EventResult};
use crate::keybindings::KeyAction;
use crate::ui::views::list_model::{self, ItemList, UserFilter};
use crate::ui::{components, styles};
use glab_core::domain::{Item, MergeRequest};
use glab_core::filter::matches_mr;
use glab_core::sort;
use glab_core::sort::label_order::LabelOrders;
use glab_core::team::Scope;

#[derive(Default)]
pub struct MrListState {
    pub list: ItemList<MergeRequest>,
    pub filter: UserFilter,
}

impl MrListState {
    pub fn handle_key(
        &mut self,
        key: &KeyEvent,
        action: Option<KeyAction>,
        fx: &mut Effects,
    ) -> EventResult {
        list_model::handle_key(&mut self.list, &mut self.filter, key, action, fx)
    }

    pub fn apply_filters(
        &mut self,
        mrs: &[Arc<MergeRequest>],
        scope: Scope,
        label_orders: &LabelOrders,
    ) {
        let anchor = self.list.anchor(mrs);
        self.list.indices = mrs
            .iter()
            .enumerate()
            .filter(|(_, item)| scope.owns_mr(item))
            .filter(|(_, item)| matches_mr(item, &self.filter.conditions, scope.me))
            .filter(|(_, item)| {
                self.filter
                    .fuzzy_matches(&item.title, &list_model::mr_annotation(item))
            })
            .map(|(i, _)| i)
            .collect();

        sort::sort_mrs(
            &mut self.list.indices,
            mrs,
            &self.filter.sort_specs,
            label_orders,
        );

        self.list.restore(mrs, anchor.as_deref());
    }

    pub fn selected_mr<'a>(&self, mrs: &'a [Arc<MergeRequest>]) -> Option<&'a Arc<MergeRequest>> {
        self.list.selected_item(mrs)
    }
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    state: &mut MrListState,
    mrs: &[Arc<MergeRequest>],
    ctx: &crate::ui::RenderCtx<'_>,
) {
    let label_colors = ctx.label_colors;
    let has_selection = state.list.table_state.selected().is_some();
    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(1),
        Constraint::Length(if has_selection { 2 } else { 0 }),
    ])
    .split(area);

    components::filter_bar::render(
        frame,
        chunks[0],
        &state.filter.conditions,
        &state.filter.sort_specs,
        state.filter.bar_focused,
        state.filter.bar_selected,
    );

    let now = chrono::Utc::now();
    let selected_idx = state.list.table_state.selected();
    let table_block = list_model::search_block("Merge Requests", &state.filter);
    // Header row plus its bottom margin.
    state
        .list
        .set_limit(table_block.inner(chunks[1]).height.saturating_sub(2));
    let (window, mut table_state) = state.list.window();
    let query = state.filter.fuzzy_query.as_str();
    let mark = |text: &str, style| list_model::marked(text, style, query, true);
    let rows: Vec<Row> = window
        .clone()
        .zip(&state.list.indices[window])
        .map(|(row_idx, &idx)| {
            let item = &mrs[idx];
            let source_str = {
                let p = item.project_path();
                p.rsplit('/').next().unwrap_or(p).to_string()
            };
            let author = item.author.as_ref().map_or("-", |a| a.username.as_str());

            let pipeline_status = item.pipeline_status().unwrap_or("-");
            let pipeline_icon = styles::pipeline_icon(pipeline_status);

            let title = list_model::marked(&item.title, Style::default(), query, false);

            let state_text = list_model::show_mr_state(item);
            let state_style = styles::state_style(state_text);
            let mut state_line = mark(state_text, state_style);
            let state_icon = styles::state_icon(state_text);
            state_line
                .spans
                .insert(0, Span::styled(format!("{state_icon} "), state_style));

            let reviewers = item
                .reviewers
                .iter()
                .map(|r| r.username.as_str())
                .collect::<Vec<_>>()
                .join(",");

            let diff_cell = match item.diff_stats() {
                Some(d) => Cell::from(Line::from(vec![
                    Span::styled(format!("+{}", d.additions), styles::fg(styles::green())),
                    Span::raw(" "),
                    Span::styled(format!("-{}", d.deletions), styles::fg(styles::red())),
                ])),
                None => Cell::from(""),
            };

            let approval_cell = match item.approved {
                Some(false) => Cell::from(Span::styled(
                    styles::ICON_UNCHECK,
                    styles::fg(styles::red()),
                )),
                None if item.approved_by.is_empty() => Cell::from(""),
                Some(true) | None => Cell::from(Span::styled(
                    styles::ICON_CHECK,
                    styles::fg(styles::green()),
                )),
            };

            let threads_cell = match (item.unresolved_threads(), item.notes_count()) {
                (u, n) if u > 0 && n > 0 => Cell::from(Line::from(vec![
                    Span::styled(format!("{u}!"), styles::fg(styles::orange())),
                    Span::styled(format!(" {n}"), styles::fg(styles::text_dim())),
                ])),
                (u, 0) if u > 0 => {
                    Cell::from(Span::styled(format!("{u}!"), styles::fg(styles::orange())))
                }
                (_, n) if n > 0 => {
                    Cell::from(Span::styled(format!("{n}"), styles::fg(styles::text_dim())))
                }
                _ => Cell::from(""),
            };

            let age = list_model::format_age(&item.updated_at, now);

            let row = Row::new([
                Cell::from(mark(
                    &format!("!{}", item.iid),
                    styles::fg(styles::text_dim()),
                )),
                Cell::from(mark(&source_str, styles::source_external_style())),
                Cell::from(title),
                Cell::from(state_line),
                Cell::from(mark(author, styles::fg(styles::cyan()))),
                Cell::from(mark(&reviewers, styles::fg(styles::magenta()))),
                diff_cell,
                Cell::from({
                    let style = styles::pipeline_style(pipeline_status);
                    let mut line = mark(pipeline_status, style);
                    line.spans
                        .insert(0, Span::styled(format!("{pipeline_icon} "), style));
                    line
                }),
                approval_cell,
                threads_cell,
                Cell::from(Span::styled(age, styles::fg(styles::text_dim()))),
            ]);
            let is_selected = selected_idx == Some(row_idx);
            if is_selected {
                row.style(styles::selected_style())
            } else if !item.is_open() {
                row.style(styles::draft_style())
            } else if row_idx % 2 == 1 {
                row.style(styles::row_alt_style())
            } else {
                row
            }
        })
        .collect();

    let widths = [
        Constraint::Length(7),  // IID
        Constraint::Length(10), // Source
        Constraint::Min(20),    // Title
        Constraint::Length(9),  // State
        Constraint::Length(12), // Author
        Constraint::Length(12), // Reviewer
        Constraint::Length(14), // +/- diff
        Constraint::Length(12), // Pipeline
        Constraint::Length(3),  // Approved (icon only)
        Constraint::Length(8),  // Threads
        Constraint::Length(8),  // Age
    ];

    let header = Row::new(vec![
        "ID", "Source", "Title", "State", "Author", "Reviewer", "+/-", "Pipeline", " A", "Threads",
        "Updated",
    ])
    .style(styles::header_style())
    .bottom_margin(1);

    let table = Table::new(rows, widths)
        .header(header)
        .highlight_symbol(styles::ICON_SELECTOR)
        .block(table_block);

    frame.render_stateful_widget(table, chunks[1], &mut table_state);

    if let Some(item) = state.list.selected_item(mrs) {
        let spans = list_model::label_preview(&item.labels, label_colors);
        let pipeline_status = item.pipeline_status().unwrap_or("none");

        let mut detail_spans = vec![
            Span::styled(" Branch: ", styles::help_desc_style()),
            Span::styled(&item.source_branch, styles::fg(styles::teal())),
            Span::styled(
                format!(" {} ", styles::ICON_ARROW),
                styles::help_desc_style(),
            ),
            Span::styled(&item.target_branch, styles::fg(styles::teal())),
            Span::styled("  Pipeline: ", styles::help_desc_style()),
            Span::styled(pipeline_status, styles::pipeline_style(pipeline_status)),
        ];

        let approved_by: Vec<&str> = item
            .approved_by
            .iter()
            .map(|a| a.username.as_str())
            .collect();
        if !approved_by.is_empty() {
            detail_spans.push(Span::styled("  Approved: ", styles::help_desc_style()));
            detail_spans.push(Span::styled(
                format!("{} {}", styles::ICON_CHECK, approved_by.join(", ")),
                styles::source_tracking_style(),
            ));
        }

        if let Some(stats) = item.diff_stats() {
            detail_spans.push(Span::styled("  Diff: ", styles::help_desc_style()));
            detail_spans.push(Span::styled(
                format!("+{}", stats.additions),
                styles::fg(styles::green()),
            ));
            detail_spans.push(Span::styled(
                format!(" -{}", stats.deletions),
                styles::fg(styles::red()),
            ));
            {
                let f = stats.file_count;
                detail_spans.push(Span::styled(
                    format!(" ({f} files)"),
                    styles::help_desc_style(),
                ));
            }
        }

        let preview = Paragraph::new(vec![Line::from(spans), Line::from(detail_spans)])
            .style(ratatui::style::Style::default().bg(styles::surface()));
        frame.render_widget(preview, chunks[2]);
    }
}
