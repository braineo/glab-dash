//! The replica in memory: what the server said, with pending edits shown
//! over it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use glab_core::domain::{
    Discussion, Issue, Item, ItemKind, ItemRef, Iteration, MergeRequest, ProjectLabel, RelatedItem,
    StatusValue, User, WorkItemStatus,
};

/// A change shown before the server confirms it.
#[derive(Debug, Clone)]
pub(crate) enum Edit {
    State(&'static str),
    Status(StatusValue),
    Labels(Vec<String>),
    Assignees(Vec<User>),
    Iteration(Option<Iteration>),
}

pub(crate) trait Synced:
    Item + Clone + Serialize + DeserializeOwned + Send + Sync + 'static
{
    fn updated_at(&self) -> DateTime<Utc>;
    fn apply(&mut self, edit: &Edit);
    /// The items and their revision counter.
    fn items_mut(store: &mut Store) -> (&mut Items<Self>, &mut u64);
}

impl Synced for Issue {
    fn updated_at(&self) -> DateTime<Utc> {
        self.updated_at
    }

    fn apply(&mut self, edit: &Edit) {
        match edit {
            Edit::State(state) => self.state = (*state).to_string(),
            Edit::Status(status) => self.status = Some(status.clone()),
            Edit::Labels(labels) => self.labels.clone_from(labels),
            Edit::Assignees(users) => self.assignees.clone_from(users),
            Edit::Iteration(iteration) => self.iteration.clone_from(iteration),
        }
    }

    fn items_mut(store: &mut Store) -> (&mut Items<Self>, &mut u64) {
        (&mut store.issues, &mut store.revisions.issues)
    }
}

impl Synced for MergeRequest {
    fn updated_at(&self) -> DateTime<Utc> {
        self.updated_at
    }

    fn apply(&mut self, edit: &Edit) {
        match edit {
            Edit::State(state) => self.state = (*state).to_string(),
            Edit::Labels(labels) => self.labels.clone_from(labels),
            Edit::Assignees(users) => self.assignees.clone_from(users),
            Edit::Status(_) | Edit::Iteration(_) => {}
        }
    }

    fn items_mut(store: &mut Store) -> (&mut Items<Self>, &mut u64) {
        (&mut store.mrs, &mut store.revisions.mrs)
    }
}

pub(crate) struct Items<T> {
    /// What readers see.
    list: Vec<Arc<T>>,
    index: HashMap<ItemRef, usize>,
    /// The server's copy of each item an edit is shown over.
    server: HashMap<ItemRef, Arc<T>>,
    edits: Vec<(u64, ItemRef, Edit)>,
}

impl<T> Default for Items<T> {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            index: HashMap::new(),
            server: HashMap::new(),
            edits: Vec::new(),
        }
    }
}

impl<T: Synced> Items<T> {
    fn find(&self, item: &ItemRef) -> Option<&Arc<T>> {
        self.index.get(item).map(|&i| &self.list[i])
    }

    /// What the server last said, whatever edits show over it.
    pub(crate) fn find_server(&self, item: &ItemRef) -> Option<&Arc<T>> {
        self.server.get(item).or_else(|| self.find(item))
    }

    fn list_server(&self) -> impl Iterator<Item = &Arc<T>> {
        let server = |shown: &Arc<T>| self.server.get(&shown.item_ref());
        self.list
            .iter()
            .map(move |shown| server(shown).unwrap_or(shown))
    }

    /// Keeps whichever copy is newer, so a slow page cannot undo a later one,
    /// and returns the copies it kept.  Compares at second precision: GraphQL
    /// truncates a merge request's `updatedAt`, and a pipeline finishing
    /// leaves it alone, so an equal timestamp still carries news.
    fn upsert(&mut self, fetched: Vec<T>) -> Vec<Arc<T>> {
        let mut kept = Vec::new();
        for item in fetched {
            let key = item.item_ref();
            let stored = self.find_server(&key);
            if stored.is_some_and(|s| s.updated_at().timestamp() > item.updated_at().timestamp()) {
                continue;
            }
            if let Some(stored) = stored.filter(|s| s.state() != item.state()) {
                let (from, to) = (stored.state(), item.state());
                tracing::info!(item = item.reference(), from, to, "state changed");
            }
            let item = Arc::new(item);
            kept.push(item.clone());
            match self.index.get(&key) {
                Some(&i) if self.server.contains_key(&key) => {
                    self.server.insert(key.clone(), item);
                    self.show(&key, i);
                }
                Some(&i) => self.list[i] = item,
                None => {
                    self.index.insert(key, self.list.len());
                    self.list.push(item);
                }
            }
        }
        kept
    }

