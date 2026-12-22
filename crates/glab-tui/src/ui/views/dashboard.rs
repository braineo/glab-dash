use chrono::{DateTime, Local, NaiveDate, Utc};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Cell, Paragraph, Row, Table};
use std::sync::Arc;

use crossterm::event::KeyEvent;

use crate::cmd::{Effects, EventResult};
use crate::keybindings::KeyAction;
use crate::ui::styles;
use crate::ui::views::list_model::{self, ItemList, UserFilter};
use glab_config::Config;
use glab_core::domain::{Issue, Item, Iteration, MergeRequest, WorkItemStatus};
use glab_core::kanban::KanbanColumn;
use glab_core::sort::label_order::LabelOrders;
use glab_core::team::Scope;

use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HealthTab {
    #[default]
    UnplannedWork,
    ShadowWork,
    AtRisk,
}

impl HealthTab {
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::UnplannedWork => Self::ShadowWork,
            Self::ShadowWork => Self::AtRisk,
            Self::AtRisk => Self::UnplannedWork,
        }
    }

    #[must_use]
    pub fn prev(self) -> Self {
        match self {
            Self::UnplannedWork => Self::AtRisk,
            Self::ShadowWork => Self::UnplannedWork,
            Self::AtRisk => Self::ShadowWork,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BurnRate {
    OnTrack,
    Behind,
    Ahead,
    #[default]
    Unknown,
}

use crate::binding_group;

binding_group! {
    /// Ahead of the filter group, so the board's `Tab` wins over the filter
    /// bar's.
    pub BOARD_NAV_GROUP: "Board Navigation" {
        (key Tab) => ToggleDashboardFocus | "Tab" "Toggle health/board focus",
        ('[') => ColumnLeft | "[/]" "Switch column/tab",
        (key Left) => ColumnLeft,
        (']') => ColumnRight,
        (key Right) => ColumnRight,
    }
}

#[derive(Default)]
pub struct IterationHealth {
    pub total_issues: usize,
    pub done_issues: usize,
    pub days_elapsed: i64,
    pub days_remaining: i64,
    pub days_total: i64,
    pub burn_rate: BurnRate,
    /// One per `HealthTab`, in its order.  Indices into `App::data.issues`.
    pub lists: [ItemList<Issue>; 3],
    pub unplanned_work_loading: bool,
    pub active_tab: HealthTab,
}

impl IterationHealth {
    pub fn handle_key(&mut self, action: KeyAction, fx: &mut Effects) -> EventResult {
        list_model::handle_nav(self.active_list_mut(), action, fx)
    }

    pub fn active_list(&self) -> &ItemList<Issue> {
        &self.lists[self.active_tab as usize]
    }

    pub fn active_list_mut(&mut self) -> &mut ItemList<Issue> {
        &mut self.lists[self.active_tab as usize]
    }

    pub fn active_tab_loading(&self) -> bool {
        match self.active_tab {
            HealthTab::UnplannedWork => self.unplanned_work_loading,
            HealthTab::ShadowWork | HealthTab::AtRisk => false,
        }
    }

    pub fn selected_issue<'a>(&self, issues: &'a [Arc<Issue>]) -> Option<&'a Arc<Issue>> {
        self.active_list().selected_item(issues)
    }
}

pub struct StatusColumn {
    pub column: KanbanColumn,
    pub list: ItemList<Issue>,
}

const DEFAULT_VISIBLE_COLUMNS: usize = 3;

#[derive(Default)]
pub struct IterationBoardState {
    pub columns: Vec<StatusColumn>,
    pub focused_column: usize,
    pub filter: UserFilter,
    /// `[`, `]`, `j` and `k` steer the health panel rather than the board.
    pub health_focused: bool,
}

impl IterationBoardState {
    pub fn handle_key(
        &mut self,
        key: &KeyEvent,
        action: Option<KeyAction>,
        mut health: Option<&mut IterationHealth>,
        fx: &mut Effects,
    ) -> EventResult {
        if list_model::handle_filter_key(&mut self.filter, key, fx) {
            return EventResult::Consumed;
        }

        let Some(action) = action else {
            return EventResult::Bubble;
        };

        let child = if self.health_focused {
            health
                .as_mut()
                .map_or(EventResult::Bubble, |h| h.handle_key(action, fx))
        } else {
            self.columns
                .get_mut(self.focused_column)
                .map_or(EventResult::Bubble, |col| {
                    list_model::handle_nav(&mut col.list, action, fx)
                })
        };
        if child.handled() {
            return child;
        }

        match action {
            KeyAction::ToggleDashboardFocus => self.health_focused = !self.health_focused,
            KeyAction::ColumnLeft => {
                if let Some(h) = health.as_mut().filter(|_| self.health_focused) {
                    h.active_tab = h.active_tab.prev();
                    h.active_list_mut().table_state.select(Some(0));
                } else if !self.health_focused && !self.columns.is_empty() {
                    self.focused_column = self.focused_column.saturating_sub(1);
                }
            }
            KeyAction::ColumnRight => {
                if let Some(h) = health.as_mut().filter(|_| self.health_focused) {
                    h.active_tab = h.active_tab.next();
                    h.active_list_mut().table_state.select(Some(0));
                } else if !self.health_focused && self.focused_column + 1 < self.columns.len() {
                    self.focused_column += 1;
                }
            }
            KeyAction::StartSearch => self.filter.start_search(),
            _ => return EventResult::Bubble,
        }
        fx.dirty.selection = true;
        EventResult::Consumed
    }

