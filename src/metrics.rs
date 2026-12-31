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
pub(crate) mod hourly;
mod live;
mod targets;
#[cfg(test)]
mod tests;
mod writer;

pub(crate) use live::{GrpcStatus, SessionKind, Upload, WsContext};
pub(crate) use writer::MeasuredWriter;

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
    latency: Durations,
}

/// Each event increments only one distribution. The original all-event
/// histogram is assembled on reads to avoid a second update on HTTP traffic.
#[derive(Clone, Copy, Default)]
struct Durations {
    http: Histogram,
    other: Histogram,
}

impl Durations {
    fn select(&mut self, http: bool) -> &mut Histogram {
        if http {
            &mut self.http
        } else {
            &mut self.other
        }
    }

    fn all(&self) -> Histogram {
        let mut combined = self.http;
        combined.merge(self.other);
        combined
    }

    fn merge(&mut self, other: Self) {
        self.http.merge(other.http);
        self.other.merge(other.other);
    }
}

type Histogram = Distribution<{ UPPER_US.len() + 1 }>;

#[derive(Clone, Copy)]
struct Distribution<const N: usize> {
    buckets: [u64; N],
    sum_ns: u128,
    max_us: u64,
}

impl<const N: usize> Default for Distribution<N> {
    fn default() -> Self {
        Self {
            buckets: [0; N],
            sum_ns: 0,
            max_us: 0,
        }
    }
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
        self.observe_with(duration, &UPPER_US)
    }

    fn percentile_ms(&self, percentile: u64) -> f64 {
        self.percentile_with(percentile, &UPPER_US)
    }
}

impl<const N: usize> Distribution<N> {
    fn count(&self) -> u64 {
        self.buckets.iter().sum()
    }

    fn mean_ms(&self) -> f64 {
        self.sum_ns as f64 / self.count().max(1) as f64 / 1e6
    }

    fn observe_with(&mut self, duration: Duration, limits: &[u64]) -> Timing {
        debug_assert_eq!(limits.len() + 1, N);
        let ns = duration.as_nanos();
        let us = if duration.as_secs() == 0 {
            u64::from(duration.subsec_nanos().div_ceil(1_000))
        } else {
            ns.div_ceil(1_000).min(u128::from(u64::MAX)) as u64
        };
        let bucket = if us <= limits[0] {
            0
        } else {
            limits.partition_point(|&limit| limit < us)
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
    fn percentile_with(&self, percentile: u64, limits: &[u64]) -> f64 {
        debug_assert_eq!(limits.len() + 1, N);
        let count = self.count();
        let mut remaining = count.saturating_mul(percentile).div_ceil(100);
        for (&samples, &limit) in self.buckets.iter().zip(limits) {
            if samples >= remaining {
                return limit.min(self.max_us) as f64 / 1_000.0;
            }
            remaining -= samples;
        }
        self.max_us as f64 / 1_000.0
    }
}

/// Only generated IDs and fixed classifications enter the bounded event log.
/// The RPC code is the only field here exported as a fixed timeseries label.
#[derive(Clone, Copy, Default)]
pub(crate) struct Trace {
    pub revision: u64,
    pub reason: &'static str,
    pub request_id: Option<uuid::Uuid>,
    pub canary: Option<bool>,
    pub http: bool,
    pub grpc_status: Option<GrpcStatus>,
    pub streamed_in: bool,
    pub streamed_out: bool,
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
    latency: Durations,
    live: live::Totals,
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
            latency: Durations::default(),
            live: live::Totals::default(),
            breakdown: dashboard::Breakdown::default(),
            minutes: Box::new([Minute::default(); MINUTES]),
            routes: Default::default(),
            targets: targets::Targets::default(),
            logs: VecDeque::new(),
        }
    }
}

impl Shard {
    fn account(&mut self, now: u64, delta: Traffic) -> &mut Minute {
        self.total.add(delta);
        let epoch = now / MINUTE_US;
        let minute = &mut self.minutes[epoch as usize % MINUTES];
        if minute.epoch != epoch {
            *minute = Minute {
                epoch,
                ..Default::default()
            };
        }
        minute.traffic.add(delta);
        minute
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
    active_sessions: [AtomicU64; live::PROTOCOLS.len()],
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

fn safe_method(method: &str) -> &str {
    if method.len() <= METHOD_BYTES
        && method
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        method
    } else {
        "OTHER"
    }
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
            active_sessions: Default::default(),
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

    fn worker(&self) -> MutexGuard<'_, Shard> {
        lock(&self.shards[WORKER.with(|id| *id)].0)
    }

