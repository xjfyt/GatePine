//! Host-level single flight and rotation for system DNS. The OS resolver does
//! not expose record TTLs; these are local freshness and stale-grace budgets.
use hyper_util::client::legacy::connect::dns::Name;
use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    io,
    net::{IpAddr, SocketAddr, ToSocketAddrs},
    pin::Pin,
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, Semaphore};

const MAX_HOSTS: usize = 2048;
const MAX_IPS: usize = 32;
const TTL: Duration = Duration::from_secs(30);
const MAX_AGE: Duration = Duration::from_secs(120);
const RETRY: Duration = Duration::from_secs(2);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone)]
pub struct Resolver {
    hosts: Arc<Mutex<Hosts>>,
    budget: Arc<Semaphore>,
}

impl Default for Resolver {
    fn default() -> Self {
        Self {
            hosts: Arc::default(),
            budget: Arc::new(Semaphore::new(32)),
        }
    }
}

#[derive(Default)]
struct Hosts {
    entries: HashMap<String, Arc<AsyncMutex<Entry>>>,
    fifo: VecDeque<String>,
}

impl Hosts {
    fn slot(&mut self, name: &str) -> Arc<AsyncMutex<Entry>> {
        if let Some(slot) = self.entries.get(name) {
            return slot.clone();
        }
        if self.entries.len() >= MAX_HOSTS
            && let Some(old) = self.fifo.pop_front()
        {
            self.entries.remove(&old);
        }
        self.fifo.push_back(name.to_owned());
        self.entries.entry(name.to_owned()).or_default().clone()
    }
}

#[derive(Default)]
struct Entry {
    ips: Vec<IpAddr>,
    // Only this entry owns the generation. A replacement or cache eviction
    // invalidates worker hints without walking the registry or closing streams.
    generation: Arc<()>,
    valid_until: Option<Instant>,
    refresh_at: Option<Instant>,
    offset: usize,
}

/// A pool may accept new work up to the next DNS check. This ticket neither
/// holds the address list nor extends the lifetime of a cache entry.
#[derive(Clone)]
pub(crate) struct AddressLease {
    generation: Weak<()>,
    check_at: Instant,
}

impl AddressLease {
    pub(crate) fn usable(&self, now: Instant) -> bool {
        now < self.check_at && self.generation.strong_count() != 0
    }

    pub(crate) fn same_generation(&self, other: &Self) -> bool {
        self.generation.ptr_eq(&other.generation)
    }
}

impl Entry {
    fn refresh(&mut self, ips: Vec<IpAddr>, now: Instant) {
        if ips.is_empty() {
            self.refresh_at = Some(now + RETRY);
        } else {
            // Keep a healthy pool through answer reordering and expansion.
            // Retire it if it could still contain an obsolete destination.
            if self.valid_until.is_some_and(|until| now >= until)
                || self.ips.iter().any(|ip| !ips.contains(ip))
            {
                self.generation = Arc::default();
            }
            self.ips = ips;
            self.valid_until = Some(now + MAX_AGE);
            self.refresh_at = Some(now + TTL);
        }
    }

    fn deadline(&self, now: Instant) -> io::Result<Instant> {
        self.valid_until
            .filter(|&until| now < until && !self.ips.is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "没有可用的上游地址"))
    }

    fn lease(&self, now: Instant) -> io::Result<AddressLease> {
        let deadline = self.deadline(now)?;
        Ok(AddressLease {
            generation: Arc::downgrade(&self.generation),
            check_at: self.refresh_at.unwrap_or(deadline).min(deadline),
        })
    }

    fn answers(&mut self, port: u16, now: Instant) -> io::Result<Vec<SocketAddr>> {
        self.deadline(now)?;
        let mut addrs: Vec<_> = self
            .ips
            .iter()
            .map(|ip| SocketAddr::new(*ip, port))
            .collect();
        self.offset %= addrs.len();
        addrs.rotate_left(self.offset);
        self.offset += 1;
        Ok(addrs)
    }
}

impl Resolver {
    /// Check a pooled transport before reuse, without advancing address
    /// rotation. Only an actual dial consumes a turn.
    pub(crate) async fn lease(&self, host: &str) -> io::Result<Option<AddressLease>> {
        let host = host.trim_matches(['[', ']']);
        if host.parse::<IpAddr>().is_ok() {
            return Ok(None);
        }
        self.resolved(host).await.lease(Instant::now()).map(Some)
    }

