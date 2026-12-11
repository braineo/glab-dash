use super::{centered_rect, orderless_marks};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use glab_core::label;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, List, ListItem, ListState, Paragraph};

use crate::ui::{keys, styles, wrap};

pub struct PickerState {
    pub title: String,
    pub items: Vec<String>,
    pub subtitles: Vec<String>,
    pub filtered: Vec<usize>,
    pub query: String,
    pub list_state: ListState,
    pub multi_select: bool,
    pub selected: Vec<bool>,
    /// Must be idempotent and cheap: it runs on every keystroke.
    preview: Option<fn(&str) -> bool>,
    /// Handed to `preview` if the picker is cancelled.
    preview_restore: String,
    /// Accepts the typed query as a pick of its own.
    free_input: Option<fn(&str) -> bool>,
    free_placeholder: &'static str,
    /// Rows the list showed when last drawn.
    page: usize,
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
            preview: None,
            preview_restore: String::new(),
            free_input: None,
            free_placeholder: "Type to filter...",
            page: 10,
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
    pub fn with_free_input(mut self, accept: fn(&str) -> bool, placeholder: &'static str) -> Self {
        self.free_input = Some(accept);
        self.free_placeholder = placeholder;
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
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::PageDown => self.move_by(self.page.cast_signed()),
            KeyCode::Char('v') if ctrl => self.move_by(self.page.cast_signed()),
            KeyCode::PageUp => self.move_by(-self.page.cast_signed()),
            KeyCode::Char('v') if alt => self.move_by(-self.page.cast_signed()),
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
        self.filtered = super::orderless_filter(&self.items, &self.subtitles, &self.query);
        if self.filtered.is_empty() && self.free_row().is_none() {
            self.list_state.select(None);
        } else {
            self.list_state.select(Some(0));
        }
    }

    fn move_by(&mut self, rows: isize) {
        let len = self.filtered.len() + usize::from(self.free_row().is_some());
        if let Some(selected) = self.list_state.selected() {
            let last = len.saturating_sub(1);
            self.list_state
                .select(Some(selected.saturating_add_signed(rows).min(last)));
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
    let annotated = !state.subtitles.is_empty();
    let popup = if annotated {
        centered_rect(80, 70, area)
    } else {
        centered_rect(50, 60, area)
    };
    frame.render_widget(Clear, popup);

    let chunks = Layout::vertical([Constraint::Length(3), Constraint::Min(1)]).split(popup);

    let count = Line::from(Span::styled(
        format!(" {}/{} ", state.filtered.len(), state.items.len()),
        styles::overlay_desc_style(),
    ))
    .right_aligned();
    let search_block = styles::overlay_block(&state.title).title_top(count);
    let mut search_line = vec![Span::styled("\u{276F} ", styles::bold(styles::cyan()))];
    if state.query.is_empty() {
        search_line.push(Span::styled(
            state.free_placeholder,
            styles::overlay_desc_style().add_modifier(Modifier::ITALIC),
        ));
    } else {
        search_line.push(Span::styled(
            state.query.as_str(),
            styles::bold(styles::text_bright()),
        ));
        search_line.push(Span::styled("\u{258e}", styles::fg(styles::cyan())));
    }
    frame.render_widget(
        Paragraph::new(Line::from(search_line)).block(search_block),
        chunks[0],
    );

    // Less the borders and the highlight symbol.
    let inner = usize::from(chunks[1].width).saturating_sub(2 + wrap::width(styles::ICON_SELECTOR));
    let query = state.query.as_str();
    let free_row = state.free_row().map(|query| {
        ListItem::new(Line::from(vec![
            Span::styled("Use ", styles::overlay_desc_style()),
            Span::styled(query.to_string(), styles::bold(styles::cyan())),
        ]))
    });
    let items: Vec<ListItem> = free_row
        .into_iter()
        .chain(state.filtered.iter().map(|&idx| {
            let item = &state.items[idx];
            let marks = orderless_marks(query, item, false);
            let mut spans = Vec::new();
            if state.multi_select {
                let (icon, style) = if state.selected[idx] {
                    (styles::ICON_CHECK, styles::source_tracking_style())
                } else {
                    (styles::ICON_UNCHECK, styles::overlay_desc_style())
                };
                spans.push(Span::styled(format!("{icon} "), style));
            }
            if let Some(color) = label_colors.get(item) {
                spans.extend(styles::label_spans(item, Some(color)));
            } else if state.title == "Set Status" {
                let style = styles::status_style(item);
                spans.push(Span::styled(
                    format!("{} ", styles::status_icon(item)),
                    style,
                ));
                spans.extend(highlighted(item, usize::MAX, style, &marks));
            } else if let Some(sub) = state.subtitles.get(idx).filter(|s| !s.is_empty()) {
                spans.extend(annotated_row(item, &marks, sub, query, inner));
            } else {
                spans.extend(highlighted(
                    item,
                    inner,
                    styles::overlay_text_style(),
                    &marks,
                ));
            }
            ListItem::new(Line::from(spans))
        }))
        .collect();

    let hint = if state.multi_select {
        "Space:toggle  Enter:confirm  Esc:cancel"
    } else {
        "Enter:select  ^v/M-v:page  Esc:cancel"
    };
    let list_block = styles::overlay_block(hint);
    let list = List::new(items)
        .block(list_block)
        .highlight_style(styles::selected_style().add_modifier(Modifier::BOLD))
        .highlight_symbol(styles::ICON_SELECTOR);

    state.page = usize::from(chunks[1].height.saturating_sub(2)).max(1);
    frame.render_stateful_widget(list, chunks[1], &mut state.list_state);
}

/// orderless's match faces, one per component in turn.
const MATCH_COLORS: [fn() -> Color; 4] =
    [styles::orange, styles::magenta, styles::green, styles::blue];

/// `text` cut to `width`, each matched char in its component's color.
pub fn highlighted(
    text: &str,
    width: usize,
    base: Style,
    marks: &[Option<usize>],
) -> Vec<Span<'static>> {
    let shown = wrap::truncate(text, width);
    // A cut leaves the kept chars a prefix of `text`, then the ellipsis.
    let kept = if shown == text {
        marks.len()
    } else {
        shown.chars().count().saturating_sub(1)
    };
    let style = |mark: Option<usize>| {
        mark.map_or(base, |i| {
            // Underlined too: every accent is also some state's color.
            base.patch(styles::bold(MATCH_COLORS[i % MATCH_COLORS.len()]()))
                .add_modifier(Modifier::UNDERLINED)
        })
    };
    let mut spans = Vec::new();
    let mut run = String::new();
    let mut run_mark = None;
    for (i, c) in shown.chars().enumerate() {
        let mark = marks.get(i).copied().flatten().filter(|_| i < kept);
        if mark != run_mark && !run.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut run), style(run_mark)));
        }
        run_mark = mark;
        run.push(c);
    }
    if !run.is_empty() {
        spans.push(Span::styled(run, style(run_mark)));
    }
    spans
}

