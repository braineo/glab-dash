use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use chrono::{DateTime, Utc};
use futures::StreamExt;
use futures::future::try_join_all;
use tokio::sync::mpsc::UnboundedSender;

use glab_api::client::UpdatedAtPage;
use glab_api::{GitLabClient, IssueState, MrState, UserMrRole};
use glab_config::Config;
use glab_core::domain::{Issue, Item, ItemRef, MergeRequest};

use crate::cmd::Cmd;

use super::{App, AsyncMsg, ClosedPage, ClosedSync, ClosedWalk, FetchState, OpenRecheck};

pub(super) const CLOSED_SYNC: &str = "closed_walk_syncs";

/// How far back the merge request walks reach.
const MR_HISTORY: chrono::Duration = chrono::Duration::days(365);

/// A walk is one request at a time, so this is also the closed fetch's
/// request concurrency, on top of a refresh's own.
const CLOSED_WALKS_AT_ONCE: usize = 4;

/// What the store holds of each item, for telling which listed ones to read.
type Known = Arc<Mutex<HashMap<ItemRef, DateTime<Utc>>>>;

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

/// GraphQL truncates a merge request's `updatedAt` to the second, so two
/// copies of one change can differ below it.
fn is_stale(stored: Option<&DateTime<Utc>>, listed: DateTime<Utc>) -> bool {
    stored.is_none_or(|stored| stored.timestamp() < listed.timestamp())
}

/// One page of `walk`, read in full only where the store is behind.  Returns
/// the `updatedAt` the page ended on and the cursor of the next.
async fn fetch_closed_page(
    client: &GitLabClient,
    config: &Config,
    known: &Known,
    walk: &ClosedWalk,
    updated_after: Option<&str>,
    after: Option<&str>,
) -> Result<(ClosedPage, Option<DateTime<Utc>>, Option<String>)> {
    let closed = Some(IssueState::Closed);
    let ua = updated_after;
    let (nodes, next) = match walk {
        ClosedWalk::Namespace(ns) => {
            client
                .namespace_issues_updated_at_page(ns, closed, ua, after)
                .await?
        }
        ClosedWalk::Member(m) => {
            client
                .assigned_issues_updated_at_page(m, closed, ua, after)
                .await?
        }
        // Merge requests in every state: GraphQL takes one state per query,
        // and the open ones are few.
        ClosedWalk::MrProject(p) => {
            client
                .project_mrs_updated_at_page(p, None, ua, after)
                .await?
        }
        ClosedWalk::MrMember(m, role) => {
            client
                .user_mrs_updated_at_page(m, *role, None, ua, after)
                .await?
        }
    };
    let reached = nodes.last().map(|(_, at)| *at);
    // A member walk is instance-wide: the project walks already have what
    // lies in a tracking project.
    let member = matches!(walk, ClosedWalk::Member(_) | ClosedWalk::MrMember(..));
    let stale: Vec<ItemRef> = {
        let known = known.lock().expect("no holder panics");
        nodes
            .into_iter()
            .filter(|(item, _)| !member || !config.is_tracking_project(&item.project))
            .filter(|(item, at)| is_stale(known.get(item), *at))
            .map(|(item, _)| item)
            .collect()
    };
    let page = match walk {
        ClosedWalk::Namespace(_) | ClosedWalk::Member(_) => {
            let issues = client.find_issues(&stale).await?;
            remember(known, &issues, |i| i.updated_at);
            ClosedPage::Issues(issues)
        }
        ClosedWalk::MrProject(_) | ClosedWalk::MrMember(..) => {
            let mrs = client.find_mrs(&stale).await?;
            remember(known, &mrs, |m| m.updated_at);
            ClosedPage::Mrs(mrs)
        }
    };
    Ok((page, reached, next))
}

fn remember<T: Item>(known: &Known, items: &[T], updated_at: impl Fn(&T) -> DateTime<Utc>) {
    let mut known = known.lock().expect("no holder panics");
    known.extend(items.iter().map(|i| (i.item_ref(), updated_at(i))));
}

