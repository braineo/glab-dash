use crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, TableState};
use std::sync::Arc;

use crate::cmd::{Effects, EventResult};
use crate::keybindings::KeyAction;
use crate::ui::components::picker::highlighted;
use crate::ui::components::{orderless_marks, orderless_matches};
use crate::ui::keys;
use crate::ui::styles;
use glab_core::domain::Item;
use glab_core::domain::{Issue, MergeRequest};
use glab_core::filter::FilterCondition;
use glab_core::sort::SortSpec;
use glab_core::sort::{self, label_order::LabelOrders};

use crate::binding_group;

binding_group! {
    pub LIST_NAV_GROUP: "List Navigation" {
        ('j') => MoveDown | "j/k" "Move down/up",
        (key Down) => MoveDown,
        (ctrl 'n') => MoveDown,
        ('k') => MoveUp,
        (key Up) => MoveUp,
        (ctrl 'p') => MoveUp,
        ('g') => Top | "g/G" "Jump to top/bottom",
        ('G') => Bottom,
        (ctrl 'v') => PageDown | "^v/M-v" "Page down/up",
        (alt 'v') => PageUp,
        (key Enter) => OpenDetail | "Enter" "Open detail",
    }
}

binding_group! {
    pub FILTER_GROUP: "Filtering" {
        ('/') => StartSearch | "/" "Fuzzy search",
        ('f') => FilterMenu | "f" "Filter menu",
        ('F') => ClearFilters | "F" "Clear all filters",
        ('S') => SortByField | "S" "Sort by field",
        (key Tab) => FocusFilterBar | "Tab" "Focus filter bar",
    }
}

/// True when the filter bar or the fuzzy search took the key.
pub fn handle_filter_key(filter: &mut UserFilter, key: &KeyEvent, fx: &mut Effects) -> bool {
    if filter.bar_focused {
        if matches!(filter.handle_bar_key(key), FilterBarAction::Deleted) {
            fx.dirty.view_state = true;
            fx.dirty.persist_view_state = true;
        }
        return true;
    }
    if !filter.is_searching() {
        return false;
    }
    let is_exit = matches!(key.code, KeyCode::Enter | KeyCode::Esc);
    if filter.handle_fuzzy_input(key) == Some(true) {
        fx.dirty.view_state = true;
    }
    if is_exit {
        fx.dirty.persist_view_state = true;
    }
    fx.dirty.selection = true;
    true
}

pub fn handle_nav<T>(list: &mut ItemList<T>, action: KeyAction, fx: &mut Effects) -> EventResult {
    match list.nav(action) {
        Some(true) => fx.dirty.selection = true,
        Some(false) => *fx.needs_redraw = false,
        None => return EventResult::Bubble,
    }
    EventResult::Consumed
}

/// Focused children first — filter bar, fuzzy search, list navigation.
/// Everything else bubbles.
pub fn handle_key<T>(
    list: &mut ItemList<T>,
    filter: &mut UserFilter,
    key: &KeyEvent,
    action: Option<KeyAction>,
    fx: &mut Effects,
) -> EventResult {
    if handle_filter_key(filter, key, fx) {
        return EventResult::Consumed;
    }
    let Some(action) = action else {
        return EventResult::Bubble;
    };
    if handle_nav(list, action, fx).handled() {
        return EventResult::Consumed;
    }
    if action == KeyAction::StartSearch {
        filter.start_search();
        fx.dirty.selection = true;
        return EventResult::Consumed;
    }
    EventResult::Bubble
}

