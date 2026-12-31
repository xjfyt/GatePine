//! Per-service smooth weighted round robin with bounded passive/active health state.
//! A snapshot change makes reports from an incompatible generation ineffective.
mod dns;
mod limits;
#[cfg(test)]
mod tests;

use crate::{
    model::{Config, Endpoint, Service},
    runtime::Runtime,
};
pub(crate) use dns::AddressLease;
pub use dns::Resolver;
use futures_util::{StreamExt, stream};
pub(crate) use limits::Flight;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(10);
const CHECK_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_PROBES: usize = 16;

#[derive(Default)]
pub struct Pool {
    resolver: Resolver,
    groups: RwLock<HashMap<String, Arc<Group>>>,
    limits: limits::Registry,
    changed: tokio::sync::Notify,
}

/// Keep all attempts on the same service generation. Validation bounds a service
/// to 256 endpoints and five retries, so the history fits inline with no allocation.
pub struct Selection {
    group: Arc<Group>,
    node: u8,
    retries_used: u8,
    tried: [u8; 5],
}
impl Selection {
    pub fn endpoint(&self) -> &Endpoint {
        &self.group.spec.endpoints[usize::from(self.node)]
    }
    pub fn report(self, success: bool) {
        self.group
            .record_node(usize::from(self.node), false, success);
    }
    pub fn can_retry(&self) -> bool {
        self.retries_used < self.group.spec.retries
            && usize::from(self.retries_used) < self.tried.len()
    }
    /// Account for this failure even when the retry budget has run out.
    pub fn after_failure(mut self) -> Option<Self> {
        self.group.record_node(usize::from(self.node), false, false);
        if !self.can_retry() {
            return None;
        }
        self.tried[usize::from(self.retries_used)] = self.node;
        self.retries_used += 1;
        let tried = &self.tried[..usize::from(self.retries_used)];
        self.node = self
            .group
            .choose_index(Instant::now(), tried)?
            .try_into()
            .ok()?;
        Some(self)
    }
}

/// The service and its scheduling state must belong to the same snapshot.
/// An unbound index (tests, offline simulation) can still resolve via the pool.
pub(crate) struct Backend<'a> {
    pub service: &'a Service,
    pub group: Option<&'a Arc<Group>>,
}

impl Backend<'_> {
    pub fn select(&self, pool: &Pool) -> Option<Selection> {
        match self.group {
            Some(group) => Pool::select_group(group.clone()),
            None => pool.select(self.service),
        }
    }
}

pub(crate) struct Group {
    spec: Service,
    nodes: Mutex<Vec<State>>,
    // With one choice there is no weight cursor. While healthy, successful
    // requests have no effect on the state. All transitions still take the
    // nodes lock, including the first failure and the last recovery probe.
    single_clean: AtomicBool,
}

#[derive(Default, Clone)]
struct State {
    score: i64,
    failures: u8,
    recovered: u8,
    down_since: Option<Instant>,
}

impl State {
    fn eligible(&self, now: Instant, active: bool) -> bool {
        self.down_since
            .is_none_or(|t| !active && now.duration_since(t) >= INTERVAL)
    }

    fn record(&mut self, now: Instant, active_check: bool, ok: bool) {
        if ok {
            self.failures = 0;
            if self.down_since.is_some() {
                self.recovered = self.recovered.saturating_add(1);
                if !active_check || self.recovered >= 2 {
                    self.down_since = None;
                    self.recovered = 0;
                }
            }
        } else {
            self.recovered = 0;
            self.failures = self.failures.saturating_add(1);
            if self.failures >= 3 || self.down_since.is_some() {
                self.down_since = Some(now);
                self.score = 0;
            }
        }
    }
}

impl Group {
    fn new(spec: &Service) -> Self {
        Self {
            spec: spec.clone(),
            single_clean: AtomicBool::new(spec.endpoints.len() == 1),
            nodes: Mutex::new(vec![State::default(); spec.endpoints.len()]),
        }
    }