/// One page at a time, so a quit loses at most the page in flight; the
/// `ClosedPage` handler records progress as each page is stored.
async fn fetch_closed_walk(
    client: GitLabClient,
    tx: UnboundedSender<AsyncMsg>,
    config: Arc<Config>,
    known: Known,
    sync: ClosedSync,
) {
    let walk = sync.walk;
    // A second back: items sharing the last stored timestamp may not all
    // have made it onto that page.
    let resume_at = sync.updated_at.map(|at| at - chrono::Duration::seconds(1));
    let since = match walk {
        ClosedWalk::Namespace(_) | ClosedWalk::Member(_) => resume_at,
        ClosedWalk::MrProject(_) | ClosedWalk::MrMember(..) => {
            resume_at.or_else(|| Some(Utc::now() - MR_HISTORY))
        }
    };
    let updated_after = since.map(|at| at.to_rfc3339());
    let mut cursor: Option<String> = None;
    loop {
        let page = fetch_closed_page(
            &client,
            &config,
            &known,
            &walk,
            updated_after.as_deref(),
            cursor.as_deref(),
        )
        .await;
        let (page, reached, next) = match page {
            Ok(page) => page,
            Err(e) => {
                let _ = tx.send(AsyncMsg::ClosedPage {
                    walk,
                    page: Err(e),
                    reached: None,
                    last: false,
                });
                return;
            }
        };
        let last = next.is_none();
        let msg = AsyncMsg::ClosedPage {
            walk: walk.clone(),
            page: Ok(page),
            reached,
            last,
        };
        if tx.send(msg).is_err() || last {
            return;
        }
        cursor = next;
    }
}

/// Every page of one walk.
async fn list_updated_at<F, Fut>(page: F) -> Result<Vec<(ItemRef, DateTime<Utc>)>>
where
    F: Fn(Option<String>) -> Fut,
    Fut: Future<Output = Result<UpdatedAtPage>>,
{
    let mut all = Vec::new();
    let mut cursor = None;
    loop {
        let (nodes, next) = page(cursor).await?;
        all.extend(nodes);
        cursor = next;
        if cursor.is_none() {
            return Ok(all);
        }
    }
}

/// Reads in full the open issues the store is behind on, and the ones it
/// holds as open that no walk lists any more.  Returns those read and those
/// GitLab no longer has.
async fn recheck_issues(
    client: &GitLabClient,
    config: &Config,
    stored_open: HashMap<ItemRef, DateTime<Utc>>,
) -> Result<(Vec<Issue>, Vec<ItemRef>)> {
    let opened = Some(IssueState::Opened);
    let namespaces = config.all_tracking_projects();
    let members = config.all_members();
    let (in_namespaces, assigned) = tokio::try_join!(
        try_join_all(namespaces.iter().map(|ns| {
            list_updated_at(move |after| async move {
                client
                    .namespace_issues_updated_at_page(ns, opened, None, after.as_deref())
                    .await
            })
        })),
        try_join_all(members.iter().map(|member| {
            list_updated_at(move |after| async move {
                client
                    .assigned_issues_updated_at_page(member, opened, None, after.as_deref())
                    .await
            })
        })),
    )?;
    let listed: HashMap<ItemRef, DateTime<Utc>> = in_namespaces
        .into_iter()
        .chain(assigned)
        .flatten()
        .collect();
    let unlisted: Vec<ItemRef> = stored_open
        .keys()
        .filter(|item| !listed.contains_key(item))
        .cloned()
        .collect();
    let stale: Vec<ItemRef> = listed
        .into_iter()
        .filter(|(item, at)| is_stale(stored_open.get(item), *at))
        .map(|(item, _)| item)
        .chain(unlisted.iter().cloned())
        .collect();
    let issues = client.find_issues(&stale).await?;
    let gone = missing_from(unlisted, &issues);
    Ok((issues, gone))
}

