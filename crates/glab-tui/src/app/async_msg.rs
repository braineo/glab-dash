use std::collections::{HashMap, HashSet};

use crate::cmd::Cmd;
use glab_core::domain::RelatedItem;
use glab_core::domain::{Issue, Item, ItemKind, ItemRef, MergeRequest, StatusValue};

use super::fetch::{CLOSED_SYNC, closed_walks};
use super::issue_actions;
use super::{App, AsyncMsg, ClosedPage, ClosedSync, ClosedWalk, FetchState, View};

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
            AsyncMsg::ClosedPage { walk, page, last } => match page {
                Ok(page) => {
                    // A member walk is instance-wide: the project walks
                    // already have what lies in a tracking project.
                    let config = &self.ctx.config;
                    let member = matches!(walk, ClosedWalk::Member(_) | ClosedWalk::MrMember(..));
                    let untracked = |path: &str| !member || !config.is_tracking_project(path);
                    // Items before progress: a quit in between fetches the
                    // page again rather than skipping it.
                    let reached = match page {
                        ClosedPage::Issues(issues) => {
                            let reached = issues.last().map(|i| i.updated_at);
                            let issues = issues
                                .into_iter()
                                .filter(|i| untracked(i.project_path()))
                                .collect();
                            let changed = self.merge_issues(issues);
                            self.persist_issues(changed);
                            self.ui.dirty.issues = true;
                            reached
                        }
                        ClosedPage::Mrs(mrs) => {
                            let reached = mrs.last().map(|m| m.updated_at);
                            let mrs = mrs
                                .into_iter()
                                .filter(|m| untracked(m.project_path()))
                                .collect();
                            let changed = self.merge_mrs(mrs, true);
                            self.persist_mrs(changed);
                            self.ui.dirty.mrs = true;
                            reached
                        }
                    };
                    let sync = if last {
                        let walks = closed_walks(&self.ctx.config);
                        let next = walks.iter().skip_while(|w| **w != walk).nth(1);
                        ClosedSync {
                            walk: next.cloned(),
                            updated_at: None,
                        }
                    } else {
                        ClosedSync {
                            walk: Some(walk),
                            updated_at: reached,
                        }
                    };
                    let _ = self.ctx.db.set_kv(CLOSED_SYNC, &sync);
                    self.ui.closed_sync = sync.walk.is_some().then_some(sync);
                }
                Err(e) => {
                    self.ui.closed_sync = None;
                    self.show_error(format!("Closed items: {e:#}"));
                }
            },
            AsyncMsg::MrsLoaded(result, incremental) => match result {
                Ok(mrs) => {
                    let changed = self.merge_mrs(mrs, incremental);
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
            AsyncMsg::ItemGone(item) => self.drop_item(&item),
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
        let mut pos: HashMap<String, usize> = self
            .data
            .issues
            .iter()
            .enumerate()
            .map(|(i, issue)| (issue.id.clone(), i))
            .collect();
        let mut changed = Vec::new();
        for item in fetched {
            match pos.get(&item.id) {
                Some(&i) if self.data.issues[i].updated_at > item.updated_at => {}
                Some(&i) => {
                    changed.push(item.id.clone());
                    self.data.issues[i] = item;
                }
                None => {
                    changed.push(item.id.clone());
                    pos.insert(item.id.clone(), self.data.issues.len());
                    self.data.issues.push(item);
                }
            }
        }
        changed
    }

    /// As [`merge_issues`](Self::merge_issues), comparing at second
    /// precision: GraphQL truncates sub-second timestamps.
    fn merge_mrs(&mut self, fetched: Vec<MergeRequest>, incremental: bool) -> Vec<String> {
        let mut changed = Vec::new();
        if !incremental {
            // A full walk lists open merge requests only, so a cached open one
            // it did not return is no longer open.  Closed stands in until the
            // background walk brings the real state, merged or closed.
            let returned: HashSet<&String> = fetched.iter().map(|m| &m.id).collect();
            for mr in &mut self.data.mrs {
                if mr.is_open() && !returned.contains(&mr.id) {
                    mr.state = "closed".to_string();
                    changed.push(mr.id.clone());
                }
            }
        }
        let mut pos: HashMap<String, usize> = self
            .data
            .mrs
            .iter()
            .enumerate()
            .map(|(i, mr)| (mr.id.clone(), i))
            .collect();
        for item in fetched {
            match pos.get(&item.id) {
                Some(&i)
                    if self.data.mrs[i].updated_at.timestamp() > item.updated_at.timestamp() => {}
                Some(&i) => {
                    changed.push(item.id.clone());
                    self.data.mrs[i] = item;
                }
                None => {
                    changed.push(item.id.clone());
                    pos.insert(item.id.clone(), self.data.mrs.len());
                    self.data.mrs.push(item);
                }
            }
        }
        changed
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
        self.show_error(format!(
            "{} is gone from GitLab; removed it",
            item.reference()
        ));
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