    // Notes, inbound ACLs and telemetry affect neither upstream health nor
    // the weighted schedule. Keep those lists out of per-request comparisons.
    fn same_upstream(&self, service: &Service) -> bool {
        self.spec.id == service.id
            && self.spec.protocol == service.protocol
            && self.spec.endpoints == service.endpoints
            && self.spec.health_path == service.health_path
            && self.spec.health_host == service.health_host
            && self.spec.server_name == service.server_name
            && self.spec.preserve_host == service.preserve_host
            && self.spec.timeout_ms == service.timeout_ms
            && self.spec.retries == service.retries
    }

    fn states(&self) -> std::sync::MutexGuard<'_, Vec<State>> {
        self.nodes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn choose_index(&self, now: Instant, tried: &[u8]) -> Option<usize> {
        if self.single_clean.load(Ordering::Acquire) {
            return Some(0);
        }
        let mut nodes = self.states();
        let active = !self.spec.health_path.is_empty();
        if let [only] = nodes.as_mut_slice() {
            if !only.eligible(now, active) {
                return None;
            }
            if only.down_since.is_some() {
                only.down_since = Some(now);
            }
            return Some(0);
        }
        for standby in [false, true] {
            let mut best = None;
            let mut oldest = None;
            let mut best_score = i64::MIN;
            let mut total = 0;
            for (index, (ep, state)) in self.spec.endpoints.iter().zip(nodes.iter_mut()).enumerate()
            {
                if ep.backup != standby || !state.eligible(now, active) {
                    continue;
                }
                // Only untried peers take part in this weighted draw. When the
                // tier is exhausted, reuse its least recently tried healthy peer
                // before considering standby nodes, without changing its score.
                if let Some(last) = tried.iter().rposition(|&n| usize::from(n) == index) {
                    if oldest.is_none_or(|(previous, _)| last < previous) {
                        oldest = Some((last, index));
                    }
                    continue;
                }
                let weight = i64::from(ep.weight.max(1));
                total += weight;
                state.score += weight;
                if state.score > best_score {
                    best_score = state.score;
                    best = Some(index);
                }
            }
            if let Some(index) = best.or_else(|| oldest.map(|(_, index)| index)) {
                let state = &mut nodes[index];
                state.score -= total;
                // A passive retry reserves one trial until it reports or times out.
                if state.down_since.is_some() {
                    state.down_since = Some(now);
                }
                return Some(index);
            }
        }
        None
    }

    fn record(&self, endpoint: &Endpoint, probe: bool, success: bool) {
        if let Some(i) = self.spec.endpoints.iter().position(|ep| ep == endpoint) {
            self.record_node(i, probe, success);
        }
    }

    fn record_node(&self, i: usize, probe: bool, success: bool) {
        if success && self.single_clean.load(Ordering::Acquire) {
            return;
        }
        let mut states = self.states();
        // Late replies from in-flight traffic must not bypass probe recovery.
        if !probe && !self.spec.health_path.is_empty() && states[i].down_since.is_some() {
            return;
        }
        states[i].record(Instant::now(), probe, success);
        if let [node] = states.as_slice() {
            self.single_clean.store(
                node.failures == 0 && node.down_since.is_none(),
                Ordering::Release,
            );
        }
    }
}

impl Pool {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn resolver(&self) -> Resolver {
        self.resolver.clone()
    }
    pub async fn resolve(&self, endpoint: &Endpoint) -> std::io::Result<Vec<SocketAddr>> {
        self.resolver.lookup(&endpoint.host, endpoint.port).await
    }

    pub(crate) fn existing(&self, spec: &Service) -> Option<Arc<Group>> {
        let pool = self.groups.read().unwrap_or_else(|e| e.into_inner());
        pool.get(&spec.id)
            .filter(|g| g.same_upstream(spec))
            .cloned()
    }

