//! Keep administrative key usage writes out of the hot path. Batches are
//! indexed by digest, so a pending update cannot attach to a rotated secret.
use super::*;
use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    sync::Weak,
};

pub(super) struct Store {
    db: Connection,
    pending: HashMap<DigestKey, (u64, chrono::DateTime<Utc>)>,
    scheduled: bool,
    views: site_grants::Grants,
}

impl Deref for Store {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.db
    }
}

impl DerefMut for Store {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.db
    }
}

impl Store {
    pub(super) fn new(db: Connection) -> Self {
        Self {
            db,
            pending: HashMap::new(),
            scheduled: false,
            views: Default::default(),
        }
    }

    pub(super) fn site_grants(&mut self) -> (&mut Connection, &mut site_grants::Grants) {
        (&mut self.db, &mut self.views)
    }

    pub(super) fn record(&mut self, digest: DigestKey, weak: Weak<Mutex<Self>>) {
        if self.pending.len() >= keys::MAX_KEYS && !self.pending.contains_key(&digest) {
            // Rotations can introduce new digests before the timer fires.
            if self.flush().is_err() {
                tracing::warn!("key usage queue full, skipping usage sample");
                return;
            }
        }
        let now = Utc::now();
        let usage = self.pending.entry(digest).or_insert((0, now));
        usage.0 = usage.0.saturating_add(1);
        usage.1 = now;
        if self.scheduled {
            return;
        }
        self.scheduled = true;
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let _ = tokio::task::spawn_blocking(move || {
                if let Some(db) = weak.upgrade()
                    && let Ok(mut db) = db.lock()
                {
                    db.scheduled = false;
                    if db.flush().is_err() {
                        tracing::warn!("key usage batch could not be persisted");
                    }
                }
            })
            .await;
        });
    }

    pub(super) fn flush(&mut self) -> rusqlite::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let tx = self.db.transaction()?;
        {
            let mut write = tx.prepare_cached(
                "UPDATE token_meta SET use_count=use_count+?1,last_used=?2
                 WHERE credential=(SELECT id FROM credentials WHERE digest=?3 AND label IS NOT NULL)",
            )?;
            for (key, (count, last)) in &self.pending {
                write.execute(params![
                    count,
                    last.to_rfc3339_opts(SecondsFormat::Millis, true),
                    key
                ])?;
            }
        }
        tx.commit()?;
        self.pending.clear();
        Ok(())
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        if self.flush().is_err() {
            tracing::warn!("could not persist final key usage counters");
        }
    }
}