    /// Keep per-frame work independent of label admission and event logging.
    pub(crate) fn stream_bytes(&self, bytes_in: u64, bytes_out: u64) {
        if bytes_in != 0 || bytes_out != 0 {
            self.worker().account(
                unix_us(),
                Traffic {
                    bytes_in,
                    bytes_out,
                    ..Traffic::default()
                },
            );
        }
    }

    fn record_route<'a>(&self, shard: &mut Shard, route: &'a str, delta: Traffic) -> &'a str {
        // A matching row has already passed validation. The shared overflow
        // bucket is never a valid caller-supplied route ID.
        if let Some((label, counts)) = shard.routes.recent()
            && label == route
            && label != OTHER
        {
            counts.add(delta);
            return route;
        }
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
        let mut guard = self.worker();
        let shard = &mut *guard;
        let failed = match trace.grpc_status {
            Some(code) => shard.live.record_rpc(code, status),
            None => status >= 400,
        };
        let delta = Traffic {
            requests: 1,
            errors: u64::from(failed),
            bytes_in,
            bytes_out,
        };
        let now = unix_us();
        let previous = shard.logs.front();
        let method = if previous.is_some_and(|event| event.method == method) {
            method
        } else {
            safe_method(method)
        };
        let upstream = if previous.is_some_and(|event| event.upstream == upstream) {
            upstream
        } else {
            safe_endpoint(upstream)
        };
        let route = self.record_route(shard, route, delta);
        // Real HTTP callbacks identify themselves so extension methods named
        // after transport protocols cannot masquerade as L4 sessions.
        let http = trace.http
            || (!matches!(method, "TCP" | "TLS" | "UDP")
                && !matches!(route, "<limit>" | "<udp-drop>"));
        shard
            .breakdown
            .record(status, if http { "" } else { method });
        let timing = shard.latency.select(http).observe(duration);
        // The full byte counts always belong to the selected objects. Global
        // and minute counters have already seen any streamed direction.
        let remaining = Traffic {
            bytes_in: if trace.streamed_in { 0 } else { bytes_in },
            bytes_out: if trace.streamed_out { 0 } else { bytes_out },
            ..delta
        };
        shard
            .account(now, remaining)
            .latency
            .select(http)
            .increment(timing);
        let service = shard.targets.record(
            &self.registry,
            service,
            route,
            if http { method } else { "" },
            delta,
            Some(timing),
        );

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
            let live = guard.live;
            let breakdown = guard.breakdown;
            let routes = guard.routes.entries.clone();
            // Prometheus does not expose minute rows or recent logs.
            let details = include_details.then(|| {
                (
                    guard.targets.snapshot(),
                    guard.logs.clone(),
                    guard.minutes.clone(),
                )
            });
            drop(guard);

            merged.total.add(total);
            merged.latency.merge(latency);
            merged.live.merge(live);
            merged.breakdown.merge(breakdown);
            for (id, counters) in routes {
                merged.routes.insert(id).add(counters);
            }
            let Some((targets, logs, minutes)) = details else {
                continue;
            };
            merged.targets.merge(targets);
            merged.logs.extend(logs);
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
        data.latency.all().write(&mut result);
        let mut http = json!({"samples": data.latency.http.count()});
        data.latency.http.write(&mut http);
        result["http"] = http;
        data.live.write(&mut result, &self.active_sessions);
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
            if let Some(code) = event.trace.grpc_status {
                row["grpcStatus"] = code.label().into();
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
                let latency = if minute.epoch == epoch {
                    minute.latency
                } else {
                    Durations::default()
                };
                item["p95Ms"] = latency.all().percentile_ms(95).into();
                item["httpSamples"] = latency.http.count().into();
                item["httpP95Ms"] = latency.http.percentile_ms(95).into();
                item["time"] = timestamp(epoch * MINUTE_US).into();
                item
            })
            .collect(),
    )
}
