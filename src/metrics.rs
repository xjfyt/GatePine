//! Request accounting is in-memory and resets on process restart. Writers touch
//! one worker shard. Only previously unseen labels need global admission.
//! Formatting, sorting and RSS collection happen exclusively on a scrape.

use std::{
    cmp::Reverse,
    collections::VecDeque,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};

pub(crate) mod buffers;
mod dashboard;
mod export;
mod targets;
#[cfg(test)]
mod tests;

const WORKERS: usize = 8;
const MINUTES: usize = 60;
const LOGS: usize = 100;
const ROUTES: usize = 1024;
const ID_BYTES: usize = 64;
const METHOD_BYTES: usize = 24;
const OTHER: &str = "<other>";
const UNMATCHED: &str = "<unmatched>";
const MINUTE_US: u64 = 60_000_000;

// Non-cumulative counts on writes. Convert to cumulative buckets on export.
const UPPER_US: [u64; 20] = [
    100,
    250,
    500,
    1_000,
    2_500,
    5_000,
    10_000,
    25_000,
    50_000,
    100_000,
    250_000,
    500_000,
    1_000_000,
    2_500_000,
    5_000_000,
    10_000_000,
    15_000_000,
    30_000_000,
    60_000_000,
    120_000_000,
];

thread_local! {
    static WORKER: usize = {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        NEXT.fetch_add(1, Relaxed) % WORKERS
    };
}

#[derive(Clone, Copy, Default)]
struct Traffic {
    requests: u64,
    errors: u64,
    bytes_in: u64,
    bytes_out: u64,
}

impl Traffic {
    fn add(&mut self, delta: Self) {
        self.requests = self.requests.saturating_add(delta.requests);
        self.errors = self.errors.saturating_add(delta.errors);
        self.bytes_in = self.bytes_in.saturating_add(delta.bytes_in);
        self.bytes_out = self.bytes_out.saturating_add(delta.bytes_out);
    }

    fn json(&self) -> Value {
        json!({
            "requests": self.requests, "errors": self.errors,
            "bytesIn": self.bytes_in, "bytesOut": self.bytes_out
        })
    }
}

#[derive(Clone, Copy, Default)]
struct Minute {
    epoch: u64,
    traffic: Traffic,
    latency: Histogram,
}

#[derive(Clone, Copy, Default)]
struct Histogram {
    buckets: [u64; UPPER_US.len() + 1],
    sum_ns: u128,
    max_us: u64,
}

// Derive one sample for the total, minute, service and API histograms.
#[derive(Clone, Copy)]
struct Timing {
    ns: u128,
    us: u64,
    bucket: usize,
}

impl Histogram {
    fn observe(&mut self, duration: Duration) -> Timing {
        let ns = duration.as_nanos();
        let us = if duration.as_secs() == 0 {
            u64::from(duration.subsec_nanos().div_ceil(1_000))
        } else {
            ns.div_ceil(1_000).min(u128::from(u64::MAX)) as u64
        };
        let bucket = if us <= UPPER_US[0] {
            0
        } else {
            UPPER_US.partition_point(|&limit| limit < us)
        };
        let timing = Timing { ns, us, bucket };
        self.increment(timing);
        timing
    }

    fn increment(&mut self, timing: Timing) {
        self.buckets[timing.bucket] += 1;
        self.sum_ns = self.sum_ns.saturating_add(timing.ns);
        self.max_us = self.max_us.max(timing.us);
    }

    fn merge(&mut self, other: Self) {
        for (count, delta) in self.buckets.iter_mut().zip(other.buckets) {
            *count += delta;
        }
        self.sum_ns = self.sum_ns.saturating_add(other.sum_ns);
        self.max_us = self.max_us.max(other.max_us);
    }

    // Conservative bucket upper bound, clipped to the observed maximum.
    fn percentile_ms(&self, percentile: u64) -> f64 {
        let count: u64 = self.buckets.iter().sum();
        let mut remaining = count.saturating_mul(percentile).div_ceil(100);
        for (&samples, &limit) in self.buckets.iter().zip(UPPER_US.iter()) {
            if samples >= remaining {
                return limit.min(self.max_us) as f64 / 1_000.0;
            }
            remaining -= samples;
        }
        self.max_us as f64 / 1_000.0
    }
}

/// Only generated IDs and fixed classifications enter the bounded event log.
/// They are never exported as timeseries labels.
#[derive(Clone, Copy, Default)]
pub(crate) struct Trace {
    pub revision: u64,
    pub reason: &'static str,
    pub request_id: Option<uuid::Uuid>,
    pub canary: Option<bool>,
}

#[derive(Clone, Default)]
struct Event {
    unix_us: u64,
    trace: Trace,
    service: String,
    route: String,
    method: String,
    status: u16,
    duration: Duration,
    upstream: String,
}