/// A board or planning column's frame; `title` is restyled by focus.
pub fn column_block(title: Line<'_>, focused: bool) -> Block<'_> {
    let (border_type, border, text) = if focused {
        (
            BorderType::Thick,
            styles::bold(styles::blue()),
            styles::bold(styles::text_bright()),
        )
    } else {
        (
            BorderType::Rounded,
            styles::fg(styles::text_dim()),
            styles::fg(styles::text()),
        )
    };
    Block::default()
        .borders(Borders::ALL)
        .border_type(border_type)
        .border_style(border)
        .title(title.style(text))
}

/// `None` while the filter has no fuzzy query to show.
pub fn search_title(header: &str, filter: &UserFilter) -> Option<Line<'static>> {
    if !filter.is_searching() && !filter.has_query() {
        return None;
    }
    let mut spans = vec![
        Span::styled(format!(" {header} /"), styles::bold(styles::cyan())),
        Span::styled(
            filter.fuzzy_query.clone(),
            styles::bold(styles::text_bright()),
        ),
    ];
    if filter.is_searching() {
        spans.push(Span::styled("\u{258e}", styles::fg(styles::cyan())));
    }
    Some(Line::from(spans))
}

/// Applies `filter`'s fuzzy query and sort to each freshly partitioned list.
pub fn settle_issues(
    list: &mut ItemList<Issue>,
    issues: &[Arc<Issue>],
    filter: &UserFilter,
    label_orders: &LabelOrders,
    anchor: Option<&str>,
) {
    list.indices.retain(|&i| {
        let item = &issues[i];
        filter.fuzzy_matches(&item.title, &issue_annotation(item))
    });
    sort::sort_issues(&mut list.indices, issues, &filter.sort_specs, label_orders);
    list.restore(issues, anchor);
}

/// Every column but the title, for the search's `&` components.
pub fn issue_annotation(item: &Issue) -> String {
    let state = item.status_name().unwrap_or(&item.state);
    let author = item.author.iter().map(|a| a.username.as_str());
    let assignees = item.assignees.iter().map(|a| a.username.as_str());
    let labels = item.labels.iter().map(String::as_str);
    [
        format!("#{}", item.iid).as_str(),
        item.project_path(),
        state,
    ]
    .into_iter()
    .chain(author)
    .chain(assignees)
    .chain(labels)
    .collect::<Vec<_>>()
    .join(" ")
}

pub fn show_mr_state(item: &MergeRequest) -> &str {
    if item.draft && item.is_open() {
        "draft"
    } else {
        &item.state
    }
}

/// Every column but the title, and the assignees, for the search's `&`
/// components.
pub fn mr_annotation(item: &MergeRequest) -> String {
    let pipeline = item.pipeline_status().unwrap_or("-");
    let author = item.author.iter().map(|a| a.username.as_str());
    let people = item.reviewers.iter().chain(&item.assignees);
    [
        format!("!{}", item.iid).as_str(),
        item.project_path(),
        show_mr_state(item),
        pipeline,
    ]
    .into_iter()
    .chain(author)
    .chain(people.map(|a| a.username.as_str()))
    .collect::<Vec<_>>()
    .join(" ")
}

/// `text` with the chars `query` matched in their component's color;
/// `annotation` for a column other than the title.
pub fn marked(text: &str, style: Style, query: &str, annotation: bool) -> Line<'static> {
    let marks = orderless_marks(query, text, annotation);
    Line::from(highlighted(text, usize::MAX, style, &marks))
}

pub fn label_preview<'a>(labels: &'a [String], colors: &styles::LabelColors) -> Vec<Span<'a>> {
    let mut spans = vec![Span::styled(" Labels: ", styles::help_desc_style())];
    if labels.is_empty() {
        spans.push(Span::styled("none", styles::help_desc_style()));
    }
    for (i, label) in labels.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.extend(styles::label_spans(
            label,
            colors.get(label).map(String::as_str),
        ));
    }
    spans
}

pub struct ItemList<T> {
    pub table_state: TableState,
    pub indices: Vec<usize>,
    /// Body rows at the last render; 0 until the first one.
    limit: usize,
    _phantom: std::marker::PhantomData<fn() -> T>,
}

impl<T> Default for ItemList<T> {
    fn default() -> Self {
        Self {
            table_state: TableState::default(),
            indices: Vec::new(),
            limit: 0,
            _phantom: std::marker::PhantomData,
        }
    }
}

