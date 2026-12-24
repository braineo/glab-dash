use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, Paragraph, Row, Table};
use std::sync::Arc;

use crossterm::event::KeyEvent;

use crate::cmd::{Effects, EventResult};
use crate::keybindings::KeyAction;
use crate::ui::views::list_model::{self, ItemList, UserFilter};
use crate::ui::{RenderCtx, components, styles};
use glab_config::Config;
use glab_core::domain::{Issue, Item, Iteration};
use glab_core::sort::label_order::LabelOrders;
use glab_core::team::Scope;

#[derive(Debug, Clone, PartialEq)]
pub enum PlanningLayout {
    ThreeColumn,
    TwoColumn,
}

use crate::binding_group;

binding_group! {
    pub PLANNING_NAV_GROUP: "Planning Navigation" {
        ('[') => ColumnLeft | "[/]" "Switch column",
        (']') => ColumnRight,
        ('<') => ToggleColumnPrev | "</>" "Toggle prev/next column",
        ('>') => ToggleColumnNext,
        ('v') => ToggleLayout | "v" "Toggle 3-col / 2-col",
    }
}

#[derive(Default)]
pub struct PlanningColumn {
    pub list: ItemList<Issue>,
    pub filter: UserFilter,
}

pub struct PlanningViewState {
    pub focused_column: usize,
    pub columns: [PlanningColumn; 3],
    pub column_visible: [bool; 3],
    pub prev_iteration: Option<Iteration>,
    pub current_iteration: Option<Iteration>,
    pub next_iteration: Option<Iteration>,
    pub layout_mode: PlanningLayout,
}

impl Default for PlanningViewState {
    fn default() -> Self {
        Self {
            focused_column: 1, // start on current
            columns: [
                PlanningColumn::default(),
                PlanningColumn::default(),
                PlanningColumn::default(),
            ],
            column_visible: [true, true, true],
            prev_iteration: None,
            current_iteration: None,
            next_iteration: None,
            layout_mode: PlanningLayout::ThreeColumn,
        }
    }
}

impl PlanningViewState {
    pub fn handle_key(
        &mut self,
        key: &KeyEvent,
        action: Option<KeyAction>,
        fx: &mut Effects,
    ) -> EventResult {
        let col = &mut self.columns[self.focused_column];
        let child = list_model::handle_key(&mut col.list, &mut col.filter, key, action, fx);
        let (false, Some(action)) = (child.handled(), action) else {
            return child;
        };

        match action {
            KeyAction::ColumnLeft => self.move_focus_left(),
            KeyAction::ColumnRight => self.move_focus_right(),
            KeyAction::ToggleColumnPrev => {
                self.column_visible[0] = !self.column_visible[0];
                self.clamp_focus();
            }
            KeyAction::ToggleColumnNext => {
                self.column_visible[2] = !self.column_visible[2];
                self.clamp_focus();
            }
            KeyAction::ToggleLayout => {
                self.toggle_layout();
                fx.dirty.view_state = true;
            }
            _ => return EventResult::Bubble,
        }
        fx.dirty.selection = true;
        EventResult::Consumed
    }

