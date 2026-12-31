//! Per-deployment limits and numeric counters. The publisher owns the set of
//! keys, so unrecognised client model names never allocate accounting state.
use crate::model::{AiTarget, Config};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};
use tokio::sync::OwnedSemaphorePermit;

const WINDOW: Duration = Duration::from_secs(60);
const COOLDOWN: Duration = Duration::from_secs(10);
const DEFAULT_CONCURRENCY: u16 = 32;

#[derive(Default)]
pub struct Registry {
    entries: RwLock<HashMap<String, Entry>>,
}

struct Entry {
    spec: AiTarget,
    state: Arc<Mutex<State>>,
}

impl Entry {
    // Scheduling, alias and quota edits keep in-flight requests, the current
    // window, and any cooldown. A replacement backend starts with a clean slate.
    fn same_backend(&self, target: &AiTarget) -> bool {
        self.spec.provider == target.provider
            && self.spec.service_id == target.service_id
            && self.spec.model == target.model
            && self.spec.base_path == target.base_path
            && self.spec.key_env == target.key_env
    }
}

#[derive(Clone, Copy, Default)]
struct State {
    window_start: Option<Instant>,
    admitted: u32,
    cooldown_until: Option<Instant>,
    active: u16,
    requests: u64,
    errors: u64,
    limited: u64,
    input_tokens: u64,
    output_tokens: u64,
    usage_samples: u64,
}

impl State {
    fn admit(&mut self, spec: &AiTarget, now: Instant) -> bool {
        let concurrency = match spec.max_concurrency {
            0 => DEFAULT_CONCURRENCY,
            n => n,
        };
        let fresh = self
            .window_start
            .is_none_or(|start| now.saturating_duration_since(start) >= WINDOW);
        if self.active >= concurrency
            || self.cooldown_until.is_some_and(|end| end > now)
            || (!fresh && spec.rpm != 0 && self.admitted >= spec.rpm)
        {
            self.limited = self.limited.saturating_add(1);
            return false;
        }
        if fresh {
            self.window_start = Some(now);
            self.admitted = 0;
        }
        // Count even with RPM disabled, so enabling it mid-window cannot
        // inadvertently grant a fresh burst.
        self.admitted = self.admitted.saturating_add(1);
        self.active += 1;
        self.requests = self.requests.saturating_add(1);
        true
    }

    fn complete(&mut self, status: u16, usage: Option<(u64, u64)>, now: Instant) {
        self.active -= 1;
        if matches!(status, 429 | 503) {
            self.cooldown_until = Some(now + COOLDOWN);
        }
        if !(200..300).contains(&status) {
            self.errors = self.errors.saturating_add(1);
        } else if let Some((input, output)) = usage {
            self.input_tokens = self.input_tokens.saturating_add(input);
            self.output_tokens = self.output_tokens.saturating_add(output);
            self.usage_samples = self.usage_samples.saturating_add(1);
        }
    }

    fn row(&self, id: &str, now: Instant) -> Value {
        let remaining = self
            .cooldown_until
            .map(|end| end.saturating_duration_since(now))
            .unwrap_or_default();
        json!({
            "id": id, "requests": self.requests, "errors": self.errors,
            "active": self.active, "limited": self.limited,
            "cooldownSeconds": remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0),
            "inputTokens": self.input_tokens, "outputTokens": self.output_tokens,
            "usageSamples": self.usage_samples,
        })
    }
}

impl Registry {
    pub fn reconcile(&self, cfg: &Config) {
        let mut entries = self.entries.write().unwrap_or_else(|e| e.into_inner());
        let mut next = HashMap::with_capacity(cfg.ai_targets.len());
        for target in &cfg.ai_targets {
            let state = entries
                .remove(&target.id)
                .filter(|entry| entry.same_backend(target))
                .map(|entry| entry.state)
                .unwrap_or_default();
            next.insert(
                target.id.clone(),
                Entry {
                    spec: target.clone(),
                    state,
                },
            );
        }
        *entries = next;
    }

