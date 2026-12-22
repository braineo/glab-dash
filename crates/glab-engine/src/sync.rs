//! Keeps the store level with GitLab.  A walk reads what changed since it
//! last looked; the recheck corrects what a change date cannot show.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use futures::future::{join_all, try_join_all};
use futures::{StreamExt, TryStreamExt, stream};
use serde::{Deserialize, Serialize};

use glab_api::client::UpdatedAtPage;
use glab_api::{GitLabClient, IssueState, MrState, UserMrRole};
use glab_config::Config;
use glab_core::domain::{Item, ItemKind, ItemRef};

use crate::store::Synced;
use crate::{Engine, Pending, SyncStatus};

pub(crate) const WALKS: &str = "walks";

/// How far back the merge request walks reach.
const MR_HISTORY: TimeDelta = TimeDelta::days(365);

/// A walk is one request at a time, so this is the refresh's request
/// concurrency.  At 4, a refresh with nothing new spent 5 s on some 80 walks.
const WALKS_AT_ONCE: usize = 16;

/// GitLab refuses an `iids` argument of more than 100.
const IIDS_AT_ONCE: usize = 100;

/// One listing GitLab offers of the items a team cares about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Walk {
    Namespace(String),
    Member(String),
    MrProject(String),
    MrMember(String, UserMrRole),
}

impl Walk {
    fn kind(&self) -> ItemKind {
        match self {
            Walk::Namespace(_) | Walk::Member(_) => ItemKind::Issue,
            Walk::MrProject(_) | Walk::MrMember(..) => ItemKind::MergeRequest,
        }
    }

    /// Oldest change first.
    async fn list_page(
        &self,
        client: &GitLabClient,
        open_only: bool,
        updated_after: Option<&str>,
        after: Option<&str>,
    ) -> Result<UpdatedAtPage> {
        let issues = open_only.then_some(IssueState::Opened);
        let mrs = open_only.then_some(MrState::Opened);
        let ua = updated_after;
        match self {
            Walk::Namespace(ns) => {
                client
                    .namespace_issues_updated_at_page(ns, issues, ua, after)
                    .await
            }
            Walk::Member(m) => {
                client
                    .assigned_issues_updated_at_page(m, issues, ua, after)
                    .await
            }
            Walk::MrProject(p) => client.project_mrs_updated_at_page(p, mrs, ua, after).await,
            Walk::MrMember(m, role) => {
                client
                    .user_mrs_updated_at_page(m, *role, mrs, ua, after)
                    .await
            }
        }
    }
}

/// Everything `walk` lists that changed up to `updated_at` is stored.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WalkSync {
    walk: Walk,
    updated_at: Option<DateTime<Utc>>,
    /// Has reached the present in this run.
    #[serde(skip)]
    caught_up: bool,
}

/// Every walk of `config`, each with the progress `stored` holds for it.
pub(crate) fn list_walks(config: &Config, stored: &[WalkSync]) -> Vec<WalkSync> {
    let projects = config.all_tracking_projects();
    let members = config.all_members();
    let roles = members
        .iter()
        .flat_map(|m| UserMrRole::ALL.map(|role| Walk::MrMember(m.clone(), role)));
    let walks = (projects.iter().cloned().map(Walk::Namespace))
        .chain(members.iter().cloned().map(Walk::Member))
        .chain(projects.iter().cloned().map(Walk::MrProject))
        .chain(roles);
    walks
        .map(|walk| WalkSync {
            updated_at: stored
                .iter()
                .find(|s| s.walk == walk)
                .and_then(|s| s.updated_at),
            walk,
            caught_up: false,
        })
        .collect()
}

/// Iterations are defined on the group: one per team, each once.
fn list_groups(config: &Config) -> Vec<(String, String)> {
    let mut groups: Vec<(String, String)> = Vec::new();
    for (i, team) in config.teams.iter().enumerate() {
        let group = config.team_tracking_group(Some(i)).to_string();
        if let Some(project) = team.tracking_projects.first()
            && !groups.iter().any(|(known, _)| *known == group)
        {
            groups.push((group, project.clone()));
        }
    }
    groups
}