struct Shard {
    total: Traffic,
    latency: Histogram,
    breakdown: dashboard::Breakdown,
    minutes: Box<[Minute; MINUTES]>,
    // Plus unmatched, connection limit, UDP drops and the overflow bucket.
    routes: targets::Rows<Traffic, { ROUTES + 4 }>,
    targets: targets::Targets,
    logs: VecDeque<Event>,
}

impl Default for Shard {
    fn default() -> Self {
        Self {
            total: Traffic::default(),
            latency: Histogram::default(),
            breakdown: dashboard::Breakdown::default(),
            minutes: Box::new([Minute::default(); MINUTES]),
            routes: Default::default(),
            targets: targets::Targets::default(),
            logs: VecDeque::new(),
        }
    }
}

// Keep the mutex of one worker away from its neighbor's frequently written
// counters, including on CPUs with a 128-byte cache line.
#[repr(align(128))]
#[derive(Default)]
struct Worker(Mutex<Shard>);

pub struct Metrics {
    started: Instant,
    started_at_us: u64,
    cpu: Mutex<dashboard::Cpu>,
    active: AtomicU64,
    labels: targets::Labels<ROUTES>,
    registry: targets::Registry,
    shards: [Worker; WORKERS],
}

pub struct Active(Arc<Metrics>);

// The active guard already keeps the registry alive through cancellation and
// response streaming. HTTP access records need only this one strong reference.
impl std::ops::Deref for Active {
    type Target = Metrics;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Relaxed);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn unix_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros() as u64
}

