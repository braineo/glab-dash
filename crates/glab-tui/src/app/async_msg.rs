use std::collections::HashMap;

use crate::cmd::Cmd;
use glab_core::domain::RelatedItem;
use glab_core::domain::{Issue, Item, ItemKind, ItemRef, MergeRequest, StatusValue};

use super::fetch::CLOSED_SYNC;
use super::issue_actions;
use super::{App, AsyncMsg, ClosedPage, FetchState, OpenRecheck, View};

impl App {
    pub(super) fn handle_async_msg(&mut self, msg: AsyncMsg) {
        match msg {
            AsyncMsg::IssuesLoaded(result) => match result {
                Ok(issues) => {
                    let changed = self.merge_issues(issues);
                    self.ui.pending_cmds.push(Cmd::PersistIssues(changed));
                    self.sync_detail_snapshots();
                    self.ui.error = None;
                    self.record_fetch_done();
                    self.ui.dirty.issues = true;
                    self.ui.pending_cmds.push(Cmd::FetchHealthData);
                }
                Err(e) => {
                    self.cancel_fetch();
                    self.show_error(format!("Issues: {e:#}"));
                }
            },
            AsyncMsg::ClosedPage {
                walk,
                page,
                reached,
                last,
            } => match page {
                Ok(page) => {
                    // Items before progress: a quit in between fetches the
                    // page again rather than skipping it.
                    match page {
                        ClosedPage::Issues(issues) if !issues.is_empty() => {
                            let changed = self.merge_issues(issues);
                            self.persist_issues(changed);
                            self.ui.dirty.issues = true;
                        }
                        ClosedPage::Mrs(mrs) if !mrs.is_empty() => {
                            let changed = self.merge_mrs(mrs);
                            self.persist_mrs(changed);
                            self.ui.dirty.mrs = true;
                        }
                        ClosedPage::Issues(_) | ClosedPage::Mrs(_) => {}
                    }
                    if let Some(sync) = self.ui.closed_syncs.iter_mut().find(|s| s.walk == walk) {
                        sync.done = last;
                        sync.updated_at = reached.or(sync.updated_at);
                    }
                    let _ = self.ctx.db.set_kv(CLOSED_SYNC, &self.ui.closed_syncs);
                    if last {
                        tracing::info!(?walk, "closed walk done");
                    }
                }
                Err(e) => {
                    tracing::warn!(?walk, error = format!("{e:#}"), "closed walk ✗");
                    self.show_error(format!("Closed items: {e:#}"));
                }
            },
            AsyncMsg::OpenRechecked(result) => match result {
                Ok(OpenRecheck { issues, mrs, gone }) => {
                    let changed = self.merge_issues(issues);
                    self.ui.pending_cmds.push(Cmd::PersistIssues(changed));
                    let changed = self.merge_mrs(mrs);
                    self.ui.pending_cmds.push(Cmd::PersistMrs(changed));
                    for item in &gone {
                        self.drop_item(item);
                    }
                    if !gone.is_empty() {
                        self.ui.error = Some(format!(
                            "removed {} no longer on GitLab, the log names them",
                            gone.len()
                        ));
                    }
                    self.sync_detail_snapshots();
                    self.ui.dirty.issues = true;
                    self.ui.dirty.mrs = true;
                }
                Err(e) => self.show_error(format!("Recheck: {e:#}")),
            },
            AsyncMsg::MrsLoaded(result) => match result {
                Ok(mrs) => {
                    let changed = self.merge_mrs(mrs);
                    self.ui.pending_cmds.push(Cmd::PersistMrs(changed));
                    self.sync_detail_snapshots();
                    self.record_fetch_done();
                    self.ui.error = None;
                    self.ui.dirty.mrs = true;
                }
                Err(e) => {
                    self.cancel_fetch();
                    self.show_error(format!("MRs: {e:#}"));
                }
            },
            AsyncMsg::ItemGone(item) => {
                self.drop_item(&item);
                self.show_error(format!(
                    "{} is gone from GitLab; removed it",
                    item.reference()
                ));
            }
            AsyncMsg::DiscussionsLoaded(result) => {
                self.ui.loading = false;
                match result {
                    Ok(discussions) => {
                        let discussions = self.ctx.comment_filter.visible_threads(discussions);
                        if self.ui.view == View::IssueDetail {
                            self.ui
                                .views
                                .issue_detail
                                .conversation
                                .set_discussions(discussions);
                        } else if self.ui.view == View::MrDetail {
                            self.ui
                                .views
                                .mr_detail
                                .conversation
                                .set_discussions(discussions);
                        }
                    }
                    Err(e) => {
                        self.show_error(format!("Notes: {e:#}"));
                    }
                }
            }
            AsyncMsg::RelatedLoaded(result, gid) => match result {
                Ok(mut related) => {
                    related.sort_by_key(RelatedItem::rank);
                    self.data.related_by_gid.insert(gid, related);
                }
                Err(e) => self.show_error(format!("Related: {e:#}")),
            },
            AsyncMsg::Notice(msg) => self.ui.notice = Some(msg),
            AsyncMsg::ActionDone(result) => {
                self.ui.loading = false;
                match result {
                    Ok(()) => {
                        self.ui.error = None;
                        self.ui.pending_cmds.push(Cmd::FetchAll);
                    }
                    Err(e) => {
                        self.show_error(format!("{e:#}"));
                    }
                }
            }
            AsyncMsg::IssueUpdated(result) => {
                self.ui.loading = false;
                match result {
                    Ok(issue) => {
                        self.ui
                            .pending_cmds
                            .push(Cmd::PersistIssues(vec![issue.id.clone()]));
                        // The server's copy wins over the optimistic one,
                        // whatever the clocks say.
                        match self.data.issues.iter().position(|e| e.id == issue.id) {
                            Some(pos) => self.data.issues[pos] = issue,
                            None => self.data.issues.push(issue),
                        }
                        self.sync_detail_snapshots();
                        self.ui.error = None;
                        self.ui.dirty.issues = true;
                    }
                    Err(e) => self.show_error(format!("{e:#}")),
                }
            }
            AsyncMsg::MrUpdated(result) => {
                self.ui.loading = false;
                match result {
                    Ok(mr) => {
                        self.ui
                            .pending_cmds
                            .push(Cmd::PersistMrs(vec![mr.id.clone()]));
                        if let Some(pos) =
                            self.data.mrs.iter().position(|e| {
                                e.iid == mr.iid && e.project_path() == mr.project_path()
                            })
                        {
                            self.data.mrs[pos] = mr;
                        }
                        self.ui.error = None;
                        self.ui.dirty.mrs = true;
                    }
                    Err(e) => self.show_error(format!("{e:#}")),
                }
            }
            AsyncMsg::IssueStatusUpdated(result) => {
                self.ui.loading = false;
                match result {
                    Ok((project_path, iid, status_name)) => {
                        let category = self
                            .data
                            .work_item_statuses
                            .get(&project_path)
                            .and_then(|statuses| statuses.iter().find(|s| s.name == status_name))
                            .and_then(|s| s.category.clone());
                        if let Some(pos) = self
                            .data
                            .issues
                            .iter()
                            .position(|e| e.iid == iid && e.project_path() == project_path)
                        {
                            self.data.issues[pos].status = Some(StatusValue {
                                name: status_name,
                                category,
                            });
                            let id = self.data.issues[pos].id.clone();
                            self.ui.pending_cmds.push(Cmd::PersistIssues(vec![id]));
                        }
                        self.ui.error = None;
                        self.ui.dirty.issues = true;
                    }
                    Err(e) => self.show_error(format!("{e:#}")),
                }
            }
            AsyncMsg::LabelsLoaded(labels) => {
                self.data.labels = labels;
                self.ui.dirty.labels = true;
                self.ui.pending_cmds.push(Cmd::PersistLabels);
            }
            AsyncMsg::StatusesLoaded(result, project, chord, close_only) => {
                self.ui.loading = false;
                match result {
                    Ok(statuses) => {
                        if statuses.is_empty() {
                            if let Some((issue_id, iid)) = &chord {
                                let item_state = self
                                    .ui
                                    .views
                                    .issue_list
                                    .selected_issue(&self.data.issues)
                                    .or_else(|| self.current_detail_issue())
                                    .map_or("opened".to_string(), |i| i.state.clone());
                                issue_actions::show_close_reopen_confirm(
                                    issue_id,
                                    iid,
                                    &item_state,
                                    &mut self.ui,
                                );
                            }
                        } else {
                            self.data
                                .work_item_statuses
                                .insert(project.clone(), statuses);
                            self.ui.dirty.statuses = true;
                            self.ui.pending_cmds.push(Cmd::PersistStatuses {
                                project: project.clone(),
                            });
                            if let Some((issue_id, iid)) = &chord
                                && let Some(statuses) = self.data.work_item_statuses.get(&project)
                            {
                                issue_actions::build_status_chord(
                                    &project,
                                    issue_id,
                                    iid,
                                    close_only,
                                    statuses,
                                    &self.data,
                                    &mut self.ui,
                                );
                            }
                        }
                    }
                    Err(e) => {
                        if chord.is_some() {
                            self.show_error(format!("Statuses: {e:#}"));
                        }
                    }
                }
            }
            AsyncMsg::IterationsLoaded(result) => match result {
                Ok(iters) => {
                    self.data.iterations = iters;
                    self.classify_iterations();
                    self.ui.dirty.iterations = true;
                    self.ui.pending_cmds.push(Cmd::PersistIterations);
                    self.ui.pending_cmds.push(Cmd::FetchHealthData);
                }
                Err(e) => {
                    self.cancel_fetch();
                    self.show_error(format!("Iterations: {e:#}"));
                }
            },
            AsyncMsg::IterationUpdated(result, issue_id, old_iteration) => {
                self.ui.loading = false;
                match result {
                    Ok(()) => {
                        self.ui.error = None;
                        self.ui
                            .pending_cmds
                            .push(Cmd::PersistIssues(vec![issue_id]));
                    }
                    Err(e) => {
                        if let Some(pos) = self.data.issues.iter().position(|i| i.id == issue_id) {
                            self.data.issues[pos].iteration = old_iteration;
                            self.ui.dirty.issues = true;
                        }
                        self.show_error(format!("Move iteration: {e:#}"));
                    }
                }
            }
            AsyncMsg::UnplannedWorkLoaded(result) => {
                if let Ok(dates) = result {
                    self.data.unplanned_work_cache.extend(dates);
                }
                self.data.unplanned_work_state = FetchState::Done;
                self.compute_iteration_health();
                self.ui.pending_cmds.push(Cmd::PersistUnplannedWork);
            }
        }
    }

