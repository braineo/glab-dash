//! What a focused issue answers to differently from a merge request; the rest
//! is in [`item_actions`](super::item_actions).

use crate::cmd::EventResult;
use crate::keybindings::KeyAction;
use crate::ui::components::chord_popup;
use glab_core::domain::{Issue, Item, ItemRef, Iteration, StatusCategory, WorkItemStatus};
use glab_engine::Store;

use super::item_actions;
use super::{App, AppCtx, Overlay, UiState};

use crate::binding_group;

binding_group! {
    pub ISSUE_ACTION_GROUP: "Issue Actions" {
        ('s') => SetStatus | "s" "Set status",
        ('x') => ToggleState | "x" "Close / Reopen",
        ('l') => EditLabels | "l" "Set labels",
        ('a') => EditAssignee | "a" "Set assignee",
        ('c') => Comment | "c" "Add comment",
        ('i') => MoveIteration | "i" "Move to iteration",
        ('o') => OpenBrowser | "o" "Open in browser",
        ('O') => OpenWith | "O" "Open with…",
    }
}

pub fn handle_action_key(
    issue: &Issue,
    action: KeyAction,
    ctx: &AppCtx,
    store: &Store,
    ui: &mut UiState,
) -> EventResult {
    let item = issue.item_ref();
    match action {
        KeyAction::SetStatus | KeyAction::ToggleState => {
            let close_only = action == KeyAction::ToggleState;
            // Also a project that defines none: asked again each time.
            if store.statuses(&item.project).is_empty() {
                ui.loading = true;
                ctx.run(
                    ctx.engine.load_statuses(&item.project),
                    move |app, loaded| {
                        app.ui.loading = false;
                        match loaded {
                            Ok(()) => app.show_status_chord(&item, close_only),
                            Err(e) => app.show_error(format!("Statuses: {e:#}")),
                        }
                    },
                );
            } else {
                show_status_chord(&item, close_only, store, ui);
            }
        }
        // GitLab resolves merge request threads only.
        KeyAction::ResolveThread => {
            ui.error = Some("GitLab does not support resolving issue threads".to_string());
        }
        KeyAction::MoveIteration => {
            let group = ctx.config().team_tracking_group(ui.active_team);
            show_iteration_chord(item, store.iterations(group), ui);
        }
        _ => return item_actions::handle_key(action, issue, ctx, store, ui),
    }
    EventResult::Consumed
}

impl App {
    fn show_status_chord(&mut self, item: &ItemRef, close_only: bool) {
        let store = self.ctx.engine.read();
        show_status_chord(item, close_only, &store, &mut self.ui);
    }
}

/// A project with no statuses of its own closes and reopens instead.
fn show_status_chord(item: &ItemRef, close_only: bool, store: &Store, ui: &mut UiState) {
    let statuses = store.statuses(&item.project);
    let state = store.find(item).map_or("opened", Item::state);
    let no_settled = !statuses.iter().any(|s| s.category().is_settled());
    if statuses.is_empty() || (close_only && no_settled) {
        show_close_reopen_confirm(item.clone(), state, ui);
    } else {
        build_status_chord(item.clone(), close_only, statuses, ui);
    }
}

