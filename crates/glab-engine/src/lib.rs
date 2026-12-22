//! A local replica of the GitLab items the configured teams care about.  It
//! syncs itself, and shows an edit at once while the server is asked.
//!
//! An [`Engine`] is a handle: clone it freely.  [`Engine::read`] gives the
//! data, [`Engine::subscribe`] says when it changed, and every other call
//! returns its own `Result`.  The engine does its work on the tokio runtime
//! it was opened with, so its futures can be awaited from any executor.

#![expect(
    dead_code,
    reason = "sync and the mutations arrive in the next commits"
)]

mod db;
mod store;

use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard};

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use tokio::runtime::Handle;
use tokio::sync::watch;

use glab_api::GitLabClient;
use glab_config::Config;
use glab_core::domain::{Issue, ItemKind, ItemRef, MergeRequest};

use db::Db;
use store::Synced;
pub use store::{Revisions, Store, SyncStatus};

const META: &str = "meta";
const POISONED: &str = "no holder panics";

#[derive(Clone)]
pub struct Engine(Arc<Inner>);

struct Inner {
    config: Config,
    client: GitLabClient,
    rt: Handle,
    store: RwLock<Store>,
    /// Held across a store write and the SQLite write that follows it, so
    /// two writers cannot store their copies in the other order.
    db: Mutex<Db>,
    changed: watch::Sender<u64>,
}

impl Engine {
    /// Loads what the last run stored.  A config with no `me` gets the
    /// token's owner.
    pub async fn open(mut config: Config, rt: Handle) -> Result<Self> {
        let client = GitLabClient::new(&config.gitlab_url, &config.token)
            .context("Failed to create GitLab client")?;
        if config.me.is_empty() {
            let asking = client.clone();
            let user = rt
                .spawn(async move { asking.get_authenticated_user().await })
                .await?
                .context("`me` is not set, and asking GitLab who owns the token failed")?;
            let username = user.get("username").and_then(|v| v.as_str());
            config.me = username
                .context("no username in GitLab's answer")?
                .to_string();
        }
        let db = Db::open().context("Failed to open database")?;
        Self::build(config, client, db, rt)
    }

    fn build(config: Config, client: GitLabClient, db: Db, rt: Handle) -> Result<Self> {
        let mut store = Store::default();
        store.upsert(db.load_items::<Issue>(ItemKind::Issue)?);
        store.upsert(db.load_items::<MergeRequest>(ItemKind::MergeRequest)?);
        if let Some(meta) = db.get_kv(META)? {
            store.set_meta(meta);
        }
        Ok(Self(Arc::new(Inner {
            config,
            client,
            rt,
            store: RwLock::new(store),
            db: Mutex::new(db),
            changed: watch::Sender::new(0),
        })))
    }

    /// Not to be held across an `await`: every write waits for it.
    pub fn read(&self) -> RwLockReadGuard<'_, Store> {
        self.0.store.read().expect(POISONED)
    }

    /// Moves after every change to the store.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.changed.subscribe()
    }

    pub fn config(&self) -> &Config {
        &self.0.config
    }

    /// A setting of the host's own, kept beside the data.
    pub fn get_pref<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.db().get_kv(key).ok().flatten()
    }

    pub fn set_pref<T: Serialize + ?Sized>(&self, key: &str, value: &T) {
        log_failure("pref", self.db().set_kv(key, value));
    }

    fn db(&self) -> MutexGuard<'_, Db> {
        self.0.db.lock().expect(POISONED)
    }

    /// Changes the store, then tells the subscribers.
    fn write<R>(&self, change: impl FnOnce(&mut Store) -> R) -> R {
        let out = change(&mut self.0.store.write().expect(POISONED));
        self.0.changed.send_modify(|n| *n += 1);
        out
    }

    fn upsert<T: Synced>(&self, fetched: Vec<T>) {
        if fetched.is_empty() {
            return;
        }
        let db = self.db();
        let kept = self.write(|store| store.upsert(fetched));
        log_failure("items", db.upsert_items(&kept));
    }

    fn remove(&self, item: &ItemRef) {
        let db = self.db();
        if self.write(|store| store.remove(item)) {
            log_failure("item", db.delete_item(item));
            tracing::info!(item = item.reference(), "gone from GitLab, removed");
        }
    }

    /// For a change to labels, iterations, statuses or iteration dates.
    fn write_meta(&self, change: impl FnOnce(&mut Store)) {
        let db = self.db();
        self.write(change);
        log_failure(META, db.set_kv(META, self.read().meta()));
    }
}

/// The store in memory stays right; what is lost is read again from GitLab
/// by the next run.
fn log_failure(what: &str, written: Result<()>) {
    if let Err(e) = written {
        tracing::warn!(what, error = format!("{e:#}"), "not stored");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::Edit;

    fn engine() -> Engine {
        let config: Config = serde_json::from_value(serde_json::json!({
            "gitlab_url": "http://localhost:0", "token": "t", "me": "me",
        }))
        .unwrap();
        let client = GitLabClient::new(&config.gitlab_url, &config.token).unwrap();
        let rt = tokio::runtime::Runtime::new().unwrap();
        Engine::build(
            config,
            client,
            Db::open_in_memory().unwrap(),
            rt.handle().clone(),
        )
        .unwrap()
    }

    #[test]
    fn an_edit_is_shown_and_never_stored() {
        let engine = engine();
        let item = ItemRef::issue("g/p", "7");
        engine.upsert(vec![Issue {
            iid: "7".into(),
            reference: "g/p#7".into(),
            state: "opened".into(),
            ..Default::default()
        }]);
        let ticks = *engine.subscribe().borrow();

        engine.write(|store| store.add_edit(&item, Edit::State("closed")));

        assert_eq!(engine.read().find_issue(&item).unwrap().state, "closed");
        assert_eq!(*engine.subscribe().borrow(), ticks + 1);
        let stored: Vec<Issue> = engine.db().load_items(ItemKind::Issue).unwrap();
        assert_eq!(stored[0].state, "opened");

        engine.remove(&item);
        assert!(engine.read().issues().is_empty());
        let stored: Vec<Issue> = engine.db().load_items(ItemKind::Issue).unwrap();
        assert!(stored.is_empty());
    }
}
