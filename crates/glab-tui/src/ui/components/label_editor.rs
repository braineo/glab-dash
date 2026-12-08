use super::{centered_rect, centered_rect_abs};
use std::collections::HashMap;

use crossterm::event::{KeyCode, KeyEvent};
use glab_core::label;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::chord_popup;
use super::picker::{self, PickerAction, PickerState};
use crate::ui::styles;

pub enum LabelEditorAction {
    Continue,
    Confirmed(Vec<String>),
    Cancel,
}

pub struct LabelEditorState {
    all_labels: Vec<String>,
    selected: Vec<bool>,
    /// Indices into `all_labels`.
    pinned: Vec<usize>,
    /// Parallel to `pinned`.
    chord_codes: Vec<String>,
    max_code_len: usize,
    chord_input: String,
    /// Open while the user is searching all labels rather than chording.
    search: Option<PickerState>,
}

impl LabelEditorState {
    pub fn new(
        all_labels: Vec<String>,
        current_labels: &[String],
        label_usage: &HashMap<String, u32>,
        issue_labels: &[Vec<String>],
        max_pinned: usize,
    ) -> Self {
        let selected: Vec<bool> = all_labels
            .iter()
            .map(|l| current_labels.contains(l))
            .collect();

        let pinned = select_pinned(
            &all_labels,
            current_labels,
            label_usage,
            issue_labels,
            max_pinned,
        );

        let pinned_names: Vec<String> = pinned.iter().map(|&i| all_labels[i].clone()).collect();
        let chord_codes = chord_popup::generate_name_codes(&pinned_names);
        let max_code_len = chord_codes.iter().map(String::len).max().unwrap_or(1);

        Self {
            all_labels,
            selected,
            pinned,
            chord_codes,
            max_code_len,
            chord_input: String::new(),
            search: None,
        }
    }

    pub fn handle_key(&mut self, key: &KeyEvent) -> LabelEditorAction {
        let Some(mut search) = self.search.take() else {
            return self.handle_chord_key(key);
        };
        match search.handle_key(key) {
            PickerAction::Continue => self.search = Some(search),
            PickerAction::Cancel => {}
            PickerAction::Picked(picked) => {
                if let Some(idx) = self
                    .all_labels
                    .iter()
                    .position(|l| Some(l) == picked.first())
                {
                    self.toggle_label(idx);
                    self.rebuild_pinned();
                }
            }
        }
        self.chord_input.clear();
        LabelEditorAction::Continue
    }

    fn handle_chord_key(&mut self, key: &KeyEvent) -> LabelEditorAction {
        match key.code {
            KeyCode::Char('/') => {
                self.search = Some(PickerState::new(
                    "Labels (search)",
                    self.all_labels.clone(),
                    false,
                ));
                LabelEditorAction::Continue
            }
            KeyCode::Char(c) if c.is_ascii_alphabetic() => {
                let c = c.to_ascii_lowercase();
                let mut test = self.chord_input.clone();
                test.push(c);

                if let Some(pos) = self.chord_codes.iter().position(|code| *code == test) {
                    let label_idx = self.pinned[pos];
                    self.toggle_label(label_idx);
                    self.chord_input.clear();
                    return LabelEditorAction::Continue;
                }
                if self.chord_codes.iter().any(|code| code.starts_with(&test)) {
                    self.chord_input = test;
                    return LabelEditorAction::Continue;
                }
                LabelEditorAction::Continue
            }
            KeyCode::Backspace => {
                self.chord_input.pop();
                LabelEditorAction::Continue
            }
            KeyCode::Enter => {
                let labels = self.confirmed_labels();
                LabelEditorAction::Confirmed(labels)
            }
            KeyCode::Esc => LabelEditorAction::Cancel,
            _ => LabelEditorAction::Continue,
        }
    }

    /// Pins every selected label, so one toggled in search shows in chord
    /// mode.
    fn rebuild_pinned(&mut self) {
        for (i, &sel) in self.selected.iter().enumerate() {
            if sel && !self.pinned.contains(&i) {
                self.pinned.push(i);
            }
        }
        self.pinned
            .sort_by(|&a, &b| scope_key(&self.all_labels[a]).cmp(scope_key(&self.all_labels[b])));
        let pinned_names: Vec<String> = self
            .pinned
            .iter()
            .map(|&i| self.all_labels[i].clone())
            .collect();
        self.chord_codes = chord_popup::generate_name_codes(&pinned_names);
        self.max_code_len = self.chord_codes.iter().map(String::len).max().unwrap_or(1);
    }

    fn toggle_label(&mut self, idx: usize) {
        label::toggle(&self.all_labels, &mut self.selected, idx);
    }

    fn confirmed_labels(&self) -> Vec<String> {
        self.all_labels
            .iter()
            .enumerate()
            .filter(|(i, _)| self.selected[*i])
            .map(|(_, s)| s.clone())
            .collect()
    }
}

