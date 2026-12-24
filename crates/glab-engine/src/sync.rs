//! Keeps the store level with GitLab.  A walk reads what changed since it
//! last looked; the recheck corrects what a change date cannot show.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use futures::future::{join_all, try_join_all};
use serde::{Deserialize, Serialize};

use glab_api::client::UpdatedAtPage;
use glab_api::{PageAsk, UserMrRole, Walk};
use glab_config::Config;
use glab_core::domain::{Item, ItemKind, ItemRef};

use crate::store::Synced;
use crate::{Engine, Pending, SyncStatus};

pub(crate) const WALKS: &str = "walks";

/// How far back the merge request walks reach.
const MR_HISTORY: TimeDelta = TimeDelta::days(365);

/// Pages of a walk read in full at once.  Only a walk catching up on history
/// is held to it; a recheck and a refresh read all they need at once.
pub(crate) const READS_AT_ONCE: usize = 4;

/// Labels, statuses and iterations change by the week, and reading them is
/// the slowest part of a refresh.
const META_EVERY: Duration = Duration::from_secs(600);

/// GitLab refuses an `iids` argument of more than 100.
const ISSUES_A_READ: usize = 100;

/// `find_mrs` gets 40 merge requests a page, and a second page waits for the
/// first.
const MRS_A_READ: usize = 40;