/// Reads every open merge request in full, each once: pipeline and merge
/// status change without moving `updatedAt`, so the lists cannot tell a stale
/// copy, and the three roles of a member mostly list the same ones.  Then
/// the ones the store holds as open that no walk lists any more.
async fn recheck_mrs(
    client: &GitLabClient,
    config: &Config,
    stored_open: Vec<ItemRef>,
) -> Result<(Vec<MergeRequest>, Vec<ItemRef>)> {
    let opened = Some(MrState::Opened);
    let projects = config.all_tracking_projects();
    let members = config.all_members();
    let roles = members
        .iter()
        .flat_map(|member| UserMrRole::ALL.map(|role| (member, role)));
    let (in_projects, by_member) = tokio::try_join!(
        try_join_all(projects.iter().map(|project| {
            list_updated_at(move |after| async move {
                client
                    .project_mrs_updated_at_page(project, opened, None, after.as_deref())
                    .await
            })
        })),
        try_join_all(roles.map(|(member, role)| {
            list_updated_at(move |after| async move {
                client
                    .user_mrs_updated_at_page(member, role, opened, None, after.as_deref())
                    .await
            })
        })),
    )?;
    let listed: HashSet<ItemRef> = in_projects
        .into_iter()
        .chain(by_member)
        .flatten()
        .map(|(item, _)| item)
        .collect();
    let unlisted: Vec<ItemRef> = stored_open
        .into_iter()
        .filter(|item| !listed.contains(item))
        .collect();
    let asked: Vec<ItemRef> = listed.into_iter().chain(unlisted.iter().cloned()).collect();
    let mrs = client.find_mrs(&asked).await?;
    let gone = missing_from(unlisted, &mrs);
    Ok((mrs, gone))
}

fn missing_from<T: Item>(asked: Vec<ItemRef>, found: &[T]) -> Vec<ItemRef> {
    let found: HashSet<ItemRef> = found.iter().map(Item::item_ref).collect();
    asked
        .into_iter()
        .filter(|item| !found.contains(item))
        .collect()
}

async fn list_mrs(
    client: &GitLabClient,
    config: &Config,
    state: Option<MrState>,
    updated_after: Option<&str>,
) -> Result<Vec<MergeRequest>> {
    let tracking_projects = config.all_tracking_projects();
    let members = config.all_members();
    let (mut mrs, by_member) = tokio::try_join!(
        client.list_project_mrs(&tracking_projects, state, updated_after),
        client.list_user_mrs(&members, state, updated_after),
    )?;
    // Instance-wide; the per-project walk already returned the ones inside a
    // tracking project.
    mrs.extend(
        by_member
            .into_iter()
            .filter(|m| !config.is_tracking_project(m.project_path())),
    );
    Ok(mrs)
}

