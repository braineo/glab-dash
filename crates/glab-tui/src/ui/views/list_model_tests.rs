use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

use super::*;
use glab_core::domain::{ItemKind, User};

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent {
        code,
        modifiers: KeyModifiers::NONE,
        kind: KeyEventKind::Press,
        state: KeyEventState::NONE,
    }
}

#[test]
fn test_item_list_default_is_empty() {
    let list: ItemList<u32> = ItemList::default();
    assert_eq!(list.len(), 0);
    assert_eq!(list.selected_index(), None);
}

#[test]
fn test_item_list_selected_item() {
    let items = [10, 20, 30].map(Arc::new);
    let mut list: ItemList<i32> = ItemList {
        indices: vec![2, 0], // points to items[2]=30, items[0]=10
        ..Default::default()
    };
    list.table_state.select(Some(0));

    assert_eq!(list.selected_item(&items).map(|i| **i), Some(30));
    list.table_state.select(Some(1));
    assert_eq!(list.selected_item(&items).map(|i| **i), Some(10));
}

#[test]
fn test_item_list_selected_index_out_of_bounds() {
    let mut list: ItemList<u32> = ItemList {
        indices: vec![5],
        ..Default::default()
    };
    list.table_state.select(Some(3)); // beyond indices len
    assert_eq!(list.selected_index(), None);
}

#[test]
fn test_clamp_selection_empty() {
    let mut list: ItemList<u32> = ItemList::default();
    list.table_state.select(Some(5));
    list.clamp_selection();
    assert_eq!(list.table_state.selected(), None);
}

#[test]
fn test_clamp_selection_none_to_first() {
    let mut list: ItemList<u32> = ItemList {
        indices: vec![0, 1, 2],
        ..Default::default()
    };
    list.clamp_selection();
    assert_eq!(list.table_state.selected(), Some(0));
}

#[test]
fn test_clamp_selection_past_end() {
    let mut list: ItemList<u32> = ItemList {
        indices: vec![0, 1],
        ..Default::default()
    };
    list.table_state.select(Some(5));
    list.clamp_selection();
    assert_eq!(list.table_state.selected(), Some(1));
}

#[test]
fn test_clamp_selection_valid_unchanged() {
    let mut list: ItemList<u32> = ItemList {
        indices: vec![0, 1, 2],
        ..Default::default()
    };
    list.table_state.select(Some(1));
    list.clamp_selection();
    assert_eq!(list.table_state.selected(), Some(1));
}

#[test]
fn test_user_filter_default() {
    let f = UserFilter::default();
    assert!(!f.is_searching());
    assert!(!f.has_query());
    assert!(f.conditions.is_empty());
    assert!(f.sort_specs.is_empty());
}

fn query(q: &str) -> UserFilter {
    UserFilter {
        fuzzy_query: q.to_string(),
        ..Default::default()
    }
}

#[test]
fn test_fuzzy_matches_empty_query() {
    assert!(UserFilter::default().fuzzy_matches("anything", ""));
}

#[test]
fn test_fuzzy_matches_words_in_any_order() {
    let f = query("bug parser");
    assert!(f.fuzzy_matches("fix bug in parser", ""));
    assert!(f.fuzzy_matches("parser has a bug", ""));
    assert!(!f.fuzzy_matches("fix bug in lexer", ""));
}

#[test]
fn test_fuzzy_matches_smart_case() {
    assert!(query("bug").fuzzy_matches("Fix Bug in Parser", ""));
    assert!(!query("BUG").fuzzy_matches("Fix Bug in Parser", ""));
}

#[test]
fn test_fuzzy_matches_ampersand_searches_other_columns() {
    let f = query("&alice parser");
    assert!(f.fuzzy_matches("fix parser", "#12 alice"));
    assert!(!f.fuzzy_matches("fix alice parser", "#12 bob"));
    assert!(!query("alice").fuzzy_matches("fix parser", "#12 alice"));
    assert!(!query("!&bob").fuzzy_matches("fix parser", "#12 bob"));
}

#[test]
fn test_handle_fuzzy_input_not_active() {
    let mut f = UserFilter::default();
    assert_eq!(f.handle_fuzzy_input(&key(KeyCode::Char('a'))), None);
}

#[test]
fn test_handle_fuzzy_input_char() {
    let mut f = UserFilter::default();
    f.start_search();

    assert_eq!(f.handle_fuzzy_input(&key(KeyCode::Char('a'))), Some(true));
    assert_eq!(f.fuzzy_query, "a");
    assert!(f.is_searching());

    assert_eq!(f.handle_fuzzy_input(&key(KeyCode::Char('b'))), Some(true));
    assert_eq!(f.fuzzy_query, "ab");
}

