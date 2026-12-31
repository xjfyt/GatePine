//! Smooth weighted round robin and opt-in affinity share each service's health state.
//! A snapshot change makes reports from an incompatible generation ineffective.
mod dns;
mod limits;
#[cfg(test)]
mod tests;

use crate::{
    affinity::{self, EndpointTag, Key},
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
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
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

/// New attempts never push the total deadline forward, even after a failure
/// that happened well before the per-attempt timeout.
pub(crate) struct AttemptBudget {
    limit: Duration,
    total: tokio::time::Instant,
    current: tokio::time::Instant,
}

impl AttemptBudget {
    pub(crate) fn new(service: &Service) -> Self {
        let now = tokio::time::Instant::now();
        let total = match service.timeout_ms {
            0 => 30_000,
            ms => ms.min(3_600_000),
        };
        let limit = Duration::from_millis(match service.attempt_timeout_ms {
            0 => total,
            ms => ms.min(total),
        });
        Self {
            limit,
            total: now + Duration::from_millis(total),
            current: now + limit,
        }
    }

    pub(crate) fn deadline(&self) -> tokio::time::Instant {
        self.current
    }

    pub(crate) fn advance(&mut self) -> bool {
        self.advance_at(tokio::time::Instant::now())
    }

    fn advance_at(&mut self, now: tokio::time::Instant) -> bool {
        if now >= self.total {
            return false;
        }
        self.current = self.total.min(now + self.limit);
        true
    }
}

// The high bit and count share one modification order. Once maintenance starts,
// no stale selector can claim a new attempt after an operator observes zero.
const DRAIN: usize = 1 << (usize::BITS - 1);

#[derive(Default)]
struct Activity {
    packed: AtomicUsize,
}

impl Activity {
    fn set_drain(&self, drain: bool) {
        if drain {
            self.packed.fetch_or(DRAIN, Ordering::Relaxed);
        } else {
            self.packed.fetch_and(!DRAIN, Ordering::Relaxed);
        }
    }
    fn draining(&self) -> bool {
        self.packed.load(Ordering::Relaxed) & DRAIN != 0
    }
    fn count(&self) -> usize {
        self.packed.load(Ordering::Relaxed) & !DRAIN
    }
    fn acquire(self: &Arc<Self>) -> Option<NodeFlight> {
        self.packed
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                if n < DRAIN - 1 { Some(n + 1) } else { None }
            })
            .ok()?;
        Some(NodeFlight(self.clone()))
    }
}

/// Only the activity counter follows a long-lived stream. Old service specs,
/// scheduler generations and route tables can all be dropped independently.
pub(crate) struct NodeFlight(Arc<Activity>);

