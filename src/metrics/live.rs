//! Fixed protocol dimensions. No session map, per-stream timer or payload
//! history is needed. A guard closes its sample even on cancellation.
use super::{Distribution, Metrics, Traffic, UPPER_US};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
    time::Instant,
};

pub(super) const PROTOCOLS: [&str; 4] = ["TCP", "TLS", "UDP", "WebSocket"];
#[derive(Clone, Copy)]
pub(crate) enum SessionKind {
    Tcp,
    Tls,
    Udp,
    WebSocket,
}

// Extend only four session distributions. Copying this tail into thousands
// of HTTP service and API histograms would waste memory on idle routes.
const LONG_SECONDS: [u64; 11] = [
    180, 300, 600, 900, 1_800, 3_600, 7_200, 21_600, 43_200, 86_400, 604_800,
];
pub(super) const SESSION_UPPER_US: [u64; UPPER_US.len() + LONG_SECONDS.len()] = {
    let mut limits = [0; UPPER_US.len() + LONG_SECONDS.len()];
    let mut i = 0;
    while i < limits.len() {
        limits[i] = if i < UPPER_US.len() {
            UPPER_US[i]
        } else {
            LONG_SECONDS[i - UPPER_US.len()] * 1_000_000
        };
        i += 1;
    }
    limits
};
type SessionTimes = Distribution<{ SESSION_UPPER_US.len() + 1 }>;

