//! Bounded, single-account demonstration. One point per completed HTTP 2xx.
//! No money, external accounts, response bodies, or per-token prices.
#![forbid(unsafe_code)]

#[path = "credits/inspect.rs"]
mod inspect;

use gatepine_plugin_sdk::{
    Authorize, Capabilities, Credential, Decision, Finish, Plugin, ReportMode,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use std::{
    env, fs, io,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;

const RULE: &str = "http-2xx-v1";
const APP: i64 = 0x47504331; // GPC1
const LIMIT: i64 = 4096;
const BYTES: i64 = 16 * 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid credit ledger or event")
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))
}

fn now_ms() -> io::Result<i64> {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis();
    i64::try_from(ms).map_err(|_| invalid())
}

#[derive(PartialEq, Eq)]
enum Access {
    Create,
    Serve,
    Inspect,
}

fn connect(file: &Path, access: Access) -> io::Result<Connection> {
    let parent = file
        .parent()
        .filter(|p| p.is_absolute())
        .ok_or_else(invalid)?;
    let dir = parent.symlink_metadata()?;
    if !dir.is_dir() || dir.mode() & 0o777 != 0o700 {
        return Err(io::Error::other("use a private database directory (0700)"));
    }
    // Restart must never silently replenish a missing ledger.
    if access == Access::Create {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(file)?;
    }
    let meta = file.symlink_metadata()?;
    if !meta.is_file() || meta.len() > BYTES as u64 {
        return Err(invalid());
    }
    let flags = if access == Access::Inspect {
        // SQLite can create -shm and -wal even on a read-only open of a WAL
        // database. The demo uses a rollback journal only. Reject any other
        // header format before SQLite opens the file, then verify APP below.
        let mut header = [0_u8; 20];
        fs::File::open(file)?.read_exact(&mut header)?;
        if &header[..16] != b"SQLite format 3\0" || header[18..] != [1, 1] {
            return Err(invalid());
        }
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let db = Connection::open_with_flags(file, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)
        .map_err(io::Error::other)?;
    db.busy_timeout(Duration::from_millis(150))
        .map_err(io::Error::other)?;
    let number = |sql: &str| {
        db.query_row(sql, [], |r| r.get::<_, i64>(0))
            .map_err(io::Error::other)
    };
    if access != Access::Create && number("PRAGMA application_id")? != APP {
        return Err(invalid());
    }
    if access == Access::Inspect {
        return Ok(db);
    }
    let pages = BYTES / number("PRAGMA page_size")?;
    if number(&format!("PRAGMA max_page_count={pages}"))? != pages {
        return Err(invalid());
    }
    db.execute_batch(
        "PRAGMA journal_mode=DELETE; PRAGMA synchronous=EXTRA;
                      PRAGMA cache_size=-256;",
    )
    .map_err(io::Error::other)?;
    Ok(db)
}

fn initialize(file: &Path, scope: &str, owner: &str, quota: i64, ttl: i64) -> io::Result<()> {
    if !valid_id(scope)
        || !valid_id(owner)
        || !(1..=LIMIT).contains(&quota)
        || !(1..=86_400).contains(&ttl)
    {
        return Err(invalid());
    }
    let mut db = connect(file, Access::Create)?;
    let tx = db.transaction().map_err(io::Error::other)?;
    tx.pragma_update(None, "application_id", APP)
        .map_err(io::Error::other)?;
    tx.execute_batch(
        "CREATE TABLE account (
           id INTEGER PRIMARY KEY CHECK(id=1), rule TEXT NOT NULL,
           scope TEXT NOT NULL, owner TEXT NOT NULL, quota INTEGER NOT NULL,
           ttl_ms INTEGER NOT NULL, last_ms INTEGER NOT NULL
         ) STRICT;
         CREATE TABLE calls (
           request_id TEXT PRIMARY KEY NOT NULL, revision TEXT NOT NULL,
           policy TEXT NOT NULL, route TEXT NOT NULL, method TEXT NOT NULL,
           started_ms INTEGER NOT NULL, deadline_ms INTEGER NOT NULL,
           state TEXT NOT NULL CHECK(state IN ('held','spent','released','expired','limited')),
           status INTEGER, details TEXT, reported_ms INTEGER
         ) STRICT;
         CREATE INDEX states ON calls(state,deadline_ms);",
    )
    .map_err(io::Error::other)?;
    tx.execute(
        "INSERT INTO account VALUES(1,?1,?2,?3,?4,?5,?6)",
        params![RULE, scope, owner, quota, ttl * 1000, now_ms()?],
    )
    .map_err(io::Error::other)?;
    tx.commit().map_err(io::Error::other)
}