    /// Falls back to one column per status when none are configured.
    pub fn build_columns(&mut self, statuses: &[WorkItemStatus], configured: &[KanbanColumn]) {
        let columns = if configured.is_empty() {
            KanbanColumn::from_statuses(statuses)
        } else {
            configured.to_vec()
        };
        // Runs on every refresh: a column keeps its list, and so its cursor.
        let mut old = std::mem::take(&mut self.columns);
        self.columns = columns
            .into_iter()
            .map(|column| {
                let list = old
                    .iter_mut()
                    .find(|c| c.column.name == column.name)
                    .map_or_else(ItemList::default, |c| std::mem::take(&mut c.list));
                StatusColumn { column, list }
            })
            .collect();
        if self.focused_column >= self.columns.len() {
            self.focused_column = self.columns.len().saturating_sub(1);
        }
    }

    fn window_start(&self, visible: usize) -> usize {
        let total = self.columns.len();
        if total <= visible {
            return 0;
        }
        let half = visible / 2;
        let start = self.focused_column.saturating_sub(half);
        start.min(total - visible)
    }

    /// Current iteration only; the shared fuzzy search and sort run per
    /// column afterwards.
    pub fn partition_issues(
        &mut self,
        issues: &[Arc<Issue>],
        current_iteration: Option<&Iteration>,
        label_orders: &LabelOrders,
        scope: Scope,
    ) {
        let anchors: Vec<_> = self
            .columns
            .iter()
            .map(|col| col.list.anchor(issues))
            .collect();
        for col in &mut self.columns {
            col.list.indices.clear();
        }

        let current_id = current_iteration.map(|i| i.id.as_str());

        for (i, item) in issues.iter().enumerate() {
            let iter_id = item.iteration.as_ref().map(|it| it.id.as_str());
            if iter_id != current_id || current_id.is_none() || !scope.owns_issue(item) {
                continue;
            }

            // Left off the board entirely, rather than filed under whichever
            // column happens to be first.
            let Some(col_idx) = self
                .columns
                .iter()
                .position(|c| c.column.matches(item.status_name()))
            else {
                continue;
            };

            self.columns[col_idx].list.indices.push(i);
        }

        for (col, anchor) in self.columns.iter_mut().zip(&anchors) {
            col.list.indices.retain(|&i| {
                glab_core::filter::condition::matches_issue(
                    &issues[i],
                    &self.filter.conditions,
                    scope.me,
                )
            });
            list_model::settle_issues(
                &mut col.list,
                issues,
                &self.filter,
                label_orders,
                anchor.as_deref(),
            );
        }
    }

