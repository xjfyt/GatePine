//! Durable configuration revisions and the management audit trail.
//!
//! Call these methods on a blocking worker. Forwarding never reads SQLite.
use crate::model::Config;
use anyhow::{Context, Result, ensure};
use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::{
    fmt,
    path::Path,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

pub(crate) mod audit;
mod operations;
pub use operations::{DuplicateOperation, OperationId, Receipt};

const REVISIONS: u64 = 100;
const AUDIT_EVENTS: i64 = 5_000;

pub struct History(Mutex<Connection>);

#[derive(Debug)]
pub struct Conflict {
    pub base: u64,
    pub current: u64,
}

impl fmt::Display for Conflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "配置已更新，提交基线为 {}，当前版本为 {}。请刷新后重新预览",
            self.base, self.current
        )
    }
}

impl std::error::Error for Conflict {}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

impl History {
    pub fn open(path: &Path) -> Result<Self> {
        // Create the database with owner-only permissions, also inherited by WAL files.
        #[cfg(unix)]
        if path != Path::new(":memory:") {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
                .context("打开配置库失败")?;
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut db = Connection::open_with_flags(path, flags)?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.execute_batch(
            "PRAGMA trusted_schema = OFF;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA journal_size_limit = 8388608;",
        )?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        match version {
            0 => tx.execute_batch(
                "CREATE TABLE revisions (
                    revision INTEGER PRIMARY KEY CHECK (revision > 0),
                    content TEXT NOT NULL,
                    actor TEXT NOT NULL,
                    reason TEXT NOT NULL,
                    created_at TEXT NOT NULL
                 ) STRICT;
                 CREATE TABLE audit (
                    id INTEGER PRIMARY KEY,
                    actor TEXT NOT NULL,
                    action TEXT NOT NULL,
                    detail TEXT NOT NULL,
                    created_at TEXT NOT NULL
                 ) STRICT;
                 PRAGMA user_version = 1;",
            )?,
            1 => {}
            _ => anyhow::bail!("不支持的配置数据库版本 {version}"),
        }
        tx.execute_batch("CREATE INDEX IF NOT EXISTS audit_by_time ON audit(created_at, id)")?;
        operations::initialize(&tx)?;
        tx.commit()?;
        Ok(Self(Mutex::new(db)))
    }