impl Engine {
    /// Reads what changed since the last refresh.  Does nothing while one is
    /// running.
    pub fn refresh(&self) -> Pending {
        self.offload(|engine| async move { engine.refresh_now().await })
    }

    /// A refresh, and every open item listed again: only that shows an item
    /// deleted, moved or out of every walk, or a pipeline that moved on.
    pub fn recheck_open(&self) -> Pending {
        self.offload(|engine| async move {
            tokio::try_join!(engine.recheck_now(), engine.refresh_now()).map(drop)
        })
    }

    /// Syncs now and then every `refresh_interval_secs`, for as long as a
    /// handle to the engine lives.
    pub(crate) fn start(&self) {
        let first_run = self.walks().iter().all(|w| w.updated_at.is_none());
        let weak = std::sync::Arc::downgrade(&self.0);
        let interval = Duration::from_secs(self.0.config.refresh_interval_secs);
        let engine = self.clone();
        self.0.rt.spawn(async move {
            // The walks start at the oldest change, so with nothing stored
            // the open items come first.
            if first_run {
                let _ = engine.recheck_now().await;
            } else {
                let rechecking = engine.clone();
                engine
                    .0
                    .rt
                    .spawn(async move { rechecking.recheck_now().await });
            }
            drop(engine);
            while let Some(engine) = weak.upgrade().map(Engine) {
                let _ = engine.refresh_now().await;
                drop(engine);
                tokio::time::sleep(interval).await;
            }
        });
    }

    fn set_sync_status(&self, change: impl FnOnce(&mut SyncStatus)) {
        self.write(|store| store.set_sync_status(change));
    }

    async fn refresh_now(&self) -> Result<()> {
        let Ok(_running) = self.0.refreshing.try_lock() else {
            return Ok(());
        };
        let started = Instant::now();
        self.set_sync_status(|s| s.refreshing = true);
        let result = self.sync_all().await;
        let error = result.as_ref().err().map(|e| format!("{e:#}"));
        tracing::info!(ms = started.elapsed().as_millis(), error, "refresh");
        self.set_sync_status(|s| {
            s.refreshing = false;
            if error.is_none() {
                s.last_refresh = Some((Utc::now(), started.elapsed()));
            }
            s.last_error = error;
        });
        result
    }

    async fn sync_all(&self) -> Result<()> {
        let walks = 0..self.walks().len();
        let synced = stream::iter(walks)
            .map(|walk| self.sync_walk(walk))
            .buffer_unordered(WALKS_AT_ONCE)
            .collect::<Vec<_>>();
        let (synced, meta, unlisted) = tokio::join!(synced, self.sync_meta(), self.sync_unlisted());
        // Each walk keeps what it got, so one failing does not stop the rest.
        synced.into_iter().collect::<Result<()>>()?;
        meta?;
        unlisted?;
        self.sync_iteration_added().await;
        Ok(())
    }

    async fn sync_walk(&self, index: usize) -> Result<()> {
        let WalkSync {
            walk, updated_at, ..
        } = self.walks()[index].clone();
        // A second back: items sharing the last stored timestamp may not all
        // have made it onto that page.
        let since = updated_at
            .map(|at| at - TimeDelta::seconds(1))
            .or_else(|| (walk.kind() == ItemKind::MergeRequest).then(|| Utc::now() - MR_HISTORY));
        let updated_after = since.map(|at| at.to_rfc3339());
        let mut cursor: Option<String> = None;
        loop {
            let (listed, next) = walk
                .list_page(
                    &self.0.client,
                    false,
                    updated_after.as_deref(),
                    cursor.as_deref(),
                )
                .await?;
            let reached = listed.last().map(|(_, at)| *at);
            // A member's listing is instance-wide, and the project walks
            // already have what lies in a tracking project.
            let instance_wide = matches!(walk, Walk::Member(_) | Walk::MrMember(..));
            let stale: Vec<ItemRef> = {
                let store = self.read();
                listed
                    .into_iter()
                    .filter(|(item, _)| {
                        !instance_wide || !self.0.config.is_tracking_project(&item.project)
                    })
                    .filter(|(item, at)| store.is_behind(item, *at))
                    .map(|(item, _)| item)
                    .collect()
            };
            self.read_items(&stale).await?;

            // After the items: a quit in between reads the page again rather
            // than skipping it.
            let caught_up = {
                let mut walks = self.walks();
                walks[index].updated_at = reached.or(walks[index].updated_at);
                walks[index].caught_up = next.is_none();
                crate::log_failure(WALKS, self.db().set_kv(WALKS, &*walks));
                walks.iter().filter(|w| w.caught_up).count()
            };
            self.set_sync_status(|s| s.walks.0 = caught_up);
            match next {
                Some(next) => cursor = Some(next),
                None => return Ok(()),
            }
        }
    }