    pub fn try_acquire(&self, target: &AiTarget) -> Option<Lease> {
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        let entry = entries.get(&target.id).filter(|e| e.same_backend(target))?;
        let mut state = entry.state.lock().unwrap_or_else(|e| e.into_inner());
        // Use the live limits even if this request looked up the route before
        // a concurrent publication lowered the deployment's quota.
        state.admit(&entry.spec, Instant::now()).then(|| Lease {
            state: Some(entry.state.clone()),
            _permit: None,
        })
    }

    pub fn snapshot(&self, cfg: &Config) -> Option<Value> {
        if cfg.ai_targets.is_empty() {
            return None;
        }
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        let counts: Vec<_> = cfg
            .ai_targets
            .iter()
            .map(|target| {
                entries
                    .get(&target.id)
                    .filter(|e| e.same_backend(target))
                    .map(|entry| *entry.state.lock().unwrap_or_else(|e| e.into_inner()))
                    .unwrap_or_default()
            })
            .collect();
        drop(entries);
        let now = Instant::now();
        let rows = counts
            .iter()
            .zip(&cfg.ai_targets)
            .map(|(state, target)| state.row(&target.id, now))
            .collect();
        let mut view = Value::Object(serde_json::Map::new());
        view["targets"] = Value::Array(rows);
        Some(view)
    }
}

