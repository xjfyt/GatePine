//! Bounded, read-only scans for the combined audit timeline.
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, named_params};
use serde::{Deserialize, Serialize};
use std::{sync::MutexGuard, time::Duration};

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Identity,
    Config,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Category {
    Config,
    Certificate,
    User,
    Key,
    Denied,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Filter {
    pub source: Option<Source>,
    pub category: Option<Category>,
    pub actor: Option<String>,
    pub action: Option<String>,
    pub q: Option<String>,
    pub from: Option<String>,
    pub until: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(skip_serializing)]
    pub cursor: Option<String>,
}

fn default_limit() -> usize {
    50
}

impl Filter {
    pub fn includes(&self, source: Source) -> bool {
        self.source.is_none_or(|s| s == source)
            && match self.category {
                Some(Category::Config | Category::Certificate) => source == Source::Config,
                Some(Category::User | Category::Key | Category::Denied) => {
                    source == Source::Identity
                }
                None => true,
            }
    }

    fn predicate(&self) -> &'static str {
        match self.category {
            Some(Category::Config) => "action = 'publish'",
            Some(Category::Certificate) => "action = 'certificate.import'",
            Some(Category::User) => "action NOT GLOB 'token.*'",
            Some(Category::Key) => "action GLOB 'token.*'",
            Some(Category::Denied) => "action GLOB '*.denied'",
            None => "1",
        }
    }
}

#[derive(Debug)]
pub(crate) struct Expired;

impl std::fmt::Display for Expired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("audit history expired")
    }
}

impl std::error::Error for Expired {}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Marker {
    // The two writers persist UTC RFC 3339 timestamps with exactly three
    // fractional digits. Keep each cached position fixed-size and heapless.
    at: [u8; 24],
    source: Source,
    sequence: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Position {
    ranges: [Option<(i64, i64)>; 2],
    pub before: Option<Marker>,
}

#[derive(Serialize)]
pub(crate) struct Event {
    #[serde(skip)]
    pub marker: Marker,
    source: Source,
    id: String,
    #[serde(rename = "createdAt")]
    created_at: String,
    actor: String,
    action: String,
    detail: String,
}

/// Don't keep the login or publication mutex while searching audit details.
/// A private in-memory test database has no second connection to open.
pub(crate) fn read<T>(
    guard: MutexGuard<'_, T>,
    connection: impl FnOnce(&T) -> &Connection,
    source: Source,
    filter: &Filter,
    pos: &mut Position,
) -> Result<Vec<Event>> {
    let current = connection(&guard);
    let Some(path) = current
        .path()
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
    else {
        return scan(current, source, filter, pos);
    };
    drop(guard);
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA cache_size=-512;")?;
    scan(&db, source, filter, pos)
}

fn scan(
    db: &Connection,
    source: Source,
    filter: &Filter,
    pos: &mut Position,
) -> Result<Vec<Event>> {
    // All SQL identifiers and expressions are constants. Search text, times
    // and the page boundary are bound, including literal '%' and '_' in q.
    let (table, id, at, name, index) = match source {
        Source::Config => ("audit", "id", "created_at", "config", "audit_by_time"),
        Source::Identity => (
            "auth_audit",
            "seq",
            "created",
            "identity",
            "auth_audit_by_time",
        ),
    };
    let tx = db.unchecked_transaction()?;
    let bounds = tx.query_row(
        &format!(
            "SELECT COALESCE((SELECT MIN({id}) FROM {table}),0),
                         COALESCE((SELECT MAX({id}) FROM {table}),0)"
        ),
        [],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
    )?;
    let (first, last) = *pos.ranges[source as usize].get_or_insert(bounds);
    if last == 0 {
        return Ok(Vec::new());
    }
    // Appends may have timestamps in the past. Freeze sequence bounds even
    // for an empty source. Retention only removes the lowest sequence IDs.
    ensure!(bounds.0 <= first && bounds.1 >= last, Expired);
    let rank = source as i64;
    let predicate = filter.predicate();
    // Otherwise SQLite can prefer the ID range then sort thousands of
    // details in a temporary B-tree even for a small first page.
    let mut stmt = tx.prepare(&format!(
        "SELECT {id}, {at}, actor, action, detail FROM {table} INDEXED BY {index}
          WHERE {id} BETWEEN :first AND :last
            AND {at} <= COALESCE(:before, :end, '9999-12-31T23:59:59.999Z')
            AND {at} >= COALESCE(:start,'')
            AND (:before IS NULL OR ({at}, {rank}, {id}) < (:before, :source, :seq))
            AND (:end IS NULL OR {at} < :end)
            AND ({predicate})
            AND (:actor IS NULL OR actor = :actor)
            AND (:action IS NULL OR action = :action)
            AND (:q IS NULL OR instr(lower(actor), lower(:q)) > 0
                OR instr(lower(action), lower(:q)) > 0
                OR instr(lower(detail), lower(:q)) > 0)
          ORDER BY {at} DESC, {id} DESC LIMIT :limit"
    ))?;
    let before = pos.before.as_ref();
    let rows = stmt.query_map(
        named_params! {
            ":first": first, ":last": last,
            ":before": before.map(|key| std::str::from_utf8(&key.at)).transpose()?,
            ":source": before.map(|key| key.source as i64),
            ":seq": before.map(|key| key.sequence),
            ":start": filter.from, ":end": filter.until,
            ":actor": filter.actor, ":action": filter.action, ":q": filter.q,
            ":limit": filter.limit + 1,
        },
        |row| {
            let sequence = row.get::<_, i64>(0)?;
            let created_at = row.get::<_, String>(1)?;
            let at = created_at.as_bytes().try_into().map_err(|_| {
                rusqlite::Error::InvalidColumnType(1, at.to_owned(), rusqlite::types::Type::Text)
            })?;
            Ok(Event {
                source,
                id: format!("{name}:{sequence}"),
                created_at,
                marker: Marker {
                    at,
                    source,
                    sequence,
                },
                actor: row.get(2)?,
                action: row.get(3)?,
                detail: row.get(4)?,
            })
        },
    )?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
