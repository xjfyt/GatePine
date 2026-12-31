//! Datagram and byte-stream forwarding. A session keeps its destination across
//! publishes but never pins a complete configuration while relaying traffic.

use crate::{
    model::{Config, Listener},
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
    route: String,
    upstream: String,
    bytes_in: u64,
    bytes_out: u64,
}

impl Session {
    fn record(self, rt: &Runtime, protocol: &str, status: u16, start: Instant) {
        rt.metrics.record(
            &self.route,
            protocol,
            status,
            start.elapsed(),
            &self.upstream,
            self.bytes_in,
            self.bytes_out,
        );
    }

    /// Only connection establishment is retried. Replaying bytes or datagrams
    /// once a transfer has begun would be unsafe for arbitrary protocols.
    async fn connect<T, F: Future<Output = io::Result<T>>>(
        &mut self,
        rt: &Runtime,
        listener: &Listener,
        host: &str,
        dial: impl Fn(Vec<SocketAddr>) -> F,
    ) -> Result<(T, Duration), u16> {
        let config = rt.config();
        if !current(&config, listener) {
            return Err(404);
        }
        let route = routing::select(&config, &listener.id, host, "/", "", &HeaderMap::new(), "")
            .ok_or(404u16)?;
        self.route.clone_from(&route.id);
        let service = config
            .services
            .iter()
            .find(|s| s.id == route.service_id)
            .ok_or(503u16)?;
        let idle = match route.idle_seconds {
            0 if listener.protocol == "udp" => 30,
            0 => 300,
            n => n,
        };
        let budget = Duration::from_millis(match service.timeout_ms {
            0 => 30_000,
            n => n,
        });
        let start = Instant::now();
        let mut status = 503;
        for _ in 0..=service.retries {
            let Some(endpoint) = rt.pool.pick(service) else {
                break;
            };
            self.upstream = if endpoint.host.contains(':') {
                format!("[{}]:{}", endpoint.host, endpoint.port)
            } else {
                format!("{}:{}", endpoint.host, endpoint.port)
            };
            let Some(remaining) = budget.checked_sub(start.elapsed()) else {
                return Err(504);
            };
            let connected = timeout(remaining, async {
                let addrs = rt.pool.resolve(&endpoint).await?;
                dial(addrs).await
            })
            .await;
            rt.pool
                .report(service, &endpoint, matches!(connected, Ok(Ok(_))));
            match connected {
                Ok(Ok(socket)) => return Ok((socket, Duration::from_secs(idle))),
                Ok(Err(_)) => status = 502,
                Err(_) => return Err(504),
            }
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