    /// Reads `items` in full and stores them.  Returns those GitLab still
    /// has.
    pub(crate) async fn read_items(&self, items: &[ItemRef]) -> Result<HashSet<ItemRef>> {
        let mut found = HashSet::new();
        for batch in items.chunks(IIDS_AT_ONCE) {
            found.extend(self.read_batch(batch).await?);
        }
        Ok(found)
    }

    async fn read_batch(&self, items: &[ItemRef]) -> Result<HashSet<ItemRef>> {
        let of = |kind| -> Vec<ItemRef> {
            let of_kind = items.iter().filter(|item| item.kind == kind);
            of_kind.cloned().collect()
        };
        let (issues, mrs) = (of(ItemKind::Issue), of(ItemKind::MergeRequest));
        let client = &self.0.client;
        let (issues, mrs) = tokio::try_join!(
            async {
                anyhow::Ok(if issues.is_empty() {
                    Vec::new()
                } else {
                    client.find_issues(&issues).await?
                })
            },
            async {
                anyhow::Ok(if mrs.is_empty() {
                    Vec::new()
                } else {
                    client.find_mrs(&mrs).await?
                })
            },
        )?;
        let mut found = self.store_found(issues);
        found.extend(self.store_found(mrs));
        Ok(found)
    }

    fn store_found<T: Synced>(&self, found: Vec<T>) -> HashSet<ItemRef> {
        let refs = found.iter().map(Item::item_ref).collect();
        self.upsert(found);
        refs
    }

    /// Open issues outside every tracking project: only a member's assignment
    /// lists them, and that walk goes quiet about one the moment it is
    /// unassigned.
    async fn sync_unlisted(&self) -> Result<()> {
        let mut iids = HashMap::<String, Vec<String>>::new();
        for issue in self.read().issues().iter().filter(|i| i.is_open()) {
            let project = issue.project_path();
            if !self.0.config.is_tracking_project(project) {
                let iids = iids.entry(project.to_string()).or_default();
                iids.push(issue.iid.clone());
            }
        }
        let mut batches = Vec::new();
        for (project, iids) in iids {
            for iids in iids.chunks(IIDS_AT_ONCE) {
                let (client, project, iids) =
                    (self.0.client.clone(), project.clone(), iids.to_vec());
                batches.push(async move { client.issues_updated_at(&project, &iids).await });
            }
        }
        let listed: Vec<_> = stream::iter(batches)
            .buffer_unordered(WALKS_AT_ONCE)
            .try_collect()
            .await?;
        let behind: Vec<ItemRef> = {
            let store = self.read();
            let listed = listed.into_iter().flatten();
            let behind = listed.filter(|(item, updated_at)| store.is_behind(item, *updated_at));
            behind.map(|(item, _)| item).collect()
        };
        self.read_items(&behind).await.map(drop)
    }