    pub fn selected_issue<'a>(&self, issues: &'a [Arc<Issue>]) -> Option<&'a Arc<Issue>> {
        self.columns
            .get(self.focused_column)
            .and_then(|col| col.list.selected_item(issues))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render(
    frame: &mut Frame,
    area: Rect,
    config: &Config,
    active_team: Option<usize>,
    issues: &[Arc<Issue>],
    mrs: &[Arc<MergeRequest>],
    loading: bool,
    board: &mut IterationBoardState,
    current_iteration: Option<&Iteration>,
    health: Option<&mut IterationHealth>,
    unplanned_work_cache: &HashMap<String, DateTime<Utc>>,
) {
    let chunks = Layout::vertical([
        Constraint::Length(3),      // Header
        Constraint::Percentage(35), // Summary + Health
        Constraint::Min(5),         // Iteration board
    ])
    .split(area);

    let team_name = active_team
        .and_then(|idx| config.teams.get(idx))
        .map_or("all", |t| t.name.as_str());
    let tracking_display = config.team_tracking_projects(active_team).join(", ");
    let header_text = Line::from(vec![
        Span::styled(
            format!(" {} glab-dash", styles::ICON_DASHBOARD),
            styles::title_style(),
        ),
        Span::styled(styles::ICON_SEPARATOR, styles::help_desc_style()),
        Span::styled(format!("Team: {team_name}"), styles::fg(styles::teal())),
        Span::styled(styles::ICON_SEPARATOR, styles::help_desc_style()),
        Span::styled(
            format!("Tracking: {tracking_display}"),
            styles::help_desc_style(),
        ),
        if loading {
            Span::styled(
                format!(" {}", styles::ICON_LOADING),
                styles::fg(styles::yellow()),
            )
        } else {
            Span::raw("")
        },
    ]);
    let header = Paragraph::new(header_text).block(
        Block::default()
            .borders(Borders::BOTTOM)
            .border_type(BorderType::Rounded)
            .border_style(styles::fg(styles::border())),
    );
    frame.render_widget(header, chunks[0]);

    let content_chunks =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(chunks[1]);
    let scope = config.scope(active_team);
    let open: Vec<&Arc<Issue>> = issues
        .iter()
        .filter(|i| i.is_open() && scope.owns_issue(i))
        .collect();
    let open_mrs: Vec<&Arc<MergeRequest>> = mrs
        .iter()
        .filter(|m| m.is_open() && scope.owns_mr(m))
        .collect();
    render_quick_stats(
        frame,
        content_chunks[0],
        config,
        active_team,
        &open,
        &open_mrs,
    );
    render_iteration_health(
        frame,
        content_chunks[1],
        health,
        current_iteration,
        board.health_focused,
        issues,
        unplanned_work_cache,
    );

    render_iteration_board(
        frame,
        chunks[2],
        board,
        issues,
        current_iteration,
        !board.health_focused,
    );
}

fn iteration_title(iter: &Iteration) -> String {
    match iter.title.as_deref().filter(|t| !t.is_empty()) {
        Some(title) => title.to_string(),
        // Titles are often null for auto-generated iterations.
        None => match (&iter.start_date, &iter.due_date) {
            (Some(s), Some(d)) => format!("{s} \u{2014} {d}"),
            _ => "Current".to_string(),
        },
    }
}

