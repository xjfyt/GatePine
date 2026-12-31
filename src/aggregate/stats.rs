//! Process-wide admission and fixed-cardinality accounting. No per-user,
//! per-host or per-revision labels survive the parent request.
use super::Issue;
use crate::model::Config;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const LIMIT: usize = 16;

#[derive(Default)]
pub(crate) struct Registry(OnceLock<Inner>);

struct Inner {
    slots: Arc<Semaphore>,
    counts: Mutex<Counts>,
}

#[derive(Default, Serialize)]
struct Counts {
    complete: u64,
    partial: u64,
    failed: u64,
    cancelled: u64,
    rejected: u64,
    sources: Sources,
}

#[derive(Default, Serialize)]
struct Sources {
    ok: u64,
    timeout: u64,
    busy: u64,
    unavailable: u64,
    upstream: u64,
    invalid_json: u64,
    too_large: u64,
}

pub(super) enum Outcome {
    Complete,
    Partial,
    Failed,
    Cancelled,
}

pub(super) struct Attempt<'a> {
    inner: &'a Inner,
    outcome: Outcome,
}

impl Inner {
    fn counts(&self) -> std::sync::MutexGuard<'_, Counts> {
        self.counts.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Registry {
    pub(crate) fn snapshot(&self, config: &Config) -> Option<Value> {
        let (mut stats, used) = match self.0.get() {
            Some(inner) => (
                json!(&*inner.counts()),
                LIMIT - inner.slots.available_permits(),
            ),
            None if config.routes.iter().any(|route| route.aggregate.is_some()) => {
                (json!(Counts::default()), 0)
            }
            None => return None,
        };
        stats["limit"] = LIMIT.into();
        stats["inUse"] = used.into();
        Some(stats)
    }

    pub(super) fn start(&self) -> Option<(Attempt<'_>, OwnedSemaphorePermit)> {
        let inner = self.0.get_or_init(|| Inner {
            slots: Arc::new(Semaphore::new(LIMIT)),
            counts: Mutex::default(),
        });
        let Ok(slot) = inner.slots.clone().try_acquire_owned() else {
            let mut counts = inner.counts();
            counts.failed += 1;
            counts.rejected += 1;
            return None;
        };
        Some((
            Attempt {
                inner,
                outcome: Outcome::Cancelled,
            },
            slot,
        ))
    }
}

impl Attempt<'_> {
    pub(super) fn source(&self, failure: Option<Issue>) {
        let sources = &mut self.inner.counts().sources;
        let count = match failure {
            None => &mut sources.ok,
            Some(Issue::Busy) => &mut sources.busy,
            Some(Issue::Timeout) => &mut sources.timeout,
            Some(Issue::Unavailable) => &mut sources.unavailable,
            Some(Issue::Upstream) => &mut sources.upstream,
            Some(Issue::InvalidJson) => &mut sources.invalid_json,
            Some(Issue::TooLarge) => &mut sources.too_large,
        };
        *count += 1;
    }

    pub(super) fn finish(mut self, outcome: Outcome) {
        self.outcome = outcome;
    }
}

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        let counts = &mut *self.inner.counts();
        match self.outcome {
            Outcome::Complete => counts.complete += 1,
            Outcome::Partial => counts.partial += 1,
            Outcome::Failed => counts.failed += 1,
            Outcome::Cancelled => counts.cancelled += 1,
        }
    }
}
