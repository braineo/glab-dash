use crossterm::event::{KeyCode, KeyEvent};
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use glab_core::label;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, ListState, Paragraph};

use crate::ui::{keys, styles};

pub struct PickerState {
    pub title: String,
    pub items: Vec<String>,
    pub subtitles: Vec<String>,
    pub filtered: Vec<usize>,
    pub query: String,
    pub list_state: ListState,
    pub multi_select: bool,
    pub selected: Vec<bool>,
    matcher: SkimMatcherV2,
    /// Must be idempotent and cheap: it runs on every keystroke.
    preview: Option<fn(&str) -> bool>,
    /// Handed to `preview` if the picker is cancelled.
    preview_restore: String,
    /// Accepts the typed query as a pick of its own.
    free_input: Option<fn(&str) -> bool>,
}

impl PickerState {
    pub fn new(title: &str, items: Vec<String>, multi_select: bool) -> Self {
        let filtered: Vec<usize> = (0..items.len()).collect();
        let selected = vec![false; items.len()];
        let mut state = Self {
            title: title.to_string(),
            subtitles: Vec::new(),
            filtered,
            query: String::new(),
            list_state: ListState::default(),
            multi_select,
            selected,
            matcher: SkimMatcherV2::default(),
            preview: None,
            preview_restore: String::new(),
            free_input: None,
            items,
        };
        if !state.filtered.is_empty() {
            state.list_state.select(Some(0));
        }
        state
    }

    /// The highlight starts on `current`, and `current` is applied again if
    /// the picker is cancelled.
    #[must_use]
    pub fn with_preview(mut self, current: &str, apply: fn(&str) -> bool) -> Self {
        if let Some(idx) = self.items.iter().position(|item| item == current) {
            self.list_state.select(Some(idx));
        }
        self.preview = Some(apply);
        self.preview_restore = current.to_string();
        self
    }

    #[must_use]
    pub fn with_subtitles(mut self, subtitles: Vec<String>) -> Self {
        self.subtitles = subtitles;
        self
    }

    /// Single-select only.
    #[must_use]
    pub fn with_free_input(mut self, accept: fn(&str) -> bool) -> Self {
        self.free_input = Some(accept);
        self
    }

    /// When `Some`, row 0 is the query itself and every list index is one
    /// past its `filtered` index.
    pub fn free_row(&self) -> Option<&str> {
        let query = self.query.trim();
        self.free_input
            .is_some_and(|accept| accept(query))
            .then_some(query)
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> PickerAction {
        let action = self.dispatch_key(key);
        if let Some(apply) = self.preview {
            match action {
                PickerAction::Continue => {
                    if let Some(idx) = self.current_item_idx() {
                        apply(&self.items[idx]);
                    }
                }
                PickerAction::Cancel => {
                    apply(&self.preview_restore);
                }
                PickerAction::Picked(_) => {}
            }
        }
        action
    }

    fn dispatch_key(&mut self, key: &KeyEvent) -> PickerAction {
        // Nav variants only: j and k are typing here.
        if keys::is_nav_up(key) {
            self.move_up();
            return PickerAction::Continue;
        }
        if keys::is_nav_down(key) {
            self.move_down();
            return PickerAction::Continue;
        }
        match key.code {
            KeyCode::Esc => return PickerAction::Cancel,
            KeyCode::Enter => return self.confirm(),
            KeyCode::Char(' ') if self.multi_select => {
                if let Some(idx) = self.current_item_idx() {
                    self.toggle_label(idx);
                }
                self.move_down();
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.refilter();
            }
            KeyCode::Char(c) => {
                self.query.push(c);
                self.refilter();
            }
            _ => {}
        }
        PickerAction::Continue
    }

    fn toggle_label(&mut self, idx: usize) {
        label::toggle(&self.items, &mut self.selected, idx);
    }

    fn refilter(&mut self) {
        if self.query.is_empty() {
            self.filtered = (0..self.items.len()).collect();
        } else {
            let mut scored: Vec<(usize, i64)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(i, item)| {
                    self.matcher
                        .fuzzy_match(item, &self.query)
                        .map(|score| (i, score))
                })
                .collect();
            scored.sort_by_key(|item| std::cmp::Reverse(item.1));
            self.filtered = scored.into_iter().map(|(i, _)| i).collect();
        }
        if self.filtered.is_empty() && self.free_row().is_none() {
            self.list_state.select(None);
        } else {
            self.list_state.select(Some(0));
        }
    }

