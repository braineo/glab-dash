use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState};
use std::sync::Arc;

use crate::ui::styles;
use glab_core::domain::{Issue, Item, MergeRequest};

const MAX_VISIBLE: usize = 6;

#[derive(Debug, Clone)]
pub struct CompletionItem {
    pub label: String,
    /// Replaces the trigger character along with the query.
    pub insert: String,
}

#[derive(Default)]
pub struct AutocompleteState {
    /// The character that opened the list: `@`, `#` or `!`.
    trigger: Option<char>,
    pub trigger_pos: usize,
    pub query: String,
    pub items: Vec<CompletionItem>,
    pub filtered: Vec<usize>,
    pub selected: usize,
}

impl AutocompleteState {
    pub fn update(
        &mut self,
        text: &str,
        cursor_byte_pos: usize,
        members: &[String],
        issues: &[Arc<Issue>],
        mrs: &[Arc<MergeRequest>],
    ) {
        let before = &text[..cursor_byte_pos];
        let mut found_trigger = None;

        for (i, ch) in before.char_indices().rev() {
            if ch.is_whitespace() {
                break;
            }
            if ch == '@' || ch == '#' || ch == '!' {
                found_trigger = Some((i, ch));
                break;
            }
        }

        let Some((pos, trigger_char)) = found_trigger else {
            self.dismiss();
            return;
        };

        let query = &text[pos + trigger_char.len_utf8()..cursor_byte_pos];

        if self.trigger != Some(trigger_char) || self.trigger_pos != pos {
            self.trigger = Some(trigger_char);
            self.trigger_pos = pos;
            self.items = match trigger_char {
                '@' => members
                    .iter()
                    .map(|m| CompletionItem {
                        label: m.clone(),
                        insert: format!("@{m}"),
                    })
                    .collect(),
                '#' => reference_items(issues),
                _ => reference_items(mrs),
            };
        }

        self.query = query.to_string();
        self.refilter();
    }

    fn refilter(&mut self) {
        self.filtered = super::fuzzy_rank(
            self.items.iter().map(|item| item.label.as_str()),
            &self.query,
        );
        self.filtered.truncate(MAX_VISIBLE * 3);
        self.selected = 0;
    }

    pub fn dismiss(&mut self) {
        self.trigger = None;
        self.items.clear();
        self.filtered.clear();
        self.selected = 0;
    }

    pub fn move_down(&mut self) {
        if !self.filtered.is_empty() {
            self.selected = (self.selected + 1).min(self.filtered.len() - 1);
        }
    }

    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn is_active(&self) -> bool {
        !self.filtered.is_empty()
    }

    pub fn selected_item(&self) -> Option<&CompletionItem> {
        let idx = *self.filtered.get(self.selected)?;
        self.items.get(idx)
    }
}

fn reference_items<T: Item>(items: &[Arc<T>]) -> Vec<CompletionItem> {
    items
        .iter()
        .map(|item| CompletionItem {
            label: format!("{} {}", item.iid(), item.title()),
            insert: item.reference().to_string(),
        })
        .collect()
}

pub fn render(frame: &mut Frame, input_area: Rect, state: &AutocompleteState) {
    if !state.is_active() {
        return;
    }

    let count = state.filtered.len().min(MAX_VISIBLE);
    let height = u16::try_from(count + 2).unwrap_or(u16::MAX); // borders

    let prefix = state.trigger.map_or_default(String::from);

    let dropdown = Rect {
        x: input_area.x + 1,
        y: input_area.y + input_area.height,
        width: input_area.width.saturating_sub(2).min(50),
        height,
    };

    frame.render_widget(Clear, dropdown);

    let items: Vec<ListItem<'_>> = state
        .filtered
        .iter()
        .take(MAX_VISIBLE)
        .enumerate()
        .map(|(vi, &idx)| {
            let item = &state.items[idx];
            let is_selected = vi == state.selected;
            let style = if is_selected {
                styles::fg(styles::text_bright())
                    .bg(styles::highlight())
                    .add_modifier(Modifier::BOLD)
            } else {
                styles::fg(styles::overlay_text())
            };
            let line = Line::from(vec![
                Span::styled(prefix.clone(), styles::fg(styles::overlay_text_dim())),
                Span::styled(&item.label, style),
            ]);
            ListItem::new(line)
        })
        .collect();

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(styles::fg(styles::border()))
        .style(ratatui::style::Style::default().bg(styles::overlay()));

    let mut list_state = ListState::default();
    list_state.select(Some(state.selected));

    let list = List::new(items).block(block);
    frame.render_stateful_widget(list, dropdown, &mut list_state);
}
