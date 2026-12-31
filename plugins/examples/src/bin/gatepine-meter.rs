//! Record observations, not charges. Missing reports require reconciliation.
use gatepine_plugin_sdk::{
    Authorize, Capabilities, Credential, Decision, Finish, Plugin, ReportMode,
};
use rusqlite::{Connection, OpenFlags, params};
use std::{env, fs, io, os::unix::fs::MetadataExt, path::Path, sync::Arc, time::Duration};
use tokio::sync::Mutex;

const DATABASE_BYTES: u64 = 32 * 1024 * 1024;

struct Meter(Arc<Mutex<Connection>>);

impl Meter {
    fn open(path: &Path) -> io::Result<Self> {
        let parent = path
            .parent()
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("absolute database path required"))?;
        let dir = fs::symlink_metadata(parent)?;
        if !dir.is_dir() || dir.mode() & 0o777 != 0o700 {
            return Err(io::Error::other("use a private database directory (0700)"));
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE
                | OpenFlags::SQLITE_OPEN_CREATE
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(io::Error::other)?;
        db.busy_timeout(Duration::from_millis(150))
            .map_err(io::Error::other)?;
        let page_bytes: u64 = db
            .query_row("PRAGMA page_size", [], |r| r.get(0))
            .map_err(io::Error::other)?;
        let pages = DATABASE_BYTES / page_bytes;
        let actual: u64 = db
            .query_row(&format!("PRAGMA max_page_count={pages}"), [], |r| r.get(0))
            .map_err(io::Error::other)?;
        if actual > pages {
            return Err(io::Error::other(
                "database exceeds the example's size limit",
            ));
        }
        // TEXT keeps unsigned 64-bit counters exact, even past SQLite's i64.
        db.execute_batch(
            "PRAGMA synchronous=FULL;
             CREATE TABLE IF NOT EXISTS events (
                request_id TEXT PRIMARY KEY NOT NULL,
                revision TEXT NOT NULL, policy TEXT NOT NULL,
                route TEXT NOT NULL, consumer_policy TEXT NOT NULL, consumer TEXT NOT NULL,
                status INTEGER NOT NULL, bytes_in TEXT NOT NULL, bytes_out TEXT NOT NULL,
                input_tokens TEXT, output_tokens TEXT,
                recorded_at INTEGER NOT NULL DEFAULT (unixepoch())
             ) STRICT;",
        )
        .map_err(io::Error::other)?;
        Ok(Self(Arc::new(Mutex::new(db))))
    }
}

fn record(db: &Connection, report: Finish) -> io::Result<()> {
    let scope = report
        .consumer_policy
        .filter(|id| !id.is_empty())
        .ok_or(io::ErrorKind::InvalidData)?;
    let owner = report
        .consumer
        .filter(|id| !id.is_empty())
        .ok_or(io::ErrorKind::InvalidData)?;
    let fields = params![
        report.request_id.to_string(),
        report.revision.to_string(),
        report.policy,
        report.route,
        scope,
        owner,
        report.status,
        report.bytes_in.to_string(),
        report.bytes_out.to_string(),
        report.usage.map(|usage| usage.input_tokens.to_string()),
        report.usage.map(|usage| usage.output_tokens.to_string()),
    ];
    // Never replace a previously acknowledged observation. A retry after a
    // lost ack must agree on all fields, including missing vs zero usage.
    let inserted = db.execute(
        "INSERT INTO events (request_id, revision, policy, route, consumer_policy, consumer, status,
             bytes_in, bytes_out, input_tokens, output_tokens)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT(request_id) DO NOTHING",
        fields,
    ).map_err(io::Error::other)?;
    if inserted == 0 {
        db.query_row(
            "SELECT 1 FROM events WHERE request_id=?1 AND revision=?2 AND policy=?3
             AND route=?4 AND consumer_policy=?5 AND consumer=?6 AND status=?7
             AND bytes_in=?8 AND bytes_out=?9 AND input_tokens IS ?10 AND output_tokens IS ?11",
            fields,
            |_| Ok(()),
        )
        .map_err(io::Error::other)?;
    }
    Ok(())
}

impl Plugin for Meter {
    const CAPABILITIES: Option<Capabilities> = Some(Capabilities {
        credential: Credential::None,
        requires_consumer: true,
        report: ReportMode::Required,
    });

