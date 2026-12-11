use glab_core::domain::Item;
use std::time::{SystemTime, UNIX_EPOCH};

use glab_api::{IssueState, MrState, UserMrRole};
use glab_config::Config;
use glab_core::domain::ItemRef;

use crate::cmd::Cmd;

use super::{App, AsyncMsg, ClosedPage, ClosedSync, ClosedWalk, FetchState};

pub(super) const CLOSED_SYNC: &str = "closed_items_sync";

/// How far back the merge request walks reach.
const MR_HISTORY: chrono::Duration = chrono::Duration::days(365);

/// In config order: a stored walk says which ones came before it.
pub(super) fn closed_walks(config: &Config) -> Vec<ClosedWalk> {
    let projects = config.all_tracking_projects();
    let members = config.all_members();
    let issue_walks = projects
        .iter()
        .cloned()
        .map(ClosedWalk::Namespace)
        .chain(members.iter().cloned().map(ClosedWalk::Member));
    let mr_walks = projects.iter().cloned().map(ClosedWalk::MrProject).chain(
        members
            .iter()
            .flat_map(|m| UserMrRole::ALL.map(|role| ClosedWalk::MrMember(m.clone(), role))),
    );
    issue_walks.chain(mr_walks).collect()
}

/// Saved under the old key before the walks took merge requests in, a
/// finished record still has those to do.  `None` when no walk was ever
/// recorded, which a cache filled before the walks existed has.
fn stored_closed_sync(config: &Config, db: &glab_store::Db) -> Option<ClosedSync> {
    if let Ok(Some(sync)) = db.get_kv::<ClosedSync>(CLOSED_SYNC) {
        return Some(sync);
    }
    let mut sync: ClosedSync = db.get_kv("closed_sync").ok().flatten()?;
    if sync.walk.is_none() {
        sync.walk = closed_walks(config)
            .into_iter()
            .find(|w| matches!(w, ClosedWalk::MrProject(_) | ClosedWalk::MrMember(..)));
    }
    Some(sync)
}

impl App {
    pub fn fetch_all(&mut self) {
        if self.fetch_in_flight() {
            return;
        }
        self.ui.loading = true;
        self.ui.fetch_started_at = Some(std::time::Instant::now());
        // Promoted to `last_fetched_at` only once every leg has succeeded;
        // see `record_fetch_done`.
        self.ui.fetch_pending_at = Some(Self::now_secs());
        self.ui.fetch_legs_left = 2; // issues + MRs
        let full = self.ui.last_fetched_at.is_none();
        let idle = self
            .ui
            .closed_fetch
            .as_ref()
            .is_none_or(tokio::task::JoinHandle::is_finished);
        if full || idle {
            let stored = (!full)
                .then(|| stored_closed_sync(&self.ctx.config, &self.ctx.db))
                .flatten();
            let sync = stored.unwrap_or_else(|| {
                let start = ClosedSync {
                    walk: closed_walks(&self.ctx.config).into_iter().next(),
                    updated_at: None,
                };
                let _ = self.ctx.db.set_kv(CLOSED_SYNC, &start);
                start
            });
            self.fetch_closed(&sync);
        }
        self.ui.fetch_tasks = vec![
            self.fetch_issues(),
            self.fetch_mrs(),
            self.fetch_labels(),
            self.fetch_iterations(),
        ];
        let statuses = self.fetch_statuses_for_board();
        self.ui.fetch_tasks.extend(statuses);
    }