fn select_pinned(
    all_labels: &[String],
    current_labels: &[String],
    label_usage: &HashMap<String, u32>,
    issue_labels: &[Vec<String>],
    max_pinned: usize,
) -> Vec<usize> {
    let mut pinned: Vec<usize> = all_labels
        .iter()
        .enumerate()
        .filter(|(_, name)| current_labels.contains(name))
        .map(|(i, _)| i)
        .collect();

    // Both sources count: the user's own history alone only ever names labels
    // already on this item.
    let mut effective_usage: HashMap<&str, u32> = HashMap::new();
    for labels in issue_labels {
        for label in labels {
            *effective_usage.entry(label.as_str()).or_insert(0) += 1;
        }
    }
    for (name, count) in label_usage {
        *effective_usage.entry(name.as_str()).or_insert(0) += count;
    }

    let mut by_usage: Vec<(usize, u32)> = all_labels
        .iter()
        .enumerate()
        .filter(|(i, _)| !pinned.contains(i))
        .map(|(i, name)| (i, effective_usage.get(name.as_str()).copied().unwrap_or(0)))
        .filter(|(_, count)| *count > 0)
        .collect();
    by_usage.sort_by_key(|item| std::cmp::Reverse(item.1));

    let remaining = max_pinned.saturating_sub(pinned.len());
    pinned.extend(by_usage.iter().take(remaining).map(|(i, _)| *i));

    // Groups one scope's labels together, keeping their order within it.
    pinned.sort_by(|&a, &b| scope_key(&all_labels[a]).cmp(scope_key(&all_labels[b])));

    pinned
}

/// A scoped label's scope, an unscoped label's own name.
fn scope_key(label: &str) -> &str {
    label::scope(label).unwrap_or(label)
}

pub fn render(
    frame: &mut Frame,
    area: Rect,
    state: &mut LabelEditorState,
    ctx: &crate::ui::RenderCtx<'_>,
) {
    match &mut state.search {
        Some(search) => picker::render(frame, area, search, ctx),
        None => render_chord_mode(frame, area, state, ctx.label_colors),
    }
}