#[test]
fn test_handle_fuzzy_input_backspace() {
    let mut f = UserFilter::default();
    f.start_search();
    f.fuzzy_query = "abc".to_string();

    assert_eq!(f.handle_fuzzy_input(&key(KeyCode::Backspace)), Some(true));
    assert_eq!(f.fuzzy_query, "ab");
}

#[test]
fn test_handle_fuzzy_input_enter_confirms() {
    let mut f = UserFilter::default();
    f.start_search();
    f.fuzzy_query = "test".to_string();

    assert_eq!(f.handle_fuzzy_input(&key(KeyCode::Enter)), Some(false));
    assert!(!f.is_searching());
    assert_eq!(f.fuzzy_query, "test");
}

#[test]
fn test_handle_fuzzy_input_esc_cancels() {
    let mut f = UserFilter::default();
    f.start_search();
    f.fuzzy_query = "test".to_string();

    assert_eq!(f.handle_fuzzy_input(&key(KeyCode::Esc)), Some(true));
    assert!(!f.is_searching());
    assert_eq!(f.fuzzy_query, "");
}

#[test]
fn test_start_search() {
    let mut f = UserFilter::default();
    assert!(!f.is_searching());
    f.start_search();
    assert!(f.is_searching());
}

#[test]
fn test_format_age_days() {
    let now = chrono::Utc::now();
    let dt = now - chrono::Duration::days(3);
    assert_eq!(format_age(&dt, now), "3d");
}

#[test]
fn test_format_age_hours() {
    let now = chrono::Utc::now();
    let dt = now - chrono::Duration::hours(5);
    assert_eq!(format_age(&dt, now), "5h");
}

#[test]
fn test_format_age_minutes() {
    let now = chrono::Utc::now();
    let dt = now - chrono::Duration::minutes(42);
    assert_eq!(format_age(&dt, now), "42m");
}

fn cond() -> FilterCondition {
    FilterCondition::new(
        glab_core::filter::Field::Label,
        glab_core::filter::Op::Eq,
        "x",
    )
}

#[test]
fn the_filter_bar_walks_and_deletes_conditions() {
    let mut f = UserFilter {
        conditions: vec![cond(), cond(), cond()],
        bar_focused: true,
        ..UserFilter::default()
    };

    for expected in [1, 2, 2] {
        f.handle_bar_key(&key(KeyCode::Right));
        assert_eq!(f.bar_selected, expected);
    }
    for expected in [1, 0, 0] {
        f.handle_bar_key(&key(KeyCode::Left));
        assert_eq!(f.bar_selected, expected);
    }

    assert!(matches!(
        f.handle_bar_key(&key(KeyCode::Char('x'))),
        FilterBarAction::Deleted
    ));
    assert_eq!(f.conditions.len(), 2);
    assert!(f.bar_focused);
}

#[test]
fn the_filter_bar_releases_focus_on_esc_tab_and_the_last_delete() {
    for k in [key(KeyCode::Esc), key(KeyCode::Tab)] {
        let mut f = UserFilter {
            conditions: vec![cond()],
            bar_focused: true,
            ..UserFilter::default()
        };
        assert!(matches!(f.handle_bar_key(&k), FilterBarAction::Unfocused));
        assert!(!f.bar_focused);
    }

    let mut f = UserFilter {
        conditions: vec![cond()],
        bar_focused: true,
        ..UserFilter::default()
    };
    f.handle_bar_key(&key(KeyCode::Char('d')));
    assert!(f.conditions.is_empty());
    assert!(!f.bar_focused);
}

struct Row(&'static str);

impl Item for Row {
    fn kind(&self) -> ItemKind {
        ItemKind::Issue
    }
    fn gid(&self) -> &str {
        self.0
    }
    fn iid(&self) -> &str {
        self.0
    }
    fn reference(&self) -> &str {
        self.0
    }
    fn title(&self) -> &str {
        self.0
    }
    fn state(&self) -> &'static str {
        "opened"
    }
    fn web_url(&self) -> Option<&str> {
        None
    }
    fn labels(&self) -> &[String] {
        &[]
    }
    fn assignees(&self) -> &[User] {
        &[]
    }
}

