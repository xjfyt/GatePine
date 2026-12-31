//! Built-in HTTP policies. Only policy IDs consume limiter entries, never IPs or raw paths.
use crate::model::{AffinitySource, Config, Policy, Route};
use axum::{
    body::{Body, HttpBody},
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use http_body_util::Limited;

use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

mod compiled;
pub(crate) use compiled::{Chain, Table};
mod consumer;
pub(crate) use consumer::Lease as ConsumerLease;
mod cors;
mod validate;
pub use validate::validate;
#[cfg(test)]
mod tests;

const MAX_POLICIES: usize = 4096;
const MAX_PER_ROUTE: usize = 16;
const KEY_HEADER: &str = "x-api-key";

pub struct Policies {
    window: Mutex<Window>,
    consumers: consumer::Registry,
}

// Positions always refer to the same snapshot that matched this request.
// HTTP headers cannot supply an extension or influence either position.
#[derive(Clone, Copy)]
struct ConsumerRef(usize, usize);

pub(crate) fn uses_consumer_affinity(route: &Route) -> bool {
    route
        .affinity
        .is_some_and(|a| a.source == AffinitySource::Consumer)
}

pub(crate) fn consumer_models<'a>(req: &Request, cfg: &'a Config) -> &'a [String] {
    match req.extensions().get::<ConsumerRef>() {
        Some(ConsumerRef(p, c)) => &cfg.policies[*p].consumers[*c].models,
        None => &[],
    }
}

pub(crate) fn consumer_identity<'a>(req: &Request, cfg: &'a Config) -> Option<(&'a str, &'a str)> {
    let ConsumerRef(p, c) = *req.extensions().get::<ConsumerRef>()?;
    let policy = &cfg.policies[p];
    Some((&policy.id, &policy.consumers[c].id))
}

// Offline simulation uses the same CORS rules without consulting credentials,
// mutating limits, invoking extensions, or making upstream requests.
pub(crate) fn simulate_cors(req: &Request, route: &Route, p: &Policy) -> Option<StatusCode> {
    cors::preflight(req, route, p).map(|r| r.status())
}

pub(crate) fn simulate_origin(headers: &HeaderMap, p: &Policy) -> Option<bool> {
    let origin = origin(headers)?;
    let mut response = StatusCode::OK.into_response();
    cors::respond(&mut response, p, Some(&origin)).ok()?;
    Some(
        response
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN),
    )
}

struct Window {
    start: Instant,
    counts: HashMap<String, u32>,
}

impl Window {
    fn admit<'a>(
        &mut self,
        limited: impl Iterator<Item = &'a Policy> + Clone,
        now: Instant,
    ) -> bool {
        if now.saturating_duration_since(self.start) >= Duration::from_secs(1) {
            self.start = now;
            self.counts.clear();
        }
        let mut entries = self.counts.len();
        for p in limited.clone() {
            match self.counts.get(&p.id) {
                Some(n) if *n >= p.rate_per_second => return false,
                None => entries += 1,
                _ => {}
            }
        }
        // Multiple configuration generations can overlap within this second.
        if entries > MAX_POLICIES {
            return false;
        }
        for p in limited {
            if let Some(n) = self.counts.get_mut(&p.id) {
                *n += 1;
            } else {
                self.counts.insert(p.id.clone(), 1);
            }
        }
        true
    }
}

/// Capture the actual browser origin before request-header rewrites or forwarding.
pub fn origin(headers: &HeaderMap) -> Option<HeaderValue> {
    let mut entries = headers.get_all(header::ORIGIN).iter();
    let entry = entries.next()?;
    (entries.next().is_none() && !entry.is_empty()).then(|| entry.clone())
}

fn check_key(headers: &mut HeaderMap, expected: Option<&str>) -> Result<(), StatusCode> {
    let Some(expected) = expected.filter(|v| !v.is_empty()) else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    let mut values = headers.get_all(KEY_HEADER).iter();
    if !values
        .next()
        .is_some_and(|value| bool::from(expected.as_bytes().ct_eq(value.as_bytes())))
        || values.next().is_some()
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    headers.remove(KEY_HEADER);
    Ok(())
}

