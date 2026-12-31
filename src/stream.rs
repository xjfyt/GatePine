//! Datagram and byte-stream forwarding. A session keeps its destination across
//! publishes but never pins a complete configuration while relaying traffic.
//! Count payload on each successful write, including partial TCP writes and the
//! TLS prefix. Only the per-route and per-service totals wait for session end.

use crate::{
    index::Index,
    metrics::{Metrics, Trace},
    model::{Config, Listener, Route, Service},
    pool::{AttemptBudget, NodeFlight},
    routing,
    runtime::Runtime,
};
use axum::http::HeaderMap;
use std::{future::Future, io, net::SocketAddr, sync::Arc, time::Duration};
use tokio::time::{Instant, timeout};

mod hello;
mod tcp;
mod udp;

pub use tcp::tcp;
pub use udp::udp;

#[derive(Default)]
struct Session {
    revision: u64,
    route: String,
    service: String,
    upstream: String,
    bytes_in: u64,
    bytes_out: u64,
    _node: Option<NodeFlight>,
}

impl Session {
    // Disjoint borrows let both directions advance independently without extra
    // allocations or per-connection atomics. Do not count reads or queued data.
    fn counters(&mut self, metrics: &Metrics) -> (impl FnMut(u64), impl FnMut(u64)) {
        let Self {
            bytes_in,
            bytes_out,
            ..
        } = self;
        (
            move |n| {
                *bytes_in = bytes_in.saturating_add(n);
                metrics.stream_bytes(n, 0);
            },
            move |n| {
                *bytes_out = bytes_out.saturating_add(n);
                metrics.stream_bytes(0, n);
            },
        )
    }

    fn record(self, metrics: &Metrics, protocol: &str, status: u16, start: Instant) {
        metrics.record_target_at(
            &self.route,
            protocol,
            status,
            start.elapsed(),
            &self.upstream,
            self.bytes_in,
            self.bytes_out,
            &self.service,
            Trace {
                revision: self.revision,
                streamed_in: true,
                streamed_out: true,
                ..Trace::default()
            },
        );
    }

    // Resolve the service and admit the peer against the same snapshot,
    // before DNS lookup, endpoint selection or data transfer.
    fn target<'a>(
        &mut self,
        config: &'a Config,
        index: &Index,
        listener: &Listener,
        host: &str,
        peer: SocketAddr,
    ) -> Result<(&'a Route, &'a Service), u16> {
        if !current(config, listener) {
            return Err(404);
        }
        let route = routing::select(config, &listener.id, host, "/", "", &HeaderMap::new(), "")
            .ok_or(404u16)?;
        self.route.clone_from(&route.id);
        let service = index.service(config, &route.service_id).ok_or(503u16)?;
        self.service.clone_from(&service.id);
        if !index.allows(&service.id, peer.ip()) {
            return Err(403);
        }
        Ok((route, service))
    }

    /// Only connection establishment is retried. Replaying bytes or datagrams
    /// once a transfer has begun would be unsafe for arbitrary protocols.
    async fn connect<T, F: Future<Output = io::Result<T>>>(
        &mut self,
        rt: &Runtime,
        listener: &Listener,
        host: &str,
        peer: SocketAddr,
        dial: impl Fn(Vec<SocketAddr>) -> F,
    ) -> Result<(T, Duration), u16> {
        let snapshot = rt.snapshot();
        self.revision = snapshot.revision;
        let config = &snapshot.config;
        let (route, service) = self.target(config, &snapshot.index, listener, host, peer)?;
        let idle = match route.idle_seconds {
            0 if listener.protocol == "udp" => 30,
            0 => 300,
            n => n,
        };
        let mut budget = AttemptBudget::new(service);
        let mut selected = snapshot
            .index
            .upstream(config, &service.id)
            .and_then(|(backend, _)| backend.select(&rt.pool));
        drop(snapshot);
        let mut status = 503;
        while let Some(selection) = selected {
            let (selection, node) = selection.start().ok_or(503u16)?;
            let endpoint = selection.endpoint();
            self.upstream = if endpoint.host.contains(':') {
                format!("[{}]:{}", endpoint.host, endpoint.port)
            } else {
                format!("{}:{}", endpoint.host, endpoint.port)
            };
            let connected = tokio::time::timeout_at(budget.deadline(), async {
                let addrs = rt.pool.resolve(endpoint).await?;
                dial(addrs).await
            })
            .await;
            match connected {
                Ok(Ok(socket)) => {
                    selection.report(true);
                    self._node = Some(node);
                    return Ok((socket, Duration::from_secs(idle)));
                }
                Ok(Err(_)) => status = 502,
                Err(_) => status = 504,
            }
            if selection.can_retry() && !budget.advance() {
                selection.report(false);
                return Err(504);
            }
            selected = selection.after_failure();
        }
        Err(status)
    }
}

fn current(cfg: &Config, old: &Listener) -> bool {
    cfg.listeners.iter().any(|new| {
        new.id == old.id
            && new.port == old.port
            && new.bind == old.bind
            && new.protocol == old.protocol
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_streams_use_current_service_permissions_and_keep_attribution() {
        for protocol in ["tcp", "tls", "udp"] {
            let listener = Listener {
                id: "private".into(),
                protocol: protocol.into(),
                ..Default::default()
            };
            let mut cfg = Config {
                listeners: vec![listener.clone()],
                services: vec![Service {
                    id: "backend".into(),
                    allow_ips: vec!["192.0.2.0/24".into()],
                    ..Default::default()
                }],
                routes: vec![Route {
                    id: "forward".into(),
                    host: if protocol == "tls" {
                        "db.example.org"
                    } else {
                        "*"
                    }
                    .into(),
                    listener_id: listener.id.clone(),
                    action: "proxy".into(),
                    service_id: "backend".into(),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let host = if protocol == "tls" {
                "db.example.org"
            } else {
                ""
            };
            let peer = "192.0.2.10:8000".parse().unwrap();
            let mut session = Session::default();
            let original = Index::new(&cfg);
            assert!(
                session
                    .target(&cfg, &original, &listener, host, peer)
                    .is_ok()
            );
            cfg.services[0].deny_ips.push("192.0.2.10".into());
            let next = Index::new(&cfg);
            assert_eq!(
                session
                    .target(&cfg, &next, &listener, host, peer)
                    .unwrap_err(),
                403
            );
            assert_eq!(session.route, "forward");
            assert_eq!(session.service, "backend");
            assert!(session.upstream.is_empty());
            assert!(original.allows("backend", peer.ip()));
            assert!(!next.allows("backend", peer.ip()));
        }
    }
}
