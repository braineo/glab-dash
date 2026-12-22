use crossterm::event::KeyEvent;
use glab_core::domain::{ItemKind, ItemRef};

use crate::binding_group;
use crate::cmd::{Effects, EventResult};
use crate::keybindings::BindingGroup;
use crate::keybindings::{self, KeyAction};
use crate::ui::components::picker;
use crate::ui::views::Views;

use super::issue_actions;
use super::mr_actions;
use super::{App, Overlay, View};

binding_group! {
    /// Outermost in the chain, so a view or the focused item shadows any key
    /// it re-binds.
    GLOBAL_GROUP: "Global" {
        ('q') => Back | "q" "Back / Quit",
        ('?') => ToggleHelp | "?" "Toggle help",
        (key Esc) => Back | "Esc" "Go back / close",
        ('E') => ShowLastError | "E" "Show last error",
        ('t') => SwitchTeam | "t" "Switch team",
        ('T') => SwitchTheme | "T" "Switch theme",
        ('r') => Refresh | "r" "Refresh data",
        ('R') => FullRefresh | "R" "Refresh and check every open item",
    }
}

binding_group! {
    GLOBAL_NAV_GROUP: "Navigation" {
        ('1') => NavigateTo(View::Dashboard) | "1" "Dashboard (home)",
        ('2') => NavigateTo(View::IssueList) | "2" "Go to issues",
        ('3') => NavigateTo(View::MrList) | "3" "Go to merge requests",
        ('4') => NavigateTo(View::Planning) | "4" "Go to planning",
    }
}

static GLOBAL_GROUPS: &[&BindingGroup] = &[&GLOBAL_GROUP, &GLOBAL_NAV_GROUP];

impl App {
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        self.ui.needs_redraw = true;

        // An open overlay owns raw presses: while a comment or a filter value
        // is being typed, `f` is text, not the filter menu.
        let overlay = self.dispatch_overlay(&key);
        if overlay.handled() {
            return matches!(overlay, EventResult::Quit);
        }

        // Views are still handed the raw key for their own text-input modes,
        // which read it and ignore the action.
        let action = keybindings::resolve(&self.active_groups(), &key);