    async fn authorize(&self, request: &Authorize) -> io::Result<Decision> {
        if !request.report || request.bearer.is_some() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(
            if request
                .consumer_policy
                .as_ref()
                .is_some_and(|id| !id.is_empty())
                && request.consumer.as_ref().is_some_and(|id| !id.is_empty())
            {
                Decision::Allow
            } else {
                Decision::Forbidden
            },
        )
    }

    async fn finish(&self, report: Finish) -> io::Result<()> {
        // Only one blocking task can survive cancellation, even when the
        // filesystem is slow. The other calls wait asynchronously for ownership.
        let db = self.0.clone().lock_owned().await;
        tokio::task::spawn_blocking(move || record(&db, report))
            .await
            .map_err(io::Error::other)?
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    let mut args = env::args_os().skip(1);
    let (Some(socket), Some(path), None) = (args.next(), args.next(), args.next()) else {
        return Err(io::Error::other(
            "usage: gatepine-meter <absolute-socket-path> <absolute-database-path>",
        ));
    };
    let plugin = Meter::open(Path::new(&path))?;
    gatepine_plugin_examples::run(Path::new(&socket), plugin).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use gatepine_plugin_sdk::Usage;
    use std::os::unix::fs::PermissionsExt;
    use uuid::Uuid;

    fn event(id: Uuid, usage: Option<Usage>) -> Finish {
        Finish {
            version: 1,
            request_id: id,
            revision: 2,
            policy: "measured".into(),
            route: "api".into(),
            consumer_policy: Some("keys".into()),
            consumer: Some("team".into()),
            status: 200,
            bytes_in: 19,
            bytes_out: u64::MAX,
            usage,
        }
    }

    #[tokio::test]
    async fn retries_survive_restart_and_keep_null_distinct_from_zero() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let file = dir.path().canonicalize().unwrap().join("events.sqlite");
        let id = Uuid::new_v4();
        let zero = Some(Usage {
            input_tokens: 0,
            output_tokens: 0,
        });
        let meter = Meter::open(&file).unwrap();
        meter.finish(event(id, None)).await.unwrap();
        drop(meter);
        let meter = Meter::open(&file).unwrap();
        let (first, second) =
            tokio::join!(meter.finish(event(id, None)), meter.finish(event(id, None)));
        first.unwrap();
        second.unwrap();
        assert!(meter.finish(event(id, zero)).await.is_err());
        let mut conflicting = event(id, None);
        conflicting.consumer_policy = Some("other".into());
        assert!(meter.finish(conflicting).await.is_err());
        let mut incomplete = event(id, None);
        incomplete.status = 499;
        assert!(meter.finish(incomplete).await.is_err());
        let mut unowned = event(Uuid::new_v4(), None);
        unowned.consumer = None;
        assert!(meter.finish(unowned).await.is_err());
        meter.finish(event(Uuid::new_v4(), zero)).await.unwrap();
        let db = meter.0.lock().await;
        let counts: (i64, i64, i64, String) = db.query_row(
            "SELECT count(*), count(input_tokens), sum(output_tokens='0'), max(bytes_out) FROM events",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        ).unwrap();
        assert_eq!(counts, (2, 1, 1, u64::MAX.to_string()));
    }

    #[tokio::test]
    async fn refuses_untrusted_or_unreported_calls() {
        let meter = Meter(Arc::new(Mutex::new(Connection::open_in_memory().unwrap())));
        let mut request = Authorize {
            version: 1,
            request_id: Uuid::new_v4(),
            revision: 1,
            policy: "guard".into(),
            route: "site".into(),
            method: "GET".into(),
            consumer_policy: None,
            consumer: None,
            bearer: None,
            report: true,
        };
        assert_eq!(
            meter.authorize(&request).await.unwrap(),
            Decision::Forbidden
        );
        request.consumer = Some("team".into());
        assert_eq!(
            meter.authorize(&request).await.unwrap(),
            Decision::Forbidden
        );
        request.consumer_policy = Some("keys".into());
        assert_eq!(meter.authorize(&request).await.unwrap(), Decision::Allow);
        request.bearer = Some("unexpected".into());
        assert!(meter.authorize(&request).await.is_err());
        request.bearer = None;
        request.report = false;
        assert!(meter.authorize(&request).await.is_err());
    }
}