fn render_chord_mode(
    frame: &mut Frame,
    area: Rect,
    state: &LabelEditorState,
    label_colors: &styles::LabelColors,
) {
    if state.pinned.is_empty() {
        let popup = centered_rect(40, 20, area);
        frame.render_widget(Clear, popup);
        let block = styles::overlay_block("Labels");
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let lines = vec![
            Line::from(Span::styled(
                "No frequent labels yet",
                styles::overlay_desc_style(),
            )),
            Line::from(vec![
                Span::styled("/", styles::overlay_key_style()),
                Span::styled(" search all labels", styles::overlay_desc_style()),
            ]),
        ];
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }

    let max_label_display: usize = state
        .pinned
        .iter()
        .map(|&i| styles::label_chip_width(&state.all_labels[i]))
        .max()
        .unwrap_or(8);
    let item_width = 2 + 1 + state.max_code_len + 1 + max_label_display + 2;
    let usable_width = usize::from(area.width).saturating_sub(6);
    let cols = (usable_width / item_width).clamp(1, 4);
    let rows = state.pinned.len().div_ceil(cols);

    let popup_width = u16::try_from(item_width * cols + 4)
        .unwrap_or(u16::MAX)
        .min(area.width.saturating_sub(2));
    let popup_height = u16::try_from(rows + 4)
        .unwrap_or(u16::MAX)
        .min(area.height.saturating_sub(2));

    let popup = centered_rect_abs(popup_width, popup_height, area);
    frame.render_widget(Clear, popup);

    let block = styles::overlay_block("Labels");
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let typed_len = state.chord_input.len();
    let mut lines = Vec::new();

    for row_idx in 0..rows {
        let mut spans = Vec::new();
        for col_idx in 0..cols {
            let pin_idx = col_idx * rows + row_idx; // column-major
            if pin_idx < state.pinned.len() {
                let label_idx = state.pinned[pin_idx];
                let code = &state.chord_codes[pin_idx];
                let label = &state.all_labels[label_idx];
                let is_selected = state.selected[label_idx];
                let is_active =
                    state.chord_input.is_empty() || code.starts_with(&state.chord_input);

                let (icon, icon_style) = if is_selected {
                    (
                        styles::ICON_CHECK,
                        if is_active {
                            styles::source_tracking_style()
                        } else {
                            styles::fg(styles::chord_dim())
                        },
                    )
                } else {
                    (
                        styles::ICON_UNCHECK,
                        if is_active {
                            styles::overlay_desc_style()
                        } else {
                            styles::fg(styles::chord_dim())
                        },
                    )
                };
                spans.push(Span::styled(format!("{icon} "), icon_style));

                chord_popup::render_code(
                    &mut spans,
                    code,
                    state.max_code_len,
                    typed_len,
                    is_active,
                );
                spans.push(Span::raw(" "));

                if is_active {
                    let color = label_colors.get(label).map(String::as_str);
                    spans.extend(styles::label_spans(label, color));
                    let chip_w = styles::label_chip_width(label);
                    let pad = max_label_display.saturating_sub(chip_w) + 1;
                    spans.push(Span::raw(" ".repeat(pad)));
                } else {
                    let padded = format!("{label:<w$}", w = max_label_display + 2);
                    spans.push(Span::styled(padded, styles::fg(styles::chord_dim())));
                }
            }
        }
        lines.push(Line::from(spans));
    }

    let hint_spans = if state.chord_input.is_empty() {
        vec![
            Span::styled("/", styles::overlay_key_style()),
            Span::styled(" search  ", styles::overlay_desc_style()),
            Span::styled("Enter", styles::overlay_key_style()),
            Span::styled(" apply  ", styles::overlay_desc_style()),
            Span::styled("Esc", styles::overlay_key_style()),
            Span::styled(" cancel", styles::overlay_desc_style()),
        ]
    } else {
        super::chord_popup::typed_hint(
            &state.chord_input,
            state.max_code_len.saturating_sub(typed_len),
        )
    };
    lines.push(Line::from(vec![])); // spacer
    lines.push(Line::from(hint_spans));

    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::HashMap;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn make_state(all: &[&str], current: &[&str]) -> LabelEditorState {
        let all_labels: Vec<String> = all.iter().map(std::string::ToString::to_string).collect();
        let current_labels: Vec<String> = current
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        LabelEditorState::new(all_labels, &current_labels, &HashMap::new(), &[], 20)
    }

    #[test]
    fn chord_toggle_and_confirm() {
        let mut state = make_state(&["A", "B", "C"], &["A", "B"]);
        assert!(state.selected[0], "A starts selected");
        assert!(state.selected[1], "B starts selected");

        let a_pin_idx = state
            .pinned
            .iter()
            .position(|&i| state.all_labels[i] == "A")
            .unwrap();
        let code = state.chord_codes[a_pin_idx].clone();
        for c in code.chars() {
            state.handle_key(&key(KeyCode::Char(c)));
        }
        assert!(
            !state.selected[0],
            "A should be deselected after chord toggle"
        );

        let action = state.handle_key(&key(KeyCode::Enter));
        match action {
            LabelEditorAction::Confirmed(labels) => {
                assert!(
                    labels.iter().any(|l| l == "B"),
                    "B should still be confirmed"
                );
                assert!(!labels.iter().any(|l| l == "A"), "A should be deselected");
            }
            _ => panic!("Expected Confirmed"),
        }
    }

    #[test]
    fn pins_frequent_labels_alongside_explicit_usage() {
        let all: Vec<String> = ["A", "B", "C", "D"]
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        let current = vec!["A".to_string()];
        let usage = HashMap::from([("A".to_string(), 5)]);
        let issue_labels = vec![vec!["C".to_string()], vec!["C".to_string()]];

        let state = LabelEditorState::new(all, &current, &usage, &issue_labels, 20);
        let pinned: Vec<&str> = state
            .pinned
            .iter()
            .map(|&i| state.all_labels[i].as_str())
            .collect();
        assert!(pinned.contains(&"A"), "current label stays pinned");
        assert!(
            pinned.contains(&"C"),
            "frequent label pinned despite usage map"
        );
    }

    #[test]
    fn search_space_types_into_query() {
        let mut state = make_state(&["Alpha", "Beta", "Gamma"], &[]);

        state.handle_key(&key(KeyCode::Char('/')));
        state.handle_key(&key(KeyCode::Char(' ')));
        assert_eq!(state.search.unwrap().query, " ");
    }

    #[test]
    fn search_enter_selects_and_returns_to_chord() {
        let mut state = make_state(&["Alpha", "Beta", "Gamma"], &[]);

        state.handle_key(&key(KeyCode::Char('/')));
        assert!(state.search.is_some());
        let first_idx = 0;
        let action = state.handle_key(&key(KeyCode::Enter));
        assert!(matches!(action, LabelEditorAction::Continue));
        assert!(state.search.is_none());
        assert!(state.selected[first_idx], "Label should be selected");
        assert!(state.pinned.contains(&first_idx), "Label should be pinned");

        let action = state.handle_key(&key(KeyCode::Enter));
        match action {
            LabelEditorAction::Confirmed(labels) => {
                assert_eq!(labels.len(), 1);
                assert_eq!(labels[0], "Alpha");
            }
            _ => panic!("Expected Confirmed"),
        }
    }

    #[test]
    fn search_enter_then_search_again_for_multi_label() {
        let mut state = make_state(&["Alpha", "Beta", "Gamma"], &[]);

        state.handle_key(&key(KeyCode::Char('/')));
        state.handle_key(&key(KeyCode::Enter)); // selects Alpha, back to chord
        assert!(state.search.is_none());

        state.handle_key(&key(KeyCode::Char('/')));
        assert!(state.search.is_some());
        state.handle_key(&key(KeyCode::Down));
        state.handle_key(&key(KeyCode::Enter)); // selects Beta, back to chord
        assert!(state.search.is_none());

        let action = state.handle_key(&key(KeyCode::Enter));
        match action {
            LabelEditorAction::Confirmed(labels) => {
                assert!(labels.iter().any(|l| l == "Alpha"));
                assert!(labels.iter().any(|l| l == "Beta"));
                assert!(!labels.iter().any(|l| l == "Gamma"));
            }
            _ => panic!("Expected Confirmed"),
        }
    }
}