fn log_fetch<T>(
    what: &str,
    updated_after: Option<&str>,
    result: &Result<Vec<T>>,
    started: std::time::Instant,
) {
    let ms = started.elapsed().as_millis();
    match result {
        Ok(items) => tracing::info!(updated_after, count = items.len(), ms, "{what} ✓"),
        Err(e) => tracing::warn!(updated_after, error = format!("{e:#}"), ms, "{what} ✗"),
    }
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
        let idle = self
            .ui
            .closed_fetch
            .as_ref()
            .is_none_or(tokio::task::JoinHandle::is_finished);
        if idle {
            // With no cursor, nothing vouches for what the walks stored
            // before: they start over.
            self.fetch_closed(self.ui.last_fetched_at.is_none());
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

    fn fetch_closed(&mut self, restart: bool) {
        if restart || self.ui.closed_syncs.is_empty() {
            let stored: Vec<ClosedSync> = (!restart)
                .then(|| self.ctx.db.get_kv(CLOSED_SYNC).ok().flatten())
                .flatten()
                .unwrap_or_default();
            self.ui.closed_syncs = closed_walks(&self.ctx.config)
                .into_iter()
                .map(|walk| {
                    let fresh = ClosedSync {
                        walk,
                        updated_at: None,
                        done: false,
                    };
                    let stored = stored.iter().find(|s| s.walk == fresh.walk);
                    stored.cloned().unwrap_or(fresh)
                })
                .collect();
            let _ = self.ctx.db.set_kv(CLOSED_SYNC, &self.ui.closed_syncs);
        }
        let pending: Vec<ClosedSync> = self
            .ui
            .closed_syncs
            .iter()
            .filter(|s| !s.done)
            .cloned()
            .collect();
        if pending.is_empty() {
            return;
        }
        let issues = self
            .data
            .issues
            .iter()
            .map(|i| (i.item_ref(), i.updated_at));
        let mrs = self.data.mrs.iter().map(|m| (m.item_ref(), m.updated_at));
        let known: Known = Arc::new(Mutex::new(issues.chain(mrs).collect()));
        let config = Arc::new(self.ctx.config.clone());
        let client = self.ctx.client.clone();
        let tx = self.ctx.async_tx.clone();
        self.ui.closed_fetch = Some(tokio::spawn(
            futures::stream::iter(pending).for_each_concurrent(CLOSED_WALKS_AT_ONCE, move |sync| {
                fetch_closed_walk(
                    client.clone(),
                    tx.clone(),
                    config.clone(),
                    known.clone(),
                    sync,
                )
            }),
        ));
    }

    /// Lists every open item again and corrects the store against the lists.
    /// The refresh cursor cannot see an item that left every walk, was
    /// deleted or moved, or a merge request whose pipeline moved on.
    pub fn recheck_open(&mut self) {
        let running = |task: &tokio::task::JoinHandle<()>| !task.is_finished();
        // A first fetch lists every open item itself.
        if self.ui.last_fetched_at.is_none() || self.ui.open_recheck.as_ref().is_some_and(running) {
            return;
        }
        let open_issues: HashMap<ItemRef, DateTime<Utc>> = self
            .data
            .issues
            .iter()
            .filter(|i| i.is_open())
            .map(|i| (i.item_ref(), i.updated_at))
            .collect();
        let open_mrs: Vec<ItemRef> = self
            .data
            .mrs
            .iter()
            .filter(|m| m.is_open())
            .map(Item::item_ref)
            .collect();
        let config = self.ctx.config.clone();
        self.ui.open_recheck = Some(self.ctx.spawn(|client| async move {
            let started = std::time::Instant::now();
            let result = tokio::try_join!(
                recheck_issues(&client, &config, open_issues),
                recheck_mrs(&client, &config, open_mrs),
            )
            .map(|((issues, mut gone), (mrs, gone_mrs))| {
                gone.extend(gone_mrs);
                OpenRecheck { issues, mrs, gone }
            });
            let ms = started.elapsed().as_millis();
            match &result {
                Ok(r) => tracing::info!(
                    issues = r.issues.len(),
                    mrs = r.mrs.len(),
                    gone = r.gone.len(),
                    ms,
                    "recheck ✓"
                ),
                Err(e) => tracing::warn!(error = format!("{e:#}"), ms, "recheck ✗"),
            }
            AsyncMsg::OpenRechecked(result)
        }));
    }

    /// `recheck · closed 4/12`, whichever of the two is unfinished.
    pub(super) fn show_background_work(&self) -> Option<String> {
        let rechecking = self
            .ui
            .open_recheck
            .as_ref()
            .is_some_and(|t| !t.is_finished());
        let walks = self.ui.closed_syncs.len();
        let done = self.ui.closed_syncs.iter().filter(|s| s.done).count();
        let parts: Vec<String> = [
            rechecking.then(|| "recheck".to_string()),
            (done < walks).then(|| format!("closed {done}/{walks}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!parts.is_empty()).then(|| parts.join(" \u{b7} "))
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

        self.ctx.spawn(|client| async move {
            let ua = updated_after.as_deref();
            let t0 = std::time::Instant::now();
            let (tracking, assigned, external) = tokio::join!(
                client.list_namespace_issues(&tracking_projects, state, ua),
                client.list_assigned_issues(&members, state, ua),
                client.list_namespace_issues(&external_projects, state, ua),
            );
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
            log_fetch("issues", ua, &result, t0);
            AsyncMsg::IssuesLoaded(result)
        })
    }

    fn fetch_mrs(&self) -> tokio::task::JoinHandle<()> {
        let updated_after = self.ui.last_fetched_at.map(Self::updated_after_param);
        // A first fetch asks for open merge requests only, as `fetch_issues`
        // does.
        let state = if updated_after.is_some() {
            None
        } else {
            Some(MrState::Opened)
        };
        let config = self.ctx.config.clone();
        self.ctx.spawn(|client| async move {
            let t0 = std::time::Instant::now();
            let ua = updated_after.as_deref();
            let result = list_mrs(&client, &config, state, ua).await;
            log_fetch("mrs", ua, &result, t0);
            AsyncMsg::MrsLoaded(result)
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
