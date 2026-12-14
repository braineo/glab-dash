use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use serde::{Serialize, de::DeserializeOwned};

use glab_core::domain::{
    Issue, Item, ItemKind, ItemRef, Iteration, MergeRequest, ProjectLabel, WorkItemStatus,
};

const SCHEMA_VERSION: u32 = 5;

pub struct Db {
    conn: Connection,
    /// Held, never read: the lock goes when the file closes.
    _lock: Option<std::fs::File>,
}

fn db_path() -> Option<PathBuf> {
    dirs::cache_dir().map(|d| d.join("glab-dash").join("data.db"))
}

impl Db {
    /// Creates `~/.cache/glab-dash/data.db` when it does not exist.
    pub fn open() -> Result<Self> {
        let path = db_path().context("could not determine cache directory")?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Two processes would each merge fetches into their own copy of the
        // lists and write over the other's rows.
        let lock = std::fs::File::create(path.with_extension("lock"))?;
        lock.try_lock()
            .map_err(|e| anyhow::anyhow!("another glab-dash is using {}: {e}", path.display()))?;

        let conn = Connection::open(&path)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;

        let db = Self {
            conn,
            _lock: Some(lock),
        };
        db.migrate()?;
        Ok(db)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let db = Self { conn, _lock: None };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&self) -> Result<()> {
        let version: u32 = self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?;

        if version < 1 {
            self.conn.execute_batch(
                "
                CREATE TABLE IF NOT EXISTS issues (
                    id           TEXT PRIMARY KEY,
                    iid          TEXT NOT NULL,
                    project_path TEXT NOT NULL,
                    state        TEXT NOT NULL,
                    updated_at   TEXT NOT NULL,
                    data         TEXT NOT NULL,
                    UNIQUE(project_path, iid)
                );
                CREATE INDEX IF NOT EXISTS idx_issues_state ON issues(state);
                CREATE INDEX IF NOT EXISTS idx_issues_updated ON issues(updated_at);

                CREATE TABLE IF NOT EXISTS merge_requests (
                    id           TEXT PRIMARY KEY,
                    iid          TEXT NOT NULL,
                    project_path TEXT NOT NULL,
                    state        TEXT NOT NULL,
                    updated_at   TEXT NOT NULL,
                    data         TEXT NOT NULL,
                    UNIQUE(project_path, iid)
                );
                CREATE INDEX IF NOT EXISTS idx_mrs_state ON merge_requests(state);

                CREATE TABLE IF NOT EXISTS labels (
                    id   INTEGER PRIMARY KEY,
                    data TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS iterations (
                    id   TEXT PRIMARY KEY,
                    data TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS work_item_statuses (
                    project_path TEXT PRIMARY KEY,
                    data         TEXT NOT NULL
                );

                CREATE TABLE IF NOT EXISTS kv (
                    key   TEXT PRIMARY KEY,
                    value TEXT NOT NULL
                );
                ",
            )?;
        }

        if version < 2 {
            self.conn.execute_batch(
                "ALTER TABLE issues ADD COLUMN closed_at TEXT;
                 CREATE INDEX IF NOT EXISTS idx_issues_closed ON issues(closed_at);",
            )?;
        }

        if version < 3 {
            // The cached MergeRequest JSON gained `detailedMergeStatus`; drop
            // the rows and the fetch timestamp so the next fetch is full.
            self.conn.execute_batch(
                "DELETE FROM merge_requests;
                 DELETE FROM kv WHERE key = 'last_fetched_at';",
            )?;
        }

        if version < 4 {
            self.conn.execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_issues_closed_iteration
                 ON issues(json_extract(data, '$.iteration.id')) WHERE state = 'closed';",
            )?;
        }

        if version < 5 {
            // Issues are filtered in memory now; nothing queries by these.
            self.conn.execute_batch(
                "DROP INDEX IF EXISTS idx_issues_closed;
                 DROP INDEX IF EXISTS idx_issues_closed_iteration;",
            )?;
        }

        self.conn
            .pragma_update(None, "user_version", SCHEMA_VERSION)?;
        Ok(())
    }

    pub fn upsert_issues(&self, issues: &[Issue]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO issues (id, iid, project_path, state, updated_at, closed_at, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for item in issues {
                let data = serde_json::to_string(item).context("serialize Issue")?;
                stmt.execute(params![
                    item.id,
                    item.iid,
                    item.project_path(),
                    item.state,
                    item.updated_at.to_rfc3339(),
                    item.closed_at.map(|dt| dt.to_rfc3339()),
                    data,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_mrs(&self, mrs: &[MergeRequest]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO merge_requests (id, iid, project_path, state, updated_at, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for item in mrs {
                let data = serde_json::to_string(item).context("serialize MergeRequest")?;
                stmt.execute(params![
                    item.id,
                    item.iid,
                    item.project_path(),
                    item.state,
                    item.updated_at.to_rfc3339(),
                    data,
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn delete_item(&self, item: &ItemRef) -> Result<()> {
        let table = match item.kind {
            ItemKind::Issue => "issues",
            ItemKind::MergeRequest => "merge_requests",
        };
        self.conn.execute(
            &format!("DELETE FROM {table} WHERE project_path = ?1 AND iid = ?2"),
            params![item.project, item.iid],
        )?;
        Ok(())
    }

    pub fn upsert_labels(&self, labels: &[ProjectLabel]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt =
                tx.prepare_cached("INSERT OR REPLACE INTO labels (id, data) VALUES (?1, ?2)")?;
            for label in labels {
                let data = serde_json::to_string(label).context("serialize ProjectLabel")?;
                stmt.execute(params![i64::try_from(label.id)?, data])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upsert_iterations(&self, iters: &[Iteration]) -> Result<()> {
        let tx = self.conn.unchecked_transaction()?;
        {
            // Each fetch is one group's full cadence, and a team switch
            // changes groups.
            tx.execute("DELETE FROM iterations", [])?;
            let mut stmt =
                tx.prepare_cached("INSERT OR REPLACE INTO iterations (id, data) VALUES (?1, ?2)")?;
            for iter in iters {
                let data = serde_json::to_string(iter).context("serialize Iteration")?;
                stmt.execute(params![iter.id, data])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_work_item_statuses(&self, project: &str, statuses: &[WorkItemStatus]) -> Result<()> {
        let data = serde_json::to_string(statuses)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO work_item_statuses (project_path, data) VALUES (?1, ?2)",
            params![project, data],
        )?;
        Ok(())
    }

    fn load<T: DeserializeOwned>(
        &self,
        sql: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<T>> {
        let mut stmt = self.conn.prepare_cached(sql)?;
        parse_rows(sql, stmt.query_map(params, |row| row.get(0))?)
    }

    pub fn load_issues(&self) -> Result<Vec<Issue>> {
        self.load("SELECT data FROM issues", [])
    }

    pub fn load_mrs(&self) -> Result<Vec<MergeRequest>> {
        self.load("SELECT data FROM merge_requests", [])
    }

    pub fn load_labels(&self) -> Result<Vec<ProjectLabel>> {
        self.load("SELECT data FROM labels", [])
    }

    pub fn load_iterations(&self) -> Result<Vec<Iteration>> {
        self.load("SELECT data FROM iterations", [])
    }

    pub fn load_work_item_statuses(&self) -> Result<HashMap<String, Vec<WorkItemStatus>>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT project_path, data FROM work_item_statuses")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (project, json) = row?;
            if let Ok(statuses) = serde_json::from_str(&json) {
                map.insert(project, statuses);
            }
        }
        Ok(map)
    }

    pub fn set_kv<T: Serialize>(&self, key: &str, value: &T) -> Result<()> {
        let json = serde_json::to_string(value)?;
        self.conn.execute(
            "INSERT OR REPLACE INTO kv (key, value) VALUES (?1, ?2)",
            params![key, json],
        )?;
        Ok(())
    }

    pub fn get_kv<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT value FROM kv WHERE key = ?1")?;
        let mut rows = stmt.query_map(params![key], |row| row.get::<_, String>(0))?;
        if let Some(row) = rows.next() {
            let json = row?;
            Ok(serde_json::from_str(&json).ok())
        } else {
            Ok(None)
        }
    }
}

/// A row whose JSON no longer matches the type is logged and skipped.
fn parse_rows<T: DeserializeOwned>(
    sql: &str,
    rows: impl Iterator<Item = rusqlite::Result<String>>,
) -> Result<Vec<T>> {
    let mut items = Vec::new();
    for row in rows {
        let json = row?;
        match serde_json::from_str(&json) {
            Ok(item) => items.push(item),
            Err(e) => tracing::warn!(sql, error = %e, "cached row no longer readable, skipped"),
        }
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use glab_core::domain::{Issue, MergeRequest};

    fn make_issue(id: u64, state: &str) -> Issue {
        Issue {
            id: id.to_string(),
            iid: id.to_string(),
            title: format!("Issue {id}"),
            state: state.to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            closed_at: if state == "closed" {
                Some(Utc::now())
            } else {
                None
            },
            reference: format!("test/project#{id}"),
            ..Default::default()
        }
    }

    fn make_mr(id: u64, state: &str) -> MergeRequest {
        MergeRequest {
            id: id.to_string(),
            iid: id.to_string(),
            title: format!("MR {id}"),
            state: state.to_string(),
            created_at: Utc::now(),
            updated_at: Utc::now(),
            source_branch: "feature".to_string(),
            target_branch: "main".to_string(),
            reference: format!("test/project!{id}"),
            ..Default::default()
        }
    }

    #[test]
    fn test_issue_round_trip() {
        let db = Db::open_in_memory().unwrap();
        let issues = vec![make_issue(1, "opened"), make_issue(2, "closed")];
        db.upsert_issues(&issues).unwrap();

        let all = db.load_issues().unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn an_unreadable_cached_row_is_skipped_not_fatal() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_mrs(&[make_mr(1, "opened")]).unwrap();
        db.conn
            .execute(
                "INSERT INTO merge_requests (id, iid, project_path, state, updated_at, data)
                 VALUES ('99', '99', 'test/project', 'opened', '2026-01-01T00:00:00+00:00', '{}')",
                [],
            )
            .unwrap();

        let mrs = db.load_mrs().unwrap();
        assert_eq!(mrs.len(), 1);
        assert_eq!(mrs[0].id, "1");
    }

    #[test]
    fn test_mr_round_trip() {
        let db = Db::open_in_memory().unwrap();
        let mrs = vec![make_mr(1, "opened"), make_mr(2, "merged")];
        db.upsert_mrs(&mrs).unwrap();

        let all = db.load_mrs().unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn delete_item_drops_only_that_kind_and_iid() {
        let db = Db::open_in_memory().unwrap();
        db.upsert_issues(&[make_issue(1, "opened"), make_issue(2, "opened")])
            .unwrap();
        db.upsert_mrs(&[make_mr(1, "opened")]).unwrap();

        db.delete_item(&ItemRef::issue("test/project", "1"))
            .unwrap();

        let issues = db.load_issues().unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].iid, "2");
        assert_eq!(db.load_mrs().unwrap().len(), 1);
    }

    #[test]
    fn test_upsert_replaces() {
        let db = Db::open_in_memory().unwrap();
        let mut issue = make_issue(1, "opened");
        db.upsert_issues(&[issue.clone()]).unwrap();

        issue.state = "closed".to_string();
        db.upsert_issues(&[issue]).unwrap();

        let all = db.load_issues().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].state, "closed");
    }

    #[test]
    fn test_kv_round_trip() {
        let db = Db::open_in_memory().unwrap();

        let usage: HashMap<String, u32> = [("bug".to_string(), 5), ("feature".to_string(), 3)]
            .into_iter()
            .collect();
        db.set_kv("label_usage", &usage).unwrap();

        let loaded: Option<HashMap<String, u32>> = db.get_kv("label_usage").unwrap();
        assert_eq!(loaded.unwrap(), usage);
    }

    #[test]
    fn test_kv_missing_key() {
        let db = Db::open_in_memory().unwrap();
        let val: Option<String> = db.get_kv("nonexistent").unwrap();
        assert!(val.is_none());
    }

    #[test]
    fn test_work_item_statuses_round_trip() {
        let db = Db::open_in_memory().unwrap();
        let statuses = vec![WorkItemStatus {
            id: "1".to_string(),
            name: "Done".to_string(),
            position: Some(1),
            category: Some("done".to_string()),
        }];
        db.set_work_item_statuses("test/project", &statuses)
            .unwrap();

        let loaded = db.load_work_item_statuses().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded["test/project"][0].name, "Done");
    }

    #[test]
    fn test_labels_round_trip() {
        let db = Db::open_in_memory().unwrap();
        let labels = vec![ProjectLabel {
            id: 1,
            name: "bug".to_string(),
            color: Some("#ff0000".to_string()),
        }];
        db.upsert_labels(&labels).unwrap();

        let loaded = db.load_labels().unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].name, "bug");
    }
}