pub(super) const RPC_LABELS: [&str; 20] = [
    "0",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "10",
    "11",
    "12",
    "13",
    "14",
    "15",
    "16",
    "missing",
    "invalid",
    "cancelled",
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GrpcStatus(u8);

impl GrpcStatus {
    pub const MISSING: Self = Self(17);
    pub const INVALID: Self = Self(18);
    pub const CANCELLED: Self = Self(19);

    pub fn parse(value: &[u8]) -> Self {
        match value {
            [n @ b'0'..=b'9'] => Self(n - b'0'),
            [b'1', n @ b'0'..=b'6'] => Self(10 + n - b'0'),
            _ => Self::INVALID,
        }
    }

    pub(super) fn label(self) -> &'static str {
        RPC_LABELS[self.0 as usize]
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Totals {
    pub sessions: [SessionTimes; PROTOCOLS.len()],
    pub rpc: [u64; RPC_LABELS.len()],
    rpc_errors: u64,
}

impl Totals {
    pub fn record_rpc(&mut self, code: GrpcStatus, status: u16) -> bool {
        self.rpc[code.0 as usize] += 1;
        let failed = status != 200 || code.0 != 0;
        self.rpc_errors += u64::from(failed);
        failed
    }

    pub fn merge(&mut self, other: Self) {
        for (row, delta) in self.sessions.iter_mut().zip(other.sessions) {
            row.merge(delta);
        }
        for (count, delta) in self.rpc.iter_mut().zip(other.rpc) {
            *count += delta;
        }
        self.rpc_errors += other.rpc_errors;
    }

    pub fn write(&self, result: &mut Value, active: &[AtomicU64; PROTOCOLS.len()]) {
        result["sessions"] = Value::Array(
            PROTOCOLS
                .iter()
                .enumerate()
                .map(|(i, protocol)| {
                    let hist = &self.sessions[i];
                    json!({
                        "protocol": protocol, "active": active[i].load(Relaxed),
                        "completed": hist.count(), "avgMs": hist.mean_ms(),
                        "p95Ms": hist.percentile_with(95, &SESSION_UPPER_US)
                    })
                })
                .collect(),
        );
        let statuses: Vec<_> = RPC_LABELS
            .iter()
            .zip(self.rpc)
            .filter(|(_, n)| *n != 0)
            .map(|(status, requests)| json!({"status": status, "requests": requests}))
            .collect();
        result["grpc"] = json!({
            "requests": self.rpc.iter().sum::<u64>(), "errors": self.rpc_errors, "statuses": statuses,
        });
    }
}

pub(crate) struct SessionGuard {
    metrics: Arc<Metrics>,
    kind: SessionKind,
    start: Instant,
}

impl Metrics {
    #[must_use = "hold until both directions of a session have stopped"]
    pub(crate) fn session(self: &Arc<Self>, kind: SessionKind) -> SessionGuard {
        self.active_sessions[kind as usize].fetch_add(1, Relaxed);
        SessionGuard {
            metrics: Arc::clone(self),
            kind,
            start: Instant::now(),
        }
    }

    // These bytes already entered the global and minute counters. Reuse the
    // same label limits as the access event without creating a second sample.
    fn append_bytes(
        &self,
        route: &str,
        service: &str,
        method: &str,
        bytes_in: u64,
        bytes_out: u64,
    ) {
        if bytes_in == 0 && bytes_out == 0 {
            return;
        }
        let mut shard = self.worker();
        let delta = Traffic {
            bytes_in,
            bytes_out,
            ..Traffic::default()
        };
        let route = self.record_route(&mut shard, route, delta);
        shard
            .targets
            .record(&self.registry, service, route, method, delta, None);
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let index = self.kind as usize;
        let elapsed = self.start.elapsed();
        self.metrics.worker().live.sessions[index].observe_with(elapsed, &SESSION_UPPER_US);
        self.metrics.active_sessions[index].fetch_sub(1, Relaxed);
    }
}

/// The upstream can still pull request frames after a full-duplex response
/// has ended. Retain bounded target IDs only when the upload outlives Access.
pub(crate) struct Upload {
    metrics: Arc<Metrics>,
    bytes: AtomicU64,
    tail: OnceLock<Box<UploadTail>>,
}

struct UploadTail {
    accounted: u64,
    route: Box<str>,
    service: Box<str>,
    method: Box<str>,
}

fn target_label(id: &str) -> Box<str> {
    if super::valid_id(id) {
        id.into()
    } else {
        "".into()
    }
}

impl Upload {
    pub(crate) fn new(metrics: &Arc<Metrics>) -> Arc<Self> {
        Arc::new(Self {
            metrics: Arc::clone(metrics),
            bytes: AtomicU64::new(0),
            tail: OnceLock::new(),
        })
    }

    pub(crate) fn observe(&self, n: u64) {
        self.bytes.fetch_add(n, Relaxed);
        self.metrics.stream_bytes(n, 0);
    }

    pub(crate) fn finish(self: Arc<Self>, route: &str, service: &str, method: &str) -> u64 {
        match Arc::try_unwrap(self) {
            Ok(mut complete) => *complete.bytes.get_mut(),
            Err(shared) => {
                let accounted = shared.bytes.load(Relaxed);
                shared.tail.get_or_init(|| {
                    Box::new(UploadTail {
                        accounted,
                        route: target_label(route),
                        service: target_label(service),
                        method: super::safe_method(method).into(),
                    })
                });
                accounted
            }
        }
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        if let Some(tail) = self.tail.get() {
            let remaining = self.bytes.get_mut().saturating_sub(tail.accounted);
            self.metrics
                .append_bytes(&tail.route, &tail.service, &tail.method, remaining, 0);
        }
    }
}

// Use a one-word request extension so a normal upstream exchange doesn't
// keep the labels in its future. Only an upgrade candidate creates this.
#[derive(Clone)]
pub(crate) struct WsContext(Arc<Upgrade>);

struct Upgrade {
    metrics: Arc<Metrics>,
    route: Box<str>,
    service: Box<str>,
}

impl WsContext {
    pub(crate) fn new(metrics: Arc<Metrics>, route: &str, service: &str) -> Self {
        Self(Arc::new(Upgrade {
            metrics,
            route: target_label(route),
            service: target_label(service),
        }))
    }

    pub(crate) fn start(self) -> WsSession {
        WsSession {
            _session: self.0.metrics.session(SessionKind::WebSocket),
            context: self,
            ingress: AtomicU64::new(0),
            egress: AtomicU64::new(0),
        }
    }
}

pub(crate) struct WsSession {
    _session: SessionGuard,
    context: WsContext,
    ingress: AtomicU64,
    egress: AtomicU64,
}

impl WsSession {
    pub(crate) fn bytes_in(&self, bytes: u64) {
        self.ingress.fetch_add(bytes, Relaxed);
        self.context.0.metrics.stream_bytes(bytes, 0);
    }

    pub(crate) fn bytes_out(&self, bytes: u64) {
        self.egress.fetch_add(bytes, Relaxed);
        self.context.0.metrics.stream_bytes(0, bytes);
    }
}

impl Drop for WsSession {
    fn drop(&mut self) {
        let bytes_in = *self.ingress.get_mut();
        let bytes_out = *self.egress.get_mut();
        // The HTTP 101 already supplied the request, timing and access log.
        let target = &self.context.0;
        target
            .metrics
            .append_bytes(&target.route, &target.service, "GET", bytes_in, bytes_out);
    }
}