#[derive(Clone)]
struct Credits(Arc<Mutex<Connection>>);

struct Grant {
    id: String,
    revision: String,
    policy: String,
    route: String,
    method: String,
    scope: Option<String>,
    owner: Option<String>,
}

enum Operation {
    Grant(Grant),
    Finish(Finish),
    Sweep,
}

impl Credits {
    fn open(path: &Path) -> io::Result<Self> {
        let mut db = connect(path, Access::Serve)?;
        transaction(&mut db, Operation::Sweep, now_ms)?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }

    async fn apply(&self, action: Operation) -> io::Result<Decision> {
        // Acquire before spawning. Even on cancellation only one blocking
        // transaction can remain alive per plugin process.
        let mut db = self.0.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || transaction(&mut db, action, now_ms))
            .await
            .map_err(io::Error::other)?
    }

    async fn sweep(&self) {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            // Every business transaction rechecks expiry on its own.
            let _ = self.apply(Operation::Sweep).await;
        }
    }
}

struct Account {
    scope: String,
    owner: String,
    quota: i64,
    ttl: i64,
    last: i64,
}

fn account(db: &Connection) -> io::Result<Account> {
    let (rule, scope, owner, quota, ttl, last): (String, String, String, i64, i64, i64) = db
        .query_row(
            "SELECT rule,scope,owner,quota,ttl_ms,last_ms FROM account WHERE id=1",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .map_err(io::Error::other)?;
    if rule != RULE
        || !(1..=LIMIT).contains(&quota)
        || !(1_000..=86_400_000).contains(&ttl)
        || !valid_id(&scope)
        || !valid_id(&owner)
        || last < 0
    {
        return Err(invalid());
    }
    Ok(Account {
        scope,
        owner,
        quota,
        ttl,
        last,
    })
}

fn transaction(
    db: &mut Connection,
    action: Operation,
    clock: impl FnOnce() -> io::Result<i64>,
) -> io::Result<Decision> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(io::Error::other)?;
    let now = clock()?;
    let Account {
        scope,
        owner,
        quota,
        ttl,
        last,
    } = account(&tx)?;
    // A clock rollback can otherwise revive a hold whose true expiry is
    // unknowable. Retire all pending holds and stop admitting until recovery.
    let rollback = now < last;
    let retired = tx
        .execute(
            "UPDATE calls SET state='expired' WHERE state='held' AND deadline_ms<=?1",
            [if rollback { i64::MAX } else { now }],
        )
        .map_err(io::Error::other)?;
    let tick = matches!(action, Operation::Sweep);
    if !rollback
        && (!tick
            || retired != 0
            || tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM calls WHERE state='held')",
                    [],
                    |r| r.get::<_, bool>(0),
                )
                .map_err(io::Error::other)?)
    {
        tx.execute("UPDATE account SET last_ms=?1", [now])
            .map_err(io::Error::other)?;
    }
    // Persist expiry even if the incoming identity or event is invalid.
    let decision = match action {
        Operation::Sweep => Ok(Decision::Allow),
        Operation::Grant(_) if rollback => Err(io::Error::other("clock moved backwards")),
        Operation::Grant(grant) => {
            if grant.scope.as_ref() != Some(&scope) || grant.owner.as_ref() != Some(&owner) {
                Ok(Decision::Forbidden)
            } else {
                reserve(&tx, grant, now, ttl, quota)
            }
        }
        Operation::Finish(report) => {
            if report.consumer_policy.as_ref() != Some(&scope)
                || report.consumer.as_ref() != Some(&owner)
            {
                Err(invalid())
            } else {
                settle(&tx, report, now.max(last))
            }
        }
    };
    tx.commit().map_err(io::Error::other)?;
    decision
}

