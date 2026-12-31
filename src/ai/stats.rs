//! Per-deployment limits and numeric counters. The publisher owns the set of
//! keys, so unrecognised client model names never allocate accounting state.
mod decisions;

use crate::model::{AiTarget, Config};
use http::{HeaderMap, header};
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

fn retry_delay(headers: &HeaderMap) -> Duration {
    let mut values = headers.get_all(header::RETRY_AFTER).iter();
    let Some(raw) = values.next().map(|v| v.as_bytes().trim_ascii()) else {
        return COOLDOWN;
    };
    // Only unambiguous delta seconds. Date strings and duplicates use the
    // local default. Saturate during parsing so even enormous integers clamp.
    if values.next().is_some() || raw.is_empty() || !raw.iter().all(u8::is_ascii_digit) {
        return COOLDOWN;
    }
    let seconds = raw
        .iter()
        .fold(0_u64, |n, b| (n * 10 + u64::from(*b - b'0')).min(300));
    Duration::from_secs(seconds.max(1))
}

fn ceil_seconds(duration: Duration) -> u64 {
    duration.as_secs() + u64::from(duration.subsec_nanos() != 0)
}

#[derive(Default)]
pub struct Registry {
    recent: decisions::History,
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
    window_tokens: u64,
    rpm_limited: u64,
    tpm_limited: u64,
    concurrency_limited: u64,
    cooldown_limited: u64,
    service_busy: u64,
    no_healthy: u64,
    cancelled: u64,
    usage_late: u64,
    cooldown_until: Option<Instant>,
    active: u16,
    requests: u64,
    errors: u64,
    input_tokens: u64,
    output_tokens: u64,
    usage_samples: u64,
}

#[derive(Debug)]
pub(super) struct Block {
    pub reason: &'static str,
    pub cooldown_seconds: Option<u64>,
}

impl Block {
    const CHANGED: Self = Self {
        reason: "changed",
        cooldown_seconds: None,
    };
}

impl State {
    fn remaining(&self, now: Instant) -> Duration {
        self.window_start
            .map(|start| WINDOW.saturating_sub(now.saturating_duration_since(start)))
            .unwrap_or_default()
    }

    fn available(&mut self, spec: &AiTarget, now: Instant) -> Result<(), Block> {
        let concurrency = match spec.max_concurrency {
            0 => DEFAULT_CONCURRENCY,
            n => n,
        };
        // Attribute a single primary rejection, even when multiple limits
        // are simultaneously exhausted. Preserve the original quota total.
        let active_window = !self.remaining(now).is_zero();
        let (reason, count, cooldown_seconds) =
            if active_window && spec.rpm != 0 && self.admitted >= spec.rpm {
                ("rpm", &mut self.rpm_limited, None)
            } else if active_window && spec.tpm != 0 && self.window_tokens >= u64::from(spec.tpm) {
                ("tpm", &mut self.tpm_limited, None)
            } else if self.active >= concurrency {
                ("concurrency", &mut self.concurrency_limited, None)
            } else if let Some(end) = self.cooldown_until.filter(|end| *end > now) {
                (
                    "cooldown",
                    &mut self.cooldown_limited,
                    Some(ceil_seconds(end - now)),
                )
            } else {
                return Ok(());
            };
        *count = count.saturating_add(1);
        Err(Block {
            reason,
            cooldown_seconds,
        })
    }

    fn admit(&mut self, spec: &AiTarget, now: Instant) -> Result<(), Block> {
        self.available(spec, now)?;
        if self.remaining(now).is_zero() {
            self.window_start = Some(now);
            self.admitted = 0;
            self.window_tokens = 0;
        }
        // Count usage even with RPM/TPM disabled. Turning on either limit
        // mid-window must not grant a fresh burst.
        self.admitted = self.admitted.saturating_add(1);
        self.active += 1;
        self.requests = self.requests.saturating_add(1);
        Ok(())
    }

    fn backoff(&mut self, until: Instant) {
        self.cooldown_until = Some(self.cooldown_until.map_or(until, |old| old.max(until)));
    }

