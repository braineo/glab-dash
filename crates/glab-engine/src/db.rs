use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde::{Serialize, de::DeserializeOwned};

use glab_core::domain::{Item, ItemKind, ItemRef};

const SCHEMA_VERSION: u32 = 6;

pub(crate) struct Db {
    conn: Connection,
    /// Held, never read: the lock goes when the file closes.
    _lock: Option<std::fs::File>,
}

fn kind_name(kind: ItemKind) -> &'static str {
    match kind {
        ItemKind::Issue => "issue",
        ItemKind::MergeRequest => "merge_request",
    }
}

impl Db {
    /// Creates `~/.cache/glab-dash/data.db` when it does not exist.
    pub fn open() -> Result<Self> {
        let path: PathBuf = dirs::cache_dir()
            .map(|d| d.join("glab-dash").join("data.db"))
            .context("could not determine cache directory")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Two processes would each sync into their own copy of the store and
        // write over the other's rows.
        let lock = std::fs::File::create(path.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|e| anyhow::anyhow!("another glab-dash is using {}: {e}", path.display()))?;

        let conn = Connection::open(&path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        Self::migrate(conn, Some(lock))
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        Self::migrate(Connection::open_in_memory()?, None)
    }

    fn migrate(conn: Connection, lock: Option<std::fs::File>) -> Result<Self> {
        let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS items (
                 kind         TEXT NOT NULL,
                 project_path TEXT NOT NULL,
                 iid          TEXT NOT NULL,
                 data         TEXT NOT NULL,
                 PRIMARY KEY (kind, project_path, iid)
             );
             CREATE TABLE IF NOT EXISTS kv (
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )?;
        // Version 5 kept a table per kind with the same JSON in `data`.  Its
        // closed-walk progress is a watermark per walk already; the single
        // refresh cursor has no successor.
        if version == 5 {
            conn.execute_batch(
                "INSERT OR REPLACE INTO items
                     SELECT 'issue', project_path, iid, data FROM issues;
                 INSERT OR REPLACE INTO items
                     SELECT 'merge_request', project_path, iid, data FROM merge_requests;
                 UPDATE OR REPLACE kv SET key = 'walks' WHERE key = 'closed_walk_syncs';",
            )?;
        }
        if version < SCHEMA_VERSION {
            conn.execute_batch(
                "DROP TABLE IF EXISTS issues;
                 DROP TABLE IF EXISTS merge_requests;
                 DROP TABLE IF EXISTS labels;
                 DROP TABLE IF EXISTS iterations;
                 DROP TABLE IF EXISTS work_item_statuses;
                 DELETE FROM kv WHERE key IN
                     ('last_fetched_at', 'closed_walk_syncs', 'unplanned_work_dates');",
            )?;
        }
        conn.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(Self { conn, _lock: lock })
    }

    /// A row whose JSON no longer matches the type is logged and skipped.
    pub fn load_items<T: DeserializeOwned>(&self, kind: ItemKind) -> Result<Vec<T>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT data FROM items WHERE kind = ?1")?;
        let rows = stmt.query_map(params![kind_name(kind)], |row| row.get::<_, String>(0))?;
        let mut items = Vec::new();
        for row in rows {
            match serde_json::from_str(&row?) {
                Ok(item) => items.push(item),
                Err(e) => tracing::warn!(error = %e, "stored item no longer readable, skipped"),
            }
        }
        Ok(items)
    }

    pub fn upsert_items<T: Item + Serialize>(&self, items: &[Arc<T>]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO items (kind, project_path, iid, data)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for item in items {
                stmt.execute(params![
                    kind_name(item.kind()),
                    item.project_path(),
                    item.iid(),
                    serde_json::to_string(item.as_ref())?,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_item(&self, item: &ItemRef) -> Result<()> {
        self.conn.execute(
            "DELETE FROM items WHERE kind = ?1 AND project_path = ?2 AND iid = ?3",
            params![kind_name(item.kind), item.project, item.iid],
        )?;
        Ok(())
    }

    pub fn set_kv<T: Serialize + ?Sized>(&self, key: &str, value: &T) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }

    /// `None` as well for a value that no longer matches the type.
    pub fn get_kv<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT value FROM kv WHERE key = ?1")?;
        let mut rows = stmt.query_map(params![key], |row| row.get::<_, String>(0))?;
        Ok(match rows.next() {
            Some(json) => serde_json::from_str(&json?).ok(),
            None => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glab_core::domain::{Issue, MergeRequest};

    #[test]
    fn a_version_5_database_keeps_its_items_and_walk_progress() {
        let conn = Connection::open_in_memory().unwrap();
        let issue = serde_json::to_string(&Issue {
            iid: "7".into(),
            reference: "g/p#7".into(),
            ..Default::default()
        })
        .unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE issues (id TEXT PRIMARY KEY, iid TEXT, project_path TEXT, data TEXT);
             CREATE TABLE merge_requests (id TEXT PRIMARY KEY, iid TEXT, project_path TEXT, data TEXT);
             CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO issues VALUES ('1', '7', 'g/p', '{issue}');
             INSERT INTO merge_requests VALUES ('2', '9', 'g/p', '{{}}');
             INSERT INTO kv VALUES ('closed_walk_syncs', '[1]'), ('last_fetched_at', '5'), ('theme', '\"nord\"');
             PRAGMA user_version = 5;"
        ))
        .unwrap();

        let db = Db::migrate(conn, None).unwrap();

        let issues: Vec<Issue> = db.load_items(ItemKind::Issue).unwrap();
        assert_eq!(issues[0].reference, "g/p#7");
        let unreadable: Vec<MergeRequest> = db.load_items(ItemKind::MergeRequest).unwrap();
        assert!(
            unreadable.is_empty(),
            "a row that does not parse is skipped"
        );
        assert_eq!(db.get_kv::<Vec<u8>>("walks").unwrap(), Some(vec![1]));
        assert_eq!(db.get_kv::<u64>("last_fetched_at").unwrap(), None);
        assert_eq!(
            db.get_kv::<String>("theme").unwrap().as_deref(),
            Some("nord")
        );
    }
}
