//! One admission per service call, shared across worker threads, routes and retries.
//! Counters survive changes to a service's endpoint set and limit values. Retiring
//! the service detaches its state so an old stream cannot release a new slot.
use super::{Config, Pool, Service};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc, RwLock,
        atomic::{AtomicU32, AtomicU64, Ordering::Relaxed},
    },
};

fn enabled(s: &Service) -> bool {
    s.max_in_flight != 0 || s.response_idle_ms != 0
}

#[derive(Default)]
pub(super) struct Registry(RwLock<HashMap<String, Arc<Load>>>);

#[derive(Default)]
struct Load {
    active: AtomicU32,
    rejected: AtomicU64,
    timed_out: AtomicU64,
}

impl Registry {
    pub(super) fn reconcile(&self, config: &Config) {
        let mut map = self.0.write().unwrap_or_else(|e| e.into_inner());
        if map.is_empty() && !config.services.iter().any(enabled) {
            return;
        }
        // Only the publisher can create an entry. Do not reset a service's
        // outstanding leases if a limit is disabled and enabled again.
        let mut current = std::mem::take(&mut *map);
        for service in &config.services {
            if let Some(load) = current.remove(&service.id) {
                map.insert(service.id.clone(), load);
            } else if enabled(service) {
                map.insert(service.id.clone(), Arc::default());
            }
        }
    }
}

/// A unique owner, first the exchange, then its HTTP body or upgraded tunnel.
pub(crate) struct Flight(Arc<Load>);

impl Flight {
    pub(crate) fn idle_timeout(&self) {
        self.0.timed_out.fetch_add(1, Relaxed);
    }
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Relaxed);
    }
}

impl Pool {
    pub(crate) fn admit(&self, service: &Service) -> Result<Option<Flight>, ()> {
        if !enabled(service) {
            return Ok(None);
        }
        let map = self.limits.0.read().unwrap_or_else(|e| e.into_inner());
        // A late request for a removed service must not recreate its entry.
        let load = map.get(&service.id).ok_or(())?;
        let cap = service.max_in_flight;
        let admitted = load.active.try_update(Relaxed, Relaxed, |n| {
            if cap != 0 && n >= cap {
                None
            } else {
                n.checked_add(1)
            }
        });
        if admitted.is_err() {
            load.rejected.fetch_add(1, Relaxed);
            return Err(());
        }
        Ok(Some(Flight(load.clone())))
    }

    pub fn service_limits(&self, config: &Config) -> Value {
        let map = self.limits.0.read().unwrap_or_else(|e| e.into_inner());
        let rows = config.services.iter().filter_map(|s| {
            if !enabled(s) {
                return None;
            }
            let load = map.get(&s.id)?;
            Some(json!({
                "service": s.id,
                "maxInFlight": s.max_in_flight,
                "responseIdleMs": s.response_idle_ms,
                "inFlight": load.active.load(Relaxed),
                "rejected": load.rejected.load(Relaxed),
                "idleTimeouts": load.timed_out.load(Relaxed),
            }))
        });
        Value::Array(rows.collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(cap: u32) -> Config {
        Config {
            services: vec![Service {
                id: "orders".into(),
                protocol: "http".into(),
                max_in_flight: cap,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn disabled_limits_skip_registry_and_idle_only_still_counts() {
        let pool = Pool::new();
        let mut cfg = config(0);
        pool.reconcile(&cfg);
        assert!(pool.admit(&cfg.services[0]).unwrap().is_none());
        assert_eq!(pool.service_limits(&cfg), json!([]));
        cfg.services[0].response_idle_ms = 200;
        pool.reconcile(&cfg);
        let slots: Vec<_> = (0..4)
            .map(|_| pool.admit(&cfg.services[0]).unwrap())
            .collect();
        assert_eq!(pool.service_limits(&cfg)[0]["inFlight"], 4);
        drop(slots);
        assert_eq!(pool.service_limits(&cfg)[0]["inFlight"], 0);
    }

    #[test]
    fn cap_changes_and_disable_enable_cycles_keep_existing_streams() {
        let pool = Pool::new();
        let mut cfg = config(2);
        pool.reconcile(&cfg);
        let a = pool.admit(&cfg.services[0]).unwrap();
        let b = pool.admit(&cfg.services[0]).unwrap();
        assert!(pool.admit(&cfg.services[0]).is_err());
        cfg.services[0].max_in_flight = 0;
        pool.reconcile(&cfg);
        assert!(pool.admit(&cfg.services[0]).unwrap().is_none());
        cfg.services[0].max_in_flight = 1;
        cfg.services[0].server_name = "new.internal".into();
        pool.reconcile(&cfg);
        drop(a);
        assert!(pool.admit(&cfg.services[0]).is_err());
        assert_eq!(pool.service_limits(&cfg)[0]["rejected"], 2);
        drop(b);
        assert!(pool.admit(&cfg.services[0]).is_ok());
    }

    #[test]
    fn removal_and_recreation_detach_late_timeout_and_release() {
        let pool = Pool::new();
        let cfg = config(1);
        pool.reconcile(&cfg);
        let stale = pool.admit(&cfg.services[0]).unwrap().unwrap();
        pool.reconcile(&Config::default());
        assert!(pool.admit(&cfg.services[0]).is_err());
        pool.reconcile(&cfg);
        let current = pool.admit(&cfg.services[0]).unwrap();
        stale.idle_timeout();
        drop(stale);
        let rows = pool.service_limits(&cfg);
        assert_eq!(rows[0]["idleTimeouts"], 0);
        assert_eq!(rows[0]["inFlight"], 1);
        drop(current);
    }

    #[test]
    fn concurrent_workers_never_overbook_the_service() {
        let pool = Pool::new();
        let cfg = config(3);
        pool.reconcile(&cfg);
        std::thread::scope(|scope| {
            let mut workers = Vec::new();
            for _ in 0..12 {
                workers.push(scope.spawn(|| pool.admit(&cfg.services[0])));
            }
            let results: Vec<_> = workers.into_iter().map(|j| j.join().unwrap()).collect();
            assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 3);
            let rows = pool.service_limits(&cfg);
            assert_eq!(rows[0]["inFlight"], 3);
            assert_eq!(rows[0]["rejected"], 9);
        });
        assert_eq!(pool.service_limits(&cfg)[0]["inFlight"], 0);
    }
}
