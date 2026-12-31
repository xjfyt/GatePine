//! The simulator and data plane use precisely the same routing rules.
use crate::model::{Config, Route};
use anyhow::{Result, ensure};
use axum::http::{HeaderMap, header};
use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
};

pub(crate) mod redirect;
mod simulation;
mod validation;
pub use simulation::{compare, simulate};
pub use validation::validate;
pub(crate) use validation::{check_admin_port, valid_request_authority};
#[cfg(test)]
mod tests;

/// Unescape unreserved octets before matching. The result is still a URI path,
/// not a filesystem path. Keep escaped reserved characters and UTF-8 encoded.
pub fn normalize_path(path: &str) -> Result<Cow<'_, str>> {
    ensure!(
        path.len() <= 16384 && path.starts_with('/'),
        "路径必须以 / 开头且不超过 16384 字节"
    );
    // Scan an ordinary path once. Delay a dot-segment error until raw bytes
    // and any percent escapes have passed their higher-priority checks.
    let mut previous = 0;
    let mut escaped = false;
    let mut dot_segment = false;
    for (i, byte) in path.bytes().enumerate() {
        ensure!(
            byte.is_ascii_graphic()
                && !matches!(byte, b'?' | b'#' | b'\\')
                && !(byte == b'/' && previous == b'/'),
            "路径包含非法字符或重复分隔符"
        );
        if byte == b'.' && previous == b'/' {
            dot_segment |= matches!(
                &path.as_bytes()[i + 1..],
                [] | [b'/', ..] | [b'.'] | [b'.', b'/', ..]
            );
        }
        escaped |= byte == b'%';
        previous = byte;
    }
    let result = if escaped {
        let mut out = String::with_capacity(path.len());
        let mut bytes = path.bytes();
        const HEX: &[u8] = b"0123456789ABCDEF";
        while let Some(c) = bytes.next() {
            if c != b'%' {
                out.push(char::from(c));
                continue;
            }
            let mut nibble = || {
                bytes
                    .next()
                    .and_then(|n| char::from(n).to_digit(16))
                    .ok_or_else(|| anyhow::anyhow!("路径百分号编码无效"))
            };
            let n = ((nibble()? << 4) + nibble()?) as u8;
            ensure!(
                !n.is_ascii_control() && !matches!(n, b'/' | b'\\' | b'%'),
                "拒绝含编码分隔符、控制符或重复编码的路径"
            );
            if n.is_ascii_alphanumeric() || matches!(n, b'.' | b'-' | b'_' | b'~') {
                out.push(char::from(n));
            } else {
                out.push('%');
                out.push(char::from(HEX[usize::from(n / 16)]));
                out.push(char::from(HEX[usize::from(n % 16)]));
            }
        }
        ensure!(
            percent_encoding::percent_decode_str(&out)
                .decode_utf8()
                .is_ok(),
            "路径编码必须为合法 UTF-8"
        );
        dot_segment = out.split('/').any(|part| matches!(part, "." | ".."));
        Cow::Owned(out)
    } else {
        Cow::Borrowed(path)
    };
    ensure!(!dot_segment, "路径不能包含 . 或 .. 段");
    Ok(result)
}

/// Replace only a complete path prefix. Query strings are passed separately
/// by the HTTP adapter and are never re-encoded or included in the simulation.
pub fn rewrite(route: &Route, path: &str) -> String {
    let replacement = if route.strip_prefix || route.action == "ai" {
        "/"
    } else if route.rewrite_prefix.is_empty() {
        return path.to_owned();
    } else {
        &route.rewrite_prefix
    };
    if path == route.path_prefix {
        return replacement.to_owned();
    }
    // A root match is a prefix of every absolute path. Keep the initial
    // slash on its suffix, just as for a non-root match.
    let prefix = route.path_prefix.trim_end_matches('/');
    let Some(tail) = path.strip_prefix(prefix).filter(|s| s.starts_with('/')) else {
        return path.to_owned();
    };
    if replacement == "/" {
        tail.to_owned()
    } else {
        format!("{replacement}{tail}")
    }
}

pub fn redirect_code(route: &Route) -> u16 {
    match route.redirect_code {
        0 => 307,
        code => code,
    }
}

fn specificity(route: &Route) -> usize {
    route.headers.len() + route.query.len() + usize::from(!route.methods.is_empty())
}

pub(crate) fn bare(host: &str) -> &str {
    let host = host.strip_suffix('.').unwrap_or(host);
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
}

fn site_rank(pattern: &str, host: &str) -> u8 {
    match pattern {
        "" | "*" => 1,
        _ if pattern.starts_with("*.") => {
            if host.split_once('.').is_some_and(|(label, suffix)| {
                !label.is_empty() && suffix.eq_ignore_ascii_case(&pattern[2..])
            }) {
                2
            } else {
                0
            }
        }
        _ if bare(pattern).eq_ignore_ascii_case(host) => 3,
        _ => 0,
    }
}