    fn remove(&mut self, item: &ItemRef) -> bool {
        let Some(i) = self.index.remove(item) else {
            return false;
        };
        self.list.swap_remove(i);
        if let Some(moved) = self.list.get(i) {
            self.index.insert(moved.item_ref(), i);
        }
        self.server.remove(item);
        self.edits.retain(|(_, edited, _)| edited != item);
        true
    }

    fn add_edit(&mut self, id: u64, item: &ItemRef, edit: Edit) {
        let Some(&i) = self.index.get(item) else {
            return;
        };
        self.server
            .entry(item.clone())
            .or_insert_with(|| self.list[i].clone());
        self.edits.push((id, item.clone(), edit));
        self.show(item, i);
    }

    fn remove_edit(&mut self, id: u64) {
        let Some(at) = self.edits.iter().position(|(edit, ..)| *edit == id) else {
            return;
        };
        let (_, item, _) = self.edits.remove(at);
        let Some(&i) = self.index.get(&item) else {
            return;
        };
        if self.edits.iter().any(|(_, edited, _)| *edited == item) {
            self.show(&item, i);
        } else if let Some(server) = self.server.remove(&item) {
            self.list[i] = server;
        }
    }

    /// Puts at `i` the server's copy with every pending edit applied.
    fn show(&mut self, item: &ItemRef, i: usize) {
        let mut shown = T::clone(&self.server[item]);
        for (_, edited, edit) in &self.edits {
            if edited == item {
                shown.apply(edit);
            }
        }
        self.list[i] = Arc::new(shown);
    }
}

/// One counter per collection, moved by every change to it, so a reader
/// recomputes what it derived only when its inputs did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Revisions {
    pub issues: u64,
    pub mrs: u64,
    pub labels: u64,
    pub iterations: u64,
    pub statuses: u64,
    pub iteration_added: u64,
    /// Discussions and related items.
    pub details: u64,
    pub status: u64,
}

#[derive(Debug, Clone, Default)]
pub struct SyncStatus {
    pub refreshing: bool,
    pub rechecking: bool,
    /// When the last refresh to get through every walk ended, and how long
    /// it took.
    pub last_refresh: Option<(DateTime<Utc>, Duration)>,
    /// Of the last refresh or recheck; `None` once one succeeds.
    pub last_error: Option<String>,
    /// How many walks have reached the present, and how many there are.
    pub walks: (usize, usize),
    pub iteration_added_pending: bool,
}

/// What is small enough to store as one value.
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Meta {
    /// By the project they were listed from.
    labels: HashMap<String, Vec<ProjectLabel>>,
    /// By group.
    iterations: HashMap<String, Vec<Iteration>>,
    /// By project.
    statuses: HashMap<String, Vec<WorkItemStatus>>,
    /// By iteration id, then issue id.
    iteration_added: HashMap<String, HashMap<String, DateTime<Utc>>>,
}

#[derive(Default)]
pub struct Store {
    issues: Items<Issue>,
    mrs: Items<MergeRequest>,
    meta: Meta,
    all_labels: Vec<ProjectLabel>,
    discussions: HashMap<ItemRef, Vec<Discussion>>,
    related: HashMap<ItemRef, Vec<RelatedItem>>,
    status: SyncStatus,
    revisions: Revisions,
    last_edit: u64,
}

impl Store {
    pub fn issues(&self) -> &[Arc<Issue>] {
        &self.issues.list
    }

    pub fn mrs(&self) -> &[Arc<MergeRequest>] {
        &self.mrs.list
    }

    pub fn find_issue(&self, item: &ItemRef) -> Option<&Arc<Issue>> {
        self.issues.find(item)
    }

    pub fn find_mr(&self, item: &ItemRef) -> Option<&Arc<MergeRequest>> {
        self.mrs.find(item)
    }

    pub fn find(&self, item: &ItemRef) -> Option<&dyn Item> {
        match item.kind {
            ItemKind::Issue => self.issues.find(item).map(|i| &**i as &dyn Item),
            ItemKind::MergeRequest => self.mrs.find(item).map(|m| &**m as &dyn Item),
        }
    }

    /// As [`find`](Self::find), without the edits still waiting on the server.
    pub(crate) fn find_server(&self, item: &ItemRef) -> Option<&dyn Item> {
        match item.kind {
            ItemKind::Issue => self.issues.find_server(item).map(|i| &**i as &dyn Item),
            ItemKind::MergeRequest => self.mrs.find_server(item).map(|m| &**m as &dyn Item),
        }
    }

    /// Every project's, each once.
    pub fn labels(&self) -> &[ProjectLabel] {
        &self.all_labels
    }

