use glab_core::domain::{ItemKind, ItemRef, RelatedItem};

use crate::ui::components::input::CommentTarget;
use crate::ui::components::related;

use super::{App, Overlay, View};

impl App {
    pub(super) fn show_error(&mut self, msg: String) {
        self.ui.error = Some(msg.clone());
        self.ui.overlay = Overlay::Error(msg);
    }

    /// How a call the user made ended.
    pub fn show_result(&mut self, result: anyhow::Result<()>) {
        self.ui.loading = false;
        match result {
            Ok(()) => self.ui.error = None,
            Err(e) => self.show_error(format!("{e:#}")),
        }
    }

    pub(super) fn handle_label_editor_result(&mut self, labels: &[String]) {
        for label in labels {
            *self.ui.label_usage.entry(label.clone()).or_insert(0) += 1;
        }
        let engine = &self.ctx.engine;
        engine.set_pref("label_usage", &self.ui.label_usage);
        if let Some(item) = &self.ui.focused {
            self.ctx.report(engine.set_labels(item, labels.to_vec()));
        }
    }

    pub(super) fn dispatch_update_assignee(&mut self, username: &str) {
        if let Some(item) = &self.ui.focused {
            self.ctx
                .report(self.ctx.engine.set_assignee(item, username));
        }
    }

    pub(super) fn dispatch_submit_comment(&mut self, body: String, target: CommentTarget) {
        let Some(item) = &self.ui.focused else {
            return;
        };
        let engine = &self.ctx.engine;
        self.ui.loading = true;
        self.ctx.report(match target {
            CommentTarget::Reply(discussion) => engine.reply_to_discussion(item, discussion, body),
            CommentTarget::NewThread => engine.create_thread(item, body),
            CommentTarget::Edit(note) => engine.update_note(item, note, body),
        });
    }

    pub(super) fn action_open_detail(&mut self) {
        if let Some(item) = self.ui.focused.clone() {
            self.open_detail(&item);
        }
    }

    /// False for an item the store does not hold.
    fn open_detail(&mut self, item: &ItemRef) -> bool {
        let engine = self.ctx.engine.clone();
        let store = engine.read();
        let views = &mut self.ui.views;
        let view = match item.kind {
            ItemKind::Issue => {
                let Some(issue) = store.find_issue(item) else {
                    return false;
                };
                views.issue_detail.open(issue.clone());
                View::IssueDetail
            }
            ItemKind::MergeRequest => {
                let Some(mr) = store.find_mr(item) else {
                    return false;
                };
                views.mr_detail.open(mr.clone());
                View::MrDetail
            }
        };
        // What an earlier visit read shows until the fresh copy is in.
        self.refresh_conversations(&store);
        self.ctx.run(engine.load_discussions(item), |app, loaded| {
            app.ui.views.issue_detail.conversation.loading = false;
            app.ui.views.mr_detail.conversation.loading = false;
            app.show_result(loaded);
        });
        self.ctx.report(engine.load_related(item));

        // Crossing from one kind of detail to the other stacks what it left,
        // so Esc comes back to it; following a link within one kind replaces
        // it.
        if self.ui.view != view {
            self.ui.view_stack.push(self.ui.view);
            self.ui.view = view;
        }
        self.ui.dirty.selection = true;
        true
    }

    /// An item the store does not hold has no local copy to render, so it
    /// opens in the browser instead.
    ///
    /// ponytail: a chain of blockers cannot be walked back item by item; give
    /// the detail view its own stack if that bites.
    pub(super) fn action_open_related(&mut self) {
        let Some(target) = self.related_at_cursor() else {
            return;
        };
        if !self.open_detail(&target.item) {
            let _ = open::that_detached(&target.web_url);
        }
    }

    fn related_at_cursor(&self) -> Option<RelatedItem> {
        let views = &self.ui.views;
        let (item, body) = match self.ui.view {
            View::IssueDetail => (views.issue_detail.item_ref()?, &views.issue_detail.body),
            View::MrDetail => (views.mr_detail.item_ref()?, &views.mr_detail.body),
            _ => return None,
        };
        let store = self.ctx.engine.read();
        related::at_cursor(store.related(&item), body).cloned()
    }
}