/// A `reference  title` row with its `state  @assignees` subtitle pushed to
/// the right edge, as marginalia lays out an annotation.
fn annotated_row(
    item: &str,
    marks: &[Option<usize>],
    subtitle: &str,
    query: &str,
    width: usize,
) -> Vec<Span<'static>> {
    const GAP: usize = 2;
    let sub_marks = orderless_marks(query, subtitle, true);
    let (state, who) = subtitle.split_once("  ").unwrap_or((subtitle, ""));
    let state_chars = state.chars().count() + GAP;
    let state_style = match state {
        "opened" | "closed" | "merged" | "locked" => styles::state_style(state),
        _ => styles::status_style(state),
    };
    let ann_width = wrap::width(subtitle).min(width / 3);
    let mut annotation = highlighted(state, ann_width, state_style, &sub_marks);
    let who_width = ann_width.saturating_sub(wrap::width(state) + GAP);
    if !who.is_empty() && who_width > 0 {
        annotation.push(Span::raw(" ".repeat(GAP)));
        annotation.extend(highlighted(
            who,
            who_width,
            styles::overlay_desc_style(),
            sub_marks.get(state_chars..).unwrap_or_default(),
        ));
    }

    let label_width = width.saturating_sub(ann_width + GAP);
    let (reference, title) = item.split_once("  ").unwrap_or((item, ""));
    let ref_chars = reference.chars().count() + GAP;
    let mut spans = highlighted(reference, label_width, styles::fg(styles::cyan()), marks);
    let title_width = label_width.saturating_sub(wrap::width(reference) + GAP);
    if !title.is_empty() && title_width > 0 {
        spans.push(Span::raw(" ".repeat(GAP)));
        spans.extend(highlighted(
            title,
            title_width,
            styles::overlay_text_style(),
            marks.get(ref_chars..).unwrap_or_default(),
        ));
    }

    let used: usize = spans.iter().chain(&annotation).map(Span::width).sum();
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    spans.extend(annotation);
    spans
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
            PickerState::new("Pick", items, false).with_free_input(|q| q.starts_with("g/p!"), "");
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

        let mut state = PickerState::new("Pick", Vec::new(), false).with_free_input(|_| false, "");
        state.handle_key(&key(KeyCode::Char('x')));
        assert_eq!(state.free_row(), None);
        assert!(
            matches!(state.handle_key(&key(KeyCode::Enter)), PickerAction::Cancel),
            "rejected input picks nothing"
        );
    }

    #[test]
    fn ctrl_v_and_alt_v_page_through_the_matches() {
        use crossterm::event::KeyModifiers;
        let items = (0..25).map(|i| i.to_string()).collect();
        let mut state = PickerState::new("Pick", items, false);
        let ctrl_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::CONTROL);
        let alt_v = KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT);
        state.handle_key(&ctrl_v);
        assert_eq!(state.current_item_idx(), Some(10));
        state.handle_key(&ctrl_v);
        state.handle_key(&ctrl_v);
        assert_eq!(state.current_item_idx(), Some(24), "stops on the last row");
        state.handle_key(&alt_v);
        assert_eq!(state.current_item_idx(), Some(14));
        state.handle_key(&key(KeyCode::PageUp));
        state.handle_key(&key(KeyCode::PageUp));
        assert_eq!(state.current_item_idx(), Some(0), "stops on the first row");
        assert!(state.query.is_empty(), "a page key types nothing");
    }
}