    /// One walk at a time, one page at a time, so a quit loses at most the
    /// page in flight; the `ClosedPage` handler records progress as each
    /// page is stored.
    fn fetch_closed(&mut self, sync: &ClosedSync) {
        if let Some(task) = self.ui.closed_fetch.take() {
            task.abort();
        }
        let Some(walk) = &sync.walk else {
            return;
        };
        let walks = closed_walks(&self.ctx.config);
        // A walk the config no longer has: start over.
        let (start, resume) = walks
            .iter()
            .position(|w| w == walk)
            .map_or((0, None), |i| (i, sync.updated_at));
        self.ui.closed_sync = Some(ClosedSync {
            walk: walks.get(start).cloned(),
            updated_at: resume,
        });
        let client = self.ctx.client.clone();
        let tx = self.ctx.async_tx.clone();
        self.ui.closed_fetch = Some(tokio::spawn(async move {
            let closed = Some(IssueState::Closed);
            for (i, walk) in walks.into_iter().enumerate().skip(start) {
                // A second back: items sharing the last stored timestamp may
                // not all have made it onto that page.
                let resume_at = resume
                    .filter(|_| i == start)
                    .map(|at| at - chrono::Duration::seconds(1));
                let since = match walk {
                    ClosedWalk::Namespace(_) | ClosedWalk::Member(_) => resume_at,
                    ClosedWalk::MrProject(_) | ClosedWalk::MrMember(..) => {
                        resume_at.or_else(|| Some(chrono::Utc::now() - MR_HISTORY))
                    }
                };
                let updated_after = since.map(|at| at.to_rfc3339());
                let ua = updated_after.as_deref();
                let mut cursor: Option<String> = None;
                loop {
                    let after = cursor.as_deref();
                    let issues = |(v, next)| (ClosedPage::Issues(v), next);
                    let mrs = |(v, next)| (ClosedPage::Mrs(v), next);
                    // Merge requests in every state: GraphQL takes one state
                    // per query, and the open ones are few.
                    let page = match &walk {
                        ClosedWalk::Namespace(ns) => client
                            .namespace_issues_page(ns, closed, ua, after)
                            .await
                            .map(issues),
                        ClosedWalk::Member(m) => client
                            .assigned_issues_page(m, closed, ua, after)
                            .await
                            .map(issues),
                        ClosedWalk::MrProject(p) => {
                            client.project_mrs_page(p, None, ua, after).await.map(mrs)
                        }
                        ClosedWalk::MrMember(m, role) => client
                            .user_mrs_page(m, *role, None, ua, after)
                            .await
                            .map(mrs),
                    };
                    let (items, next) = match page {
                        Ok(page) => page,
                        Err(e) => {
                            let _ = tx.send(AsyncMsg::ClosedPage {
                                walk,
                                page: Err(e),
                                last: false,
                            });
                            return;
                        }
                    };
                    let last = next.is_none();
                    let msg = AsyncMsg::ClosedPage {
                        walk: walk.clone(),
                        page: Ok(items),
                        last,
                    };
                    if tx.send(msg).is_err() || last {
                        break;
                    }
                    cursor = next;
                }
            }
        }));
    }

    /// `closed 4/12 · Mar 2024`: the walk, then how far it has reached.
    /// Walks go oldest change first, so the date climbs towards today.
    pub(super) fn closed_sync_progress(&self) -> Option<String> {
        let sync = self.ui.closed_sync.as_ref()?;
        let walks = closed_walks(&self.ctx.config);
        let at = walks.iter().position(|w| Some(w) == sync.walk.as_ref())?;
        let reached = sync
            .updated_at
            .map_or_else(String::new, |t| format!(" \u{b7} {}", t.format("%b %Y")));
        Some(format!("closed {}/{}{reached}", at + 1, walks.len()))
    }

    /// Drops finished handles, so no separate counter can drift.
    pub(super) fn fetch_in_flight(&mut self) -> bool {
        self.ui.fetch_tasks.retain(|t| !t.is_finished());
        !self.ui.fetch_tasks.is_empty()
    }

    /// One failed leg already means incomplete data, and dropping the handles
    /// lets the user retry immediately.
    pub(super) fn cancel_fetch(&mut self) {
        for task in self.ui.fetch_tasks.drain(..) {
            task.abort();
        }
        self.ui.fetch_pending_at = None;
        self.ui.loading = false;
    }

    fn fetch_statuses_for_board(&self) -> Vec<tokio::task::JoinHandle<()>> {
        let mut tasks = Vec::new();
        for project in self.ctx.config.all_tracking_projects() {
            if self.data.work_item_statuses.contains_key(&project) {
                continue;
            }
            tasks.push(self.ctx.spawn(|client| async move {
                let result = client.fetch_work_item_statuses(&project).await;
                AsyncMsg::StatusesLoaded(result, project, None, false)
            }));
        }
        tasks
    }

    /// Backdated 60s, as a safety margin against clock skew.
    pub(super) fn updated_after_param(ts: u64) -> String {
        let buffered = ts.saturating_sub(60);
        chrono::DateTime::from_timestamp(i64::try_from(buffered).unwrap_or(i64::MAX), 0)
            .unwrap_or_default()
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string()
    }

