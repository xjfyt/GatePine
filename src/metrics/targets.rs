//! Count the service chosen at request time. Remapping a route must never move
//! past traffic to a different service. API keys are route IDs and methods only.
use super::{Histogram, OTHER, Timing, Traffic, Value, lock, valid_id};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, OnceLock},
};

const SERVICES: usize = 1_024;
const APIS: usize = 2_048;

// One admission budget for the whole process, not one budget per worker.
// Once full, the registry is immutable. Overflow traffic and shards seeing an
// already admitted label for the first time can then avoid the global mutex.
pub(super) struct Labels<const LIMIT: usize> {
    admitted: Mutex<HashSet<Arc<str>>>,
    full: OnceLock<HashSet<Arc<str>>>,
    overflow: Arc<str>,
}

impl<const LIMIT: usize> Default for Labels<LIMIT> {
    fn default() -> Self {
        Self {
            admitted: Mutex::default(),
            full: OnceLock::new(),
            overflow: Arc::from(OTHER),
        }
    }
}

impl<const LIMIT: usize> Labels<LIMIT> {
    pub fn admit(&self, name: &str) -> Arc<str> {
        let lookup =
            |labels: &HashSet<Arc<str>>| Arc::clone(labels.get(name).unwrap_or(&self.overflow));
        if let Some(labels) = self.full.get() {
            return lookup(labels);
        }
        let mut labels = lock(&self.admitted);
        // The last admission might have completed while this worker waited.
        if let Some(full) = self.full.get() {
            return lookup(full);
        }
        if let Some(key) = labels.get(name) {
            return Arc::clone(key);
        }
        let key = Arc::from(name);
        labels.insert(Arc::clone(&key));
        if labels.len() == LIMIT {
            self.full.get_or_init(|| std::mem::take(&mut labels));
        }
        key
    }
}

#[derive(Default)]
pub(super) struct Registry {
    services: Labels<SERVICES>,
    apis: Labels<APIS>,
}

#[derive(Clone, Default)]
struct Counters {
    traffic: Traffic,
    latency: Histogram,
}

type Entries<T> = Vec<(Arc<str>, T)>;

// Rows are append-only and local to a single shard. A recent index remains
// valid across Vec growth and avoids a hash lookup on consecutive hits. The
// index contains only admitted keys, including one shared overflow row.
#[derive(Default)]
pub(super) struct Rows<T, const MAX_ROWS: usize> {
    positions: HashMap<Arc<str>, usize>,
    pub(super) entries: Entries<T>,
    last: usize,
}

impl<T: Default, const MAX_ROWS: usize> Rows<T, MAX_ROWS> {
    pub fn recent(&mut self) -> Option<(&str, &mut T)> {
        self.entries
            .get_mut(self.last)
            .map(|(id, value)| (&**id, value))
    }

    pub fn resolve(&mut self, name: &str, admit: impl FnOnce() -> Arc<str>) -> &mut T {
        if let Some(&index) = self.positions.get(name) {
            self.last = index;
            &mut self.entries[index].1
        } else {
            self.insert(admit())
        }
    }

    pub fn insert(&mut self, key: Arc<str>) -> &mut T {
        self.last = *self.positions.entry(key).or_insert_with_key(|id| {
            // A final overflow row should not double thousands of histograms.
            let len = self.entries.len();
            if len == self.entries.capacity() && len > MAX_ROWS / 2 {
                self.entries.reserve_exact(MAX_ROWS.saturating_sub(len));
            }
            self.entries.push((Arc::clone(id), T::default()));
            len
        });
        &mut self.entries[self.last].1
    }
}

impl<const MAX_ROWS: usize> Rows<Counters, MAX_ROWS> {
    fn merge(&mut self, other: Entries<Counters>) {
        for (key, sample) in other {
            let row = self.insert(key);
            row.traffic.add(sample.traffic);
            row.latency.merge(sample.latency);
        }
    }

    fn write(&self, label: impl Fn(&str, &mut Value)) -> Value {
        let mut rows: Vec<_> = self.entries.iter().collect();
        rows.sort_unstable_by(|(a, x), (b, y)| {
            y.traffic
                .requests
                .cmp(&x.traffic.requests)
                .then_with(|| a.cmp(b))
        });
        Value::Array(
            rows.into_iter()
                .map(|(key, row)| {
                    let mut value = row.traffic.json();
                    value["p95Ms"] = row.latency.percentile_ms(95).into();
                    label(key, &mut value);
                    value
                })
                .collect(),
        )
    }
}

#[derive(Default)]
pub(super) struct Targets {
    services: Rows<Counters, { SERVICES + 1 }>,
    apis: Rows<Counters, { APIS + 1 }>,
}

pub(super) struct Snapshot {
    services: Entries<Counters>,
    apis: Entries<Counters>,
}

impl Targets {
    // Reuse the label check for the access log. Keep valid names even if
    // the corresponding counters were pooled into the overflow bucket.
    pub fn record<'a>(
        &mut self,
        registry: &Registry,
        service: &'a str,
        route: &str,
        method: &str,
        traffic: Traffic,
        timing: Option<Timing>,
    ) -> &'a str {
        let observe = |row: &mut Counters| {
            row.traffic.add(traffic);
            if let Some(timing) = timing {
                row.latency.increment(timing);
            }
        };
        let service = if let Some((id, row)) = self.services.recent()
            && id == service
            && id != OTHER
        {
            observe(row);
            service
        } else if valid_id(service) {
            observe(
                self.services
                    .resolve(service, || registry.services.admit(service)),
            );
            service
        } else {
            ""
        };
        // The caller already reduced invalid routes and synthetic names to
        // markers with a leading '<'. They must never create API rows.
        if route.starts_with('<') || method.is_empty() {
            return service;
        }
        if let Some((key, row)) = self.apis.recent()
            && key
                .strip_prefix(route)
                .and_then(|suffix| suffix.strip_prefix(' '))
                == Some(method)
        {
            observe(row);
            return service;
        }
        // Inputs have already been reduced to ASCII IDs and sanitized methods.
        // Spaces cannot occur in either component, so the key is unambiguous.
        let mut key = [0_u8; super::ID_BYTES + 1 + super::METHOD_BYTES];
        let n = route.len();
        let len = n + 1 + method.len();
        key[..n].copy_from_slice(route.as_bytes());
        key[n] = b' ';
        key[n + 1..len].copy_from_slice(method.as_bytes());
        if let Ok(name) = std::str::from_utf8(&key[..len]) {
            observe(self.apis.resolve(name, || registry.apis.admit(name)));
        }
        service
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            services: self.services.entries.clone(),
            apis: self.apis.entries.clone(),
        }
    }

    pub fn merge(&mut self, other: Snapshot) {
        self.services.merge(other.services);
        self.apis.merge(other.apis);
    }

    pub fn write(&self, result: &mut Value) {
        result["services"] = self.services.write(|id, item| item["id"] = id.into());
        result["apis"] = self.apis.write(|key, item| {
            let (route, method) = key.split_once(' ').unwrap_or((OTHER, "*"));
            item["route"] = route.into();
            item["method"] = method.into();
        });
    }
}