impl Drop for NodeFlight {
    fn drop(&mut self) {
        self.0.packed.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Keep all attempts on the same service generation. Validation bounds a service
/// to 256 endpoints and five retries, so the history fits inline with no allocation.
pub struct Selection {
    group: Arc<Group>,
    node: u8,
    retries_used: u8,
    tried: [u8; 5],
    key: Option<Key>,
}
impl Selection {
    pub fn endpoint(&self) -> &Endpoint {
        &self.group.spec.endpoints[usize::from(self.node)]
    }
    pub(crate) fn start(mut self) -> Option<(Self, NodeFlight)> {
        // A publication can begin draining the chosen node between the draw
        // and admission. Redraw within this generation, without charging a
        // failed attempt to a node that was never contacted.
        for _ in 0..self.group.activity.len() {
            if let Some(flight) = self.group.activity[usize::from(self.node)].acquire() {
                return Some((self, flight));
            }
            let tried = &self.tried[..usize::from(self.retries_used)];
            self.node = self.group.next(tried, self.key.as_ref())?;
        }
        None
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
        self.node = self.group.next(tried, self.key.as_ref())?;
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
        self.select_with(pool, None)
    }

    pub(crate) fn select_with(&self, pool: &Pool, key: Option<Key>) -> Option<Selection> {
        let group = self
            .group
            .cloned()
            .or_else(|| pool.existing(self.service))
            .unwrap_or_else(|| Arc::new(Group::new(self.service)));
        Pool::select_group(group, key)
    }
}

pub(crate) struct Group {
    spec: Service,
    nodes: Mutex<Vec<State>>,
    activity: Vec<Arc<Activity>>,
    // Created on first sticky draw and immutable for this service generation.
    tags: OnceLock<Box<[EndpointTag]>>,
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
        Self::published(spec, None)
    }

    fn published(spec: &Service, previous: Option<&Self>) -> Self {
        let mut nodes = vec![State::default(); spec.endpoints.len()];
        let mut activity = Vec::with_capacity(spec.endpoints.len());
        let previous = previous.filter(|p| p.spec.protocol == spec.protocol);
        let positions = previous.map(|p| {
            p.spec
                .endpoints
                .iter()
                .enumerate()
                .map(|(i, peer)| (peer.identity(), i))
                .collect::<HashMap<_, _>>()
        });
        let previous_states = previous
            .filter(|p| {
                p.spec.health_path == spec.health_path
                    && p.spec.health_host == spec.health_host
                    && p.spec.server_name == spec.server_name
                    && p.spec.preserve_host == spec.preserve_host
                    && p.spec.host_header == spec.host_header
            })
            .map(|p| p.states().clone());
        for (i, ep) in spec.endpoints.iter().enumerate() {
            // Validation rejects duplicate host/port pairs. Match by identity
            // rather than index so that reordering never swaps live counts.
            let shared = previous
                .and_then(|p| {
                    let old = *positions.as_ref()?.get(&ep.identity())?;
                    if let Some(states) = &previous_states {
                        nodes[i] = states[old].clone();
                        nodes[i].score = 0;
                    }
                    Some(p.activity[old].clone())
                })
                .unwrap_or_default();
            shared.set_drain(ep.drain);
            activity.push(shared);
        }
        let single_clean = nodes.len() == 1
            && !spec.endpoints[0].drain
            && nodes[0].failures == 0
            && nodes[0].down_since.is_none();
        Self {
            spec: spec.clone(),
            single_clean: AtomicBool::new(single_clean),
            nodes: Mutex::new(nodes),
            activity,
            tags: OnceLock::new(),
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
            && self.spec.host_header == service.host_header
            && self.spec.timeout_ms == service.timeout_ms
            && self.spec.attempt_timeout_ms == service.attempt_timeout_ms
            && self.spec.retries == service.retries
    }

    fn states(&self) -> std::sync::MutexGuard<'_, Vec<State>> {
        self.nodes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next(&self, tried: &[u8], key: Option<&Key>) -> Option<u8> {
        // No clock, lock or endpoint digest for a healthy single node.
        if self.single_clean.load(Ordering::Acquire) {
            return (!self.activity[0].draining()).then_some(0);
        }
        let index = match key {
            Some(key) if self.activity.len() > 1 => self.sticky(key, tried),
            _ => self.choose_index(Instant::now(), tried),
        };
        index?.try_into().ok()
    }

    // Keep the bounded scratch space off the async exchange and default path.
    // A key never becomes an entry in a service-wide map.
    #[inline(never)]
    fn sticky(&self, key: &Key, tried: &[u8]) -> Option<usize> {
        let mut scratch = [0; 256];
        let costs = scratch.get_mut(..self.spec.endpoints.len())?;
        let tags = self.tags.get_or_init(|| {
            self.spec
                .endpoints
                .iter()
                .map(|ep| EndpointTag::new(&self.spec, ep))
                .collect()
        });
        for (cost, tag) in costs.iter_mut().zip(tags.iter()) {
            *cost = key.cost(tag);
        }
        // Check cooldowns after the potentially expensive scoring and lock wait.
        let mut nodes = self.states();
        self.draw(&mut nodes, Instant::now(), tried, Some(costs))
    }

    fn choose_index(&self, now: Instant, tried: &[u8]) -> Option<usize> {
        let mut nodes = self.states();
        let active = !self.spec.health_path.is_empty();
        if let [only] = nodes.as_mut_slice() {
            if self.spec.endpoints[0].drain
                || self.activity[0].draining()
                || !only.eligible(now, active)
            {
                return None;
            }
            if only.down_since.is_some() {
                only.down_since = Some(now);
            }
            return Some(0);
        }
        self.draw(&mut nodes, now, tried, None)
    }

    fn draw(
        &self,
        nodes: &mut [State],
        now: Instant,
        tried: &[u8],
        costs: Option<&[u64]>,
    ) -> Option<usize> {
        let active = !self.spec.health_path.is_empty();
        for standby in [false, true] {
            let mut best = None;
            let mut oldest = None;
            let mut best_score = i64::MIN;
            let mut total = 0;
            for (index, (ep, state)) in self.spec.endpoints.iter().zip(nodes.iter_mut()).enumerate()
            {
                if ep.backup != standby
                    || ep.drain
                    || self.activity[index].draining()
                    || !state.eligible(now, active)
                {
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
                if let Some(costs) = costs {
                    if best.is_none_or(|i| {
                        affinity::compare(costs[index], ep, costs[i], &self.spec.endpoints[i])
                            .is_lt()
                    }) {
                        best = Some(index);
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
                // Sticky and oldest-tried draws leave the round robin cursor alone.
                if total != 0 {
                    state.score -= total;
                }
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
                !self.spec.endpoints[0].drain && node.failures == 0 && node.down_since.is_none(),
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
                previous => {
                    changed = true;
                    Arc::new(Group::published(spec, previous.map(Arc::as_ref)))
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

    #[cfg(test)]
    fn select(&self, service: &Service) -> Option<Selection> {
        Backend {
            service,
            group: None,
        }
        .select(self)
    }

    fn select_group(group: Arc<Group>, key: Option<Key>) -> Option<Selection> {
        let node = group.next(&[], key.as_ref())?;
        Some(Selection {
            group,
            node,
            retries_used: 0,
            tried: [0; 5],
            key,
        })
    }

    pub fn health(&self, config: &Config, index: &crate::index::Index) -> Value {
        let mut result = Vec::new();
        for spec in &config.services {
            // A concurrent publish can already have replaced the live map.
            // Report the generation referenced by the sampled configuration.
            let group = index
                .upstream(config, &spec.id)
                .and_then(|(backend, _)| backend.group.cloned())
                .or_else(|| self.existing(spec));
            let states = group.as_ref().map(|g| g.states().clone());
            for (i, endpoint) in spec.endpoints.iter().enumerate() {
                let drain = endpoint.drain;
                let in_flight = group.as_ref().map_or(0, |g| g.activity[i].count());
                let endpoint = if endpoint.host.contains(':') && !endpoint.host.starts_with('[') {
                    format!("[{}]:{}", endpoint.host, endpoint.port)
                } else {
                    format!("{}:{}", endpoint.host, endpoint.port)
                };
                let healthy = states
                    .as_ref()
                    .is_none_or(|states| states[i].down_since.is_none());
                result.push(json!({
                    "service":spec.id, "endpoint":endpoint, "healthy":healthy,
                    "drain":drain, "inFlight":in_flight
                }));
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