/// Everything `walk` lists that changed up to `updated_at` is stored.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct WalkSync {
    walk: Walk,
    updated_at: Option<DateTime<Utc>>,
    /// Has listed to its end, so everything it lists that changed up to
    /// `updated_at` is stored even where it listed nothing that late.
    #[serde(default)]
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
        .map(|walk| {
            let stored = stored.iter().find(|s| s.walk == walk);
            WalkSync {
                updated_at: stored.and_then(|s| s.updated_at),
                caught_up: stored.is_some_and(|s| s.caught_up),
                walk,
            }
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

    /// A refresh, and every open item read again: only that shows an item
    /// deleted, or a pipeline that moved on.
    pub fn recheck_open(&self) -> Pending {
        self.offload(|engine| async move {
            // One after the other: a recheck's reads take all GitLab gives,
            // and a refresh beside them takes ten times as long.
            engine.refresh_now().await?;
            engine.recheck_now(true).await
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
                let _ = engine.recheck_now(true).await;
            }
            drop(engine);
            let mut rechecked = first_run;
            while let Some(engine) = weak.upgrade().map(Engine) {
                let _ = engine.refresh_now().await;
                if !std::mem::replace(&mut rechecked, true) {
                    // Without the issues: a start is for the pipelines, and
                    // the issues double the wait to find a deleted one.
                    let _ = engine.recheck_now(false).await;
                }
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
        let issues = self.sync_changed(ItemKind::Issue);
        let mrs = self.sync_changed(ItemKind::MergeRequest);
        let (walks, issues, mrs, meta) =
            tokio::join!(self.sync_walks(), issues, mrs, self.sync_meta());
        walks?;
        issues?;
        mrs?;
        meta?;
        self.sync_iteration_added().await;
        Ok(())
    }

    /// Up to where every caught-up walk of `kind` has stored what it lists.
    /// `None` while none has caught up.
    fn find_present(&self, kind: ItemKind) -> Option<DateTime<Utc>> {
        let walks = self.walks();
        let caught_up = walks
            .iter()
            .filter(|w| w.caught_up && w.walk.kind() == kind);
        caught_up.filter_map(|w| w.updated_at).min()
    }

    /// Moves the walks of `kind` that have reached the present on together.
    /// GitLab lists everything that changed after them in one listing, where
    /// each walk would ask for its own: some eighty requests a refresh.  What
    /// a walk would list is kept, and so is anything already stored, which a
    /// walk goes quiet about the moment it leaves, an issue unassigned from a
    /// member for one.
    ///
    /// ponytail: after days asleep this pages through everything the instance
    /// changed meanwhile; let the walks page themselves past some age if that
    /// bites.
    async fn sync_changed(&self, kind: ItemKind) -> Result<()> {
        let Some(present) = self.find_present(kind) else {
            return Ok(());
        };
        // A second back, as `sync_walks` explains.
        let since = (present - TimeDelta::seconds(1)).to_rfc3339();
        let config = &self.0.config;
        let (projects, members) = (config.all_tracking_projects(), config.all_members());
        let mut cursor: Option<String> = None;
        loop {
            let client = &self.0.client;
            let (changed, next) = client.list_changed(kind, &since, cursor.as_deref()).await?;
            let reached = changed.last().map(|c| c.updated_at);
            let behind: Vec<ItemRef> = {
                let store = self.read();
                let followed = changed.into_iter().filter(|c| {
                    let project = &c.item.project;
                    let tracked = |p: &String| {
                        project
                            .strip_prefix(p.as_str())
                            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
                    };
                    projects.iter().any(tracked)
                        || c.people.iter().any(|person| members.contains(person))
                        || store.find(&c.item).is_some()
                });
                let behind = followed.filter(|c| store.is_behind(&c.item, c.updated_at));
                behind.map(|c| c.item).collect()
            };
            self.read_items(&behind).await?;
            if let Some(reached) = reached {
                let mut walks = self.walks();
                let caught_up = walks
                    .iter_mut()
                    .filter(|w| w.caught_up && w.walk.kind() == kind);
                for walk in caught_up {
                    walk.updated_at = walk.updated_at.max(Some(reached));
                }
                crate::log_failure(WALKS, self.db().set_kv(WALKS, &*walks));
            }
            match next {
                Some(next) => cursor = Some(next),
                None => return Ok(()),
            }
        }
    }

    /// Pages each walk that has yet to reach the present on from where it
    /// got to, one page of each a round; `sync_changed` moves the others.
    /// A walk keeps what it got, so one failing does not stop the rest.
    async fn sync_walks(&self) -> Result<()> {
        let ask = |sync: &WalkSync| {
            // A second back: items sharing the last stored timestamp may not
            // all have made it onto that page.
            let since = (sync.updated_at.map(|at| at - TimeDelta::seconds(1))).or_else(|| {
                let is_mr = sync.walk.kind() == ItemKind::MergeRequest;
                is_mr.then(|| Utc::now() - MR_HISTORY)
            });
            PageAsk {
                walk: sync.walk.clone(),
                open_only: false,
                updated_after: since.map(|at| at.to_rfc3339()),
                after: None,
            }
        };
        let no_present = |kind| self.find_present(kind).is_none();
        let (no_issues, no_mrs) = (
            no_present(ItemKind::Issue),
            no_present(ItemKind::MergeRequest),
        );
        let pages_itself = |sync: &WalkSync| match sync.walk.kind() {
            _ if !sync.caught_up => true,
            ItemKind::Issue => no_issues,
            ItemKind::MergeRequest => no_mrs,
        };
        let floor = self.walks().iter().filter_map(|w| w.updated_at).max();
        let (mut indexes, mut asks): (Vec<usize>, Vec<PageAsk>) = {
            let walks = self.walks();
            let own = walks
                .iter()
                .enumerate()
                .filter(|(_, sync)| pages_itself(sync));
            own.map(|(index, sync)| (index, ask(sync))).unzip()
        };
        let mut result = Ok(());
        while !asks.is_empty() {
            let pages = self.0.client.list_pages(&asks).await;
            let mut storing = Vec::new();
            for ((index, ask), page) in indexes.iter().zip(&asks).zip(pages) {
                storing.push(self.store_page(*index, &ask.walk, page, floor));
            }
            let stored = join_all(storing).await;
            let asked = indexes.into_iter().zip(asks).zip(stored);
            (indexes, asks) = (Vec::new(), Vec::new());
            for ((index, ask), next) in asked {
                match next {
                    Ok(None) => {}
                    Ok(after) => {
                        indexes.push(index);
                        asks.push(PageAsk { after, ..ask });
                    }
                    Err(e) => result = Err(e),
                }
            }
        }
        result
    }

    /// Reads what `page` lists that the store is behind on, then moves the
    /// walk's watermark.  Returns the cursor of the page after.
    ///
    /// `floor` is a time GitLab had passed before it listed `page`.  A walk at
    /// its end has all that changed up to then, however old the last item it
    /// lists; without one it is not caught up, or `sync_changed` would start
    /// from that item, years back.
    async fn store_page(
        &self,
        index: usize,
        walk: &Walk,
        page: Result<UpdatedAtPage>,
        floor: Option<DateTime<Utc>>,
    ) -> Result<Option<String>> {
        let (listed, next) = page?;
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
        if !stale.is_empty() {
            let _reading = self.0.reads.acquire().await?;
            self.read_items(&stale).await?;
        }

        // After the items: a quit in between reads the page again rather
        // than skipping it.
        let caught_up = {
            let mut walks = self.walks();
            let sync = &mut walks[index];
            sync.updated_at = reached.or(sync.updated_at);
            sync.caught_up = next.is_none() && floor.is_some();
            if sync.caught_up {
                sync.updated_at = sync.updated_at.max(floor);
            }
            crate::log_failure(WALKS, self.db().set_kv(WALKS, &*walks));
            walks.iter().filter(|w| w.caught_up).count()
        };
        self.set_sync_status(|s| s.walks.0 = caught_up);
        Ok(next)
    }

    /// Reads `items` in full and stores them.  Returns those GitLab still
    /// has.
    pub(crate) async fn read_items(&self, items: &[ItemRef]) -> Result<HashSet<ItemRef>> {
        // By project, so that a request names as few projects as it can.
        let of = |kind| -> Vec<ItemRef> {
            let of_kind = items.iter().filter(|item| item.kind == kind);
            let mut of_kind: Vec<ItemRef> = of_kind.cloned().collect();
            of_kind.sort_by(|a, b| a.project.cmp(&b.project));
            of_kind
        };
        let (issues, mrs) = (of(ItemKind::Issue), of(ItemKind::MergeRequest));
        let client = &self.0.client;
        let issues = issues
            .chunks(ISSUES_A_READ)
            .map(|some| client.find_issues(some));
        let mrs = mrs.chunks(MRS_A_READ).map(|some| client.find_mrs(some));
        let (issues, mrs) = tokio::try_join!(try_join_all(issues), try_join_all(mrs))?;
        let mut found = self.store_found(issues.into_iter().flatten().collect());
        found.extend(self.store_found(mrs.into_iter().flatten().collect()));
        Ok(found)
    }

    fn store_found<T: Synced>(&self, found: Vec<T>) -> HashSet<ItemRef> {
        let refs = found.iter().map(Item::item_ref).collect();
        self.upsert(found);
        refs
    }

    async fn sync_meta(&self) -> Result<()> {
        let read_at = *self.0.meta_read_at.lock().unwrap();
        if read_at.is_some_and(|at| at.elapsed() < META_EVERY) {
            return Ok(());
        }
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
        iterations?;
        *self.0.meta_read_at.lock().unwrap() = Some(Instant::now());
        Ok(())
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

    async fn recheck_now(&self, issues: bool) -> Result<()> {
        let Ok(_running) = self.0.rechecking.try_lock() else {
            return Ok(());
        };
        let started = Instant::now();
        self.set_sync_status(|s| s.rechecking = true);
        let result = self.recheck(issues).await;
        let error = result.as_ref().err().map(|e| format!("{e:#}"));
        tracing::info!(ms = started.elapsed().as_millis(), error, "recheck");
        self.set_sync_status(|s| {
            s.rechecking = false;
            s.last_error = error;
        });
        result
    }

    /// Reads every open merge request again, and with `issues` every open
    /// issue, and drops those GitLab no longer has.  A refresh already brings
    /// every change to an issue; only one deleted outright needs this.
    async fn recheck(&self, issues: bool) -> Result<()> {
        let ask = |sync: &WalkSync| PageAsk {
            walk: sync.walk.clone(),
            open_only: true,
            updated_after: None,
            after: None,
        };
        // A walk at the present has stored all it lists, so what is stored as
        // open is all there is to check.  Listing the 1,300 open items took
        // three times as long as reading them, and asking for the issues'
        // dates alone took as long as reading the issues.
        let mut asks: Vec<PageAsk> = {
            let walks = self.walks();
            let behind = walks.iter().filter(|sync| !sync.caught_up);
            behind.map(ask).collect()
        };
        let mut listed = HashMap::<ItemRef, DateTime<Utc>>::new();
        while !asks.is_empty() {
            let pages = self.0.client.list_pages(&asks).await;
            let mut more = Vec::new();
            for (ask, page) in asks.into_iter().zip(pages) {
                let (page, after) = page?;
                listed.extend(page);
                if after.is_some() {
                    more.push(PageAsk { after, ..ask });
                }
            }
            asks = more;
        }

        let (unlisted, asked) = {
            let store = self.read();
            let unlisted: Vec<ItemRef> = store
                .list_open()
                .filter(|item| issues || item.kind == ItemKind::MergeRequest)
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