        let view = self.dispatch_view(&key, action);
        if view.handled() {
            return matches!(view, EventResult::Quit);
        }
        let Some(action) = action else {
            self.ui.needs_redraw = false; // an unbound key changed nothing
            return false;
        };
        let item = self.dispatch_focused_item(action);
        if item.handled() {
            return matches!(item, EventResult::Quit);
        }
        // Nothing claimed it: the key is bound to an action nothing
        // implements.  Trips in debug rather than silently doing nothing.
        let handled = self.execute_global_action(action);
        debug_assert!(
            handled,
            "{action:?} is bound to a key but nothing handles it"
        );
        false
    }

    /// The active view's groups, then the item under the cursor's.  The status
    /// bar hints from these.
    pub fn contextual_groups(&self) -> Vec<&'static BindingGroup> {
        let mut groups = Views::binding_groups(self.ui.view).to_vec();
        groups.extend(item_group(self.ui.focused.as_ref()));
        groups
    }

    /// Innermost first — the order `handle_key` walks.  The only place that
    /// order is written down; help reads it too.
    pub fn active_groups(&self) -> Vec<&'static BindingGroup> {
        let mut groups = self.contextual_groups();
        groups.extend(GLOBAL_GROUPS);
        groups
    }

    fn dispatch_focused_item(&mut self, action: KeyAction) -> EventResult {
        let Some(focused) = &self.ui.focused.clone() else {
            return EventResult::Bubble;
        };
        let store = self.ctx.engine.read();
        let (ctx, ui) = (&self.ctx, &mut self.ui);
        match focused.kind {
            ItemKind::Issue => {
                let Some(issue) = store.find_issue(focused).cloned() else {
                    return EventResult::Bubble;
                };
                issue_actions::handle_action_key(&issue, action, ctx, &store, ui)
            }
            ItemKind::MergeRequest => {
                let Some(mr) = store.find_mr(focused).cloned() else {
                    return EventResult::Bubble;
                };
                mr_actions::handle_action_key(&mr, action, ctx, &store, ui)
            }
        }
    }

    fn dispatch_view(&mut self, key: &KeyEvent, action: Option<KeyAction>) -> EventResult {
        let Self { ui, ctx } = self;
        let mut fx = Effects {
            dirty: &mut ui.dirty,
            needs_redraw: &mut ui.needs_redraw,
            ctx,
        };
        let views = &mut ui.views;
        match ui.view {
            View::IssueList => views.issue_list.handle_key(key, action, &mut fx),
            View::MrList => views.mr_list.handle_key(key, action, &mut fx),
            View::IssueDetail => views
                .issue_detail
                .handle_key(action, &mut ui.overlay, &mut fx),
            View::MrDetail => views.mr_detail.handle_key(action, &mut ui.overlay, &mut fx),
            View::Dashboard => views
                .board
                .handle_key(key, action, views.health.as_mut(), &mut fx),
            View::Planning => views.planning.handle_key(key, action, &mut fx),
        }
    }

    /// Exhaustive on purpose: an action reaching here with no arm is a binding
    /// nothing implements.
    fn execute_global_action(&mut self, action: KeyAction) -> bool {
        match action {
            KeyAction::Back => {
                if let Some(prev) = self.ui.view_stack.pop() {
                    self.ui.view = prev;
                    self.ui.dirty.selection = true;
                } else {
                    self.ui.overlay = Overlay::Confirm {
                        title: "Quit".to_string(),
                        message: "Quit glab-dash?".to_string(),
                        on_accept: None,
                    };
                }
            }
            KeyAction::ToggleHelp => {
                self.ui.overlay = Overlay::Help;
            }
            KeyAction::ShowLastError => {
                if let Some(err) = &self.ui.error {
                    self.ui.overlay = Overlay::Error(err.clone());
                }
            }
            KeyAction::SwitchTeam => {
                if self.ctx.config().teams.is_empty() {
                    return true;
                }
                let mut names: Vec<String> = vec!["All".to_string()];
                names.extend(self.ctx.config().teams.iter().map(|t| t.name.clone()));
                self.ui.overlay = Overlay::Picker {
                    state: picker::PickerState::new("Switch Team", names, false),
                    on_complete: Box::new(|values, app| {
                        if let Some(name) = values.first() {
                            let teams = &app.ctx.config().teams;
                            app.ui.active_team = teams.iter().position(|t| t.name == *name);
                            app.ui.dirty.team = true;
                            app.ui.dirty.selection = true;
                            app.ui.dirty.persist_view_state = true;
                        }
                    }),
                };
            }
            KeyAction::SwitchTheme => {
                self.ui.overlay = Overlay::Picker {
                    state: picker::PickerState::new(
                        "Switch Theme",
                        crate::ui::styles::theme_names(),
                        false,
                    )
                    .with_preview(
                        crate::ui::styles::theme_name(),
                        crate::ui::styles::set_theme,
                    ),
                    on_complete: Box::new(|values, app| {
                        if let Some(name) = values.first()
                            && crate::ui::styles::set_theme(name)
                        {
                            app.ui.dirty.persist_view_state = true;
                        }
                    }),
                };
            }
            KeyAction::NavigateTo(target) => {
                if self.ui.view != target {
                    self.navigate_to_view(target);
                }
            }
            KeyAction::OpenDetail => self.action_open_detail(),
            KeyAction::OpenLink => self.action_open_related(),
            KeyAction::Refresh => self.ctx.report(self.ctx.engine.refresh()),
            KeyAction::FullRefresh => self.ctx.report(self.ctx.engine.recheck_open()),
            KeyAction::FilterMenu => self.action_show_filter_menu(),
            KeyAction::SortByField => self.action_sort_by_field(),
            KeyAction::ClearFilters => self.action_clear_filters(),
            KeyAction::FocusFilterBar => {
                // With no condition set the bar would swallow every key until
                // Esc.
                let filter = self.active_filter_mut();
                filter.bar_focused = !filter.conditions.is_empty();
                filter.bar_selected = 0;
            }
            _ => return false,
        }
        true
    }

    fn navigate_to_view(&mut self, target: View) {
        self.ui.view_stack.clear();
        if target != View::Dashboard {
            self.ui.view_stack.push(View::Dashboard);
        }
        self.ui.view = target;
        self.ui.dirty.view_state = true;
        self.ui.dirty.selection = true;
    }
}