    /// Called by the single publisher. Build fresh state off the hot path
    /// and retain unchanged services, including their cooldowns, across reloads.
    pub fn reconcile(&self, config: &Config) {
        self.limits.reconcile(config);
        let current = self.groups.read().unwrap_or_else(|e| e.into_inner());
        let mut changed = current.len() != config.services.len();
        let mut next = HashMap::with_capacity(config.services.len());
        for spec in &config.services {
            let group = match current.get(&spec.id) {
                Some(group) if group.same_upstream(spec) => group.clone(),
                _ => {
                    changed = true;
                    Arc::new(Group::new(spec))
                }
            };
            next.insert(spec.id.clone(), group);
        }
        drop(current);
        if changed {
            let old = std::mem::replace(
                &mut *self.groups.write().unwrap_or_else(|e| e.into_inner()),
                next,
            );
            drop(old);
            self.changed.notify_one();
        }
    }

    pub fn select(&self, service: &Service) -> Option<Selection> {
        let group = self
            .existing(service)
            .unwrap_or_else(|| Arc::new(Group::new(service)));
        Self::select_group(group)
    }

    fn select_group(group: Arc<Group>) -> Option<Selection> {
        // No clock read is needed for a healthy single-endpoint service.
        let node = if group.single_clean.load(Ordering::Acquire) {
            0
        } else {
            group.choose_index(Instant::now(), &[])?.try_into().ok()?
        };
        Some(Selection {
            group,
            node,
            retries_used: 0,
            tried: [0; 5],
        })
    }

    pub fn health(&self, config: &Config) -> Value {
        let mut result = Vec::new();
        for spec in &config.services {
            let states = self.existing(spec).map(|g| g.states().clone());
            for (i, endpoint) in spec.endpoints.iter().enumerate() {
                let endpoint = if endpoint.host.contains(':') && !endpoint.host.starts_with('[') {
                    format!("[{}]:{}", endpoint.host, endpoint.port)
                } else {
                    format!("{}:{}", endpoint.host, endpoint.port)
                };
                let healthy = states
                    .as_ref()
                    .is_none_or(|states| states[i].down_since.is_none());
                result.push(json!({"service":spec.id,"endpoint":endpoint,"healthy":healthy}));
            }
        }
        Value::Array(result)
    }
}

async fn tcp_probe(pool: &Pool, ep: &Endpoint) -> bool {
    match pool.resolve(ep).await {
        Ok(addrs) => tokio::net::TcpStream::connect(addrs.as_slice())
            .await
            .is_ok(),
        Err(_) => false,
    }
}

async fn probe(rt: &Runtime, group: Arc<Group>, i: usize) {
    let svc = &group.spec;
    let ep = &svc.endpoints[i];
    let ok = tokio::time::timeout(CHECK_TIMEOUT, async {
        if svc.protocol == "tcp" {
            tcp_probe(&rt.pool, ep).await
        } else {
            rt.client.probe(svc, ep).await
        }
    })
    .await
    .unwrap_or(false);
    group.record(ep, true, ok);
}

async fn sweep(rt: &Runtime) {
    let active = rt
        .pool
        .groups
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .filter(|g| !g.spec.health_path.is_empty() && g.spec.protocol != "udp")
        .cloned()
        .collect::<Vec<_>>();
    let jobs = active
        .into_iter()
        .flat_map(|g| (0..g.spec.endpoints.len()).map(move |i| (g.clone(), i)));
    stream::iter(jobs)
        .for_each_concurrent(MAX_PROBES, |(group, i)| probe(rt, group, i))
        .await;
}

pub async fn run(rt: Arc<Runtime>) {
    // Changes are coalesced. An in-flight sweep is dropped on publication,
    // so removed endpoints never wait in a long queue behind slow servers.
    let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + INTERVAL, INTERVAL);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut run_now = false;
    loop {
        if !run_now {
            tokio::select! {
                biased;
                _=rt.cancel.cancelled()=>break,
                _=rt.pool.changed.notified()=>timer.reset(),
                _=timer.tick()=>(),
            }
        }
        run_now = tokio::select! {
            biased;
            _=rt.cancel.cancelled()=>break,
            _=rt.pool.changed.notified()=>{timer.reset(); true},
            _=sweep(&rt)=>false,
        };
    }
}