    pub(super) async fn lookup(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let host = host.trim_matches(['[', ']']);
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, port)]);
        }
        self.resolved(host).await.answers(port, Instant::now())
    }

    #[cfg(test)]
    pub(crate) async fn set_answers(&self, host: &str, ips: &[IpAddr]) {
        let slot = self.hosts.lock().unwrap().slot(host);
        slot.lock().await.refresh(ips.to_vec(), Instant::now());
    }

    async fn resolved(&self, host: &str) -> OwnedMutexGuard<Entry> {
        let slot = self
            .hosts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .slot(host);
        let mut entry = slot.lock_owned().await;
        if entry.refresh_at.is_none_or(|t| t <= Instant::now()) {
            let lookup = async {
                // getaddrinfo cannot be interrupted. Keep the permit on the
                // blocking worker even if the caller times out or is cancelled.
                let permit = self.budget.clone().acquire_owned().await.ok()?;
                let name = host.to_owned();
                tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    let answers = (name.as_str(), 0).to_socket_addrs().ok()?;
                    let mut ips = Vec::new();
                    for addr in answers {
                        if !ips.contains(&addr.ip()) {
                            ips.push(addr.ip());
                        }
                        if ips.len() == MAX_IPS {
                            break;
                        }
                    }
                    Some(ips)
                })
                .await
                .ok()
                .flatten()
            };
            let ips = tokio::time::timeout(LOOKUP_TIMEOUT, lookup)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
            entry.refresh(ips, Instant::now());
        }
        entry
    }
}

