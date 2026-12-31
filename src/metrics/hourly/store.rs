//! Version 1 fixes the 21 HTTP latency buckets to their current boundaries.
//! Changing those boundaries requires a schema version change or migration.
use super::{Histogram, Hour, MAX_HOURS, Traffic};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, fs, path::Path, time::Duration};

const PAGE_SIZE: u64 = 4096;
const MAX_PAGES: u64 = 1024;
const APP_ID: u32 = 0x47504831; // GPH1

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    observed: u64,
    complete: u64,
    requests: u64,
    errors: u64,
    bytes_in: u64,
    bytes_out: u64,
    counts: [u64; 21],
    sum_ns: u128,
    max_us: u64,
}

impl Record {
    fn bytes(row: &Hour) -> Result<Vec<u8>> {
        let record = Record {
            observed: row.observed,
            complete: row.complete,
            requests: row.traffic.requests,
            errors: row.traffic.errors,
            bytes_in: row.traffic.bytes_in,
            bytes_out: row.traffic.bytes_out,
            counts: row.http.buckets,
            sum_ns: row.http.sum_ns,
            max_us: row.http.max_us,
        };
        let payload = serde_json::to_vec(&record)?;
        ensure!(payload.len() <= 1024);
        Ok(payload)
    }

    fn decode(payload: &[u8], hour: u64) -> Result<Hour> {
        ensure!(payload.len() <= 1024);
        let record: Self = serde_json::from_slice(payload)?;
        let count = record.counts.iter().map(|v| u128::from(*v)).sum::<u128>();
        ensure!(record.observed > 0 && record.observed >> 60 == 0);
        ensure!(record.complete & !record.observed == 0);
        ensure!(record.errors <= record.requests && count <= u128::from(record.requests));
        // Leave room for merging fresh samples into a recovered partial hour.
        ensure!(record.requests <= i64::MAX as u64);
        Ok(Hour {
            hour,
            observed: record.observed,
            complete: record.complete,
            traffic: Traffic {
                requests: record.requests,
                errors: record.errors,
                bytes_in: record.bytes_in,
                bytes_out: record.bytes_out,
            },
            http: Histogram {
                buckets: record.counts,
                sum_ns: record.sum_ns,
                max_us: record.max_us,
            },
            pending: 0,
        })
    }
}

pub(super) struct Database {
    db: Connection,
    #[cfg(unix)]
    identity: (u64, u64),
}

#[cfg(unix)]
fn identity(path: &Path) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(path)?;
    ensure!(meta.is_file());
    Ok((meta.dev(), meta.ino()))
}

