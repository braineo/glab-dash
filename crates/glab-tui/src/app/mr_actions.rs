//! What a focused merge request answers to differently from an issue; the rest
//! is in [`item_actions`](super::item_actions).

use glab_core::domain::{Item, ItemRef, MergeRequest};
use glab_engine::{Engine, Pending, Store};

use crate::cmd::EventResult;
use crate::keybindings::KeyAction;
use crate::script::ScriptItem;

use super::item_actions;
use super::{AppCtx, Overlay, UiState};

use crate::binding_group;

binding_group! {
    pub MR_ACTION_GROUP: "MR Actions" {
        ('A') => Approve | "A" "Approve MR",
        ('M') => Merge | "M" "Merge MR",
        ('x') => ToggleState | "x" "Close MR",
        ('l') => EditLabels | "l" "Set labels",
        ('a') => EditAssignee | "a" "Set assignee",
        ('c') => Comment | "c" "Add comment",
        ('o') => OpenBrowser | "o" "Open in browser",
        ('O') => OpenWith | "O" "Open with…",
    }
}

pub fn handle_action_key(
    mr: &MergeRequest,
    action: KeyAction,
    ctx: &AppCtx,
    store: &Store,
    ui: &mut UiState,
) -> EventResult {
    let item = mr.item_ref();
    match action {
        KeyAction::ToggleState => confirm(item, ui, "Close", Engine::close),
        KeyAction::ResolveThread => resolve_thread(&item, ctx, ui),
        KeyAction::Approve => confirm(item, ui, "Approve", Engine::approve),
        KeyAction::Merge => confirm(item, ui, "Merge", Engine::merge),
        KeyAction::OpenWith => item_actions::open_with(ScriptItem::from_mr(mr), ctx, ui),
        _ => return item_actions::handle_key(action, mr, ctx, store, ui),
    }
    EventResult::Consumed
}

fn resolve_thread(item: &ItemRef, ctx: &AppCtx, ui: &mut UiState) {
    let detail = &ui.views.mr_detail;
    let Some(thread) = detail.conversation.thread_at_cursor(&detail.body) else {
        return;
    };
    if !thread.resolvable() {
        ui.error = Some("That thread cannot be resolved".to_string());
        return;
    }
    let call = ctx
        .engine
        .resolve_discussion(item, thread.id.clone(), !thread.resolved());
    ui.loading = true;
    ctx.report(call);
}

fn confirm(
    item: ItemRef,
    ui: &mut UiState,
    verb: &'static str,
    call: fn(&Engine, &ItemRef) -> Pending,
) {
    ui.overlay = Overlay::Confirm {
        title: format!("{verb} MR"),
        message: format!("{verb} MR !{}?", item.iid),
        on_accept: Some(Box::new(move |app| {
            app.ctx.report(call(&app.ctx.engine, &item));
        })),
    };
}