    /// The label as `project` lists it, or failing that as any project does:
    /// a group's label has one id in every project under it.
    pub fn find_label(&self, project: &str, name: &str) -> Option<&ProjectLabel> {
        let listed = self.meta.labels.get(project).map_or(&[][..], Vec::as_slice);
        listed
            .iter()
            .chain(&self.all_labels)
            .find(|label| label.name == name)
    }

    pub fn iterations(&self, group: &str) -> &[Iteration] {
        self.meta.iterations.get(group).map_or(&[], Vec::as_slice)
    }

    pub fn find_current_iteration(&self, group: &str) -> Option<&Iteration> {
        self.iterations(group).iter().find(|i| i.state == "current")
    }

    /// Empty for a project that defines none, or whose statuses have not
    /// been read.
    pub fn statuses(&self, project: &str) -> &[WorkItemStatus] {
        self.meta.statuses.get(project).map_or(&[], Vec::as_slice)
    }

    /// When each issue, by id, joined the iteration.
    pub fn iteration_added(&self, iteration_id: &str) -> Option<&HashMap<String, DateTime<Utc>>> {
        self.meta.iteration_added.get(iteration_id)
    }

    /// `None` until the item's threads have been read.
    pub fn discussions(&self, item: &ItemRef) -> Option<&[Discussion]> {
        self.discussions.get(item).map(Vec::as_slice)
    }

    pub fn related(&self, item: &ItemRef) -> &[RelatedItem] {
        self.related.get(item).map_or(&[], Vec::as_slice)
    }

    pub fn sync_status(&self) -> &SyncStatus {
        &self.status
    }

    pub fn revisions(&self) -> Revisions {
        self.revisions
    }

    /// True when the server's copy of `item` is missing or older than
    /// `listed`, at the second precision `Items::upsert` explains.
    pub(crate) fn is_behind(&self, item: &ItemRef, listed: DateTime<Utc>) -> bool {
        let stored = match item.kind {
            ItemKind::Issue => self.issues.find_server(item).map(|i| i.updated_at),
            ItemKind::MergeRequest => self.mrs.find_server(item).map(|m| m.updated_at),
        };
        stored.is_none_or(|stored| stored.timestamp() < listed.timestamp())
    }

    /// Every item the server last said was open.
    pub(crate) fn list_open(&self) -> impl Iterator<Item = ItemRef> {
        let issues = self.issues.list_server().filter(|i| i.is_open());
        let mrs = self.mrs.list_server().filter(|m| m.is_open());
        issues
            .map(|i| i.item_ref())
            .chain(mrs.map(|m| m.item_ref()))
    }

    pub(crate) fn meta(&self) -> &Meta {
        &self.meta
    }

    pub(crate) fn set_meta(&mut self, meta: Meta) {
        self.meta = meta;
        self.collect_labels();
    }

    pub(crate) fn upsert<T: Synced>(&mut self, fetched: Vec<T>) -> Vec<Arc<T>> {
        let (items, revision) = T::items_mut(self);
        let kept = items.upsert(fetched);
        *revision += u64::from(!kept.is_empty());
        kept
    }

    /// Its discussions and related items go with it.
    pub(crate) fn remove(&mut self, item: &ItemRef) -> bool {
        self.discussions.remove(item);
        self.related.remove(item);
        let (removed, revision) = match item.kind {
            ItemKind::Issue => (self.issues.remove(item), &mut self.revisions.issues),
            ItemKind::MergeRequest => (self.mrs.remove(item), &mut self.revisions.mrs),
        };
        *revision += u64::from(removed);
        removed
    }

    /// Returns what [`remove_edit`](Self::remove_edit) takes.
    pub(crate) fn add_edit(&mut self, item: &ItemRef, edit: Edit) -> u64 {
        self.last_edit += 1;
        match item.kind {
            ItemKind::Issue => self.issues.add_edit(self.last_edit, item, edit),
            ItemKind::MergeRequest => self.mrs.add_edit(self.last_edit, item, edit),
        }
        self.bump(item.kind);
        self.last_edit
    }

    pub(crate) fn remove_edit(&mut self, id: u64, kind: ItemKind) {
        match kind {
            ItemKind::Issue => self.issues.remove_edit(id),
            ItemKind::MergeRequest => self.mrs.remove_edit(id),
        }
        self.bump(kind);
    }

    fn bump(&mut self, kind: ItemKind) {
        match kind {
            ItemKind::Issue => self.revisions.issues += 1,
            ItemKind::MergeRequest => self.revisions.mrs += 1,
        }
    }

    pub(crate) fn set_labels(&mut self, project: String, labels: Vec<ProjectLabel>) {
        self.meta.labels.insert(project, labels);
        self.collect_labels();
        self.revisions.labels += 1;
    }