fn build_status_chord(
    item: ItemRef,
    close_only: bool,
    statuses: &[WorkItemStatus],
    ui: &mut UiState,
) {
    let is_duplicate = |s: &WorkItemStatus| s.name.to_lowercase().contains("duplicate");

    let mut sorted_indices: Vec<usize> = (0..statuses.len())
        .filter(|&i| !is_duplicate(&statuses[i]))
        .collect();
    sorted_indices.sort_by_key(|&i| match statuses[i].category() {
        StatusCategory::Done => 0,
        StatusCategory::ToDo | StatusCategory::InProgress => 1,
        StatusCategory::Canceled => 2,
        StatusCategory::Triage | StatusCategory::Other => 3,
    });
    let sorted_names: Vec<String> = sorted_indices
        .iter()
        .map(|&i| statuses[i].name.clone())
        .collect();
    let sorted_codes = chord_popup::generate_priority_codes(&sorted_names);

    let mut all_codes = vec![String::new(); statuses.len()];
    for (sorted_pos, &orig_idx) in sorted_indices.iter().enumerate() {
        all_codes[orig_idx].clone_from(&sorted_codes[sorted_pos]);
    }
    let all_names: Vec<String> = statuses.iter().map(|s| s.name.clone()).collect();

    let (title, options): (_, Vec<(String, String)>) = if close_only {
        let mut close_items: Vec<(usize, StatusCategory)> = statuses
            .iter()
            .enumerate()
            .map(|(i, s)| (i, s.category()))
            .filter(|(_, category)| category.is_settled())
            .collect();
        close_items.sort_by_key(|(_, category)| u8::from(category.is_canceled()));

        (
            "Close As",
            close_items
                .iter()
                .map(|&(i, _)| (all_codes[i].clone(), all_names[i].clone()))
                .collect(),
        )
    } else {
        (
            "Set Status",
            all_codes
                .into_iter()
                .zip(all_names)
                .filter(|(code, _)| !code.is_empty())
                .collect(),
        )
    };
    let max_code_len = options.iter().map(|(c, _)| c.len()).max().unwrap_or(1);

    ui.overlay = Overlay::Chord {
        state: chord_popup::ChordState::from_options(title, options, max_code_len)
            .with_kind(chord_popup::ChordKind::Status),
        on_complete: Box::new(move |status, app| {
            app.ctx.report(app.ctx.engine.set_status(&item, &status));
        }),
    };
}

fn show_close_reopen_confirm(item: ItemRef, state: &str, ui: &mut UiState) {
    let closing = state == "opened";
    let verb = if closing { "Close" } else { "Reopen" };
    ui.overlay = Overlay::Confirm {
        title: format!("{verb} Issue"),
        message: format!("{verb} issue #{}?", item.iid),
        on_accept: Some(Box::new(move |app| {
            let engine = &app.ctx.engine;
            app.ctx.report(if closing {
                engine.close(&item)
            } else {
                engine.reopen(&item)
            });
        })),
    };
}

fn show_iteration_chord(item: ItemRef, iterations: &[Iteration], ui: &mut UiState) {
    let current_pos = iterations.iter().position(|i| i.state == "current");

    let mut display_opts: Vec<(String, String)> = Vec::new();
    let mut action_map: Vec<(String, Option<Iteration>)> = Vec::new();

    let prefixes = ["a", "s", "d"];

    if let Some(pos) = current_pos {
        for (i, prefix_char) in prefixes.iter().enumerate() {
            if let Some(it) = iterations.get(pos + i) {
                let start = it.start_date.as_deref().unwrap_or("?");
                let end = it.due_date.as_deref().unwrap_or("?");
                let it_title = it.title.as_deref().unwrap_or("");
                let title = if it_title.is_empty() {
                    format!("{start} \u{2192} {end}")
                } else {
                    format!("{it_title} ({start} \u{2192} {end})")
                };

                let code = prefix_char.to_string();
                display_opts.push((code, title.clone()));
                action_map.push((title, Some(it.clone())));
            }
        }
    }

    display_opts.push(("x".to_string(), "Remove".to_string()));
    action_map.push(("Remove".to_string(), None));

    let max_code_len = display_opts.iter().map(|(c, _)| c.len()).max().unwrap_or(1);
    ui.overlay = Overlay::Chord {
        state: chord_popup::ChordState::from_options(
            "Move to Iteration",
            display_opts,
            max_code_len,
        ),
        on_complete: Box::new(move |value, app| {
            let target = action_map
                .into_iter()
                .find(|(t, _)| t == &value)
                .and_then(|(_, it)| it);
            app.ctx.report(app.ctx.engine.move_iteration(&item, target));
        }),
    };
}