// AI clients commonly set a bearer token. Consume exactly one credential
// using the same route policy as x-api-key. Never forward the client token.
fn ai_credential(headers: &mut HeaderMap) -> Result<(), StatusCode> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let Some(value) = values.next() else {
        return Ok(());
    };
    if values.next().is_some() || headers.contains_key(KEY_HEADER) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let token = value
        .to_str()
        .ok()
        .and_then(|s| s.split_once(' '))
        .filter(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && !token.is_empty()
                && token.bytes().all(|b| b.is_ascii_graphic())
        })
        .and_then(|(_, token)| HeaderValue::from_str(token).ok())
        .ok_or(StatusCode::UNAUTHORIZED)?;
    headers.remove(header::AUTHORIZATION);
    headers
        .try_insert(KEY_HEADER, token)
        .map_err(|_| StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE)?;
    Ok(())
}

fn limit_body(req: &mut Request, limit: usize) -> Result<(), StatusCode> {
    let length = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .map(|v| {
            v.to_str()
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or(StatusCode::BAD_REQUEST)
        })
        .transpose()?;
    if length.is_some_and(|value| value > limit as u64)
        || req.body().size_hint().lower() > limit as u64
    {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let body = std::mem::take(req.body_mut());
    *req.body_mut() = Body::new(Limited::new(body, limit));
    Ok(())
}

impl Default for Policies {
    fn default() -> Self {
        Self::new()
    }
}

impl Policies {
    pub fn new() -> Self {
        Self {
            consumers: consumer::Registry::default(),
            window: Mutex::new(Window {
                start: Instant::now(),
                counts: HashMap::new(),
            }),
        }
    }

    pub fn reconcile(&self, cfg: &Config) {
        self.consumers.reconcile(cfg);
    }

    pub fn consumer_metrics(&self, cfg: &Config) -> serde_json::Value {
        self.consumers.snapshot(cfg)
    }

    /// Err is a terminal local response, including successful CORS preflights.
    #[allow(clippy::result_large_err)]
    pub fn apply(
        &self,
        chain: Chain<'_>,
        route: &Route,
        peer: SocketAddr,
        req: &mut Request,
    ) -> Result<Option<ConsumerLease>, Response> {
        let mut lease = None;
        if chain.empty() {
            return Ok(None);
        }
        if !chain.allows(peer.ip()) {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        if chain.limited()
            && !self
                .window
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .admit(chain.rates(), Instant::now())
        {
            return Err(
                (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "1")]).into_response(),
            );
        }
        if let Some(limit) = chain.limit() {
            limit_body(req, limit).map_err(IntoResponse::into_response)?;
        }
        if let Some(p) = chain.cors()
            && let Some(response) = cors::preflight(req, route, p)
        {
            return Err(response);
        }
        if let Some((pos, policy, credentials)) = chain.authentication() {
            let ai = route.action == "ai";
            if ai {
                ai_credential(req.headers_mut()).map_err(IntoResponse::into_response)?;
            }
            if policy.consumers.is_empty() {
                let value = std::env::var(&policy.api_key_env).ok();
                check_key(req.headers_mut(), value.as_deref())
                    .map_err(IntoResponse::into_response)?;
            } else {
                let i = credentials
                    .identify(req.headers_mut())
                    .map_err(IntoResponse::into_response)?;
                lease = Some(
                    self.consumers
                        .admit(policy, &policy.consumers[i], ai)
                        .map_err(IntoResponse::into_response)?,
                );
                if ai || chain.plugin().is_some() || uses_consumer_affinity(route) {
                    req.extensions_mut().insert(ConsumerRef(pos, i));
                }
            }
        }
        chain
            .request(req.headers_mut())
            .map_err(IntoResponse::into_response)?;
        Ok(lease)
    }
}

pub fn after(chain: Chain<'_>, origin: Option<&HeaderValue>, res: &mut Response) {
    if chain.empty() {
        return;
    }
    if chain.response(res.headers_mut()).is_err()
        || chain
            .cors()
            .is_some_and(|p| cors::respond(res, p, origin).is_err())
    {
        *res = StatusCode::BAD_GATEWAY.into_response();
    }
}
