//! What a focused merge request answers to differently from an issue; the rest
//! is in [`item_actions`](super::item_actions).

use glab_core::domain::{Item, ItemKind, MergeRequest, ProjectLabel, User};

use crate::cmd::{Cmd, EventResult};
use crate::keybindings::KeyAction;
use crate::script::ScriptItem;

use super::item_actions;
use super::{AppCtx, AppData, AsyncMsg, Overlay, UiState};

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
    data: &AppData,
    ui: &mut UiState,
) -> EventResult {
    match action {
        KeyAction::ToggleState => confirm(mr, ui, "Close", Some("closed"), |project, iid| {
            Cmd::SpawnCloseMr { project, iid }
        }),
        KeyAction::ResolveThread => {
            resolve_thread(mr, ctx, ui);
        }
        KeyAction::Approve => confirm(mr, ui, "Approve", None, |project, iid| {
            Cmd::SpawnApproveMr { project, iid }
        }),
        KeyAction::Merge => confirm(mr, ui, "Merge", Some("merged"), |project, iid| {
            Cmd::SpawnMergeMr { project, iid }
        }),
        KeyAction::OpenWith => item_actions::open_with(ScriptItem::from_mr(mr), ctx, ui),
        _ => return item_actions::handle_key(action, mr, ctx, data, ui),
    }
    EventResult::Consumed
}

pub fn update_labels(
    mr: &mut MergeRequest,
    labels: &[String],
    all_labels: &[ProjectLabel],
    ctx: &AppCtx,
    ui: &mut UiState,
) {
    mr.labels = labels.to_vec();
    let project = mr.project_path().to_string();
    let iid = mr.iid.clone();
    // The mutation takes label GIDs; a title with no match is dropped.
    let label_ids: Vec<u64> = labels
        .iter()
        .filter_map(|name| all_labels.iter().find(|l| l.name == *name).map(|l| l.id))
        .collect();
    ctx.spawn(|client| async move {
        AsyncMsg::MrUpdated(client.set_mr_labels(&project, &iid, &label_ids).await)
    });
    ui.dirty.mrs = true;
}

/// `mergeRequestSetAssignees` takes usernames, so no lookup is needed.
pub fn update_assignee(mr: &mut MergeRequest, username: &str, ctx: &AppCtx, ui: &mut UiState) {
    mr.assignees = vec![User {
        id: String::new(),
        username: username.to_string(),
    }];

    let project = mr.project_path().to_string();
    let iid = mr.iid.clone();
    let usernames = vec![username.to_string()];
    ctx.spawn(|client| async move {
        AsyncMsg::MrUpdated(client.set_mr_assignees(&project, &iid, &usernames).await)
    });
    ui.dirty.mrs = true;
}

/// Re-lists the threads afterwards, so the view shows what the server
/// settled on.
pub fn resolve_thread(mr: &MergeRequest, ctx: &AppCtx, ui: &mut UiState) {
    let Some(thread) = ui
        .views
        .mr_detail
        .conversation
        .thread_at_cursor(&ui.views.mr_detail.body)
    else {
        return;
    };
    if !thread.resolvable() {
        ui.error = Some("That thread cannot be resolved".to_string());
        return;
    }
    let discussion = thread.id.clone();
    let resolved = !thread.resolved();

    let project = mr.project_path().to_string();
    let iid = mr.iid.clone();
    ui.loading = true;
    ctx.spawn(|client| async move {
        if let Err(e) = client
            .resolve_discussion(&project, &iid, &discussion, resolved)
            .await
        {
            return AsyncMsg::ActionDone(Err(e));
        }
        AsyncMsg::DiscussionsLoaded(
            client
                .list_discussions(ItemKind::MergeRequest, &project, &iid)
                .await,
        )
    });
}

/// `optimistic` is the state shown until the server answers.
fn confirm(
    mr: &MergeRequest,
    ui: &mut UiState,
    verb: &'static str,
    optimistic: Option<&'static str>,
    cmd: fn(String, String) -> Cmd,
) {
    let project = mr.project_path().to_string();
    let iid = mr.iid.clone();
    ui.overlay = Overlay::Confirm {
        title: format!("{verb} MR"),
        message: format!("{verb} MR !{iid}?"),
        on_accept: Some(Box::new(move |app| {
            if let Some(state) = optimistic
                && let Some(pos) = super::mr_position(&app.data, &project, &iid)
            {
                app.data.mrs[pos].state = state.to_string();
                app.data.mrs[pos].updated_at = chrono::Utc::now();
                app.ui.dirty.mrs = true;
                let id = app.data.mrs[pos].id.clone();
                app.ui.pending_cmds.push(Cmd::PersistMrs(vec![id]));
            }
            app.ui.pending_cmds.push(cmd(project, iid));
        })),
    };
}
