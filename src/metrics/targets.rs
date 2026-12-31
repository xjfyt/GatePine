//! Count the service chosen at request time. Remapping a route must never move
//! past traffic to a different service. API keys are route IDs and methods only.
use super::{Histogram, OTHER, Traffic, Value, lock, valid_id};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

const SERVICES: usize = 1_024;
const APIS: usize = 2_048;

// One admission budget for the whole process, not one budget per worker.
// Only a shard's first observation of a label needs to consult the registry.
pub(super) struct Labels<const LIMIT: usize> {
    admitted: Mutex<HashSet<Arc<str>>>,
    overflow: Arc<str>,
}

impl<const LIMIT: usize> Default for Labels<LIMIT> {
    fn default() -> Self {
        Self {
            admitted: Mutex::default(),
            overflow: Arc::from(OTHER),
        }
    }
}

impl<const LIMIT: usize> Labels<LIMIT> {
    pub fn admit(&self, name: &str) -> Arc<str> {
        let mut labels = lock(&self.admitted);
        if let Some(key) = labels.get(name) {
            return Arc::clone(key);
        }
        if labels.len() >= LIMIT {
            return Arc::clone(&self.overflow);
        }
        let key = Arc::from(name);
        labels.insert(Arc::clone(&key));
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

#[derive(Clone, Default)]
struct Rows(HashMap<Arc<str>, Counters>);

impl Rows {
    fn observe<const N: usize>(
        &mut self,
        labels: &Labels<N>,
        name: &str,
        update: impl FnOnce(&mut Counters),
    ) {
        // Keep hot updates free of string allocation and global locks.
        if let Some(row) = self.0.get_mut(name) {
            update(row);
        } else {
            update(self.0.entry(labels.admit(name)).or_default());
        }
    }

    fn merge(&mut self, other: Self) {
        for (key, sample) in other.0 {
            let row = self.0.entry(key).or_default();
            row.traffic.add(sample.traffic);
            row.latency.merge(sample.latency);
        }
    }

    fn write(&self, label: impl Fn(&str, &mut Value)) -> Value {
        let mut rows: Vec<_> = self.0.iter().collect();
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

#[derive(Clone, Default)]
pub(super) struct Targets {
    services: Rows,
    apis: Rows,
}

impl Targets {
    pub fn record(
        &mut self,
        registry: &Registry,
        service: &str,
        route: &str,
        method: &str,
        traffic: Traffic,
        timing: (Duration, usize, u64),
    ) {
        let (duration, bucket, us) = timing;
        let observe = |row: &mut Counters| {
            row.traffic.add(traffic);
            row.latency.increment(duration, bucket, us);
        };
        if valid_id(service) {
            self.services.observe(&registry.services, service, observe);
        }
        if !valid_id(route) || matches!(method, "" | "TCP" | "TLS" | "UDP") {
            return;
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
            self.apis.observe(&registry.apis, name, observe);
        }
    }

    pub fn merge(&mut self, other: Self) {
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