    /// Keeps whichever copy is newer, so a slow page cannot undo a later
    /// change.  Returns the ids it wrote.
    fn merge_issues(&mut self, fetched: Vec<Issue>) -> Vec<String> {
        merge_newer(&mut self.data.issues, fetched, |i| &i.id, |i| i.updated_at)
    }

    /// As [`merge_issues`](Self::merge_issues).
    fn merge_mrs(&mut self, fetched: Vec<MergeRequest>) -> Vec<String> {
        merge_newer(&mut self.data.mrs, fetched, |m| &m.id, |m| m.updated_at)
    }

    /// Leaves its detail view if that is where the user is.
    fn drop_item(&mut self, item: &ItemRef) {
        let (detail, shown) = match item.kind {
            ItemKind::Issue => {
                self.data.issues.retain(|i| i.item_ref() != *item);
                self.ui.dirty.issues = true;
                let shown = self.ui.views.issue_detail.item.as_ref();
                (View::IssueDetail, shown.map(Item::item_ref))
            }
            ItemKind::MergeRequest => {
                self.data.mrs.retain(|m| m.item_ref() != *item);
                self.ui.dirty.mrs = true;
                let shown = self.ui.views.mr_detail.item.as_ref();
                (View::MrDetail, shown.map(Item::item_ref))
            }
        };
        let _ = self.ctx.db.delete_item(item);
        if self.ui.view == detail && shown.as_ref() == Some(item) {
            if let Some(prev) = self.ui.view_stack.pop() {
                self.ui.view = prev;
            }
            self.ui.dirty.selection = true;
        }
        tracing::info!(item = item.reference(), "gone from GitLab, removed");
    }