impl tower::Service<Name> for Resolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send>>;
    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn call(&mut self, name: Name) -> Self::Future {
        let resolver = self.clone();
        Box::pin(async move { Ok(resolver.lookup(name.as_str(), 0).await?.into_iter()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tower::Service;

    #[test]
    fn lease_follows_freshness_and_grace_without_extending_either() {
        let mut e = Entry::default();
        let now = Instant::now();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        e.refresh(vec![a], now);
        let fresh = e.lease(now).unwrap();
        assert!(fresh.usable(now));
        assert!(!fresh.usable(now + TTL));
        e.refresh(Vec::new(), now + TTL);
        let stale = e.lease(now + TTL).unwrap();
        assert!(fresh.same_generation(&stale));
        assert!(stale.usable(now + TTL));
        assert!(!stale.usable(now + TTL + RETRY));
        let last = now + MAX_AGE - Duration::from_millis(50);
        e.refresh(Vec::new(), last);
        let lease = e.lease(last).unwrap();
        assert!(lease.usable(last));
        assert!(!lease.usable(now + MAX_AGE));
        assert!(e.lease(now + MAX_AGE).is_err());
        e.refresh(vec![a], now + MAX_AGE + RETRY);
        assert!(!lease.same_generation(&e.lease(now + MAX_AGE + RETRY).unwrap()));
    }

    #[test]
    fn removing_an_address_invalidates_all_prior_hints_even_before_their_deadline() {
        let mut e = Entry::default();
        let now = Instant::now();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "192.0.2.2".parse().unwrap();
        e.refresh(vec![a], now);
        let a_only = e.lease(now).unwrap();
        e.refresh(vec![a, b], now);
        let expanded = e.lease(now).unwrap();
        assert!(a_only.same_generation(&expanded));
        e.refresh(vec![b, a], now);
        assert!(expanded.same_generation(&e.lease(now).unwrap()));
        e.refresh(vec![b], now);
        assert!(!a_only.usable(now));
        assert!(!expanded.usable(now));
        let current = e.lease(now).unwrap();
        assert!(current.usable(now));
        drop(e);
        assert!(!current.usable(now));
    }

    #[test]
    fn repeated_failures_and_partial_recovery_respect_the_last_success() {
        let mut entry = Entry::default();
        let a = "192.0.2.1".parse().unwrap();
        let b = "192.0.2.2".parse().unwrap();
        let now = Instant::now();
        entry.refresh(Vec::new(), now);
        assert_eq!(entry.refresh_at, Some(now + RETRY));
        assert!(entry.lease(now).is_err());
        let initial = now + RETRY;
        entry.refresh(vec![a, b], initial);
        let both = entry.lease(initial).unwrap();
        let last = initial + MAX_AGE - RETRY;
        let mut retry = initial + TTL;
        while retry < last {
            entry.refresh(Vec::new(), retry);
            let stale = entry.lease(retry).unwrap();
            assert!(both.same_generation(&stale));
            assert!(!stale.usable(retry + RETRY));
            assert_eq!(entry.valid_until, Some(initial + MAX_AGE));
            retry += RETRY;
        }
        entry.refresh(vec![b], last);
        let single = entry.lease(last).unwrap();
        assert!(!both.same_generation(&single));
        assert_eq!(
            entry.answers(80, initial + MAX_AGE).unwrap(),
            [SocketAddr::new(b, 80)]
        );
        entry.refresh(Vec::new(), last + TTL);
        assert!(entry.lease(last + MAX_AGE).is_err());
        assert!(entry.answers(80, last + MAX_AGE).is_err());
    }

    #[tokio::test]
    async fn cancelled_wait_for_lookup_capacity_does_not_cache_a_failure() {
        let resolver = Resolver::default();
        let host = "queued.test";
        // Hold all permits. The first poll creates the entry but cannot start
        // a system lookup. Dropping the waiter releases the per-host lock.
        let count = resolver.budget.available_permits();
        let permits = resolver.budget.acquire_many(count as u32).await.unwrap();
        tokio::select! {
            biased;
            _ = resolver.lease(host) => panic!("lookup unexpectedly completed"),
            _ = std::future::ready(()) => {}
        }
        let slot = resolver.hosts.lock().unwrap().slot(host);
        let entry = slot.try_lock().expect("cancelled caller still holds slot");
        assert!(entry.refresh_at.is_none());
        assert!(entry.valid_until.is_none());
        drop(permits);
        assert_eq!(resolver.budget.available_permits(), count);
    }

    #[tokio::test]
    async fn leases_do_not_rotate_answers_or_cache_literal_addresses() {
        let resolver = Resolver::default();
        for literal in ["127.0.0.1", "::1", "[::1]"] {
            assert!(resolver.lease(literal).await.unwrap().is_none());
        }
        assert!(resolver.hosts.lock().unwrap().entries.is_empty());
        let host = "origin.test";
        let a = "192.0.2.1".parse().unwrap();
        let b = "192.0.2.2".parse().unwrap();
        resolver.set_answers(host, &[a, b]).await;
        for expected in [a, b, a] {
            assert!(resolver.lease(host).await.unwrap().is_some());
            assert_eq!(resolver.lookup(host, 80).await.unwrap()[0].ip(), expected);
        }
    }

    #[test]
    fn stale_grace_never_extends_validity_and_rotation_preserves_ports() {
        let mut e = Entry::default();
        let now = Instant::now();
        let a: IpAddr = "192.0.2.1".parse().unwrap();
        let b: IpAddr = "2001:db8::1".parse().unwrap();
        e.refresh(vec![a, b], now);
        assert_eq!(e.answers(80, now).unwrap()[0], SocketAddr::new(a, 80));
        e.refresh(Vec::new(), now + TTL);
        assert_eq!(
            e.answers(443, now + TTL).unwrap()[0],
            SocketAddr::new(b, 443)
        );
        assert!(e.answers(80, now + MAX_AGE).is_err());
    }

    #[test]
    fn host_count_is_bounded() {
        let mut cache = Hosts::default();
        for n in 0..MAX_HOSTS + 2 {
            cache.slot(&n.to_string());
        }
        assert_eq!(cache.entries.len(), MAX_HOSTS);
        assert_eq!(cache.fifo.len(), MAX_HOSTS);
        assert!(!cache.entries.contains_key("1"));
    }

    #[tokio::test]
    async fn localhost_is_resolved_with_the_requested_port() {
        let resolver = Resolver::default();
        let addrs = resolver.lookup("localhost", 8443).await.unwrap();
        assert!(!addrs.is_empty());
        assert!(addrs.iter().all(|addr| addr.port() == 8443));
    }

    #[tokio::test]
    async fn hyper_and_streams_share_address_state() {
        let mut resolver = Resolver::default();
        let host = "local.example";
        let slot = resolver.hosts.lock().unwrap().slot(host);
        slot.lock().await.refresh(
            vec!["192.0.2.1".parse().unwrap(), "192.0.2.2".parse().unwrap()],
            Instant::now(),
        );
        let first = resolver
            .call(host.parse().unwrap())
            .await
            .unwrap()
            .next()
            .unwrap();
        assert_eq!(first, "192.0.2.1:0".parse().unwrap());
        assert_eq!(
            resolver.lookup(host, 8080).await.unwrap()[0],
            "192.0.2.2:8080".parse().unwrap()
        );
        assert_eq!(
            resolver.lookup("[::1]", 80).await.unwrap()[0],
            "[::1]:80".parse().unwrap()
        );
    }
}