impl<T> ItemList<T> {
    pub fn len(&self) -> usize {
        self.indices.len()
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    pub fn selected_index(&self) -> Option<usize> {
        self.table_state
            .selected()
            .and_then(|sel| self.indices.get(sel).copied())
    }

    pub fn selected_item<'a>(&self, items: &'a [Arc<T>]) -> Option<&'a Arc<T>> {
        self.selected_index().and_then(|idx| items.get(idx))
    }

    pub fn nav(&mut self, action: KeyAction) -> Option<bool> {
        let cur = self.table_state.selected().unwrap_or(0);
        let last = self.indices.len().saturating_sub(1);
        let page = self.limit.max(1);
        let next = match action {
            KeyAction::MoveDown => (cur + 1).min(last),
            KeyAction::MoveUp => cur.saturating_sub(1),
            KeyAction::Top => 0,
            KeyAction::Bottom => last,
            KeyAction::PageDown => (cur + page).min(last),
            KeyAction::PageUp => cur.saturating_sub(page),
            _ => return None,
        };
        if self.indices.is_empty() {
            return Some(false);
        }
        self.table_state.select(Some(next));
        Some(next != cur)
    }

    /// Call before rendering, with the table's height minus block borders and
    /// header. Ratatui only scrolls to keep the cursor visible and never
    /// backfills: an offset near the end of a list that shrank would hide rows
    /// above a blank tail.
    pub fn set_limit(&mut self, rows: u16) {
        self.limit = usize::from(rows);
        let max = self.indices.len().saturating_sub(self.limit);
        let offset = self.table_state.offset_mut();
        *offset = (*offset).min(max);
    }

    /// The rows on screen, and the state for a table built from those alone.
    /// Ratatui styles and measures every row it is handed, so a long list
    /// hands it one screenful.  Call after `set_limit`.
    pub fn window(&mut self) -> (std::ops::Range<usize>, TableState) {
        let height = self.limit.max(1);
        let selected = self.table_state.selected();
        let mut offset = self.table_state.offset();
        if let Some(sel) = selected {
            offset = offset.clamp((sel + 1).saturating_sub(height), sel);
        }
        *self.table_state.offset_mut() = offset;
        let end = (offset + height).min(self.indices.len());
        let state = TableState::default().with_selected(selected.map(|sel| sel - offset));
        (offset..end, state)
    }

    pub fn clamp_selection(&mut self) {
        if self.indices.is_empty() {
            self.table_state.select(None);
        } else if self.table_state.selected().is_none() {
            self.table_state.select(Some(0));
        } else if let Some(sel) = self.table_state.selected()
            && sel >= self.indices.len()
        {
            self.table_state.select(Some(self.indices.len() - 1));
        }
    }
}

impl<T: Item> ItemList<T> {
    /// Call before a rebuild invalidates `indices`.
    pub fn anchor(&self, items: &[Arc<T>]) -> Option<String> {
        self.selected_item(items)
            .map(|item| item.reference().to_string())
    }

    /// An item that is gone leaves the cursor on whichever row inherited its
    /// index, so closing the one under the cursor steps to its successor.
    pub fn restore(&mut self, items: &[Arc<T>], anchor: Option<&str>) {
        let pos = anchor.and_then(|reference| {
            self.indices
                .iter()
                .position(|&i| items[i].reference() == reference)
        });
        if let Some(pos) = pos {
            self.table_state.select(Some(pos));
        }
        self.clamp_selection();
    }
}

#[derive(Default)]
pub struct UserFilter {
    pub conditions: Vec<FilterCondition>,
    pub sort_specs: Vec<SortSpec>,
    pub fuzzy_query: String,
    pub fuzzy_active: bool,
    pub bar_focused: bool,
    pub bar_selected: usize,
}

pub enum FilterBarAction {
    Consumed,
    Unfocused,
    /// The caller refilters and persists.
    Deleted,
}

