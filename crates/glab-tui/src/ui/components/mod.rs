pub mod autocomplete;
pub mod chord_popup;
pub mod confirm_dialog;
pub mod conversation;
pub mod detail_body;
pub mod error_popup;
pub mod filter_bar;
pub mod help;
pub mod input;
pub mod label_editor;
pub mod picker;
pub mod related;
pub mod status_bar;
pub mod tab_bar;

use ratatui::layout::{Constraint, Layout, Rect};

pub fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let [_, row, _] = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .areas(r);
    let [_, popup, _] = Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .areas(row);
    popup
}

pub fn centered_rect_abs(width: u16, height: u16, r: Rect) -> Rect {
    let x = r.x + r.width.saturating_sub(width) / 2;
    let y = r.y + r.height.saturating_sub(height) / 2;
    Rect::new(x, y, width.min(r.width), height.min(r.height))
}

/// Indices of the items matching `query`, best first; every index, in order,
/// for an empty query.
pub fn fuzzy_rank<'a>(items: impl Iterator<Item = &'a str>, query: &str) -> Vec<usize> {
    use fuzzy_matcher::FuzzyMatcher;
    let matcher = fuzzy_matcher::skim::SkimMatcherV2::default();
    let mut scored: Vec<(usize, i64)> = items
        .enumerate()
        .filter_map(|(i, item)| {
            if query.is_empty() {
                Some((i, 0))
            } else {
                matcher.fuzzy_match(item, query).map(|score| (i, score))
            }
        })
        .collect();
    scored.sort_by_key(|&(_, score)| std::cmp::Reverse(score));
    scored.into_iter().map(|(i, _)| i).collect()
}
