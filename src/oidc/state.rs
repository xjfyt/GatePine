//! Short-lived browser state. Neither an authorization code nor an access token
//! is stored here. Dropping the process invalidates all outstanding handoffs.
use super::provider::Client;
use openidconnect::{CsrfToken, Nonce, PkceCodeVerifier};
use rand::{RngCore, rngs::OsRng};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

pub(super) const FLOW_TTL: Duration = Duration::from_secs(300);
pub(super) const TICKET_TTL: Duration = Duration::from_secs(60);
const CAPACITY: usize = 256;

pub(super) struct Flow {
    pub client: Arc<Client>,
    pub state: CsrfToken,
    pub nonce: Nonce,
    pub verifier: PkceCodeVerifier,
}

impl Flow {
    pub fn matches(&self, state: &str) -> bool {
        self.state
            .secret()
            .as_bytes()
            .ct_eq(state.as_bytes())
            .into()
    }
}

pub(super) struct Pending<T> {
    ttl: Duration,
    entries: Mutex<HashMap<String, (Instant, T)>>,
}

impl<T> Pending<T> {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::default(),
        }
    }

    // Cookie values are random and independent of the state visible at the IdP.
    pub fn insert(&self, value: T) -> Option<String> {
        let mut entries = self.entries.lock().ok()?;
        let now = Instant::now();
        entries.retain(|_, (until, _)| *until > now);
        if entries.len() >= CAPACITY {
            return None;
        }
        let mut bytes = [0; 32];
        OsRng.try_fill_bytes(&mut bytes).ok()?;
        let key = hex::encode(bytes);
        entries.insert(key.clone(), (now + self.ttl, value));
        Some(key)
    }

    pub fn consume(&self, key: &str, check: impl FnOnce(&T) -> bool) -> Option<T> {
        let mut entries = self.entries.lock().ok()?;
        let now = Instant::now();
        entries.retain(|_, (until, _)| *until > now);
        if !check(&entries.get(key)?.1) {
            return None;
        }
        entries.remove(key).map(|(_, value)| value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_capacity_and_one_use() {
        let expired = Pending::new(Duration::ZERO);
        let key = expired.insert("subject").unwrap();
        assert_eq!(expired.consume(&key, |_| true), None);
        let cache = Pending::new(FLOW_TTL);
        let key = cache.insert("first").unwrap();
        for _ in 1..CAPACITY {
            cache.insert("another").unwrap();
        }
        assert!(cache.insert("overflow").is_none());
        assert!(cache.consume(&key, |_| false).is_none());
        assert_eq!(cache.consume(&key, |_| true), Some("first"));
        assert!(cache.consume(&key, |_| true).is_none());
        assert!(cache.insert("another").is_some());
    }
}