    fn move_up(&mut self) {
        if let Some(selected) = self.list_state.selected()
            && selected > 0
        {
            self.list_state.select(Some(selected - 1));
        }
    }

    fn move_down(&mut self) {
        if let Some(selected) = self.list_state.selected()
            && selected + 1 < self.filtered.len() + usize::from(self.free_row().is_some())
        {
            self.list_state.select(Some(selected + 1));
        }
    }

    fn current_item_idx(&self) -> Option<usize> {
        self.list_state
            .selected()
            .and_then(|i| i.checked_sub(usize::from(self.free_row().is_some())))
            .and_then(|i| self.filtered.get(i).copied())
    }

    fn confirm(&self) -> PickerAction {
        if self.multi_select {
            let chosen: Vec<String> = self
                .items
                .iter()
                .enumerate()
                .filter(|(i, _)| self.selected[*i])
                .map(|(_, s)| s.clone())
                .collect();
            PickerAction::Picked(chosen)
        } else if let Some(query) = self.free_row()
            && self.list_state.selected() == Some(0)
        {
            PickerAction::Picked(vec![query.to_string()])
        } else if let Some(idx) = self.current_item_idx() {
            PickerAction::Picked(vec![self.items[idx].clone()])
        } else {
            PickerAction::Cancel
        }
    }
}

pub enum PickerAction {
    Continue,
    Picked(Vec<String>),
    Cancel,
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    state: &mut PickerState,
    ctx: &crate::ui::RenderCtx<'_>,
) {
    let label_colors = ctx.label_colors;
    let popup = centered_rect(50, 60, area);
    frame.render_widget(Clear, popup);

    let chunks = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).split(popup);

    let search_block = styles::overlay_block(&state.title);
    let search_text = if state.query.is_empty() {
        let placeholder = if state.free_input.is_some() {
            "Type to filter, or paste a URL or reference..."
        } else {
            "Type to filter..."
        };
        Span::styled(
            placeholder,
            styles::overlay_desc_style().add_modifier(Modifier::ITALIC),
        )
    } else {
        Span::styled(&state.query, styles::overlay_text_style())
    };
    let search = Paragraph::new(Line::from(search_text)).block(search_block);
    frame.render_widget(search, chunks[0]);

    let free_row = state.free_row().map(|query| {
        ListItem::new(Line::from(vec![
            Span::styled("Use ", styles::overlay_desc_style()),
            Span::styled(query.to_string(), styles::overlay_text_style()),
        ]))
    });
    let items: Vec<ListItem> = free_row
        .into_iter()
        .chain(state.filtered.iter().map(|&idx| {
            let mut spans = Vec::new();
            if state.multi_select {
                let (icon, style) = if state.selected[idx] {
                    (styles::ICON_CHECK, styles::source_tracking_style())
                } else {
                    (styles::ICON_UNCHECK, styles::overlay_desc_style())
                };
                spans.push(Span::styled(format!("{icon} "), style));
            }
            if state.title == "Labels" {
                let color = label_colors.get(&state.items[idx]).map(String::as_str);
                spans.extend(styles::label_spans(&state.items[idx], color));
            } else if state.title == "Set Status" {
                let name = &state.items[idx];
                let icon = styles::status_icon(name);
                let style = styles::status_style(name);
                spans.push(Span::styled(format!("{icon} "), style));
                spans.push(Span::styled(name.clone(), style));
            } else {
                spans.push(Span::styled(
                    &state.items[idx],
                    styles::overlay_text_style(),
                ));
            }
            let mut lines = vec![Line::from(spans)];
            if let Some(sub) = state.subtitles.get(idx)
                && !sub.is_empty()
            {
                lines.push(Line::from(Span::styled(
                    format!("  {sub}"),
                    styles::overlay_desc_style(),
                )));
            }
            ListItem::new(lines)
        }))
        .collect();

    let hint = if state.multi_select {
        "Space:toggle  Enter:confirm  Esc:cancel"
    } else {
        "Enter:select  Esc:cancel"
    };
    let list_block = styles::overlay_block(hint);
    let list = List::new(items)
        .block(list_block)
        .highlight_style(styles::selected_style().add_modifier(Modifier::BOLD))
        .highlight_symbol(styles::ICON_SELECTOR);

    frame.render_stateful_widget(list, chunks[1], &mut state.list_state);
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let popup_layout = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(r);

    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(popup_layout[1])[1]
}