    fn sync_detail_snapshots(&mut self) {
        sync_snapshot(&mut self.ui.views.issue_detail.item, &self.data.issues);
        sync_snapshot(&mut self.ui.views.mr_detail.item, &self.data.mrs);
    }
}

fn sync_snapshot<T: Item + Clone>(snapshot: &mut Option<T>, items: &[T]) {
    let Some(gid) = snapshot.as_ref().map(|s| s.gid().to_string()) else {
        return;
    };
    if let Some(fresh) = items.iter().find(|i| i.gid() == gid) {
        *snapshot = Some(fresh.clone());
    }
}

/// Compares at second precision: GraphQL truncates a merge request's
/// sub-second timestamps.
fn merge_newer<T: Item>(
    stored: &mut Vec<T>,
    fetched: Vec<T>,
    id: impl Fn(&T) -> &String,
    updated_at: impl Fn(&T) -> chrono::DateTime<chrono::Utc>,
) -> Vec<String> {
    let mut pos: HashMap<String, usize> = stored
        .iter()
        .enumerate()
        .map(|(i, item)| (id(item).clone(), i))
        .collect();
    let mut changed = Vec::new();
    for item in fetched {
        match pos.get(id(&item)) {
            Some(&i) if updated_at(&stored[i]).timestamp() > updated_at(&item).timestamp() => {}
            Some(&i) => {
                if stored[i].state() != item.state() {
                    tracing::info!(
                        item = item.reference(),
                        from = stored[i].state(),
                        to = item.state(),
                        "state changed"
                    );
                }
                changed.push(id(&item).clone());
                stored[i] = item;
            }
            None => {
                changed.push(id(&item).clone());
                pos.insert(id(&item).clone(), stored.len());
                stored.push(item);
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mr(id: &str, state: &str, updated_at: &str) -> MergeRequest {
        MergeRequest {
            id: id.to_string(),
            state: state.to_string(),
            updated_at: updated_at.parse().unwrap(),
            ..Default::default()
        }
    }

    #[test]
    fn a_fetched_copy_replaces_the_stored_one_unless_it_is_older() {
        let merge = |stored: MergeRequest, fetched: MergeRequest| {
            let mut stored = vec![stored];
            let changed = merge_newer(&mut stored, vec![fetched], |m| &m.id, |m| m.updated_at);
            (stored.remove(0).state, changed.len())
        };
        let noon = "2026-01-01T12:00:00Z";

        let older = mr("a", "opened", "2026-01-01T11:00:00Z");
        assert_eq!(merge(mr("a", "merged", noon), older), ("merged".into(), 0));

        // A pipeline finishing leaves `updatedAt` alone, so an equal
        // timestamp still carries news.
        let same_second = mr("a", "merged", "2026-01-01T12:00:00.900Z");
        assert_eq!(
            merge(mr("a", "opened", noon), same_second),
            ("merged".into(), 1)
        );
    }

    #[test]
    fn an_unknown_item_is_appended() {
        let mut stored = vec![mr("a", "opened", "2026-01-01T12:00:00Z")];
        let fetched = vec![mr("b", "closed", "2026-01-01T12:00:00Z")];
        let changed = merge_newer(&mut stored, fetched, |m| &m.id, |m| m.updated_at);
        assert_eq!(changed, ["b"]);
        assert_eq!(stored.len(), 2);
    }
}