fn timestamp(us: u64) -> String {
    DateTime::from_timestamp_micros(us as i64)
        .unwrap_or_default()
        .to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= ID_BYTES
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

// Only host[:port] is accepted. Never copy URLs, query strings or userinfo
// into the log ring, even if a future adapter passes the wrong string here.
fn safe_endpoint(endpoint: &str) -> &str {
    if endpoint.len() <= 261
        && endpoint.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'[' | b']')
        })
    {
        endpoint
    } else {
        "-"
    }
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            started_at_us: unix_us(),
            cpu: Mutex::default(),
            active: AtomicU64::new(0),
            labels: Default::default(),
            registry: Default::default(),
            shards: std::array::from_fn(|_| Worker::default()),
        }
    }

    #[must_use = "keep the guard for the full request or connection lifetime"]
    pub fn enter(self: &Arc<Self>) -> Active {
        self.active.fetch_add(1, Relaxed);
        Active(Arc::clone(self))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        route: &str,
        method: &str,
        status: u16,
        duration: Duration,
        upstream: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) {
        self.record_target(
            route, method, status, duration, upstream, bytes_in, bytes_out, "",
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_target(
        &self,
        route: &str,
        method: &str,
        status: u16,
        duration: Duration,
        upstream: &str,
        bytes_in: u64,
        bytes_out: u64,
        service: &str,
    ) {
        self.record_target_at(
            route,
            method,
            status,
            duration,
            upstream,
            bytes_in,
            bytes_out,
            service,
            Trace::default(),
        );
    }

    // Capture the revision used to route the request. A later publish can
    // change the live service and route before the response stream finishes.
    #[allow(clippy::too_many_arguments)]
    pub fn record_target_at(
        &self,
        route: &str,
        method: &str,
        status: u16,
        duration: Duration,
        upstream: &str,
        bytes_in: u64,
        bytes_out: u64,
        service: &str,
        trace: Trace,
    ) {
        let delta = Traffic {
            requests: 1,
            errors: u64::from(status >= 400),
            bytes_in,
            bytes_out,
        };
        let mut guard = lock(&self.shards[WORKER.with(|id| *id)].0);
        let shard = &mut *guard;
        let now = unix_us();
        let previous = shard.logs.front();
        let method = if previous.is_some_and(|event| event.method == method)
            || (method.len() <= METHOD_BYTES
                && method
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        {
            method
        } else {
            "OTHER"
        };
        let upstream = if previous.is_some_and(|event| event.upstream == upstream) {
            upstream
        } else {
            safe_endpoint(upstream)
        };
        // A matching row has already passed validation. The shared overflow
        // bucket is never a valid caller-supplied route ID.
        let route = if let Some((label, counts)) = shard.routes.recent()
            && label == route
            && label != OTHER
        {
            counts.add(delta);
            route
        } else {
            let route = if valid_id(route) || matches!(route, "<limit>" | "<udp-drop>") {
                route
            } else {
                UNMATCHED
            };
            shard
                .routes
                .resolve(route, || {
                    if route.starts_with('<') {
                        Arc::from(route)
                    } else {
                        self.labels.admit(route)
                    }
                })
                .add(delta);
            route
        };
        shard.total.add(delta);
        shard.breakdown.record(status, method);
        let timing = shard.latency.observe(duration);
        let epoch = now / MINUTE_US;
        let minute = &mut shard.minutes[epoch as usize % MINUTES];
        if minute.epoch != epoch {
            *minute = Minute {
                epoch,
                ..Default::default()
            };
        }
        minute.traffic.add(delta);
        minute.latency.increment(timing);
        let service = shard
            .targets
            .record(&self.registry, service, route, method, delta, timing);

        // Keep the most recent event first even for identical timestamps.
        // Rotate a full deque in place and reuse its strings across requests.
        if shard.logs.len() == LOGS {
            shard.logs.rotate_right(1);
        } else {
            if shard.logs.is_empty() {
                shard.logs.reserve_exact(LOGS);
            }
            shard.logs.push_front(Event::default());
        }
        let event = &mut shard.logs[0];
        event.unix_us = now;
        event.trace = trace;
        event.status = status;
        event.duration = duration;
        if event.service != service {
            service.clone_into(&mut event.service);
        }
        if event.route != route {
            route.clone_into(&mut event.route);
        }
        if event.method != method {
            method.clone_into(&mut event.method);
        }
        if event.upstream != upstream {
            upstream.clone_into(&mut event.upstream);
        }
    }

    fn collect(&self, include_details: bool) -> Shard {
        let mut merged = Shard::default();
        for worker in &self.shards {
            // Copy only the dense rows under the lock. Lookup indexes never
            // leave their worker. Merge, sort and format off the writer path.
            let guard = lock(&worker.0);
            let total = guard.total;
            let latency = guard.latency;
            let breakdown = guard.breakdown;
            let minutes = guard.minutes.clone();
            let routes = guard.routes.entries.clone();
            let details = include_details.then(|| (guard.targets.snapshot(), guard.logs.clone()));
            drop(guard);

            merged.total.add(total);
            merged.latency.merge(latency);
            merged.breakdown.merge(breakdown);
            if let Some((targets, logs)) = details {
                merged.targets.merge(targets);
                merged.logs.extend(logs);
            }
            for (id, counters) in routes {
                merged.routes.insert(id).add(counters);
            }
            for (slot, sample) in merged.minutes.iter_mut().zip(minutes.iter()) {
                if sample.epoch > slot.epoch {
                    *slot = *sample;
                } else if sample.epoch == slot.epoch {
                    slot.traffic.add(sample.traffic);
                    slot.latency.merge(sample.latency);
                }
            }
        }
        merged
    }

    pub fn snapshot(&self) -> Value {
        let mut data = self.collect(true);
        let mut result = data.total.json();
        result["active"] = self.active.load(Relaxed).into();
        let now = unix_us();
        let elapsed = self.started.elapsed();
        result["startedAt"] = timestamp(self.started_at_us).into();
        result["uptimeSeconds"] = elapsed.as_secs().into();
        result["cpuPercent"] = lock(&self.cpu).read().into();
        result["rps"] = dashboard::rate(&data.minutes, data.total.requests, elapsed, now).into();
        data.breakdown.write(&mut result);
        data.targets.write(&mut result);
        data.latency.write(&mut result, data.total.requests);
        result["rssBytes"] = export::rss_bytes().into();
        result["series"] = series(&data.minutes, now / MINUTE_US);
        let mut routes = data.routes.entries;
        routes
            .sort_unstable_by(|(a, x), (b, y)| y.requests.cmp(&x.requests).then_with(|| a.cmp(b)));
        result["routes"] = Value::Array(
            routes
                .into_iter()
                .map(|(id, counters)| {
                    let mut item = counters.json();
                    item["id"] = id.as_ref().into();
                    item
                })
                .collect(),
        );

        data.logs
            .make_contiguous()
            .sort_by_key(|event| Reverse(event.unix_us));
        result["logs"] = Value::Array(data.logs.into_iter().take(LOGS).map(|event| {
            let mut row = json!({
                "time": timestamp(event.unix_us), "route": event.route, "method": event.method,
                "service": event.service, "revision": event.trace.revision,
                "status": event.status, "durationMs": event.duration.as_nanos() as f64 / 1_000_000.0, "upstream": event.upstream
            });
            if !event.trace.reason.is_empty() {
                row["reason"] = json!(event.trace.reason);
            }
            if let Some(id) = event.trace.request_id {
                row["requestId"] = json!(id.to_string());
            }
            if let Some(canary) = event.trace.canary {
                row["canary"] = json!(canary);
            }
            row
        }).collect());
        result
    }
}

fn series(slots: &[Minute; MINUTES], current: u64) -> Value {
    let first = current.saturating_sub(MINUTES as u64 - 1);
    Value::Array(
        (first..=current)
            .map(|epoch| {
                let minute = &slots[epoch as usize % MINUTES];
                let mut item = if minute.epoch == epoch {
                    minute.traffic.json()
                } else {
                    Traffic::default().json()
                };
                item["p95Ms"] = if minute.epoch == epoch {
                    minute.latency.percentile_ms(95)
                } else {
                    0.0
                }
                .into();
                item["time"] = timestamp(epoch * MINUTE_US).into();
                item
            })
            .collect(),
    )
}