#[cfg(test)]
mod tests {
    use super::{PickerAction, PickerState};
    use crossterm::event::{KeyCode, KeyEvent};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Lets a test watch the preview without touching the real palette.
    static PREVIEWED: AtomicUsize = AtomicUsize::new(0);

    fn record(value: &str) -> bool {
        PREVIEWED.store(value.len(), Ordering::Relaxed);
        true
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn picker() -> PickerState {
        let items = vec!["a".into(), "bb".into(), "ccc".into()];
        PickerState::new("Pick", items, false).with_preview("bb", record)
    }

    /// One test rather than two: `PREVIEWED` is a single static and the tests
    /// in a binary run in parallel.
    #[test]
    fn a_preview_follows_the_cursor_and_only_a_cancel_undoes_it() {
        let mut state = picker();
        assert_eq!(state.current_item_idx(), Some(1));

        assert!(matches!(
            state.handle_key(&key(KeyCode::Down)),
            PickerAction::Continue
        ));
        assert_eq!(PREVIEWED.load(Ordering::Relaxed), 3, "moved to 'ccc'");

        assert!(matches!(
            state.handle_key(&key(KeyCode::Up)),
            PickerAction::Continue
        ));
        assert_eq!(PREVIEWED.load(Ordering::Relaxed), 2, "back on 'bb'");

        state.handle_key(&key(KeyCode::Char('a')));
        assert_eq!(
            PREVIEWED.load(Ordering::Relaxed),
            1,
            "'a' is the only match"
        );

        assert!(matches!(
            state.handle_key(&key(KeyCode::Esc)),
            PickerAction::Cancel
        ));
        assert_eq!(PREVIEWED.load(Ordering::Relaxed), 2, "restored to 'bb'");

        let mut state = picker();
        state.handle_key(&key(KeyCode::Down));
        match state.handle_key(&key(KeyCode::Enter)) {
            PickerAction::Picked(values) => assert_eq!(values, vec!["ccc".to_string()]),
            _ => panic!("Enter should pick the highlighted item"),
        }
        assert_eq!(PREVIEWED.load(Ordering::Relaxed), 3, "not rolled back");
    }

    #[test]
    fn typed_input_the_check_accepts_is_a_pick_above_the_matches() {
        let items = vec!["g/p!1  first".into(), "g/p!2  second".into()];
        let mut state =
            PickerState::new("Pick", items, false).with_free_input(|q| q.starts_with("g/p!"));
        for c in "g/p!".chars() {
            state.handle_key(&key(KeyCode::Char(c)));
        }
        assert_eq!(state.free_row(), Some("g/p!"));
        state.handle_key(&key(KeyCode::Down));
        state.handle_key(&key(KeyCode::Down));
        assert!(
            state.current_item_idx().is_some(),
            "the matches stay reachable"
        );
        state.handle_key(&key(KeyCode::Up));
        state.handle_key(&key(KeyCode::Up));
        match state.handle_key(&key(KeyCode::Enter)) {
            PickerAction::Picked(values) => assert_eq!(values, vec!["g/p!".to_string()]),
            _ => panic!("Enter on the top row picks the query"),
        }

        let mut state = PickerState::new("Pick", Vec::new(), false).with_free_input(|_| false);
        state.handle_key(&key(KeyCode::Char('x')));
        assert_eq!(state.free_row(), None);
        assert!(
            matches!(state.handle_key(&key(KeyCode::Enter)), PickerAction::Cancel),
            "rejected input picks nothing"
        );
    }
}