impl Database {
    pub(super) fn open(path: &Path, first: u64, now: u64) -> Result<(Self, Vec<Hour>)> {
        let fresh = match fs::symlink_metadata(path) {
            Ok(meta) => {
                ensure!(meta.is_file() && meta.len() <= MAX_PAGES * PAGE_SIZE);
                meta.len() == 0
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
            Err(e) => return Err(e.into()),
        };
        // Canonicalize the directory, never the database entry. System
        // temporary directories on macOS are often reached through a link.
        let absolute = path
            .parent()
            .unwrap()
            .canonicalize()?
            .join(path.file_name().unwrap());
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW;
        let mut db = Connection::open_with_flags(absolute, flags)?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA cache_size=-256;")?;
        if fresh {
            db.pragma_update(None, "page_size", PAGE_SIZE)?;
        } else {
            let marker: u32 = db.pragma_query_value(None, "application_id", |row| row.get(0))?;
            let version: u32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
            ensure!(marker == APP_ID && version == 1);
        }
        let size: u64 = db.pragma_query_value(None, "page_size", |row| row.get(0))?;
        ensure!(size == PAGE_SIZE);
        let pages: u64 =
            db.pragma_update_and_check(None, "max_page_count", MAX_PAGES, |row| row.get(0))?;
        ensure!(pages == MAX_PAGES);
        let mode: String =
            db.pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))?;
        ensure!(mode == "delete");
        if fresh {
            let tx = db.transaction()?;
            tx.execute_batch(
                "CREATE TABLE hours (
                    hour INTEGER PRIMARY KEY,
                    payload BLOB NOT NULL CHECK (length(payload) <= 1024)
                 ) STRICT;
                 PRAGMA user_version=1;",
            )?;
            tx.pragma_update(None, "application_id", APP_ID)?;
            tx.commit()?;
        }
        let mut rows = Vec::new();
        {
            let mut stmt = db.prepare(
                "SELECT hour, payload FROM hours WHERE hour >= ?1 ORDER BY hour LIMIT ?2",
            )?;
            let mut query = stmt.query(params![first, MAX_HOURS + 1])?;
            while let Some(row) = query.next()? {
                let hour: u64 = row.get(0)?;
                ensure!(hour <= now && rows.len() < usize::from(MAX_HOURS));
                rows.push(Record::decode(row.get_ref(1)?.as_blob()?, hour)?);
            }
        }
        Ok((
            Self {
                db,
                #[cfg(unix)]
                identity: identity(path)?,
            },
            rows,
        ))
    }

    pub(super) fn save(&mut self, path: &Path, first: u64, rows: &VecDeque<Hour>) -> Result<()> {
        // Never write to a detached inode or recreate a moved data directory.
        #[cfg(unix)]
        ensure!(identity(path)? == self.identity);
        #[cfg(not(unix))]
        ensure!(path.is_file());
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM hours WHERE hour < ?1", [first])?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO hours(hour, payload) VALUES(?1, ?2)
                 ON CONFLICT(hour) DO UPDATE SET payload=excluded.payload",
            )?;
            for row in rows.iter().filter(|row| row.pending != 0) {
                stmt.execute(params![row.hour, Record::bytes(row)?])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actual_page_exhaustion_rolls_back_and_all_744_hours_fit_when_retried() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("metrics-hourly.db");
        let (mut file, _) = Database::open(&path, 0, 743).unwrap();
        let rows = (0..744)
            .map(|hour| Hour {
                hour,
                observed: (1 << 60) - 1,
                complete: (1 << 60) - 1,
                traffic: Traffic {
                    requests: i64::MAX as u64,
                    errors: 24,
                    bytes_in: u64::MAX,
                    bytes_out: u64::MAX,
                },
                http: Histogram {
                    buckets: [1_000_000_000; 21],
                    sum_ns: u128::MAX,
                    max_us: u64::MAX,
                },
                pending: 1,
            })
            .collect();
        file.db.pragma_update(None, "max_page_count", 2).unwrap();
        let failure = file.save(&path, 0, &rows).unwrap_err();
        assert_eq!(
            failure
                .downcast_ref::<rusqlite::Error>()
                .unwrap()
                .sqlite_error_code(),
            Some(rusqlite::ErrorCode::DiskFull)
        );
        assert_eq!(
            file.db
                .query_row("SELECT count(*) FROM hours", [], |row| row.get::<_, u64>(0))
                .unwrap(),
            0
        );
        file.db
            .pragma_update(None, "max_page_count", MAX_PAGES)
            .unwrap();
        file.save(&path, 0, &rows).unwrap();
        drop(file);
        let (_, reloaded) = Database::open(&path, 0, 743).unwrap();
        assert_eq!(reloaded.len(), 744);
        assert_eq!(reloaded[500].http.sum_ns, u128::MAX);
        assert!(path.metadata().unwrap().len() <= PAGE_SIZE * MAX_PAGES);
    }

    #[test]
    fn refuses_larger_unknown_or_unrelated_databases() {
        let data = tempfile::tempdir().unwrap();
        let path = data.path().join("metrics-hourly.db");
        let db = Connection::open(&path).unwrap();
        db.execute("CREATE TABLE existing(n)", []).unwrap();
        drop(db);
        let contents = fs::read(&path).unwrap();
        assert!(Database::open(&path, 0, 0).is_err());
        assert_eq!(fs::read(&path).unwrap(), contents);
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_len(PAGE_SIZE * MAX_PAGES + 1).unwrap();
        assert!(Database::open(&path, 0, 0).is_err());
    }
}