/// Owns both limits until the final downstream body frame or cancellation.
/// A removed deployment's late reply can only touch its own detached state.
#[must_use]
pub struct Lease {
    state: Option<Arc<Mutex<State>>>,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Lease {
    pub fn with_permit(mut self, permit: OwnedSemaphorePermit) -> Self {
        self._permit = Some(permit);
        self
    }

    pub fn finish(mut self, status: u16, usage: Option<(u64, u64)>) {
        self.release(status, usage);
    }

    fn release(&mut self, status: u16, usage: Option<(u64, u64)>) {
        if let Some(state) = self.state.take() {
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .complete(status, usage, Instant::now());
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.release(499, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (Registry, Config) {
        let registry = Registry::default();
        let cfg = Config {
            ai_targets: vec![AiTarget {
                id: "chat-us".into(),
                max_concurrency: 2,
                model: "private-deployment".into(),
                key_env: "GATEPINE_AI_SECRET".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        registry.reconcile(&cfg);
        (registry, cfg)
    }

    #[test]
    fn default_target_limits_concurrency_but_not_attempts_per_minute() {
        let mut state = State::default();
        let target = AiTarget::default();
        let now = Instant::now();
        for _ in 0..32 {
            assert!(state.admit(&target, now));
        }
        assert!(!state.admit(&target, now));
        state.complete(200, None, now);
        assert!(state.admit(&target, now));
        assert_eq!(state.active, 32);
        assert_eq!(state.requests, 33);
    }

    #[test]
    fn fixed_window_is_charged_per_attempt_and_starts_on_admission() {
        let mut state = State::default();
        let mut target = AiTarget::default();
        let start = Instant::now();
        assert!(state.admit(&target, start));
        state.complete(502, None, start);
        target.rpm = 1;
        assert!(!state.admit(&target, start + WINDOW - Duration::from_nanos(1)));
        assert!(state.admit(&target, start + WINDOW));
        assert_eq!(state.limited, 1);
        assert_eq!(state.requests, 2);
        assert_eq!(state.active, 1);
    }

    #[test]
    fn cooldown_survives_late_success_and_rounds_up_remaining_seconds() {
        for status in [429, 503] {
            let mut state = State::default();
            let spec = AiTarget::default();
            let t = Instant::now();
            assert!(state.admit(&spec, t));
            assert!(state.admit(&spec, t));
            state.complete(status, Some((100, 200)), t);
            state.complete(200, None, t);
            let just_before = t + COOLDOWN - Duration::from_millis(1);
            assert!(!state.admit(&spec, just_before));
            assert_eq!(state.row("x", just_before)["cooldownSeconds"], 1);
            assert!(state.admit(&spec, t + COOLDOWN));
            assert_eq!(state.row("x", t + COOLDOWN)["cooldownSeconds"], 0);
            assert_eq!(state.usage_samples, 0);
            assert_eq!(state.errors, 1);
        }
    }

    #[test]
    fn drop_releases_both_limits_and_counts_cancellation_once() {
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let (registry, cfg) = setup();
        let lease = registry
            .try_acquire(&cfg.ai_targets[0])
            .unwrap()
            .with_permit(slots.clone().try_acquire_owned().unwrap());
        assert_eq!(slots.available_permits(), 0);
        drop(lease);
        assert_eq!(slots.available_permits(), 1);
        for usage in [Some((u64::MAX, 7)), Some((3, 4)), None] {
            registry
                .try_acquire(&cfg.ai_targets[0])
                .unwrap()
                .finish(200, usage);
        }
        let snapshot = registry.snapshot(&cfg).unwrap();
        let row = &snapshot["targets"][0];
        assert_eq!(row["active"], 0);
        assert_eq!(row["requests"], 4);
        assert_eq!(row["errors"], 1);
        assert_eq!(row["usageSamples"], 2);
        assert_eq!(row["inputTokens"], u64::MAX);
        assert_eq!(row["outputTokens"], 11);
        assert!(!snapshot.to_string().contains("SECRET"));
        assert!(!snapshot.to_string().contains("private-deployment"));
    }

    #[test]
    fn parallel_admissions_and_reloads_share_the_same_quota() {
        let (registry, mut cfg) = setup();
        let old = cfg.ai_targets[0].clone();
        let leases: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..12)
                .map(|_| scope.spawn(|| registry.try_acquire(&old)))
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().unwrap())
                .collect()
        });
        assert_eq!(leases.len(), 2);
        let mut leases = leases.into_iter();
        leases.next().unwrap().finish(200, None);
        cfg.ai_targets[0].max_concurrency = 1;
        cfg.ai_targets[0].weight = 10;
        cfg.ai_targets[0].rpm = 2;
        registry.reconcile(&cfg);
        assert!(registry.try_acquire(&old).is_none());
        leases.next().unwrap().finish(200, None);
        assert!(registry.try_acquire(&cfg.ai_targets[0]).is_none());
        let snapshot = registry.snapshot(&cfg).unwrap();
        let row = &snapshot["targets"][0];
        assert_eq!(row["active"], 0);
        assert_eq!(row["requests"], 2);
        assert_eq!(row["limited"], 12);
    }

    #[test]
    fn cooldown_stays_with_the_deployment_across_reordering() {
        let (registry, mut cfg) = setup();
        let first = cfg.ai_targets[0].clone();
        let mut backup = first.clone();
        backup.id = "chat-eu".into();
        cfg.ai_targets.insert(0, backup.clone());
        registry.try_acquire(&first).unwrap().finish(429, None);
        registry.reconcile(&cfg);
        assert!(registry.try_acquire(&first).is_none());
        registry.try_acquire(&backup).unwrap().finish(200, None);
        let snapshot = registry.snapshot(&cfg).unwrap();
        let rows = &snapshot["targets"];
        assert_eq!(rows[0]["id"], backup.id);
        assert_eq!(rows[0]["errors"], 0);
        assert_eq!(rows[0]["cooldownSeconds"], 0);
        assert_eq!(rows[1]["id"], first.id);
        assert_eq!(rows[1]["errors"], 1);
        assert_eq!(rows[1]["limited"], 1);
    }

    #[test]
    fn retired_generations_cannot_charge_or_recreate_live_targets() {
        let (registry, mut cfg) = setup();
        let prior = cfg.ai_targets[0].clone();
        let lease = registry.try_acquire(&prior).unwrap();
        cfg.ai_targets[0].model = "replacement".into();
        registry.reconcile(&cfg);
        assert!(registry.try_acquire(&prior).is_none());
        lease.finish(503, None);
        registry
            .try_acquire(&cfg.ai_targets[0])
            .unwrap()
            .finish(200, None);
        assert_eq!(
            registry.snapshot(&cfg).unwrap()["targets"][0]["requests"],
            1
        );
        let empty = Config::default();
        registry.reconcile(&empty);
        assert!(registry.snapshot(&empty).is_none());
        assert!(registry.try_acquire(&cfg.ai_targets[0]).is_none());
        assert!(registry.entries.read().unwrap().is_empty());
    }
}
