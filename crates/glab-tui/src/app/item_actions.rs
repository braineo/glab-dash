use glab_core::domain::Item;
use glab_engine::Store;

use crate::cmd::EventResult;
use crate::keybindings::KeyAction;
use crate::script::ScriptItem;
use crate::ui::components::{chord_popup, conversation::draft_new_thread, label_editor, picker};

use super::{AppCtx, Overlay, UiState, View};

pub fn handle_key(
    action: KeyAction,
    item: &impl Item,
    ctx: &AppCtx,
    store: &Store,
    ui: &mut UiState,
) -> EventResult {
    match action {
        KeyAction::OpenBrowser => {
            if let Some(url) = item.web_url() {
                let _ = open::that_detached(url);
            }
        }
        KeyAction::OpenWith => open_with(ScriptItem::from_item(item), ctx, ui),
        KeyAction::EditLabels => {
            let label_names: Vec<String> = store.labels().iter().map(|l| l.name.clone()).collect();
            let issue_labels: Vec<Vec<String>> =
                store.issues().iter().map(|i| i.labels.clone()).collect();
            ui.overlay = Overlay::LabelEditor {
                state: label_editor::LabelEditorState::new(
                    label_names,
                    item.labels(),
                    &ui.label_usage,
                    &issue_labels,
                    20,
                ),
            };
        }
        KeyAction::EditAssignee => {
            let members = ctx.config().all_members();
            ui.overlay = if matches!(ui.view, View::IssueDetail | View::MrDetail) {
                Overlay::Picker {
                    state: picker::PickerState::new("Assignee", members, false),
                    on_complete: Box::new(|values, app| {
                        if let Some(username) = values.first() {
                            app.dispatch_update_assignee(username);
                        }
                    }),
                }
            } else {
                Overlay::Chord {
                    state: chord_popup::ChordState::new_for_names("Set Assignee", members),
                    on_complete: Box::new(|value, app| {
                        app.dispatch_update_assignee(&value);
                    }),
                }
            };
        }
        KeyAction::Comment => ui.overlay = draft_new_thread(),
        _ => return EventResult::Bubble,
    }
    EventResult::Consumed
}

pub fn open_with(item: ScriptItem, ctx: &AppCtx, ui: &mut UiState) {
    if ctx.scripts.openers.is_empty() {
        ui.error = Some("No openers: add glab.opener(name, fn) to config.lua".to_string());
        return;
    }
    ui.overlay = Overlay::Chord {
        state: chord_popup::ChordState::new_for_names("Open with", ctx.scripts.openers.clone()),
        on_complete: Box::new(move |name, app| app.ctx.scripts.open(name, &item)),
    };
}