enum Query<'a> {
    Empty,
    One(Cow<'a, str>, Cow<'a, str>),
    Several(HashMap<Cow<'a, str>, Option<Cow<'a, str>>>),
}
impl Query<'_> {
    fn matches(&self, name: &str, expected: &str) -> bool {
        match self {
            Self::Empty => false,
            Self::One(key, value) => key.as_ref() == name && value.as_ref() == expected,
            Self::Several(values) => values.get(name).and_then(Option::as_deref) == Some(expected),
        }
    }
}
fn parse_query(query: &str) -> Query<'_> {
    // Always use the same percent and '+' decoding. A single decoded pair
    // cannot have a duplicate and needs no hash table.
    let mut pairs = url::form_urlencoded::parse(query.as_bytes());
    let Some((key, value)) = pairs.next() else {
        return Query::Empty;
    };
    let Some(second) = pairs.next() else {
        return Query::One(key, value);
    };
    let mut parsed = HashMap::new();
    parsed.insert(key, Some(value));
    for (k, v) in std::iter::once(second).chain(pairs) {
        // Do not let route order pick a value when a key occurs twice.
        parsed
            .entry(k)
            .and_modify(|value| *value = None)
            .or_insert(Some(v));
    }
    Query::Several(parsed)
}

fn header_matches(headers: &HeaderMap, name: &str, value: &str) -> bool {
    let mut values = headers.get_all(name).iter();
    values
        .next()
        .is_some_and(|v| v.as_bytes() == value.as_bytes())
        && values.next().is_none()
}

pub(crate) fn path_matches(route: &Route, path: &str) -> bool {
    let prefix = route.path_prefix.as_str();
    if route.exact_path {
        return prefix == path;
    }
    prefix.is_empty()
        || prefix == "/"
        || prefix == path
        || path
            .strip_prefix(prefix)
            .is_some_and(|s| s.starts_with('/'))
}

/// First select a site, then a route *within that site*. An explicit site
/// without a matching path or condition must never fall through to another site.
pub fn select<'a>(
    config: &'a Config,
    listener_id: &str,
    host: &str,
    path: &str,
    method: &str,
    headers: &HeaderMap,
    query: &str,
) -> Option<&'a Route> {
    // Unpublished configurations must not load credentials or mutate the
    // active policy table. Build one borrowed ID set only for preflights.
    let mut cors_ids: Option<HashSet<&str>> = None;
    choose(
        Some((listener_id, bare(host))),
        path,
        method,
        headers,
        query,
        config.routes.iter(),
        |route| {
            if route.policy_ids.is_empty() {
                return false;
            }
            let ids = cors_ids.get_or_insert_with(|| {
                config
                    .policies
                    .iter()
                    .filter(|p| !p.cors_origin.is_empty() || !p.cors_origins.is_empty())
                    .map(|p| p.id.as_str())
                    .collect()
            });
            route.policy_ids.iter().any(|id| ids.contains(id.as_str()))
        },
    )
}

/// Indexed candidates have already been restricted to one listener and site.
/// Only the full configuration scan needs to rank sites before scoring routes.
pub(crate) fn choose<'a>(
    site_filter: Option<(&str, &str)>,
    path: &str,
    method: &str,
    headers: &HeaderMap,
    query: &str,
    candidates: impl Iterator<Item = &'a Route>,
    mut cors_enabled: impl FnMut(&Route) -> bool,
) -> Option<&'a Route> {
    let preflight = if method == "OPTIONS" && headers.contains_key(header::ORIGIN) {
        headers
            .get(header::ACCESS_CONTROL_REQUEST_METHOD)
            .and_then(|v| v.to_str().ok())
    } else {
        None
    };
    let mut site = 0;
    let mut best = None;
    let mut parsed = None;
    for route in candidates {
        if let Some((listener_id, host)) = site_filter {
            if route.listener_id != listener_id {
                continue;
            }
            let rank = site_rank(&route.host, host);
            if rank == 0 || rank < site {
                continue;
            }
            if rank > site {
                site = rank;
                best = None;
            }
        }
        if !path_matches(route, path) {
            continue;
        }
        let cors = preflight.filter(|_| cors_enabled(route));
        let m = cors.unwrap_or(method);
        if !route.methods.is_empty() && !route.methods.iter().any(|item| item == m) {
            continue;
        }
        let score = (
            cors.is_some(),
            route.path_prefix.len(),
            route.exact_path,
            specificity(route),
            route.priority,
        );
        if best.is_some_and(|(prev, _)| score <= prev) {
            continue;
        }
        if !route
            .headers
            .iter()
            .all(|(key, v)| header_matches(headers, key, v))
        {
            continue;
        }
        if !route.query.is_empty() {
            let values = parsed.get_or_insert_with(|| parse_query(query));
            if !route.query.iter().all(|(k, v)| values.matches(k, v)) {
                continue;
            }
        }
        best = Some((score, route));
    }
    best.map(|(_, route)| route)
}