    async fn sync_meta(&self) -> Result<()> {
        let client = &self.0.client;
        let projects = self.0.config.all_tracking_projects();
        let groups = list_groups(&self.0.config);
        let without_statuses: Vec<&String> = {
            let store = self.read();
            let missing = projects.iter().filter(|p| store.statuses(p).is_empty());
            missing.collect()
        };
        let (labels, statuses, iterations) = tokio::join!(
            join_all(projects.iter().map(|p| client.list_project_labels(p))),
            join_all(
                without_statuses
                    .iter()
                    .map(|p| client.fetch_work_item_statuses(p))
            ),
            try_join_all(groups.iter().map(|(g, _)| client.list_group_iterations(g))),
        );
        self.write_meta(|store| {
            for (project, labels) in projects.iter().zip(labels) {
                if let Ok(labels) = labels {
                    store.set_labels(project.clone(), labels);
                }
            }
            for (project, statuses) in without_statuses.into_iter().zip(statuses) {
                if let Ok(statuses) = statuses {
                    store.set_statuses(project.clone(), statuses);
                }
            }
            if let Ok(iterations) = &iterations {
                for ((group, _), iterations) in groups.iter().zip(iterations) {
                    store.set_iterations(group.clone(), iterations.clone());
                }
            }
        });
        iterations.map(drop)
    }

    /// When each issue of a current iteration joined it, for those not yet
    /// asked about.  An issue GitLab records no date for is asked about again
    /// on the next refresh.
    async fn sync_iteration_added(&self) {
        let asked: Vec<_> = {
            let store = self.read();
            let groups = list_groups(&self.0.config);
            let current = groups.iter().filter_map(|(group, namespace)| {
                Some((store.find_current_iteration(group)?, namespace))
            });
            current
                .map(|(iteration, namespace)| {
                    let known = store.iteration_added(&iteration.id);
                    let issues = store.issues().iter().filter(|i| {
                        i.in_iteration(&iteration.id)
                            && !known.is_some_and(|k| k.contains_key(&i.id))
                    });
                    let items = issues.map(|i| (namespace.clone(), i.iid.clone(), i.id.clone()));
                    (iteration.id.clone(), items.collect::<Vec<_>>())
                })
                .filter(|(_, items)| !items.is_empty())
                .collect()
        };
        if asked.is_empty() {
            return;
        }
        self.set_sync_status(|s| s.iteration_added_pending = true);
        for (iteration, items) in asked {
            if let Ok(dates) = self.0.client.fetch_iteration_added_dates_batch(items).await {
                self.write_meta(|store| store.add_iteration_added(&iteration, dates));
            }
        }
        self.set_sync_status(|s| s.iteration_added_pending = false);
    }

    async fn recheck_now(&self) -> Result<()> {
        let Ok(_running) = self.0.rechecking.try_lock() else {
            return Ok(());
        };
        let started = Instant::now();
        self.set_sync_status(|s| s.rechecking = true);
        let result = self.recheck().await;
        let error = result.as_ref().err().map(|e| format!("{e:#}"));
        tracing::info!(ms = started.elapsed().as_millis(), error, "recheck");
        self.set_sync_status(|s| {
            s.rechecking = false;
            s.last_error = error;
        });
        result
    }

    async fn recheck(&self) -> Result<()> {
        let client = &self.0.client;
        let walks: Vec<Walk> = self.walks().iter().map(|w| w.walk.clone()).collect();
        let listed = try_join_all(walks.iter().map(|walk| async move {
            let mut all = Vec::new();
            let mut cursor: Option<String> = None;
            loop {
                let (listed, next) = walk
                    .list_page(client, true, None, cursor.as_deref())
                    .await?;
                all.extend(listed);
                match next {
                    Some(next) => cursor = Some(next),
                    None => return anyhow::Ok(all),
                }
            }
        }))
        .await?;
        let listed: HashMap<ItemRef, DateTime<Utc>> = listed.into_iter().flatten().collect();

        let (unlisted, asked) = {
            let store = self.read();
            let unlisted: Vec<ItemRef> = store
                .list_open()
                .filter(|item| !listed.contains_key(item))
                .collect();
            // Every listed merge request: its pipeline and merge status
            // change without moving `updatedAt`.
            let stale = listed.into_iter().filter(|(item, at)| {
                item.kind == ItemKind::MergeRequest || store.is_behind(item, *at)
            });
            let asked: Vec<ItemRef> = stale
                .map(|(item, _)| item)
                .chain(unlisted.iter().cloned())
                .collect();
            (unlisted, asked)
        };
        let found = self.read_items(&asked).await?;
        for item in unlisted.iter().filter(|item| !found.contains(item)) {
            self.remove(item);
        }
        Ok(())
    }
}