    pub(super) fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    /// Advances the incremental cursor to the fetch *start* time, and only
    /// once every leg has succeeded: a failed leg goes to `cancel_fetch`.
    pub(super) fn record_fetch_done(&mut self) {
        if let Some(started) = self.ui.fetch_started_at {
            self.ui.last_fetch_ms =
                Some(u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX));
        }
        if let Some(ts) = commit_cursor(&mut self.ui.fetch_pending_at, &mut self.ui.fetch_legs_left)
        {
            self.ui.last_fetched_at = Some(ts);
            self.ui.pending_cmds.push(Cmd::PersistLastFetchedAt(ts));
        }
        // Only the last leg clears the spinner.
        self.ui.loading = self.ui.fetch_legs_left > 0;
    }

    fn fetch_issues(&self) -> tokio::task::JoinHandle<()> {
        let updated_after = self.ui.last_fetched_at.map(Self::updated_after_param);
        let incremental = updated_after.is_some();
        // A full refresh lists open issues only, so the views fill quickly;
        // `fetch_closed` brings the rest in behind it.
        let state = if incremental {
            None
        } else {
            Some(IssueState::Opened)
        };
        let members = self.ctx.config.all_members();
        let tracking_projects = self.ctx.config.all_tracking_projects();

        // Issues already tracked outside the namespaces, so a state change
        // still lands after the issue leaves a member's plate.
        let tracked_ids: std::collections::HashSet<String> =
            self.data.issues.iter().map(|i| i.id.clone()).collect();
        let external_projects: Vec<String> = self
            .data
            .issues
            .iter()
            .filter(|i| i.is_open() && !self.ctx.config.is_tracking_project(i.project_path()))
            .map(|i| i.project_path().to_string())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();

        tracing::info!(
            incremental,
            members = members.len(),
            tracking_projects = tracking_projects.len(),
            external_projects = external_projects.len(),
            tracked = tracked_ids.len(),
            updated_after = ?updated_after,
            "fetch_issues spawn"
        );
        self.ctx.spawn(|client| async move {
            let ua = updated_after.as_deref();
            let t0 = std::time::Instant::now();
            let (tracking, assigned, external) = tokio::join!(
                client.list_namespace_issues(&tracking_projects, state, ua),
                client.list_assigned_issues(&members, state, ua),
                client.list_namespace_issues(&external_projects, state, ua),
            );
            let join_ms = t0.elapsed().as_millis(); // all three legs, not each
            for (op, res) in [
                ("namespace(tracking)", tracking.as_ref()),
                ("assigned", assigned.as_ref()),
                ("namespace(external)", external.as_ref()),
            ] {
                match res {
                    Ok(v) => tracing::info!(op, count = v.len(), join_ms, "issues leg ✓"),
                    Err(e) => tracing::warn!(op, error = ?e, join_ms, "issues leg ✗"),
                }
            }
            let result = match (tracking, assigned, external) {
                (Ok(mut t), Ok(a), Ok(ext)) => {
                    let mut seen: std::collections::HashSet<String> =
                        t.iter().map(|i| i.id.clone()).collect();
                    // The assigned query is instance-wide; the namespace walk
                    // above already returned what is inside one.
                    t.extend(a.into_iter().filter(|i| {
                        !tracking_projects.iter().any(|p| p == i.project_path())
                            && seen.insert(i.id.clone())
                    }));
                    // Only external issues already tracked.
                    t.extend(
                        ext.into_iter()
                            .filter(|i| tracked_ids.contains(&i.id) && seen.insert(i.id.clone())),
                    );
                    Ok(t)
                }
                (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => Err(e),
            };
            AsyncMsg::IssuesLoaded(result)
        })
    }

    fn fetch_mrs(&self) -> tokio::task::JoinHandle<()> {
        let members = self.ctx.config.all_members();
        let tracking_projects = self.ctx.config.all_tracking_projects();
        let updated_after = self.ui.last_fetched_at.map(Self::updated_after_param);
        let incremental = updated_after.is_some();
        // A full refresh asks for open merge requests only; `merge_mrs` closes
        // out the cached open ones the walk did not return.
        let state = if incremental {
            None
        } else {
            Some(MrState::Opened)
        };
        tracing::info!(
            incremental,
            members = members.len(),
            updated_after = ?updated_after,
            "fetch_mrs spawn"
        );
        self.ctx.spawn(|client| async move {
            let ua = updated_after.as_deref();
            let t0 = std::time::Instant::now();
            let (tracking, external) = tokio::join!(
                client.list_project_mrs(&tracking_projects, state, ua),
                client.list_user_mrs(&members, state, ua),
            );
            let join_ms = t0.elapsed().as_millis(); // both legs, not each
            for (op, res) in [("project", &tracking), ("user", &external)] {
                match res {
                    Ok(v) => tracing::info!(op, count = v.len(), join_ms, "mrs leg ✓"),
                    Err(e) => tracing::warn!(op, error = ?e, join_ms, "mrs leg ✗"),
                }
            }
            // Instance-wide; the per-project walk already returned the ones
            // inside a tracking project.
            let result = tracking.and_then(|mut mrs| {
                let external = external?;
                mrs.extend(
                    external
                        .into_iter()
                        .filter(|m| !tracking_projects.iter().any(|p| p == m.project_path())),
                );
                Ok(mrs)
            });
            AsyncMsg::MrsLoaded(result, incremental)
        })
    }

    fn fetch_labels(&self) -> tokio::task::JoinHandle<()> {
        let projects = self.ctx.config.all_tracking_projects();
        self.ctx.spawn(|client| async move {
            let fetched =
                futures::future::join_all(projects.iter().map(|p| client.list_project_labels(p)))
                    .await;
            let mut seen_ids = std::collections::HashSet::new();
            let all_labels = fetched
                .into_iter()
                .flatten()
                .flatten()
                .filter(|label| seen_ids.insert(label.id))
                .collect();
            AsyncMsg::LabelsLoaded(all_labels)
        })
    }

    pub(super) fn fetch_notes(&self, item: ItemRef) {
        self.ctx.spawn(|client| async move {
            let result = client
                .list_discussions(item.kind, &item.project, &item.iid)
                .await;
            match result {
                Err(e) if e.is::<glab_api::NotFound>() => AsyncMsg::ItemGone(item),
                result => AsyncMsg::DiscussionsLoaded(result),
            }
        });
    }

    pub(super) fn fetch_iterations(&self) -> tokio::task::JoinHandle<()> {
        let group = self
            .ctx
            .config
            .team_tracking_group(self.ui.active_team)
            .to_string();
        self.ctx.spawn(|client| async move {
            AsyncMsg::IterationsLoaded(client.list_group_iterations(&group).await)
        })
    }

    pub(super) fn fetch_unplanned_work_data(&mut self) {
        if self.data.unplanned_work_state == FetchState::InFlight {
            return;
        }
        let Some(current_iter) = self.ui.views.planning.current_iteration.as_ref() else {
            return;
        };
        let current_id = current_iter.id.clone();

        let items: Vec<(String, String, String)> = self
            .data
            .issues
            .iter()
            .filter(|i| {
                i.in_iteration(&current_id) && !self.data.unplanned_work_cache.contains_key(&i.id)
            })
            .map(|i| {
                let namespace = self
                    .ctx
                    .config
                    .team_tracking_projects(self.ui.active_team)
                    .first()
                    .cloned()
                    .unwrap_or_else(|| i.project_path().to_string());
                (namespace, i.iid.clone(), i.id.clone())
            })
            .collect();

        if items.is_empty() {
            self.data.unplanned_work_state = FetchState::Done;
            self.compute_iteration_health();
            return;
        }

        self.data.unplanned_work_state = FetchState::InFlight;

        self.ctx.spawn(|client| async move {
            AsyncMsg::UnplannedWorkLoaded(client.fetch_iteration_added_dates_batch(items).await)
        });
    }
}

/// Returns the cursor to commit only once the whole cycle is in.
fn commit_cursor(pending: &mut Option<u64>, legs_left: &mut u8) -> Option<u64> {
    *legs_left = legs_left.saturating_sub(1);
    if *legs_left == 0 {
        pending.take()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::commit_cursor;

    /// `legs` successful legs of a 2-leg cycle.
    fn cycle(legs: u8) -> Option<u64> {
        let mut pending = Some(100);
        let mut left = 2;
        (0..legs)
            .filter_map(|_| commit_cursor(&mut pending, &mut left))
            .last()
    }

    #[test]
    fn cursor_commits_only_once_every_leg_is_in() {
        assert_eq!(cycle(2), Some(100));
        assert_eq!(cycle(1), None, "still one leg outstanding");
    }
}