    fn complete(
        &mut self,
        status: u16,
        usage: Option<(u64, u64)>,
        admitted_at: Instant,
        now: Instant,
    ) {
        self.active -= 1;
        if !(200..300).contains(&status) {
            self.errors = self.errors.saturating_add(1);
        } else if let Some((input, output)) = usage {
            self.input_tokens = self.input_tokens.saturating_add(input);
            self.output_tokens = self.output_tokens.saturating_add(output);
            self.usage_samples = self.usage_samples.saturating_add(1);
            // TPM is a soft stop for new admissions. We never estimate usage
            // or interrupt concurrent streams when a report crosses the cap.
            // A long stream must not consume its successor window's budget.
            if self.window_start.is_some_and(|start| admitted_at >= start)
                && !self.remaining(now).is_zero()
            {
                self.window_tokens = self
                    .window_tokens
                    .saturating_add(input)
                    .saturating_add(output);
            } else {
                self.usage_late = self.usage_late.saturating_add(1);
            }
        }
    }

    fn row(&self, id: &str, now: Instant, tpm: u32) -> Value {
        let remaining = self
            .cooldown_until
            .map(|end| end.saturating_duration_since(now))
            .unwrap_or_default();
        let window = self.remaining(now);
        let tokens = if window.is_zero() {
            0
        } else {
            self.window_tokens
        };
        let excess = if tpm == 0 {
            0
        } else {
            tokens.saturating_sub(u64::from(tpm))
        };
        let ended = self.requests.saturating_sub(u64::from(self.active));
        let unknown = ended.saturating_sub(self.usage_samples);
        let coverage = (ended > 0).then(|| self.usage_samples as f64 / ended as f64);
        let quota = self.rpm_limited.saturating_add(self.tpm_limited);
        let limited = quota
            .saturating_add(self.concurrency_limited)
            .saturating_add(self.cooldown_limited);
        json!({
            "id": id, "requests": self.requests, "errors": self.errors,
            "active": self.active, "limited": limited,
            "limitedReasons": {"rpm": self.rpm_limited, "tpm": self.tpm_limited,
                               "concurrency": self.concurrency_limited, "cooldown": self.cooldown_limited},
            "serviceBusy": self.service_busy, "noHealthy": self.no_healthy, "cancelled": self.cancelled,
            "cooldownSeconds": ceil_seconds(remaining),
            "windowTokens": tokens, "windowExcessTokens": excess,
            "windowRequests": if window.is_zero() {0} else {self.admitted},
            "windowRemainingSeconds": ceil_seconds(window),
            "quotaLimited": quota,
            "inputTokens": self.input_tokens, "outputTokens": self.output_tokens,
            "usageSamples": self.usage_samples, "usageCoverage": coverage, "usageLate": self.usage_late,
            "usageUnknown": unknown, "usageMissing": unknown.saturating_sub(self.errors),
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

    // This is a quick rejection only, never a reservation. A candidate
    // passing this test must still acquire a lease after request validation.
    pub(super) fn can_try(&self, target: &AiTarget) -> Result<(), Block> {
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get(&target.id)
            .filter(|e| e.same_backend(target))
            .ok_or(Block::CHANGED)?;
        entry
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .available(&entry.spec, Instant::now())
    }

    pub(super) fn try_acquire(&self, target: &AiTarget) -> Result<Lease, Block> {
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        let entry = entries
            .get(&target.id)
            .filter(|e| e.same_backend(target))
            .ok_or(Block::CHANGED)?;
        let mut state = entry.state.lock().unwrap_or_else(|e| e.into_inner());
        // Use the live limits even if this request looked up the route before
        // a concurrent publication lowered the deployment's quota.
        let admitted_at = Instant::now();
        state.admit(&entry.spec, admitted_at)?;
        Ok(Lease {
            admitted_at,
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
            .map(|(state, target)| state.row(&target.id, now, target.tpm))
            .collect();
        let mut view = Value::Object(serde_json::Map::new());
        view["targets"] = Value::Array(rows);
        view["recent"] = self.recent.snapshot();
        Some(view)
    }
}

/// Owns both limits until the final downstream body frame or cancellation.
/// A removed deployment's late reply can only touch its own detached state.
#[must_use]
pub struct Lease {
    admitted_at: Instant,
    state: Option<Arc<Mutex<State>>>,
    _permit: Option<OwnedSemaphorePermit>,
}

impl Lease {
    // Only used when the proxy rejected a request before selecting a node.
    // A previous window's reservation must never release another request's RPM.
    pub(super) fn unattempted(mut self, reason: &str) {
        if let Some(state) = self.state.take() {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            match reason {
                "service_busy" => state.service_busy = state.service_busy.saturating_add(1),
                "no_healthy" => state.no_healthy = state.no_healthy.saturating_add(1),
                _ => (),
            }
            state.active -= 1;
            state.requests = state.requests.saturating_sub(1);
            if state
                .window_start
                .is_some_and(|start| self.admitted_at >= start)
            {
                state.admitted = state.admitted.saturating_sub(1);
                if state.admitted == 0 {
                    state.window_start = None;
                }
            }
        }
    }

    // Cooldown starts at the provider's response head, before any attempt
    // to select a fallback. Local 503s must not penalize a healthy provider.
    pub(super) fn backoff(&mut self, headers: &HeaderMap) -> u64 {
        let delay = retry_delay(headers);
        let until = Instant::now() + delay;
        if let Some(state) = &self.state {
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .backoff(until);
        }
        ceil_seconds(delay)
    }

    pub fn with_permit(mut self, permit: OwnedSemaphorePermit) -> Self {
        self._permit = Some(permit);
        self
    }

    pub fn finish(mut self, status: u16, usage: Option<(u64, u64)>) {
        self.release(status, usage, false);
    }

    pub fn finish_with_reason(mut self, status: u16, usage: Option<(u64, u64)>, reason: &str) {
        self.release(status, usage, reason == "cancelled");
    }

    fn release(&mut self, status: u16, usage: Option<(u64, u64)>, cancelled: bool) {
        if let Some(state) = self.state.take() {
            let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
            if cancelled {
                state.cancelled = state.cancelled.saturating_add(1);
            }
            state.complete(status, usage, self.admitted_at, Instant::now());
        }
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.release(499, None, true);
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
    fn service_rejection_refunds_only_the_unattempted_reservation() {
        let (registry, cfg) = setup();
        let target = &cfg.ai_targets[0];
        let lease = registry.try_acquire(target).unwrap();
        lease.unattempted("service_busy");
        let row = &registry.snapshot(&cfg).unwrap()["targets"][0];
        assert_eq!(row["serviceBusy"], 1);
        assert!(row["usageCoverage"].is_null());
        for field in [
            "active",
            "requests",
            "windowRequests",
            "windowRemainingSeconds",
            "errors",
            "cooldownSeconds",
        ] {
            assert_eq!(row[field], 0, "{field}");
        }
        let stale = registry.try_acquire(target).unwrap();
        let state = stale.state.as_ref().unwrap().clone();
        let next = stale.admitted_at + WINDOW;
        assert!(state.lock().unwrap().admit(target, next).is_ok());
        stale.unattempted("no_healthy");
        let entry = state.lock().unwrap();
        assert_eq!(entry.window_start, Some(next));
        assert_eq!(entry.no_healthy, 1);
        assert_eq!((entry.active, entry.requests, entry.admitted), (1, 1, 1));
    }

    #[test]
    fn default_target_limits_concurrency_but_not_attempts_per_minute() {
        let mut state = State::default();
        let target = AiTarget::default();
        let now = Instant::now();
        for _ in 0..32 {
            assert!(state.admit(&target, now).is_ok());
        }
        assert!(state.admit(&target, now).is_err());
        state.complete(200, None, now, now);
        assert!(state.admit(&target, now).is_ok());
        assert_eq!(state.active, 32);
        assert_eq!(state.requests, 33);
    }

    #[test]
    fn fixed_window_is_charged_per_attempt_and_starts_on_admission() {
        let mut state = State::default();
        let mut target = AiTarget::default();
        let start = Instant::now();
        assert!(state.admit(&target, start).is_ok());
        state.complete(502, None, start, start);
        target.rpm = 1;
        assert!(
            state
                .admit(&target, start + WINDOW - Duration::from_nanos(1))
                .is_err()
        );
        assert!(state.admit(&target, start + WINDOW).is_ok());
        assert_eq!(state.rpm_limited, 1);
        assert_eq!(state.requests, 2);
        assert_eq!(state.active, 1);
    }

    #[test]
    fn cooldown_survives_late_success_and_rounds_up_remaining_seconds() {
        for status in [429, 503] {
            let mut state = State::default();
            let spec = AiTarget::default();
            let t = Instant::now();
            assert!(state.admit(&spec, t).is_ok());
            assert!(state.admit(&spec, t).is_ok());
            state.backoff(t + COOLDOWN);
            state.complete(status, Some((100, 200)), t, t);
            state.complete(200, None, t, t);
            let just_before = t + COOLDOWN - Duration::from_millis(1);
            assert!(state.admit(&spec, just_before).is_err());
            assert_eq!(state.row("x", just_before, 0)["cooldownSeconds"], 1);
            assert!(state.admit(&spec, t + COOLDOWN).is_ok());
            assert_eq!(state.row("x", t + COOLDOWN, 0)["cooldownSeconds"], 0);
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
        assert_eq!(row["usageCoverage"], 0.5);
        assert_eq!(row["usageMissing"], 1);
        assert_eq!(row["usageUnknown"], 2);
        assert_eq!(row["cancelled"], 1);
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
                .filter_map(|handle| handle.join().unwrap().ok())
                .collect()
        });
        assert_eq!(leases.len(), 2);
        let mut leases = leases.into_iter();
        leases.next().unwrap().finish(200, None);
        cfg.ai_targets[0].max_concurrency = 1;
        cfg.ai_targets[0].weight = 10;
        cfg.ai_targets[0].rpm = 2;
        registry.reconcile(&cfg);
        assert!(registry.try_acquire(&old).is_err());
        leases.next().unwrap().finish(200, None);
        assert!(registry.try_acquire(&cfg.ai_targets[0]).is_err());
        let snapshot = registry.snapshot(&cfg).unwrap();
        let row = &snapshot["targets"][0];
        assert_eq!(row["active"], 0);
        assert_eq!(row["requests"], 2);
        assert_eq!(row["limited"], 12);
        assert_eq!(row["limitedReasons"]["concurrency"], 10);
        assert_eq!(row["limitedReasons"]["rpm"], 2);
    }

    #[test]
    fn cooldown_stays_with_the_deployment_across_reordering() {
        let (registry, mut cfg) = setup();
        let first = cfg.ai_targets[0].clone();
        let mut backup = first.clone();
        backup.id = "chat-eu".into();
        cfg.ai_targets.insert(0, backup.clone());
        let mut lease = registry.try_acquire(&first).unwrap();
        lease.backoff(&HeaderMap::new());
        lease.finish(429, None);
        registry.reconcile(&cfg);
        assert!(registry.try_acquire(&first).is_err());
        registry.try_acquire(&backup).unwrap().finish(200, None);
        let snapshot = registry.snapshot(&cfg).unwrap();
        let rows = &snapshot["targets"];
        assert_eq!(rows[0]["id"], backup.id);
        assert_eq!(rows[0]["errors"], 0);
        assert_eq!(rows[0]["cooldownSeconds"], 0);
        assert_eq!(rows[1]["id"], first.id);
        assert_eq!(rows[1]["errors"], 1);
        assert_eq!(rows[1]["limited"], 1);
        assert_eq!(rows[1]["limitedReasons"]["cooldown"], 1);
    }

    #[test]
    fn retired_generations_cannot_charge_or_recreate_live_targets() {
        let (registry, mut cfg) = setup();
        let prior = cfg.ai_targets[0].clone();
        let lease = registry.try_acquire(&prior).unwrap();
        cfg.ai_targets[0].model = "replacement".into();
        registry.reconcile(&cfg);
        assert!(registry.try_acquire(&prior).is_err());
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
        assert!(registry.try_acquire(&cfg.ai_targets[0]).is_err());
        assert!(registry.entries.read().unwrap().is_empty());
    }

    #[test]
    fn window_reports_expiry_and_late_streams_only_charge_their_admission_window() {
        let now = Instant::now();
        let mut s = State::default();
        let spec = AiTarget {
            tpm: 10,
            ..Default::default()
        };
        assert_eq!(s.row("x", now, 0)["windowRemainingSeconds"], 0);
        for _ in 0..3 {
            assert!(s.admit(&spec, now).is_ok());
        }
        s.complete(200, Some((7, 4)), now, now);
        assert!(s.admit(&spec, now).is_err());
        let before = s.row("x", now + WINDOW - Duration::from_nanos(1), spec.tpm);
        assert_eq!(before["windowExcessTokens"], 1);
        assert_eq!(before["limitedReasons"]["tpm"], 1);
        assert_eq!(before["windowRemainingSeconds"], 1);
        assert_eq!(before["windowTokens"], 11);
        assert_eq!(before["windowRequests"], 3);
        assert_eq!(before["quotaLimited"], 1);
        let boundary = now + WINDOW;
        s.complete(200, Some((2, 1)), now, boundary);
        let expired = s.row("x", boundary, 0);
        for field in ["windowTokens", "windowRequests", "windowRemainingSeconds"] {
            assert_eq!(expired[field], 0);
        }
        assert!(s.admit(&spec, boundary).is_ok());
        s.complete(200, Some((80, 90)), now, boundary);
        let row = s.row("x", boundary, 0);
        assert_eq!(row["inputTokens"], 89);
        assert_eq!(row["usageLate"], 2);
        assert_eq!(row["windowExcessTokens"], 0);
        assert_eq!(row["usageCoverage"], 1.0);
        assert_eq!(row["outputTokens"], 95);
        assert_eq!(row["windowTokens"], 0);
        assert_eq!(row["windowRequests"], 1);
        assert_eq!(row["windowRemainingSeconds"], 60);
        assert_eq!(row["active"], 1);
        s.complete(200, Some((4, 6)), boundary, boundary);
        assert!(s.admit(&spec, boundary).is_err());
        assert_eq!(s.tpm_limited, 2);
    }

    #[test]
    fn live_soft_token_limit_preserves_reported_usage_on_reload() {
        let (registry, mut cfg) = setup();
        let old = cfg.ai_targets[0].clone();
        assert!(registry.can_try(&old).is_ok());
        let inflight = registry.try_acquire(&old).unwrap();
        registry
            .try_acquire(&old)
            .unwrap()
            .finish(200, Some((40, 1)));
        cfg.ai_targets[0].tpm = 50;
        cfg.ai_targets[0].task = "chat".into();
        registry.reconcile(&cfg);
        assert!(registry.can_try(&old).is_ok());
        inflight.finish(200, Some((8, 1)));
        // The final check must handle quota exhaustion during encoding.
        assert!(registry.try_acquire(&old).is_err());
        assert!(registry.can_try(&cfg.ai_targets[0]).is_err());
        let report = registry.snapshot(&cfg).unwrap();
        let row = &report["targets"][0];
        assert_eq!(row["requests"], 2);
        assert_eq!(row["windowTokens"], 50);
        assert_eq!(row["active"], 0);
        assert_eq!(row["quotaLimited"], 2);
        cfg.ai_targets[0].tpm = 51;
        registry.reconcile(&cfg);
        registry.try_acquire(&old).unwrap().finish(200, None);
        registry
            .try_acquire(&old)
            .unwrap()
            .finish(500, Some((80, 80)));
        registry
            .try_acquire(&old)
            .unwrap()
            .finish(200, Some((u64::MAX, 3)));
        let report = registry.snapshot(&cfg).unwrap();
        let row = &report["targets"][0];
        assert_eq!(row["windowRequests"], 5);
        assert_eq!(row["windowTokens"], u64::MAX);
        assert_eq!(row["usageSamples"], 3);
        assert_eq!(row["errors"], 1);
    }

    #[test]
    fn two_ongoing_reports_can_overrun_tpm_and_one_rejection_has_one_primary_reason() {
        let (registry, mut cfg) = setup();
        cfg.ai_targets[0].tpm = 100;
        registry.reconcile(&cfg);
        let target = &cfg.ai_targets[0];
        let first = registry.try_acquire(target).unwrap();
        let second = registry.try_acquire(target).unwrap();
        first.finish(200, Some((20, 40)));
        second.finish(200, Some((10, 50)));
        assert_eq!(registry.can_try(target).unwrap_err().reason, "tpm");
        let row = &registry.snapshot(&cfg).unwrap()["targets"][0];
        assert_eq!(row["windowTokens"], 120);
        assert_eq!(row["windowExcessTokens"], 20);
        assert_eq!(row["limitedReasons"]["tpm"], 1);
        cfg.ai_targets[0].rpm = 2;
        registry.reconcile(&cfg);
        assert_eq!(
            registry.can_try(&cfg.ai_targets[0]).unwrap_err().reason,
            "rpm"
        );
        let row = &registry.snapshot(&cfg).unwrap()["targets"][0];
        assert_eq!(row["limitedReasons"]["rpm"], 1);
        assert_eq!(row["limitedReasons"]["tpm"], 1);
        assert_eq!(row["quotaLimited"], 2);
        assert_eq!(row["limited"], 2);
    }

    #[test]
    fn zero_usage_is_known_and_provider_499_is_distinct_from_cancellation() {
        let (registry, cfg) = setup();
        let target = &cfg.ai_targets[0];
        let lease = registry.try_acquire(target).unwrap();
        assert!(registry.snapshot(&cfg).unwrap()["targets"][0]["usageCoverage"].is_null());
        lease.finish(200, Some((0, 0)));
        registry
            .try_acquire(target)
            .unwrap()
            .finish_with_reason(499, None, "ai");
        registry
            .try_acquire(target)
            .unwrap()
            .finish_with_reason(499, None, "cancelled");
        let row = &registry.snapshot(&cfg).unwrap()["targets"][0];
        assert_eq!(row["usageSamples"], 1);
        assert_eq!(row["usageUnknown"], 2);
        assert_eq!(row["usageMissing"], 0);
        assert_eq!(row["cancelled"], 1);
        assert_eq!(row["errors"], 2);
        assert_eq!(row["windowTokens"], 0);
    }

    #[test]
    fn retry_after_clamps_seconds_and_never_shrinks_existing_delay() {
        let mut h = HeaderMap::new();
        assert_eq!(retry_delay(&h), COOLDOWN);
        for (raw, expected) in [
            ("0", 1),
            (" 009 ", 9),
            ("299", 299),
            ("301", 300),
            ("184467440737095516160", 300),
            ("-1", 10),
            ("", 10),
            ("1.5", 10),
            ("1,5", 10),
            ("Sun, 06 Nov 1994 08:49:37 GMT", 10),
        ] {
            h.insert(header::RETRY_AFTER, raw.parse().unwrap());
            assert_eq!(retry_delay(&h), Duration::from_secs(expected));
        }
        h.insert(header::RETRY_AFTER, "2".parse().unwrap());
        h.append(header::RETRY_AFTER, "3".parse().unwrap());
        assert_eq!(retry_delay(&h), COOLDOWN);
        let mut s = State::default();
        let now = Instant::now();
        s.backoff(now + Duration::from_secs(50));
        s.backoff(now + COOLDOWN);
        assert_eq!(s.row("x", now, 0)["cooldownSeconds"], 50);
        assert!(s.admit(&AiTarget::default(), now).is_err());
        assert_eq!(s.tpm_limited + s.rpm_limited, 0);
        assert_eq!(s.cooldown_limited, 1);
    }
}
