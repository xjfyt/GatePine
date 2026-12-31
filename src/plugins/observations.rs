//! Per-plugin samples only exist on enabled hosts. Never call a plugin while
//! building a snapshot. The registry lock covers lookup and eviction only.
use super::{AUTHORIZATIONS, Config, Failure, Host, REPORTS};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Serialize, Serializer};
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::sync::{OwnedSemaphorePermit, SemaphorePermit};

const CAPACITY: usize = 512;
const _: () = assert!(CAPACITY > AUTHORIZATIONS + REPORTS);

fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(|e| e.into_inner())
}

fn timestamp<S: Serializer>(time: &Option<DateTime<Utc>>, out: S) -> Result<S::Ok, S::Error> {
    time.map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true))
        .serialize(out)
}

#[derive(Default, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    in_flight: usize,
    allowed: u64,
    denied: u64,
    unavailable: u64,
    busy: u64,
    report_pending: usize,
    report_acknowledged: u64,
    report_failed: u64,
    report_retries: u64,
    last_authorization: Option<&'static str>,
    #[serde(serialize_with = "timestamp")]
    last_authorization_at: Option<DateTime<Utc>>,
    last_report: Option<&'static str>,
    #[serde(serialize_with = "timestamp")]
    last_report_at: Option<DateTime<Utc>>,
}

impl Sample {
    fn authorization(&mut self, failure: Option<Failure>) {
        let (counter, outcome) = match failure {
            None => (&mut self.allowed, "allowed"),
            Some(Failure::Denied(_)) => (&mut self.denied, "denied"),
            Some(Failure::Rejected(_)) => (&mut self.denied, "rejected"),
            Some(Failure::Busy) => (&mut self.busy, "busy"),
            Some(Failure::Offline) => (&mut self.unavailable, "offline"),
            Some(Failure::Unavailable) => (&mut self.unavailable, "unavailable"),
        };
        *counter = counter.saturating_add(1);
        self.last_authorization = Some(outcome);
        self.last_authorization_at = Some(Utc::now());
    }
}

type Entry = Arc<Mutex<Sample>>;

#[derive(Default)]
struct History {
    samples: HashMap<Arc<str>, Entry>,
    order: VecDeque<Arc<str>>,
    evictions: u64,
}

impl History {
    fn sample(&mut self, id: &str) -> Entry {
        if let Some(sample) = self.samples.get(id) {
            return sample.clone();
        }
        if self.samples.len() == CAPACITY {
            // Only permit holders retain a clone after unlocking History.
            // Rotate past pinned entries, evict one idle entry at most.
            for _ in 0..self.order.len() {
                let Some(old) = self.order.pop_front() else {
                    break;
                };
                if Arc::strong_count(&self.samples[&old]) == 1 {
                    self.samples.remove(&old);
                    self.evictions = self.evictions.saturating_add(1);
                    break;
                }
                self.order.push_back(old);
            }
            // The permit bounds guarantee an idle entry. If these invariants
            // ever change, keep processing the RPC without retaining its row.
            if self.samples.len() == CAPACITY {
                return Entry::default();
            }
        }
        let id = Arc::<str>::from(id);
        let sample = Entry::default();
        self.order.push_back(id.clone());
        self.samples.insert(id, sample.clone());
        sample
    }
}

#[derive(Default)]
pub(super) struct Observations(Mutex<History>);

impl Observations {
    pub(super) fn busy(&self, id: &str) {
        let mut history = lock(&self.0);
        lock(&history.sample(id)).authorization(Some(Failure::Busy));
    }

    pub(super) fn begin<'a>(&self, id: &str, permit: SemaphorePermit<'a>) -> Authorization<'a> {
        let mut history = lock(&self.0);
        let sample = history.sample(id);
        lock(&sample).in_flight += 1;
        Authorization {
            sample,
            _permit: permit,
            outcome: None,
        }
    }
}

// Drop the sample handle before returning the permit. Cancellation at any
// await point releases the gauge without fabricating an authorization result.
pub(super) struct Authorization<'a> {
    sample: Entry,
    _permit: SemaphorePermit<'a>,
    outcome: Option<Result<(), Failure>>,
}

impl Authorization<'_> {
    pub(super) fn reserve(&self, permit: OwnedSemaphorePermit) -> Reservation {
        lock(&self.sample).report_pending += 1;
        Reservation {
            sample: self.sample.clone(),
            _permit: permit,
            acknowledged: None,
        }
    }

    pub(super) fn complete(mut self, failure: Option<&Failure>) {
        self.outcome = Some(failure.copied().map_or(Ok(()), Err));
    }
}

impl Drop for Authorization<'_> {
    fn drop(&mut self) {
        let mut row = lock(&self.sample);
        row.in_flight -= 1;
        if let Some(outcome) = self.outcome {
            row.authorization(outcome.err());
        }
    }
}

pub(super) struct Reservation {
    sample: Entry,
    _permit: OwnedSemaphorePermit,
    acknowledged: Option<bool>,
}

impl Reservation {
    pub(super) fn retry(&self) {
        let mut row = lock(&self.sample);
        row.report_retries = row.report_retries.saturating_add(1);
    }

    pub(super) fn complete(&mut self, acknowledged: bool) {
        self.acknowledged = Some(acknowledged);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut row = lock(&self.sample);
        row.report_pending -= 1;
        // A denied or cancelled authorization only gave back a reservation.
        let Some(acknowledged) = self.acknowledged else {
            return;
        };
        let (counter, outcome) = if acknowledged {
            (&mut row.report_acknowledged, "acknowledged")
        } else {
            (&mut row.report_failed, "failed")
        };
        *counter = counter.saturating_add(1);
        row.last_report = Some(outcome);
        row.last_report_at = Some(Utc::now());
    }
}

#[derive(Serialize)]
struct Row {
    id: String,
    configured: bool,
    sampled: bool,
    #[serde(flatten)]
    sample: Sample,
}

#[derive(Serialize)]
pub(crate) struct Snapshot {
    revision: u64,
    enabled: bool,
    capacity: usize,
    evictions: u64,
    rows: Vec<Row>,
}

impl Host {
    pub(crate) fn observations(&self, revision: u64, config: Option<&Config>) -> Snapshot {
        let mut view = Snapshot {
            revision,
            enabled: self.0.is_some(),
            capacity: CAPACITY,
            evictions: 0,
            rows: Vec::new(),
        };
        let Some(host) = &self.0 else {
            return view;
        };
        let samples = {
            let history = lock(&host.observations.0);
            view.evictions = history.evictions;
            history
                .samples
                .iter()
                .map(|(id, sample)| (id.clone(), *lock(sample)))
                .collect::<Vec<_>>()
        };
        // Copy only bounded IDs and counters under lock. Configuration may
        // contain many unobserved IDs and must never populate the registry.
        let mut rows = BTreeMap::new();
        for (id, sample) in samples {
            rows.insert(id.to_string(), (false, Some(sample)));
        }
        if let Some(config) = config {
            for binding in config.policies.iter().filter_map(|p| p.plugin.as_ref()) {
                rows.entry(binding.id.clone()).or_default().0 = true;
            }
        }
        view.rows = rows
            .into_iter()
            .map(|(id, (configured, sample))| Row {
                id,
                configured,
                sampled: sample.is_some(),
                sample: sample.unwrap_or_default(),
            })
            .collect();
        view
    }
}
