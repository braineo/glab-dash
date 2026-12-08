use std::collections::{HashMap, HashSet};

use crate::cmd::Cmd;
use glab_core::domain::RelatedItem;
use glab_core::domain::{Issue, Item, MergeRequest, StatusValue};

use super::fetch::{CLOSED_SYNC, closed_walks};
use super::issue_actions;
use super::{App, AsyncMsg, ClosedSync, ClosedWalk, FetchState, View};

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
                Ok(issues) => {
                    let reached = issues.last().map(|i| i.updated_at);
                    let issues = match walk {
                        // The namespace walks already have these.
                        ClosedWalk::Member(_) => issues
                            .into_iter()
                            .filter(|i| !self.ctx.config.is_tracking_project(i.project_path()))
                            .collect(),
                        ClosedWalk::Namespace(_) => issues,
                    };
                    let changed = self.merge_issues(issues);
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
                    // Issues before progress: a quit in between fetches the
                    // page again rather than skipping it.
                    self.persist_issues(changed);
                    let _ = self.ctx.db.set_kv(CLOSED_SYNC, &sync);
                    self.ui.closed_sync = sync.walk.is_some().then_some(sync);
                    self.ui.dirty.issues = true;
                }
                Err(e) => {
                    self.ui.closed_sync = None;
                    self.show_error(format!("Closed issues: {e:#}"));
                }
            },
            AsyncMsg::MrsLoaded(result, incremental) => match result {
                Ok(mrs) => {
                    let fetched: HashSet<String> = mrs.iter().map(|m| m.id.clone()).collect();
                    self.merge_mrs(mrs, incremental);
                    // As for issues above.
                    let mut snapshot = self.data.mrs.clone();
                    if incremental {
                        snapshot.retain(|m| fetched.contains(&m.id));
                    }
                    self.ui.pending_cmds.push(Cmd::PersistMrsFull(snapshot));
                    self.sync_detail_snapshots();
                    self.data.mrs.retain(MergeRequest::is_open);
                    self.record_fetch_done();
                    self.ui.error = None;
                    self.ui.dirty.mrs = true;
                }
                Err(e) => {
                    self.cancel_fetch();
                    self.show_error(format!("MRs: {e:#}"));
                }
            },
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
                        if let Some(pos) =
                            self.data.mrs.iter().position(|e| {
                                e.iid == mr.iid && e.project_path() == mr.project_path()
                            })
                        {
                            self.data.mrs[pos] = mr;
                        }
                        self.ui.error = None;
                        self.ui.dirty.mrs = true;
                        self.ui.pending_cmds.push(Cmd::PersistMrs);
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

    /// Compares at second precision: GraphQL truncates sub-second timestamps.
    fn merge_mrs(&mut self, mrs: Vec<MergeRequest>, incremental: bool) {
        if incremental {
            for item in mrs {
                if let Some(pos) = self.data.mrs.iter().position(|m| m.id == item.id) {
                    let old_secs = self.data.mrs[pos].updated_at.timestamp();
                    let new_secs = item.updated_at.timestamp();
                    if old_secs <= new_secs {
                        self.data.mrs[pos] = item;
                    }
                } else {
                    self.data.mrs.push(item);
                }
            }
        } else {
            let mut new_mrs = mrs;
            // A full walk lists open merge requests only, so a cached open one
            // it did not return is no longer open.  Carry it over as closed to
            // correct the stored row.
            let returned: std::collections::HashSet<&String> =
                new_mrs.iter().map(|m| &m.id).collect();
            let closed: Vec<MergeRequest> = self
                .data
                .mrs
                .iter()
                .filter(|m| m.is_open() && !returned.contains(&m.id))
                .map(|m| MergeRequest {
                    state: "closed".to_string(),
                    ..m.clone()
                })
                .collect();
            for new_mr in &mut new_mrs {
                if let Some(pos) = self.data.mrs.iter().position(|m| m.id == new_mr.id) {
                    let old_mr = &self.data.mrs[pos];
                    let old_secs = old_mr.updated_at.timestamp();
                    let new_secs = new_mr.updated_at.timestamp();
                    if old_secs > new_secs {
                        *new_mr = old_mr.clone();
                    }
                }
            }
            new_mrs.extend(closed);
            self.data.mrs = new_mrs;
        }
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