impl UserFilter {
    pub fn handle_bar_key(&mut self, key: &KeyEvent) -> FilterBarAction {
        if keys::is_back(key) || keys::is_tab(key) {
            self.bar_focused = false;
            return FilterBarAction::Unfocused;
        }
        if keys::is_left(key) {
            self.bar_selected = self.bar_selected.saturating_sub(1);
            return FilterBarAction::Consumed;
        }
        if keys::is_right(key)
            && !self.conditions.is_empty()
            && self.bar_selected + 1 < self.conditions.len()
        {
            self.bar_selected += 1;
            return FilterBarAction::Consumed;
        }
        if matches!(key.code, KeyCode::Char('x' | 'd')) && !self.conditions.is_empty() {
            self.conditions.remove(self.bar_selected);
            if self.bar_selected > 0 && self.bar_selected >= self.conditions.len() {
                self.bar_selected -= 1;
            }
            if self.conditions.is_empty() {
                self.bar_focused = false;
            }
            return FilterBarAction::Deleted;
        }
        FilterBarAction::Consumed
    }

    pub fn is_searching(&self) -> bool {
        self.fuzzy_active
    }

    pub fn has_query(&self) -> bool {
        !self.fuzzy_query.is_empty()
    }

    /// `Some(true)` when a refilter is needed, `Some(false)` when the key was
    /// handled without one, `None` when not in search mode.
    pub fn handle_fuzzy_input(&mut self, key: &KeyEvent) -> Option<bool> {
        if !self.fuzzy_active {
            return None;
        }
        match key.code {
            KeyCode::Esc => {
                self.fuzzy_active = false;
                self.fuzzy_query.clear();
                Some(true)
            }
            KeyCode::Enter => {
                self.fuzzy_active = false;
                Some(false)
            }
            KeyCode::Backspace => {
                self.fuzzy_query.pop();
                Some(true)
            }
            KeyCode::Char(c) => {
                self.fuzzy_query.push(c);
                Some(true)
            }
            _ => Some(false),
        }
    }

    pub fn start_search(&mut self) {
        self.fuzzy_active = true;
    }

    /// orderless over the title, `&` components over `annotation`.
    pub fn fuzzy_matches(&self, title: &str, annotation: &str) -> bool {
        orderless_matches(title, annotation, &self.fuzzy_query)
    }
}

/// Titled for the search state: cyan with a cursor and hints while searching,
/// the query alone when one is set, plain when it is not.
pub fn search_block<'a>(label: &'a str, filter: &'a UserFilter) -> Block<'a> {
    if filter.fuzzy_active {
        let title_line = Line::from(vec![
            Span::styled(format!(" {label} /"), styles::bold(styles::cyan())),
            Span::styled(
                filter.fuzzy_query.as_str(),
                styles::bold(styles::text_bright()),
            ),
            Span::styled("\u{258e}", styles::fg(styles::cyan())),
            Span::styled(" Enter", styles::bold(styles::yellow())),
            Span::styled(":accept ", styles::fg(styles::text_dim())),
            Span::styled("Esc", styles::bold(styles::yellow())),
            Span::styled(":cancel ", styles::fg(styles::text_dim())),
        ]);
        styles::frame(styles::cyan()).title(title_line)
    } else if filter.has_query() {
        let title_line = Line::from(vec![
            Span::styled(format!(" {label} /"), styles::bold(styles::cyan())),
            Span::styled(
                filter.fuzzy_query.as_str(),
                styles::bold(styles::text_bright()),
            ),
            Span::styled(" ", Style::default()),
        ]);
        styles::frame(styles::border()).title(title_line)
    } else {
        styles::block(label)
    }
}

/// As "3d", "5h", "12m".
pub fn format_age(
    dt: &chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let diff = now.signed_duration_since(*dt);
    if diff.num_days() > 0 {
        format!("{}d", diff.num_days())
    } else if diff.num_hours() > 0 {
        format!("{}h", diff.num_hours())
    } else {
        format!("{}m", diff.num_minutes())
    }
}

#[cfg(test)]
#[path = "list_model_tests.rs"]
mod tests;
