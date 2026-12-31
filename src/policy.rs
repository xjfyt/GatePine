//! Built-in HTTP policies. Only policy IDs consume limiter entries, never IPs or raw paths.
use crate::model::{Config, Policy, Route};
use axum::{
    body::{Body, HttpBody},
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use http_body_util::Limited;

use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, SocketAddr},
    sync::Mutex,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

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
}

struct Window {
    start: Instant,
    counts: HashMap<String, u32>,
}

impl Window {
    fn admit(&mut self, policies: &[&Policy], now: Instant) -> bool {
        if now.saturating_duration_since(self.start) >= Duration::from_secs(1) {
            self.start = now;
            self.counts.clear();
        }
        let limited = policies.iter().filter(|p| p.rate_per_second > 0);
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

fn selected<'a>(config: &'a Config, route: &Route) -> Option<Vec<&'a Policy>> {
    route
        .policy_ids
        .iter()
        .map(|id| config.policies.iter().find(|p| p.id == *id))
        .collect()
}

fn allows(p: &Policy, addr: IpAddr) -> bool {
    let peer = addr.to_canonical();
    let matches = |rule: &String| crate::acl::parse(rule).is_some_and(|net| net.contains(&peer));
    !p.deny_ips.iter().any(matches) && (p.allow_ips.is_empty() || p.allow_ips.iter().any(matches))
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

fn inject(headers: &mut HeaderMap, fields: &BTreeMap<String, String>) -> Result<(), StatusCode> {
    for (name, value) in fields {
        let key = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let val = HeaderValue::from_str(value).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        // A downstream Connection nomination must not erase a mandatory injected header.
        for entry in headers.get_all(header::CONNECTION) {
            let tokens = entry.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
            if tokens
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case(key.as_str()))
            {
                return Err(StatusCode::BAD_REQUEST);
            }
        }
        headers
            .try_insert(key, val)
            .map_err(|_| StatusCode::REQUEST_HEADER_FIELDS_TOO_LARGE)?;
    }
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
            window: Mutex::new(Window {
                start: Instant::now(),
                counts: HashMap::new(),
            }),
        }
    }

    /// Err is a terminal local response, including successful CORS preflights.
    #[allow(clippy::result_large_err)]
    pub fn apply(
        &self,
        config: &Config,
        route: &Route,
        peer: SocketAddr,
        req: &mut Request,
    ) -> Result<(), Response> {
        if route.policy_ids.is_empty() {
            return Ok(());
        }
        let chain = selected(config, route)
            .ok_or_else(|| StatusCode::INTERNAL_SERVER_ERROR.into_response())?;
        if chain.iter().any(|p| !allows(p, peer.ip())) {
            return Err(StatusCode::FORBIDDEN.into_response());
        }
        if chain.iter().any(|p| p.rate_per_second > 0)
            && !self
                .window
                .lock()
                .unwrap_or_else(|err| err.into_inner())
                .admit(&chain, Instant::now())
        {
            return Err(
                (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "1")]).into_response(),
            );
        }
        if let Some(limit) = chain
            .iter()
            .map(|p| p.max_body_bytes)
            .filter(|n| *n != 0)
            .min()
        {
            limit_body(req, limit).map_err(IntoResponse::into_response)?;
        }
        if let Some(p) = chain.iter().find(|p| cors::enabled(p))
            && let Some(response) = cors::preflight(req, route, p)
        {
            return Err(response);
        }
        if let Some(p) = chain.iter().find(|p| !p.api_key_env.is_empty()) {
            if route.action == "ai" {
                ai_credential(req.headers_mut()).map_err(IntoResponse::into_response)?;
            }
            let value = std::env::var(&p.api_key_env).ok();
            check_key(req.headers_mut(), value.as_deref()).map_err(IntoResponse::into_response)?;
        }
        for p in chain {
            inject(req.headers_mut(), &p.request_headers).map_err(IntoResponse::into_response)?;
        }
        Ok(())
    }
}

pub fn after(config: &Config, route: &Route, origin: Option<&HeaderValue>, res: &mut Response) {
    if route.policy_ids.is_empty() {
        return;
    }
    let Some(chain) = selected(config, route) else {
        *res = StatusCode::INTERNAL_SERVER_ERROR.into_response();
        return;
    };
    for p in &chain {
        if inject(res.headers_mut(), &p.response_headers).is_err() {
            *res = StatusCode::BAD_GATEWAY.into_response();
            return;
        }
    }
    if let Some(p) = chain.iter().find(|p| cors::enabled(p))
        && cors::respond(res, p, origin).is_err()
    {
        *res = StatusCode::BAD_GATEWAY.into_response();
    }
}
