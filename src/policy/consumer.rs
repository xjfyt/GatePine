//! Resolve bounded, operator-defined credentials once per snapshot. No raw
//! request key can create a counter, leak into metrics or become an HTTP header.
use super::{Config, KEY_HEADER, Policy};
use crate::model::Consumer;
use axum::{
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Mutex, RwLock},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

const MINUTE: Duration = Duration::from_secs(60);

fn valid_key(value: &[u8]) -> bool {
    (1..=4096).contains(&value.len()) && value.iter().all(u8::is_ascii_graphic)
}

// In-memory digests of opaque API tokens. Credential checks traverse the
// whole bounded list, even when the first credential already matched.
pub(super) struct Credentials(Vec<([u8; 32], usize)>);

impl Credentials {
    pub(super) fn load(policy: &Policy, read: impl Fn(&str) -> Option<String>) -> Self {
        let mut keys = Vec::new();
        for (i, consumer) in policy.consumers.iter().enumerate() {
            for name in &consumer.key_envs {
                if let Some(value) = read(name)
                    && valid_key(value.as_bytes())
                {
                    keys.push((Sha256::digest(value.as_bytes()).into(), i));
                }
            }
        }
        Self(keys)
    }

    pub(super) fn identify(&self, headers: &mut HeaderMap) -> Result<usize, StatusCode> {
        if self.0.is_empty() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let mut values = headers.get_all(KEY_HEADER).iter();
        let Some(key) = values.next().filter(|v| valid_key(v.as_bytes())) else {
            return Err(StatusCode::UNAUTHORIZED);
        };
        if values.next().is_some() {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let digest = Sha256::digest(key.as_bytes());
        let mut owner = None;
        let mut ambiguous = false;
        for (expected, index) in &self.0 {
            if bool::from(expected.ct_eq(&digest[..])) {
                ambiguous |= owner.is_some_and(|previous| previous != *index);
                owner = Some(*index);
            }
        }
        if ambiguous {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        let index = owner.ok_or(StatusCode::UNAUTHORIZED)?;
        headers.remove(KEY_HEADER);
        Ok(index)
    }
}

#[derive(Default, Clone, Copy)]
struct Usage {
    start: Option<Instant>,
    window_requests: u64,
    requests: u64,
    rejected: u64,
}

impl Usage {
    fn remaining(&self, now: Instant) -> Duration {
        self.start.map_or(Duration::ZERO, |start| {
            MINUTE.saturating_sub(now.saturating_duration_since(start))
        })
    }

    fn admit(&mut self, now: Instant, rpm: u32) -> Result<(), Denied> {
        let left = self.remaining(now);
        if left.is_zero() {
            self.start = Some(now);
            self.window_requests = 0;
        } else if rpm != 0 && self.window_requests >= u64::from(rpm) {
            self.rejected = self.rejected.saturating_add(1);
            return Err(Denied::Rate(
                left.as_secs() + u64::from(left.subsec_nanos() != 0),
            ));
        }
        self.window_requests = self.window_requests.saturating_add(1);
        self.requests = self.requests.saturating_add(1);
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Denied {
    Inactive,
    Rate(u64),
}
impl IntoResponse for Denied {
    fn into_response(self) -> Response {
        match self {
            Self::Inactive => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            Self::Rate(seconds) => (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, seconds.to_string())],
            )
                .into_response(),
        }
    }
}

struct Entry {
    rpm: u32,
    usage: Mutex<Usage>,
}

type ByConsumer = HashMap<String, Entry>;

#[derive(Default)]
pub(super) struct Registry(RwLock<HashMap<String, ByConsumer>>);

impl Registry {
    // Activation is the sole writer of the identity set. Preserve the window
    // across rotation, edits and reordering. Remove deleted identities, and
    // never let a stale request allocate an entry for a retired consumer.
    pub(super) fn reconcile(&self, cfg: &Config) {
        let mut entries = self.0.write().unwrap_or_else(|e| e.into_inner());
        let mut previous = std::mem::take(&mut *entries);
        for p in cfg.policies.iter().filter(|p| !p.consumers.is_empty()) {
            let mut old = previous.remove(&p.id).unwrap_or_default();
            let group = p
                .consumers
                .iter()
                .map(|c| {
                    let usage = old
                        .remove(&c.id)
                        .map(|entry| entry.usage)
                        .unwrap_or_default();
                    (c.id.clone(), Entry { rpm: c.rpm, usage })
                })
                .collect();
            entries.insert(p.id.clone(), group);
        }
    }

    pub(super) fn admit(&self, p: &Policy, c: &Consumer) -> Result<(), Denied> {
        let entries = self.0.read().unwrap_or_else(|e| e.into_inner());
        let counter = entries
            .get(&p.id)
            .and_then(|group| group.get(&c.id))
            .ok_or(Denied::Inactive)?;
        // A request can still hold its route snapshot when the publisher
        // lowers a shared quota. Admission must use the live window and RPM.
        let mut state = counter.usage.lock().unwrap_or_else(|e| e.into_inner());
        state.admit(Instant::now(), counter.rpm)
    }

    pub(super) fn snapshot(&self, cfg: &Config) -> Value {
        // Copy only numeric counters while holding the registry lock. Building
        // JSON must not stall a publication or hold an individual counter.
        let mut rows = Vec::new();
        {
            let entries = self.0.read().unwrap_or_else(|e| e.into_inner());
            for p in cfg.policies.iter().filter(|p| !p.consumers.is_empty()) {
                let Some(group) = entries.get(&p.id) else {
                    continue;
                };
                for c in &p.consumers {
                    if let Some(entry) = group.get(&c.id) {
                        rows.push((
                            &p.id,
                            &c.id,
                            entry.rpm,
                            *entry.usage.lock().unwrap_or_else(|e| e.into_inner()),
                        ));
                    }
                }
            }
        }
        let now = Instant::now();
        Value::Array(
            rows.into_iter()
                .map(|(policy, consumer, rpm, s)| {
                    json!({
                        "policy":policy, "consumer":consumer, "rpm":rpm,
                        "windowRequests":if s.remaining(now).is_zero(){0}else{s.window_requests},
                        "requests":s.requests,"rejected":s.rejected
                    })
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests;