    fn collect_labels(&mut self) {
        let mut seen = std::collections::HashSet::new();
        self.all_labels = self
            .meta
            .labels
            .values()
            .flatten()
            .filter(|label| seen.insert(label.id))
            .cloned()
            .collect();
        self.all_labels.sort_by(|a, b| a.name.cmp(&b.name));
    }

    pub(crate) fn set_iterations(&mut self, group: String, iterations: Vec<Iteration>) {
        self.meta.iterations.insert(group, iterations);
        self.revisions.iterations += 1;
    }

    pub(crate) fn set_statuses(&mut self, project: String, statuses: Vec<WorkItemStatus>) {
        self.meta.statuses.insert(project, statuses);
        self.revisions.statuses += 1;
    }

    pub(crate) fn add_iteration_added(
        &mut self,
        iteration_id: &str,
        dates: HashMap<String, DateTime<Utc>>,
    ) {
        let known = self
            .meta
            .iteration_added
            .entry(iteration_id.to_string())
            .or_default();
        known.extend(dates);
        self.revisions.iteration_added += 1;
    }

    pub(crate) fn set_discussions(&mut self, item: ItemRef, discussions: Vec<Discussion>) {
        self.discussions.insert(item, discussions);
        self.revisions.details += 1;
    }

    pub(crate) fn set_related(&mut self, item: ItemRef, mut related: Vec<RelatedItem>) {
        related.sort_by_key(RelatedItem::rank);
        self.related.insert(item, related);
        self.revisions.details += 1;
    }

    pub(crate) fn set_sync_status(&mut self, change: impl FnOnce(&mut SyncStatus)) {
        change(&mut self.status);
        self.revisions.status += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mr(iid: &str, state: &str, updated_at: &str) -> MergeRequest {
        MergeRequest {
            iid: iid.to_string(),
            reference: format!("g/p!{iid}"),
            state: state.to_string(),
            updated_at: updated_at.parse().unwrap(),
            ..Default::default()
        }
    }

    fn state_of(store: &Store, iid: &str) -> String {
        let item = ItemRef::merge_request("g/p", iid);
        store.find_mr(&item).unwrap().state.clone()
    }

    const NOON: &str = "2026-01-01T12:00:00Z";

    #[test]
    fn a_fetched_copy_replaces_the_stored_one_unless_it_is_older() {
        let mut store = Store::default();
        store.upsert(vec![mr("1", "merged", NOON)]);

        let kept = store.upsert(vec![mr("1", "opened", "2026-01-01T11:00:00Z")]);
        assert!(kept.is_empty());
        assert_eq!(state_of(&store, "1"), "merged");

        // A pipeline finishing leaves `updatedAt` alone, so an equal
        // timestamp still carries news.
        let kept = store.upsert(vec![mr("1", "closed", "2026-01-01T12:00:00.900Z")]);
        assert_eq!(kept.len(), 1);
        assert_eq!(state_of(&store, "1"), "closed");

        store.upsert(vec![mr("2", "opened", NOON)]);
        assert_eq!(store.mrs().len(), 2);
    }

    #[test]
    fn an_edit_shows_over_the_server_copy_until_it_is_removed() {
        let mut store = Store::default();
        let item = ItemRef::merge_request("g/p", "1");
        store.upsert(vec![mr("1", "opened", NOON)]);

        let edit = store.add_edit(&item, Edit::State("closed"));
        assert_eq!(state_of(&store, "1"), "closed");
        assert_eq!(store.mrs.find_server(&item).unwrap().state, "opened");

        // The server's news lands underneath: the edit still shows.
        let mut renamed = mr("1", "opened", "2026-01-01T13:00:00Z");
        renamed.title = "renamed".to_string();
        store.upsert(vec![renamed]);
        let shown = store.find_mr(&item).unwrap();
        assert_eq!(
            (shown.state.as_str(), shown.title.as_str()),
            ("closed", "renamed")
        );

        store.remove_edit(edit, ItemKind::MergeRequest);
        assert_eq!(state_of(&store, "1"), "opened");
        assert_eq!(store.find_mr(&item).unwrap().title, "renamed");
    }

    #[test]
    fn removing_an_item_keeps_the_others_findable() {
        let mut store = Store::default();
        store.upsert(vec![
            mr("1", "opened", NOON),
            mr("2", "merged", NOON),
            mr("3", "closed", NOON),
        ]);

        assert!(store.remove(&ItemRef::merge_request("g/p", "1")));
        assert!(!store.remove(&ItemRef::merge_request("g/p", "1")));

        assert_eq!(store.mrs().len(), 2);
        assert_eq!(state_of(&store, "2"), "merged");
        assert_eq!(state_of(&store, "3"), "closed");
    }
}