fn item_group(focused: Option<&ItemRef>) -> Option<&'static BindingGroup> {
    focused.map(|item| match item.kind {
        ItemKind::Issue => &issue_actions::ISSUE_ACTION_GROUP,
        ItemKind::MergeRequest => &mr_actions::MR_ACTION_GROUP,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybindings::{KeyMatcher, active_bindings};
    use crossterm::event::{KeyCode, KeyModifiers};

    impl KeyMatcher {
        fn to_event(self) -> KeyEvent {
            match self {
                Self::Char(c) => KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
                Self::Ctrl(c) => KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL),
                Self::Alt(c) => KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT),
                Self::Key(code) => KeyEvent::new(code, KeyModifiers::NONE),
            }
        }
    }

    /// Built the same way `active_groups` builds it.
    fn chain(view: View, item: Option<&ItemRef>) -> Vec<&'static BindingGroup> {
        let mut groups = Views::binding_groups(view).to_vec();
        groups.extend(item_group(item));
        groups.extend(GLOBAL_GROUPS);
        groups
    }

    fn an_issue() -> ItemRef {
        ItemRef::issue("g/p", "1")
    }

    fn an_mr() -> ItemRef {
        ItemRef::merge_request("g/p", "1")
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn code(c: KeyCode) -> KeyEvent {
        KeyEvent::new(c, KeyModifiers::NONE)
    }

    fn all_chains() -> Vec<(View, Vec<&'static BindingGroup>)> {
        vec![
            (View::Dashboard, chain(View::Dashboard, Some(&an_issue()))),
            (View::IssueList, chain(View::IssueList, Some(&an_issue()))),
            (
                View::IssueDetail,
                chain(View::IssueDetail, Some(&an_issue())),
            ),
            (View::MrList, chain(View::MrList, Some(&an_mr()))),
            (View::MrDetail, chain(View::MrDetail, Some(&an_mr()))),
            (View::Planning, chain(View::Planning, Some(&an_issue()))),
        ]
    }

    /// Help offers exactly what fires: fails if a group is reordered so that
    /// one shadows a key another advertises.
    #[test]
    fn help_offers_exactly_what_resolve_fires() {
        for (view, groups) in all_chains() {
            for (group, bindings) in active_bindings(&groups) {
                for b in bindings {
                    assert_eq!(
                        keybindings::resolve(&groups, &b.matcher.to_event()),
                        Some(b.action),
                        "{view:?} / {}: {:?} is offered but masked",
                        group.title,
                        b.matcher,
                    );
                }
            }
        }
    }

    /// A detail view is innermost, so its `c` shadows the focused item's "add
    /// comment".  `x` and `r` are left alone, and the view composes neither a
    /// list nor filtering, so those keys resolve to nothing.
    #[test]
    fn a_detail_chain_shadows_comment_but_leaves_close_and_refresh_alone() {
        let list = chain(View::IssueList, Some(&an_issue()));
        assert_eq!(
            keybindings::resolve(&list, &key('c')),
            Some(KeyAction::Comment)
        );

        for view in [View::IssueDetail, View::MrDetail] {
            let groups = chain(view, Some(&an_issue()));
            assert_eq!(
                keybindings::resolve(&groups, &key('c')),
                Some(KeyAction::ReplyThread),
                "{view:?}"
            );
            assert_eq!(
                keybindings::resolve(&groups, &key('C')),
                Some(KeyAction::NewThread),
                "{view:?}"
            );
            assert_eq!(
                keybindings::resolve(&groups, &code(KeyCode::Tab)),
                Some(KeyAction::ToggleThread),
                "{view:?}"
            );
            assert_eq!(
                keybindings::resolve(&groups, &key(' ')),
                Some(KeyAction::ResolveThread),
                "{view:?}"
            );
            assert_eq!(
                keybindings::resolve(&groups, &key('x')),
                Some(KeyAction::ToggleState),
                "{view:?}"
            );
            assert_eq!(
                keybindings::resolve(&groups, &key('r')),
                Some(KeyAction::Refresh),
                "{view:?}"
            );
            assert_eq!(
                keybindings::resolve(&groups, &key('R')),
                Some(KeyAction::FullRefresh)
            );
            for c in ['f', 'F', 'S'] {
                assert_eq!(
                    keybindings::resolve(&groups, &key(c)),
                    None,
                    "{view:?} / {c}"
                );
            }
            let expected =
                matches!(view, View::IssueDetail | View::MrDetail).then_some(KeyAction::OpenLink);
            assert_eq!(
                keybindings::resolve(&groups, &code(KeyCode::Enter)),
                expected,
                "{view:?} / Enter"
            );
        }
    }
}