#[test]
fn a_rebuild_keeps_the_cursor_on_its_item_wherever_it_lands() {
    let items = ["p#1", "p#2", "p#3"].map(|r| Arc::new(Row(r)));
    let mut list: ItemList<Row> = ItemList {
        indices: vec![0, 1, 2],
        ..Default::default()
    };
    list.table_state.select(Some(1));

    let anchor = list.anchor(&items);
    assert_eq!(anchor.as_deref(), Some("p#2"));

    list.indices = vec![2, 0, 1];
    list.restore(&items, anchor.as_deref());
    assert_eq!(list.selected_item(&items).map(|r| r.0), Some("p#2"));

    list.indices = vec![0, 2];
    list.table_state.select(Some(1));
    list.restore(&items, anchor.as_deref());
    assert_eq!(list.selected_item(&items).map(|r| r.0), Some("p#3"));

    list.indices = vec![0];
    list.restore(&items, anchor.as_deref());
    assert_eq!(list.selected_item(&items).map(|r| r.0), Some("p#1"));

    list.indices.clear();
    list.restore(&items, anchor.as_deref());
    assert_eq!(list.table_state.selected(), None);
}

#[test]
fn a_list_with_no_cursor_yet_starts_at_the_top() {
    let items = ["p#1", "p#2"].map(|r| Arc::new(Row(r)));
    let mut list: ItemList<Row> = ItemList {
        indices: vec![0, 1],
        ..Default::default()
    };

    assert_eq!(list.anchor(&items), None);
    list.restore(&items, None);
    assert_eq!(list.table_state.selected(), Some(0));
}

#[test]
fn a_rebuild_keeps_the_cursor_on_its_screen_row() {
    let items = ["p#1", "p#2", "p#3", "p#4", "p#5"].map(|r| Arc::new(Row(r)));
    let mut list: ItemList<Row> = ItemList {
        indices: vec![0, 1, 2, 3, 4],
        ..Default::default()
    };
    list.table_state.select(Some(3));
    *list.table_state.offset_mut() = 2;

    let anchor = list.anchor(&items);
    list.restore(&items, anchor.as_deref());
    assert_eq!(list.table_state.offset(), 2);
    assert_eq!(list.table_state.selected(), Some(3));
}

#[test]
fn a_search_from_deep_in_the_list_shows_every_match() {
    let items = ["p#1", "p#2", "p#3", "p#4", "p#5"].map(|r| Arc::new(Row(r)));
    let mut list: ItemList<Row> = ItemList {
        indices: (0..5).collect(),
        ..Default::default()
    };
    list.table_state.select(Some(4));
    *list.table_state.offset_mut() = 3;

    list.indices = vec![0, 1, 2];
    list.restore(&items, None);
    list.set_limit(2);
    assert_eq!(list.table_state.offset(), 1);
    assert_eq!(list.table_state.selected(), Some(2));
}

#[test]
fn paging_moves_one_viewport() {
    let mut list: ItemList<Row> = ItemList {
        indices: (0..10).collect(),
        ..Default::default()
    };
    list.table_state.select(Some(0));
    list.set_limit(4);

    assert_eq!(list.nav(KeyAction::PageDown), Some(true));
    assert_eq!(list.table_state.selected(), Some(4));
    list.nav(KeyAction::PageDown);
    list.nav(KeyAction::PageDown);
    assert_eq!(list.table_state.selected(), Some(9));
    list.nav(KeyAction::PageUp);
    assert_eq!(list.table_state.selected(), Some(5));
}

#[test]
fn window_scrolls_only_as_far_as_the_cursor_needs() {
    let mut list = ItemList::<()> {
        indices: (0..100).collect(),
        ..Default::default()
    };
    list.set_limit(10);
    list.table_state.select(Some(25));
    let (rows, state) = list.window();
    assert_eq!(rows, 16..26);
    assert_eq!(state.selected(), Some(9));

    list.table_state.select(Some(20));
    assert_eq!(list.window().0, 16..26, "cursor still on screen");
    list.table_state.select(Some(3));
    assert_eq!(list.window().0, 3..13);
}

#[test]
fn a_draft_is_a_state_only_while_the_merge_request_is_open() {
    let mr = |state: &str, draft| glab_core::domain::MergeRequest {
        state: state.to_string(),
        draft,
        ..Default::default()
    };
    assert_eq!(show_mr_state(&mr("opened", true)), "draft");
    assert_eq!(show_mr_state(&mr("opened", false)), "opened");
    assert_eq!(show_mr_state(&mr("merged", true)), "merged");
}