fn render_iteration_board(
    frame: &mut Frame,
    area: Rect,
    board: &mut IterationBoardState,
    issues: &[Arc<Issue>],
    current_iteration: Option<&Iteration>,
    board_focused: bool,
) {
    if board.columns.is_empty() {
        let msg = Paragraph::new(Line::from(vec![
            Span::styled(" Iteration Board", styles::section_header_style()),
            Span::styled(" — no statuses loaded yet", styles::help_desc_style()),
        ]));
        frame.render_widget(msg, area);
        return;
    }

    let iter_label =
        current_iteration.map_or_else(|| "No current iteration".to_string(), iteration_title);

    let header = format!("{} {iter_label}", styles::ICON_OPEN);
    let title_line = list_model::search_title(&header, &board.filter).unwrap_or_else(|| {
        Line::from(Span::styled(
            format!(" {header}"),
            styles::bold(styles::text_bright()),
        ))
    });

    let outer_block = styles::frame(if board.filter.is_searching() {
        styles::cyan()
    } else {
        styles::border()
    })
    .title(title_line);

    let inner = outer_block.inner(area);
    frame.render_widget(outer_block, area);

    if inner.height < 3 || board.columns.is_empty() {
        return;
    }

    let has_filter_bar = !board.filter.conditions.is_empty() || !board.filter.sort_specs.is_empty();
    let filter_bar_height = u16::from(has_filter_bar);

    let board_parts = Layout::vertical([
        Constraint::Length(filter_bar_height),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .split(inner);

    if has_filter_bar {
        crate::ui::components::filter_bar::render(
            frame,
            board_parts[0],
            &board.filter.conditions,
            &board.filter.sort_specs,
            board.filter.bar_focused,
            board.filter.bar_selected,
        );
    }
    let board_area = board_parts[1];
    let indicator_area = board_parts[2];

    let visible = DEFAULT_VISIBLE_COLUMNS.min(board.columns.len());
    let win_start = board.window_start(visible);
    let win_end = (win_start + visible).min(board.columns.len());

    let constraints: Vec<Constraint> = (win_start..win_end)
        .map(|_| Constraint::Ratio(1, u32::try_from(win_end - win_start).unwrap_or(1)))
        .collect();
    let col_rects = Layout::horizontal(constraints).split(board_area);

    for (slot, col_rect) in col_rects.iter().enumerate() {
        let col_idx = win_start + slot;
        let is_focused = board_focused && col_idx == board.focused_column;
        render_board_column(frame, *col_rect, board, col_idx, issues, is_focused);
    }

    render_column_indicator(frame, indicator_area, board, win_start, win_end);
}

fn render_board_column(
    frame: &mut Frame,
    area: Rect,
    board: &mut IterationBoardState,
    col_idx: usize,
    issues: &[Arc<Issue>],
    is_focused: bool,
) {
    let col = &board.columns[col_idx];
    let count = col.list.len();
    let header_text = format!("{} ({})", col.column.name, count);

    let block = list_model::column_block(Line::from(header_text), is_focused);

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.height < 1 {
        return;
    }

    let rows: Vec<Row> = col
        .list
        .indices
        .iter()
        .filter_map(|&i| issues.get(i))
        .map(|item| {
            let iid = format!("#{}", item.iid);
            let assignee = item.assignees.first().map_or("-", |u| u.username.as_str());

            Row::new(vec![
                Cell::from(Span::styled(iid, styles::fg(styles::text_dim()))),
                Cell::from(list_model::marked(
                    &item.title,
                    styles::fg(styles::text()),
                    &board.filter.fuzzy_query,
                    false,
                )),
                Cell::from(Span::styled(assignee, styles::fg(styles::cyan()))),
            ])
        })
        .collect();

    let widths = [
        Constraint::Length(6),  // iid
        Constraint::Min(8),     // title
        Constraint::Length(10), // assignee
    ];

    let table = Table::new(rows, widths).row_highlight_style(styles::selected_style());

    board.columns[col_idx].list.set_limit(inner.height);
    frame.render_stateful_widget(table, inner, &mut board.columns[col_idx].list.table_state);
}

fn render_column_indicator(
    frame: &mut Frame,
    area: Rect,
    board: &IterationBoardState,
    win_start: usize,
    win_end: usize,
) {
    let mut spans: Vec<Span> = Vec::new();

    if win_start > 0 {
        spans.push(Span::styled("\u{25c0} ", styles::fg(styles::text_dim())));
    } else {
        spans.push(Span::raw("  "));
    }

    for (i, col) in board.columns.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" \u{2502} ", styles::fg(styles::border())));
        }

        let label = format!("{} {}", col.column.name, col.list.len());
        let in_window = i >= win_start && i < win_end;
        let is_focused = i == board.focused_column;

        let style = if is_focused {
            styles::bold(styles::cyan())
        } else if in_window {
            styles::fg(styles::text_bright())
        } else {
            styles::fg(styles::text_dim())
        };

        spans.push(Span::styled(label, style));
    }

    if win_end < board.columns.len() {
        spans.push(Span::styled(" \u{25b6}", styles::fg(styles::text_dim())));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[allow(clippy::too_many_arguments)]
fn render_iteration_health(
    frame: &mut Frame,
    area: Rect,
    health: Option<&mut IterationHealth>,
    current_iteration: Option<&Iteration>,
    is_focused: bool,
    issues: &[Arc<Issue>],
    unplanned_work_cache: &HashMap<String, DateTime<Utc>>,
) {
    let border_color = if is_focused {
        styles::cyan()
    } else {
        styles::border()
    };

    let Some(health) = health else {
        let msg = if current_iteration.is_some() {
            "Loading iteration health\u{2026}"
        } else {
            "No active iteration"
        };
        let paragraph = Paragraph::new(Line::from(Span::styled(
            format!("  {msg}"),
            styles::help_desc_style(),
        )))
        .block(
            styles::frame(border_color)
                .title(Span::styled(" Iteration Health ", styles::title_style())),
        );
        frame.render_widget(paragraph, area);
        return;
    };

    let outer_block = styles::frame(border_color);
    let inner = outer_block.inner(area);
    frame.render_widget(outer_block, area);

    if inner.height < 3 {
        return;
    }

    let parts = Layout::vertical([
        Constraint::Length(1), // Progress line
        Constraint::Length(1), // Tab bar
        Constraint::Min(1),    // List area
    ])
    .split(inner);

    render_progress_line(frame, parts[0], &*health, current_iteration);
    render_health_tabs(frame, parts[1], &*health);
    render_health_list(
        frame,
        parts[2],
        health,
        is_focused,
        issues,
        unplanned_work_cache,
    );
}

fn render_progress_line(
    frame: &mut Frame,
    area: Rect,
    health: &IterationHealth,
    current_iteration: Option<&Iteration>,
) {
    let iter_label = current_iteration.map_or_else(|| "Iteration".to_string(), iteration_title);

    let pct = (health.done_issues * 100)
        .checked_div(health.total_issues)
        .unwrap_or(0);
    let bar_width = 12;
    let filled = (pct * bar_width) / 100;
    let empty = bar_width - filled;
    let bar_filled: String = "\u{2588}".repeat(filled);
    let bar_empty: String = "\u{2591}".repeat(empty);

    let (burn_label, burn_color) = match health.burn_rate {
        BurnRate::Ahead => ("\u{25b2} Ahead", styles::green()),
        BurnRate::OnTrack => ("\u{25cf} On Track", styles::green()),
        BurnRate::Behind => ("\u{25bc} Behind", styles::red()),
        BurnRate::Unknown => ("\u{25cb} \u{2014}", styles::text_dim()),
    };

    let mut spans = vec![
        Span::styled(
            format!(" {iter_label}"),
            styles::bold(styles::text_bright()),
        ),
        Span::styled(" \u{2502} ", styles::fg(styles::border())),
    ];

    if health.days_total > 0 {
        spans.push(Span::styled(
            format!(
                "Day {}/{} ({}d left)",
                health.days_elapsed, health.days_total, health.days_remaining
            ),
            styles::fg(styles::text()),
        ));
        spans.push(Span::styled(" \u{2502} ", styles::fg(styles::border())));
    }

    spans.push(Span::styled(bar_filled, styles::fg(styles::green())));
    spans.push(Span::styled(bar_empty, styles::fg(styles::text_dim())));
    spans.push(Span::styled(
        format!(" {}/{} done", health.done_issues, health.total_issues),
        styles::fg(styles::text()),
    ));
    spans.push(Span::styled(" \u{2502} ", styles::fg(styles::border())));

    spans.push(Span::styled(burn_label, styles::fg(burn_color)));

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_health_tabs(frame: &mut Frame, area: Rect, health: &IterationHealth) {
    let tabs = [
        (HealthTab::UnplannedWork, "Unplanned"),
        (HealthTab::ShadowWork, "Shadow Work"),
        (HealthTab::AtRisk, "At Risk"),
    ]
    .map(|(tab, label)| {
        let loading = tab == HealthTab::UnplannedWork && health.unplanned_work_loading;
        (
            tab,
            label,
            health.lists[tab as usize].indices.len(),
            loading,
        )
    });

    let mut spans = vec![Span::raw(" ")];
    for (i, (tab, label, count, loading)) in tabs.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", Style::default()));
        }
        let is_active = *tab == health.active_tab;
        let count_str = if *loading {
            format!("{label} {}", styles::ICON_LOADING)
        } else {
            format!("{label} {count}")
        };
        if is_active {
            spans.push(Span::styled(
                format!("[{count_str}]"),
                styles::bold(styles::cyan()),
            ));
        } else {
            let color = if *count > 0 {
                styles::yellow()
            } else {
                styles::text_dim()
            };
            spans.push(Span::styled(format!(" {count_str} "), styles::fg(color)));
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

#[allow(clippy::too_many_arguments)]
fn render_health_list(
    frame: &mut Frame,
    area: Rect,
    health: &mut IterationHealth,
    is_focused: bool,
    issues: &[Arc<Issue>],
    unplanned_work_cache: &HashMap<String, DateTime<Utc>>,
) {
    let list = health.active_list();
    let tab = health.active_tab;

    if list.indices.is_empty() {
        let msg = if health.active_tab_loading() {
            "  Loading\u{2026}"
        } else {
            match tab {
                HealthTab::UnplannedWork => "  No unplanned work detected",
                HealthTab::ShadowWork => "  No shadow work detected",
                HealthTab::AtRisk => "  No at-risk issues",
            }
        };
        let paragraph = Paragraph::new(Line::from(Span::styled(msg, styles::help_desc_style())));
        frame.render_widget(paragraph, area);
        return;
    }

    let source = issues;

    let rows: Vec<Row> = list
        .indices
        .iter()
        .filter_map(|&i| source.get(i))
        .enumerate()
        .map(|(i, item)| {
            let iid_str = format!(" #{}", item.iid);
            let assignee = item
                .assignees
                .first()
                .map_or(String::new(), |a| format!("@{}", a.username));
            let detail = match tab {
                HealthTab::UnplannedWork => unplanned_work_cache
                    .get(&item.id)
                    .map_or_else(String::new, |dt| {
                        format!("added {}", dt.with_timezone(&Local).format("%b %d"))
                    }),
                HealthTab::ShadowWork => {
                    let closed = item.closed_at.unwrap_or(item.updated_at);
                    format!("closed {}", closed.with_timezone(&Local).format("%b %d"))
                }
                HealthTab::AtRisk => {
                    let days = (Utc::now() - item.updated_at).num_days();
                    format!("{days}d no update")
                }
            };
            let row = Row::new(vec![
                Cell::from(Span::styled(iid_str, styles::fg(styles::text_dim()))),
                Cell::from(Span::styled(
                    item.title.as_str(),
                    styles::fg(styles::text()),
                )),
                Cell::from(Span::styled(assignee, styles::fg(styles::cyan()))),
                Cell::from(Span::styled(detail, styles::fg(styles::yellow()))),
            ]);
            if i % 2 == 1 {
                row.style(styles::row_alt_style())
            } else {
                row
            }
        })
        .collect();

    let widths = [
        Constraint::Length(7),  // #iid
        Constraint::Min(15),    // title
        Constraint::Length(12), // @assignee
        Constraint::Length(16), // detail
    ];

    let table = if is_focused {
        Table::new(rows, widths).row_highlight_style(styles::selected_style())
    } else {
        Table::new(rows, widths)
    };

    health.active_list_mut().set_limit(area.height);
    frame.render_stateful_widget(table, area, &mut health.active_list_mut().table_state);
}

fn render_quick_stats(
    frame: &mut Frame,
    area: Rect,
    config: &Config,
    active_team: Option<usize>,
    issues: &[&Arc<Issue>],
    mrs: &[&Arc<MergeRequest>],
) {
    let outer = styles::block("Overview");
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    if inner.height < 4 {
        return;
    }

    let parts = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).split(inner);

    render_stats_summary(frame, parts[0], config, issues, mrs);
    render_member_table(frame, parts[1], config, active_team, issues, mrs);
}

fn counted(count: usize, label: &'static str) -> [Span<'static>; 2] {
    [
        Span::styled(count.to_string(), styles::bold(styles::text_bright())),
        Span::styled(label, styles::fg(styles::text_dim())),
    ]
}

fn render_stats_summary(
    frame: &mut Frame,
    area: Rect,
    config: &Config,
    issues: &[&Arc<Issue>],
    mrs: &[&Arc<MergeRequest>],
) {
    let tracking_issues = issues
        .iter()
        .filter(|i| config.is_tracking_project(i.project_path()))
        .count();
    let external_issues = issues.len() - tracking_issues;
    let unassigned_issues = issues.iter().filter(|i| i.assignees.is_empty()).count();
    let open_mrs = mrs.len();
    let draft_mrs = mrs.iter().filter(|m| m.draft).count();
    let my_review_mrs = mrs
        .iter()
        .filter(|m| {
            m.reviewers
                .iter()
                .any(|r| r.username.eq_ignore_ascii_case(&config.me))
        })
        .count();

    let mut issue_spans = vec![Span::styled(
        format!(" {} ", styles::ICON_ISSUES),
        styles::section_header_style(),
    )];
    issue_spans.extend(counted(tracking_issues, " tracking  "));
    issue_spans.extend(counted(external_issues, " external"));
    if unassigned_issues > 0 {
        issue_spans.push(Span::styled("  ", Style::default()));
        issue_spans.push(Span::styled(
            format!("{unassigned_issues} unassigned"),
            styles::error_style(),
        ));
    }

    let mut mr_spans = vec![Span::styled(
        format!(" {} ", styles::ICON_MRS),
        styles::section_header_style(),
    )];
    mr_spans.extend(counted(open_mrs, " open  "));
    mr_spans.extend(counted(draft_mrs, " draft"));
    if my_review_mrs > 0 {
        mr_spans.push(Span::styled("  ", Style::default()));
        mr_spans.push(Span::styled(
            format!("{my_review_mrs} review"),
            styles::fg(styles::yellow()),
        ));
    }

    let lines = vec![
        Line::from(issue_spans),
        Line::from(mr_spans),
        Line::from(""),
    ];
    frame.render_widget(Paragraph::new(lines), area);
}

fn render_member_table(
    frame: &mut Frame,
    area: Rect,
    config: &Config,
    active_team: Option<usize>,
    issues: &[&Arc<Issue>],
    mrs: &[&Arc<MergeRequest>],
) {
    let members = config.members(active_team);

    let rows: Vec<Row> = members
        .iter()
        .enumerate()
        .map(|(i, member)| {
            let issue_count = issues
                .iter()
                .filter(|issue| {
                    issue
                        .assignees
                        .iter()
                        .any(|a| a.username.eq_ignore_ascii_case(member))
                })
                .count();
            let mr_count = mrs
                .iter()
                .filter(|m| {
                    m.assignees
                        .iter()
                        .any(|a| a.username.eq_ignore_ascii_case(member))
                        || m.reviewers
                            .iter()
                            .any(|r| r.username.eq_ignore_ascii_case(member))
                })
                .count();
            let row = Row::new(vec![
                Cell::from(Span::styled(member.clone(), styles::fg(styles::text()))),
                Cell::from(Span::styled(
                    issue_count.to_string(),
                    styles::bold(styles::text_bright()),
                )),
                Cell::from(Span::styled(
                    mr_count.to_string(),
                    styles::bold(styles::text_bright()),
                )),
            ]);
            if i % 2 == 1 {
                row.style(styles::row_alt_style())
            } else {
                row
            }
        })
        .collect();

    let widths = [
        Constraint::Min(12),   // member name
        Constraint::Length(6), // issues
        Constraint::Length(6), // MRs
    ];
    let table = Table::new(rows, widths).header(Row::new(vec![
        Cell::from(Span::styled(" Member", styles::header_style())),
        Cell::from(Span::styled("Iss", styles::header_style())),
        Cell::from(Span::styled("MRs", styles::header_style())),
    ]));
    frame.render_widget(table, area);
}

/// Pure: everything it reports comes from the arguments.
pub fn compute_health(
    issues: &[Arc<Issue>],
    scope: Scope,
    current_iteration: &Iteration,
    unplanned_work_cache: &HashMap<String, DateTime<Utc>>,
    unplanned_work_loading: bool,
    prev_health: Option<&IterationHealth>,
) -> IterationHealth {
    let current_id = &current_iteration.id;

    let parse_date = |date: &Option<String>| {
        date.as_deref()
            .and_then(|s| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok())
    };
    let start_date = parse_date(&current_iteration.start_date);
    let due_date = parse_date(&current_iteration.due_date);
    let today = Utc::now().date_naive();

    let (days_elapsed, days_remaining, days_total) = match (start_date, due_date) {
        (Some(start), Some(end)) => {
            let total = (end - start).num_days();
            let elapsed = (today - start).num_days().max(0).min(total);
            let remaining = (end - today).num_days().max(0);
            (elapsed, remaining, total)
        }
        _ => (0, 0, 0),
    };

    let scoped = || (0..issues.len()).filter(|&i| scope.owns_issue(&issues[i]));
    let iter_issues: Vec<&Arc<Issue>> = scoped()
        .map(|i| &issues[i])
        .filter(|i| i.in_iteration(current_id))
        .collect();

    let total_issues = iter_issues.len();

    let done_issues = iter_issues.iter().filter(|i| i.is_done()).count();

    #[expect(clippy::cast_precision_loss)]
    let burn_rate = if days_total > 0 && total_issues > 0 {
        let expected_pct = days_elapsed as f64 / days_total as f64;
        let actual_pct = done_issues as f64 / total_issues as f64;
        if expected_pct < 0.05 {
            BurnRate::Unknown
        } else {
            let ratio = actual_pct / expected_pct;
            if ratio >= 1.1 {
                BurnRate::Ahead
            } else if ratio >= 0.8 {
                BurnRate::OnTrack
            } else {
                BurnRate::Behind
            }
        }
    } else {
        BurnRate::Unknown
    };

    let unplanned_threshold = start_date
        .map(|s| s.and_hms_opt(0, 0, 0).unwrap_or_default().and_utc() + chrono::Duration::days(3));
    let mut unplanned_work = ItemList::<Issue>::default();
    if let Some(threshold) = unplanned_threshold {
        let added_at = |i: &usize| unplanned_work_cache.get(&issues[*i].id);
        unplanned_work.indices = scoped()
            .filter(|i| {
                issues[*i].in_iteration(current_id) && added_at(i).is_some_and(|at| *at > threshold)
            })
            .collect();
        unplanned_work
            .indices
            .sort_by_key(|i| std::cmp::Reverse(added_at(i)));
    }

    // Closed during the iteration without being planned into it.  Canceled
    // issues are not work that got done.
    let in_window = |at: DateTime<Utc>| {
        let day = at.date_naive();
        start_date.is_some_and(|s| day >= s) && due_date.is_some_and(|d| day <= d)
    };
    let mut shadow_work = ItemList::<Issue>::default();
    shadow_work.indices = scoped()
        .filter(|&i| {
            let item = &issues[i];
            !item.is_open()
                && !item.in_iteration(current_id)
                && !item.is_canceled()
                && item.closed_at.is_some_and(in_window)
        })
        .collect();
    shadow_work.indices.sort_by_key(|&i| {
        let issue = &issues[i];
        std::cmp::Reverse(issue.closed_at.unwrap_or(issue.updated_at))
    });

    let stale_threshold = Utc::now() - chrono::Duration::days(5);
    let mut at_risk = ItemList::<Issue>::default();
    at_risk.indices = scoped()
        .filter(|&i| {
            let item = &issues[i];
            item.in_iteration(current_id)
                && item.is_active()
                && item.updated_at < stale_threshold
                && !item.is_done()
        })
        .collect();
    at_risk.indices.sort_by_key(|&i| issues[i].updated_at);

    let mut lists = [unplanned_work, shadow_work, at_risk];
    for (i, list) in lists.iter_mut().enumerate() {
        if let Some(h) = prev_health {
            list.table_state = h.lists[i].table_state;
            list.restore(issues, h.lists[i].anchor(issues).as_deref());
        }
        list.clamp_selection();
    }
    let active_tab = prev_health.map_or(HealthTab::default(), |h| h.active_tab);

    IterationHealth {
        total_issues,
        done_issues,
        days_elapsed,
        days_remaining,
        days_total,
        burn_rate,
        lists,
        unplanned_work_loading,
        active_tab,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glab_core::domain::Issue;

    fn iteration(id: &str) -> glab_core::domain::Iteration {
        glab_core::domain::Iteration {
            id: id.to_string(),
            title: Some("Sprint 1".to_string()),
            start_date: None,
            due_date: None,
            state: "current".to_string(),
        }
    }

    fn make_issue(id: u64, iteration_id: Option<&str>) -> Issue {
        Issue {
            id: id.to_string(),
            iid: id.to_string(),
            title: format!("Issue {id}"),
            state: "opened".to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            reference: format!("test/project#{id}"),
            iteration: iteration_id.map(iteration),
            ..Default::default()
        }
    }

    const ANYONE: Scope = Scope { team: None, me: "" };

    #[test]
    fn partition_issues_with_empty_columns_does_not_panic() {
        let mut board = IterationBoardState::default();
        assert!(board.columns.is_empty());

        let iter = glab_core::domain::Iteration {
            start_date: Some("2026-04-01".to_string()),
            due_date: Some("2026-04-14".to_string()),
            ..iteration("gid://gitlab/Iteration/1")
        };
        let issues = [1, 2].map(|id| Arc::new(make_issue(id, Some("gid://gitlab/Iteration/1"))));

        board.partition_issues(&issues, Some(&iter), &LabelOrders::default(), ANYONE);
        assert!(board.columns.is_empty());
    }

    #[test]
    fn partition_issues_with_columns_assigns_correctly() {
        let mut board = IterationBoardState {
            columns: vec![
                StatusColumn {
                    column: KanbanColumn {
                        name: "No Status".to_string(),
                        statuses: vec![String::new()],
                    },
                    list: ItemList::default(),
                },
                StatusColumn {
                    column: KanbanColumn {
                        name: "In Progress".to_string(),
                        statuses: vec!["in progress".to_string()],
                    },
                    list: ItemList::default(),
                },
            ],
            ..Default::default()
        };

        let iter = iteration("gid://gitlab/Iteration/1");

        let mut in_progress = make_issue(1, Some("gid://gitlab/Iteration/1"));
        in_progress.status = Some(glab_core::domain::StatusValue {
            name: "In Progress".to_string(),
            category: None,
        });
        let no_status = make_issue(2, Some("gid://gitlab/Iteration/1"));

        let issues = [in_progress, no_status].map(Arc::new);
        board.partition_issues(&issues, Some(&iter), &LabelOrders::default(), ANYONE);

        assert_eq!(board.columns[0].list.indices.len(), 1); // "No Status"
        assert_eq!(board.columns[1].list.indices.len(), 1); // "In Progress"
    }

    #[test]
    fn a_refresh_rebuilding_the_columns_keeps_the_cursor() {
        let columns = [KanbanColumn {
            name: "No Status".to_string(),
            statuses: vec![String::new()],
        }];
        let iter = iteration("gid://gitlab/Iteration/1");
        let issues: Vec<Arc<Issue>> = (1..=3)
            .map(|id| Arc::new(make_issue(id, Some("gid://gitlab/Iteration/1"))))
            .collect();
        let mut board = IterationBoardState::default();
        board.build_columns(&[], &columns);
        board.partition_issues(&issues, Some(&iter), &LabelOrders::default(), ANYONE);
        board.columns[0].list.table_state.select(Some(2));
        let picked = board.selected_issue(&issues).unwrap().id.clone();

        board.build_columns(&[], &columns);
        board.partition_issues(&issues, Some(&iter), &LabelOrders::default(), ANYONE);

        assert_eq!(board.selected_issue(&issues).unwrap().id, picked);
    }

    #[test]
    fn shadow_work_is_closed_in_the_window_outside_the_iteration() {
        let iter = glab_core::domain::Iteration {
            start_date: Some("2026-04-01".to_string()),
            due_date: Some("2026-04-14".to_string()),
            ..iteration("gid://gitlab/Iteration/1")
        };
        let closed_on = |id, day: &str, iteration_id| Issue {
            state: "closed".to_string(),
            closed_at: Some(format!("{day}T12:00:00Z").parse().unwrap()),
            ..make_issue(id, iteration_id)
        };
        let issues = [
            closed_on(1, "2026-04-14", None),
            closed_on(2, "2026-03-31", None),
            closed_on(3, "2026-04-05", Some("gid://gitlab/Iteration/1")),
            make_issue(4, None),
        ]
        .map(Arc::new);

        let health = compute_health(&issues, ANYONE, &iter, &HashMap::new(), false, None);

        assert_eq!(health.lists[HealthTab::ShadowWork as usize].indices, [0]);
    }
}