    fn db(&self) -> Result<MutexGuard<'_, Connection>> {
        self.0.lock().map_err(|_| anyhow::anyhow!("配置库不可用"))
    }

    pub fn current(&self) -> Result<(u64, Config)> {
        let latest: Option<(u64, String)> = self
            .db()?
            .query_row(
                "SELECT revision, content FROM revisions ORDER BY revision DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match latest {
            None => Ok((0, Config::default())),
            Some((rev, text)) => Ok((rev, decode(&text)?)),
        }
    }

    /// Revision zero is the implicit initial configuration, never a stored release.
    pub fn load(&self, revision: u64) -> Result<Config> {
        if revision == 0 {
            return Ok(Config::default());
        }
        let text: String = self
            .db()?
            .query_row(
                "SELECT content FROM revisions WHERE revision = ?1",
                [revision],
                |row| row.get(0),
            )
            .optional()?
            .context("配置版本不存在或已超出保留范围")?;
        decode(&text)
    }

    #[cfg(test)]
    fn commit(&self, base: u64, config: &Config, actor: &str, reason: &str) -> Result<u64> {
        self.commit_operation(base, config, actor, reason, None)
    }

    pub fn commit_operation(
        &self,
        base: u64,
        config: &Config,
        actor: &str,
        reason: &str,
        op: Option<&OperationId>,
    ) -> Result<u64> {
        ensure!(reason.chars().count() <= 1_024, "发布说明最多 1024 个字符");
        let content = serde_json::to_string(config)?;
        let mut db = self.db()?;
        // Acquire SQLite's writer lock before the CAS read, even with multiple
        // connections. A failed audit insert rolls back the entire publication.
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: u64 = tx.query_row(
            "SELECT COALESCE(MAX(revision), 0) FROM revisions",
            [],
            |row| row.get(0),
        )?;
        if current != base {
            return Err(Conflict { base, current }.into());
        }
        let revision = current + 1;
        let at = now();
        tx.execute(
            "INSERT INTO revisions(revision,content,actor,reason,created_at)
             VALUES (?1,?2,?3,?4,?5)",
            params![revision, content, actor, reason, at],
        )?;
        tx.execute(
            "DELETE FROM revisions WHERE revision <= ?1",
            [revision.saturating_sub(REVISIONS)],
        )?;
        let detail = format!("版本 {base} → {revision} · {reason}");
        append_event(&tx, actor, "publish", &detail, &at)?;
        if let Some(op) = op {
            operations::finish(&tx, actor, op, revision)?;
        }
        tx.commit()?;
        Ok(revision)
    }

    pub fn list(&self) -> Result<Value> {
        let db = self.db()?;
        let mut stmt = db.prepare(
            "SELECT revision, actor, reason, created_at FROM revisions ORDER BY revision DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "revision": row.get::<_,u64>(0)?,
                "actor": row.get::<_,String>(1)?,
                "reason": row.get::<_,String>(2)?,
                "createdAt": row.get::<_,String>(3)?,
            }))
        })?;
        Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
    }

    /// Callers pass safe metadata only, never passwords, tokens or configuration bodies.
    pub fn event(&self, actor: &str, action: &str, detail: &str) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        append_event(&tx, actor, action, detail, &now())?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn audit_page(
        &self,
        filter: &audit::Filter,
        pos: &mut audit::Position,
    ) -> Result<Vec<audit::Event>> {
        audit::read(self.db()?, |db| db, audit::Source::Config, filter, pos)
    }

    /// No configuration event outside the first 300 can reach the legacy
    /// merged slice. Keep descending ID order for equal timestamps.
    pub(crate) fn recent_audit(&self) -> Result<Vec<Value>> {
        self.audit_rows(
            "SELECT actor, action, detail, created_at FROM audit
                         ORDER BY created_at DESC, id DESC LIMIT 300",
        )
    }

    #[cfg(test)]
    fn audit(&self) -> Result<Vec<Value>> {
        self.audit_rows("SELECT actor, action, detail, created_at FROM audit ORDER BY id DESC")
    }

    fn audit_rows(&self, sql: &str) -> Result<Vec<Value>> {
        let db = self.db()?;
        let mut stmt = db.prepare(sql)?;
        let rows = stmt.query_map([], |row| {
            Ok(json!({
                "actor": row.get::<_,String>(0)?,
                "action": row.get::<_,String>(1)?,
                "detail": row.get::<_,String>(2)?,
                "createdAt": row.get::<_,String>(3)?,
            }))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

fn decode(text: &str) -> Result<Config> {
    // Keep values from invalid JSON out of errors forwarded to the admin API.
    serde_json::from_str(text).map_err(|_| anyhow::anyhow!("配置版本损坏或与当前程序不兼容"))
}

fn append_event(
    db: &rusqlite::Transaction<'_>,
    actor: &str,
    action: &str,
    detail: &str,
    at: &str,
) -> Result<()> {
    ensure!(
        !actor.trim().is_empty()
            && actor.len() <= 512
            && !action.trim().is_empty()
            && action.len() <= 128
            && detail.len() <= 8192,
        "审计记录字段无效"
    );
    db.execute(
        "INSERT INTO audit(actor,action,detail,created_at) VALUES (?1,?2,?3,?4)",
        params![actor, action, detail, at],
    )?;
    db.execute(
        "DELETE FROM audit WHERE id <= ?1",
        [db.last_insert_rowid() - AUDIT_EVENTS],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
