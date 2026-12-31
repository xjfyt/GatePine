//! Site grants use the same projection at preview, issuance and read time.
//! On a ready snapshot, match one HTTP(S) listener and its explicitly named
//! DNS host. Do not evaluate wildcard or default routes. Any AI or unknown
//! action on this exact pair excludes the entire site.
//!
//! Walk the configuration only at preview or issuance. Copy at most one
//! normalized name, the port, fixed counters and the two validity bounds from
//! the listener's live SNI resolver. Never retain a snapshot, route, resolver
//! or certificate in the grant. Each read rechecks that time window using the
//! caller's clock sample, independently of the credential lifetime.
use crate::runtime::Snapshot;
use chrono::{DateTime, SecondsFormat, Utc};
use rustls::pki_types::DnsName;
use serde::Serialize;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Routes {
    total: u32,
    proxy: u32,
    #[serde(rename = "static")]
    files: u32,
    redirect: u32,
    aggregate: u32,
    exact_path: u32,
    canary: u32,
}

#[derive(Clone)]
pub(super) struct Projection {
    host: String,
    port: u16,
    routes: Routes,
    certificate: Option<(DateTime<Utc>, DateTime<Utc>)>,
}

fn without_root_dot(host: &str) -> &str {
    host.strip_suffix('.').unwrap_or(host)
}

fn exact_dns(host: &str) -> Option<&str> {
    let name = without_root_dot(host);
    // DnsName permits a root dot and underscores. We've consumed the only
    // allowed dot already, and underscores are not valid site labels.
    if name.ends_with('.') || name.contains('_') {
        return None;
    }
    DnsName::try_from(name).ok()?;
    Some(name)
}

pub(super) fn project(snapshot: &Snapshot, listener_id: &str, host: &str) -> Option<Projection> {
    if !snapshot.ready || listener_id.is_empty() {
        return None;
    }
    let host = exact_dns(host)?;
    let config = &snapshot.config;
    let listener = config.listeners.iter().find(|l| l.id == listener_id)?;
    if !matches!(listener.protocol.as_str(), "http" | "https") {
        return None;
    }
    let mut routes = Routes::default();
    for route in &config.routes {
        if route.listener_id != listener_id
            || !without_root_dot(&route.host).eq_ignore_ascii_case(host)
        {
            continue;
        }
        match route.action.as_str() {
            "proxy" => routes.proxy += 1,
            "static" => routes.files += 1,
            "redirect" => routes.redirect += 1,
            "aggregate" => routes.aggregate += 1,
            // AI and future unreviewed actions exclude the whole site.
            _ => return None,
        }
        routes.total += 1;
        routes.exact_path += u32::from(route.exact_path);
        routes.canary += u32::from(route.canary_percent != 0);
    }
    if routes.total == 0 {
        return None;
    }
    // HTTPS without a current matching chain must never look like plain HTTP.
    let certificate = if listener.protocol == "https" {
        Some(snapshot.tls.certificate_times(listener_id, host)?)
    } else {
        None
    };
    Some(Projection {
        host: host.to_ascii_lowercase(),
        port: listener.port,
        routes,
        certificate,
    })
}

impl Projection {
    pub(super) fn host(&self) -> &str {
        &self.host
    }

    pub(super) fn present(&self, now: DateTime<Utc>) -> Value {
        let timestamp = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Millis, true);
        let certificate = self.certificate.map(|(starts, expires)| {
            json!({
                "notBefore": timestamp(starts),
                "notAfter": timestamp(expires),
                "validNow": starts <= now && now < expires,
            })
        });
        json!({
            "host": self.host,
            "protocol": if certificate.is_some() { "https" } else { "http" },
            "port": self.port,
            "routes": self.routes,
            "certificate": certificate,
            "checkedAt": timestamp(now),
        })
    }
}