fn reserve(db: &Connection, g: Grant, now: i64, ttl: i64, quota: i64) -> io::Result<Decision> {
    let existing: Option<(String, bool)> = db
        .query_row(
            "SELECT state, revision=?2 AND policy=?3 AND route=?4 AND method=?5
         FROM calls WHERE request_id=?1",
            params![g.id, g.revision, g.policy, g.route, g.method],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(io::Error::other)?;
    if let Some((state, same)) = existing {
        return Ok(match (same, state.as_str()) {
            (true, "held") => Decision::Allow,
            (true, "limited") => Decision::Limited,
            _ => Decision::Forbidden,
        });
    }
    // Never prune the de-duplication history to make room for more traffic.
    let (rows, occupied): (i64, i64) = db
        .query_row(
            "SELECT count(*), count(*) FILTER (WHERE state IN ('held','spent')) FROM calls",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(io::Error::other)?;
    if rows >= LIMIT {
        return Err(io::Error::other("credit ledger full"));
    }
    let limited = occupied >= quota;
    let state = if limited { "limited" } else { "held" };
    db.execute(
        "INSERT INTO calls(request_id,revision,policy,route,method,started_ms,deadline_ms,state)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
        params![
            g.id,
            g.revision,
            g.policy,
            g.route,
            g.method,
            now,
            now.checked_add(ttl).ok_or_else(invalid)?,
            state
        ],
    )
    .map_err(io::Error::other)?;
    Ok(if limited {
        Decision::Limited
    } else {
        Decision::Allow
    })
}

fn settle(db: &Connection, r: Finish, now: i64) -> io::Result<Decision> {
    if !(100..=599).contains(&r.status) {
        return Err(invalid());
    }
    // Canonical decimal strings preserve u64::MAX and distinguish no usage
    // from explicitly reported zero. No raw headers or payload are recorded.
    let details = format!(
        "{}:{}:{}",
        r.bytes_in,
        r.bytes_out,
        r.usage.map_or_else(
            || "-".into(),
            |u| format!("{}:{}", u.input_tokens, u.output_tokens)
        )
    );
    let state = if (200..300).contains(&r.status) {
        "spent"
    } else {
        "released"
    };
    let count = db
        .execute(
            "UPDATE calls SET state=CASE WHEN state='held' THEN ?5 ELSE state END,
                          status=?6, details=?7, reported_ms=coalesce(reported_ms,?8)
         WHERE request_id=?1 AND revision=?2 AND policy=?3 AND route=?4
           AND ((state IN ('held','expired') AND status IS NULL) OR (status=?6 AND details=?7))",
            params![
                r.request_id.to_string(),
                r.revision.to_string(),
                r.policy,
                r.route,
                state,
                r.status,
                details,
                now
            ],
        )
        .map_err(io::Error::other)?;
    if count != 1 {
        return Err(invalid());
    }
    Ok(Decision::Allow)
}

impl Plugin for Credits {
    const CAPABILITIES: Option<Capabilities> = Some(Capabilities {
        credential: Credential::None,
        requires_consumer: true,
        report: ReportMode::Required,
    });

    async fn authorize(&self, r: &Authorize) -> io::Result<Decision> {
        if !r.report
            || r.bearer.is_some()
            || !valid_id(&r.policy)
            || !valid_id(&r.route)
            || !(1..=32).contains(&r.method.len())
        {
            return Err(invalid());
        }
        self.apply(Operation::Grant(Grant {
            id: r.request_id.to_string(),
            revision: r.revision.to_string(),
            policy: r.policy.clone(),
            route: r.route.clone(),
            method: r.method.clone(),
            scope: r.consumer_policy.clone(),
            owner: r.consumer.clone(),
        }))
        .await
    }

    async fn finish(&self, r: Finish) -> io::Result<()> {
        self.apply(Operation::Finish(r)).await.map(|_| ())
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let args = env::args_os()
        .skip(1)
        .map(|arg| arg.into_string().map_err(|_| invalid()))
        .collect::<io::Result<Vec<_>>>()?;
    match args.as_slice() {
        [cmd, rest @ ..] if cmd == "inspect" => inspect::run(rest),
        [cmd, path, scope, owner, quota, ttl] if cmd == "init" => initialize(
            Path::new(path),
            scope,
            owner,
            quota.parse().map_err(|_| invalid())?,
            ttl.parse().map_err(|_| invalid())?,
        ),
        [socket, path] => {
            let plugin = Credits::open(Path::new(path))?;
            tokio::select! {
                result = gatepine_plugin_examples::run(Path::new(socket), plugin.clone()) => result,
                _ = plugin.sweep() => unreachable!(),
            }
        }
        _ => Err(io::Error::other(
            "usage: gatepine-credits init <database> <consumer-policy> <consumer> <points> <seconds> | gatepine-credits inspect <database> [request-id] | gatepine-credits <socket> <database>",
        )),
    }
}

#[cfg(test)]
#[path = "credits/tests.rs"]
mod tests;
