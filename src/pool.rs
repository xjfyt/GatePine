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

/// Keep the chosen generation and node together until the response head.
/// An in-flight report never updates a replacement group with the same ID.
pub struct Selection {
    group: Arc<Group>,
    node: usize,
}
impl Selection {
    pub fn endpoint(&self) -> &Endpoint {
        &self.group.spec.endpoints[self.node]
    }
    pub fn report(self, success: bool) {
        self.group.record_node(self.node, false, success);
    }
}

struct Group {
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
            && self.spec.server_name == service.server_name
            && self.spec.preserve_host == service.preserve_host
            && self.spec.timeout_ms == service.timeout_ms
            && self.spec.retries == service.retries
    }

    fn states(&self) -> std::sync::MutexGuard<'_, Vec<State>> {
        self.nodes.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn choose(&self, now: Instant) -> Option<Endpoint> {
        self.choose_index(now)
            .map(|i| self.spec.endpoints[i].clone())
    }

    fn choose_index(&self, now: Instant) -> Option<usize> {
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
            let mut best_score = i64::MIN;
            let mut total = 0;
            for (index, (ep, state)) in self.spec.endpoints.iter().zip(nodes.iter_mut()).enumerate()
            {
                if ep.backup != standby || !state.eligible(now, active) {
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
            if let Some(index) = best {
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

    fn existing(&self, spec: &Service) -> Option<Arc<Group>> {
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
        let node = group.choose_index(Instant::now())?;
        Some(Selection { group, node })
    }

    pub fn pick(&self, service: &Service) -> Option<Endpoint> {
        if let Some(group) = self.existing(service) {
            return group.choose(Instant::now());
        }
        // A request may still refer to a just-retired config. Keep this pick
        // local, so an old retry cannot replace the live service's state.
        Group::new(service).choose(Instant::now())
    }

    pub fn report(&self, service: &Service, endpoint: &Endpoint, success: bool) {
        if let Some(group) = self.existing(service) {
            group.record(endpoint, false, success);
        }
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