    pub fn selected_issue<'a>(&self, issues: &'a [Arc<Issue>]) -> Option<&'a Arc<Issue>> {
        self.columns[self.focused_column].list.selected_item(issues)
    }

    fn visible_columns(&self) -> Vec<usize> {
        (0..3).filter(|&i| self.column_visible[i]).collect()
    }

    pub fn move_focus_left(&mut self) {
        let visible = self.visible_columns();
        if let Some(pos) = visible.iter().position(|&c| c == self.focused_column)
            && pos > 0
        {
            self.focused_column = visible[pos - 1];
        }
    }

    pub fn move_focus_right(&mut self) {
        let visible = self.visible_columns();
        if let Some(pos) = visible.iter().position(|&c| c == self.focused_column)
            && pos + 1 < visible.len()
        {
            self.focused_column = visible[pos + 1];
        }
    }

    pub fn clamp_focus(&mut self) {
        let visible = self.visible_columns();
        if !visible.is_empty() && !visible.contains(&self.focused_column) {
            self.focused_column = visible[visible.len() / 2];
        }
    }

    pub fn toggle_layout(&mut self) {
        self.layout_mode = match self.layout_mode {
            PlanningLayout::ThreeColumn => PlanningLayout::TwoColumn,
            PlanningLayout::TwoColumn => PlanningLayout::ThreeColumn,
        };
        // In 2-column mode col 0 is other, col 1 current, col 2 unused.
        if self.layout_mode == PlanningLayout::TwoColumn {
            self.column_visible = [true, true, false];
            if self.focused_column == 2 {
                self.focused_column = 1;
            }
        } else {
            self.column_visible = [true, true, true];
        }
    }

    /// By iteration; each column's own fuzzy search and sort run afterwards.
    /// Open issues only: planning is about work still to do.
    pub fn partition_issues(
        &mut self,
        issues: &[Arc<Issue>],
        scope: Scope,
        label_orders: &LabelOrders,
    ) {
        let anchors: Vec<_> = self
            .columns
            .iter()
            .map(|col| col.list.anchor(issues))
            .collect();
        for col in &mut self.columns {
            col.list.indices.clear();
        }

        let current_id = self.current_iteration.as_ref().map(|i| i.id.as_str());

        match self.layout_mode {
            PlanningLayout::ThreeColumn => {
                let prev_id = self.prev_iteration.as_ref().map(|i| i.id.as_str());
                let next_id = self.next_iteration.as_ref().map(|i| i.id.as_str());

                for (i, item) in issues.iter().enumerate() {
                    if !item.is_open() || !scope.owns_issue(item) {
                        continue;
                    }
                    let iter_id = item.iteration.as_ref().map(|it| it.id.as_str());
                    if iter_id == prev_id && prev_id.is_some() {
                        self.columns[0].list.indices.push(i);
                    } else if iter_id == current_id && current_id.is_some() {
                        self.columns[1].list.indices.push(i);
                    } else if iter_id == next_id && next_id.is_some() {
                        self.columns[2].list.indices.push(i);
                    }
                }
            }
            PlanningLayout::TwoColumn => {
                for (i, item) in issues.iter().enumerate() {
                    if !item.is_open() || !scope.owns_issue(item) {
                        continue;
                    }
                    let iter_id = item.iteration.as_ref().map(|it| it.id.as_str());
                    if iter_id == current_id && current_id.is_some() {
                        self.columns[1].list.indices.push(i);
                    } else {
                        self.columns[0].list.indices.push(i);
                    }
                }
            }
        }

        for (col, anchor) in self.columns.iter_mut().zip(&anchors) {
            list_model::settle_issues(
                &mut col.list,
                issues,
                &col.filter,
                label_orders,
                anchor.as_deref(),
            );
        }
    }
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    state: &mut PlanningViewState,
    issues: &[Arc<Issue>],
    config: &Config,
    active_team: Option<usize>,
    ctx: &RenderCtx,
) {
    let visible: Vec<usize> = state.visible_columns();
    if visible.is_empty() {
        let msg = Paragraph::new("No columns visible. Press [ or ] to show columns.");
        frame.render_widget(msg, area);
        return;
    }

    let constraints: Vec<Constraint> = visible
        .iter()
        .map(|_| Constraint::Ratio(1, u32::try_from(visible.len()).unwrap_or(u32::MAX)))
        .collect();
    let col_rects = Layout::horizontal(constraints).split(area);

    let team_members = config.members(active_team);

    for (vi, &col_idx) in visible.iter().enumerate() {
        let is_focused = col_idx == state.focused_column;
        render_column(
            frame,
            col_rects[vi],
            state,
            col_idx,
            issues,
            &team_members,
            is_focused,
            ctx,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn render_column(
    frame: &mut Frame,
    area: Rect,
    state: &mut PlanningViewState,
    col_idx: usize,
    issues: &[Arc<Issue>],
    team_members: &[String],
    is_focused: bool,
    _ctx: &RenderCtx,
) {
    let col = &state.columns[col_idx];
    let title = column_title(state, col_idx);
    let count = col.list.len();
    let total_weight: u32 = col
        .list
        .indices
        .iter()
        .filter_map(|&i| issues.get(i))
        .filter_map(|item| item.weight)
        .sum();
    let header_text = format!("{title}  ({count} issues, {total_weight}w)");

    let title = list_model::search_title(&header_text, &col.filter)
        .unwrap_or_else(|| Line::from(header_text));
    let mut block = list_model::column_block(title, is_focused);
    if col.filter.is_searching() {
        block = block.border_style(styles::fg(styles::cyan()));
    }

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 2 {
        return;
    }

    let workload = member_stats(&col.list.indices, issues, team_members);
    let stats_height = if workload.is_empty() {
        0
    } else {
        u16::try_from(workload.len())
            .unwrap_or(u16::MAX)
            .min(inner.height.saturating_sub(2))
    };

    let has_filter_bar = !col.filter.conditions.is_empty() || !col.filter.sort_specs.is_empty();
    let filter_bar_height = u16::from(has_filter_bar);

    let parts = Layout::vertical([
        Constraint::Length(filter_bar_height), // filter/sort bar
        Constraint::Min(1),                    // table
        Constraint::Length(stats_height),      // member stats
    ])
    .split(inner);

    if has_filter_bar {
        components::filter_bar::render(
            frame,
            parts[0],
            &col.filter.conditions,
            &col.filter.sort_specs,
            col.filter.bar_focused,
            col.filter.bar_selected,
        );
    }

    let rows: Vec<Row> = col
        .list
        .indices
        .iter()
        .filter_map(|&i| issues.get(i))
        .map(|item| {
            let status_icon = item
                .status_name()
                .map_or(styles::ICON_UNCHECK, styles::status_icon);
            let iid = format!("#{}", item.iid);
            let assignee = item.assignees.first().map_or("-", |u| u.username.as_str());
            let weight = item.weight.map_or_default(|w| format!("{w}w"));

            Row::new(vec![
                Cell::from(Span::styled(
                    status_icon,
                    styles::status_style(item.status_name().unwrap_or(&item.state)),
                )),
                Cell::from(Span::styled(iid, styles::fg(styles::text_dim()))),
                Cell::from(list_model::marked(
                    &item.title,
                    styles::fg(styles::text()),
                    &col.filter.fuzzy_query,
                    false,
                )),
                Cell::from(Span::styled(assignee, styles::fg(styles::cyan()))),
                Cell::from(Span::styled(weight, styles::fg(styles::yellow()))),
            ])
        })
        .collect();

    let widths = [
        Constraint::Length(2),  // status icon
        Constraint::Length(6),  // iid
        Constraint::Min(8),     // title
        Constraint::Length(10), // assignee
        Constraint::Length(4),  // weight
    ];

    let table = Table::new(rows, widths).row_highlight_style(styles::selected_style());

    state.columns[col_idx].list.set_limit(parts[1].height);
    frame.render_stateful_widget(
        table,
        parts[1],
        &mut state.columns[col_idx].list.table_state,
    );

    if stats_height > 0 {
        let stat_lines: Vec<Line> = workload
            .iter()
            .map(|(name, count, weight)| {
                Line::from(vec![
                    Span::styled(format!(" {name}"), styles::fg(styles::cyan())),
                    Span::styled(format!(": {count}"), styles::fg(styles::text())),
                    Span::styled(format!(" ({weight}w)"), styles::fg(styles::text_dim())),
                ])
            })
            .collect();
        let stats_widget = Paragraph::new(stat_lines);
        frame.render_widget(stats_widget, parts[2]);
    }
}

pub fn iteration_label(iter: &Iteration) -> String {
    if let Some(title) = iter.title.as_deref().filter(|t| !t.is_empty()) {
        return title.to_string();
    }
    // Auto-generated iterations have no title.
    match (&iter.start_date, &iter.due_date) {
        (Some(s), Some(d)) => format!("{s} — {d}"),
        (Some(s), None) => format!("{s} —"),
        (None, Some(d)) => format!("— {d}"),
        (None, None) => iter.id.clone(),
    }
}

fn column_title(state: &PlanningViewState, col_idx: usize) -> String {
    let title = |glyph: &str, fallback: &str, iteration: &Option<Iteration>| {
        let label = iteration.as_ref().map(iteration_label);
        format!("{glyph} {}", label.as_deref().unwrap_or(fallback))
    };
    match (&state.layout_mode, col_idx) {
        (PlanningLayout::ThreeColumn, 0) => title("\u{25c1}", "Previous", &state.prev_iteration),
        (PlanningLayout::ThreeColumn, 2) => title("\u{25b7}", "Next", &state.next_iteration),
        (PlanningLayout::TwoColumn, 0) => "Other".to_string(),
        (_, 1) => title("\u{25cf}", "Current", &state.current_iteration),
        _ => String::new(),
    }
}

fn member_stats(
    indices: &[usize],
    issues: &[Arc<Issue>],
    team_members: &[String],
) -> Vec<(String, usize, u32)> {
    let mut stats: Vec<(String, usize, u32)> = Vec::new();
    for member in team_members {
        let mut count = 0;
        let mut weight = 0u32;
        for &idx in indices {
            if let Some(item) = issues.get(idx)
                && item
                    .assignees
                    .iter()
                    .any(|a| a.username.eq_ignore_ascii_case(member))
            {
                count += 1;
                weight += item.weight.unwrap_or(0);
            }
        }
        if count > 0 {
            stats.push((member.clone(), count, weight));
        }
    }
    stats
}
