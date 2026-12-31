//! Keep the selected endpoint, TLS verification name and HTTP authority independent.
//! The pool's key must include all three, even when many routes share an address.
use crate::{
    model::{Endpoint, Service},
    pool::Resolver,
};
use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    http::{Uri, uri::Authority},
};
use hyper_rustls::{FixedServerNameResolver, HttpsConnector};
use hyper_util::{
    client::legacy::{Client as Hyper, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use std::{
    collections::HashMap,
    io::BufReader,
    path::Path,
    sync::{Arc, Mutex},
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tower::Service as Connect;

const MAX_POOLS: usize = 256;
type Connector = HttpsConnector<HttpConnector<Resolver>>;
pub(super) type Pooled = Hyper<Dial, Body>;

#[derive(Clone)]
pub(super) struct Dial {
    target: Uri,
    connector: Connector,
}

impl Connect<Uri> for Dial {
    type Response = <Connector as Connect<Uri>>::Response;
    type Error = <Connector as Connect<Uri>>::Error;
    type Future = <Connector as Connect<Uri>>::Future;
    fn poll_ready(&mut self, cx: &mut TaskContext<'_>) -> Poll<Result<(), Self::Error>> {
        self.connector.poll_ready(cx)
    }
    fn call(&mut self, _virtual_host: Uri) -> Self::Future {
        // Never dial an address derived from an inbound Host value.
        self.connector.call(self.target.clone())
    }
}

#[derive(Hash, Eq, PartialEq)]
struct Key {
    target: Uri,
    server_name: String,
    authority: Authority,
    h2c: bool,
    websocket: bool,
}

pub struct Client {
    resolver: Resolver,
    tls: Arc<ClientConfig>,
    tls_h1: Arc<ClientConfig>,
    idle_limit: usize,
    pools: Mutex<HashMap<Key, (Instant, Pooled)>>,
}

fn tls(ca: Option<&Path>) -> Result<ClientConfig> {
    let mut roots = RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(path) = ca {
        let file = std::fs::File::open(path).context("无法读取 GATEPINE_UPSTREAM_CA")?;
        let mut certs = BufReader::new(file);
        let mut added = false;
        for entry in rustls_pemfile::certs(&mut certs) {
            roots.add(entry.context("上游 CA 文件不完整")?)?;
            added = true;
        }
        ensure!(added, "上游 CA 文件中没有证书");
    }
    Ok(ClientConfig::builder_with_provider(crate::tls::provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

pub(super) fn address(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

fn authority(host: &str) -> Result<Authority> {
    let value = host.parse::<Authority>()?;
    ensure!(
        !value.host().is_empty() && !host.contains('@'),
        "非法回源主机"
    );
    Ok(value)
}

impl Client {
    #[cfg(test)]
    pub fn new() -> Result<Self> {
        Self::with_resolver(Resolver::default())
    }
    pub fn with_resolver(resolver: Resolver) -> Result<Self> {
        let ca = std::env::var_os("GATEPINE_UPSTREAM_CA").map(std::path::PathBuf::from);
        Self::with_roots(resolver, ca.as_deref())
    }
    pub(super) fn with_roots(resolver: Resolver, ca: Option<&Path>) -> Result<Self> {
        let mut tls = tls(ca)?;
        tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let mut tls_h1 = tls.clone();
        tls_h1.alpn_protocols = vec![b"http/1.1".to_vec()];
        let idle_limit = std::env::var("GATEPINE_POOL_IDLE")
            .ok()
            .map(|s| s.parse::<usize>())
            .transpose()
            .context("GATEPINE_POOL_IDLE 应为 1 至 256 的整数")?
            .unwrap_or(32);
        ensure!(
            (1..=256).contains(&idle_limit),
            "GATEPINE_POOL_IDLE 超出 1 至 256 的范围"
        );
        Ok(Self {
            idle_limit,
            resolver,
            tls: Arc::new(tls),
            tls_h1: Arc::new(tls_h1),
            pools: Mutex::default(),
        })
    }
    /// The health scheduler owns the timeout. Never collect an arbitrary health body.
    pub async fn probe(&self, service: &Service, endpoint: &Endpoint) -> bool {
        let path = if service.health_path.is_empty() {
            "/"
        } else {
            &service.health_path
        };
        let Ok((client, uri)) = self.upstream(service, endpoint, None, false, path) else {
            return false;
        };
        let mut request = axum::extract::Request::new(Body::empty());
        *request.uri_mut() = uri;
        if service.protocol == "h2c" {
            *request.version_mut() = axum::http::Version::HTTP_2;
        }
        client
            .request(request)
            .await
            .is_ok_and(|reply| reply.status().is_success() || reply.status().is_redirection())
    }

    pub(super) fn upstream(
        &self,
        service: &Service,
        endpoint: &Endpoint,
        original: Option<&str>,
        ws: bool,
        path: &str,
    ) -> Result<(Pooled, Uri)> {
        let secure = service.protocol == "https";
        let h2c = service.protocol == "h2c";
        ensure!(!ws || !h2c, "WebSocket 上游需要 HTTP/1.1");
        ensure!(
            matches!(service.protocol.as_str(), "http" | "https" | "h2c"),
            "不兼容的回源协议"
        );
        let scheme = if secure { "https" } else { "http" };
        let destination = authority(&address(&endpoint.host, endpoint.port))?;
        let target = Uri::builder()
            .scheme(scheme)
            .authority(destination.clone())
            .path_and_query("/")
            .build()?;
        let server_name = if secure && !service.server_name.is_empty() {
            service.server_name.as_str()
        } else {
            endpoint.host.as_str()
        };
        let host = match original.filter(|_| service.preserve_host) {
            Some(value) => authority(value)?,
            None if secure && !service.server_name.is_empty() => {
                authority(&address(server_name, endpoint.port))?
            }
            _ => destination,
        };
        let uri = Uri::builder()
            .scheme(scheme)
            .authority(host.clone())
            .path_and_query(path)
            .build()?;
        let key = Key {
            target,
            server_name: server_name.trim_matches(['[', ']']).to_owned(),
            authority: host,
            h2c,
            websocket: ws,
        };
        let mut pools = self.pools.lock().unwrap_or_else(|err| err.into_inner());
        if let Some((used, client)) = pools.get_mut(&key) {
            *used = Instant::now();
            return Ok((client.clone(), uri));
        }
        let tls = if ws {
            self.tls_h1.clone()
        } else {
            self.tls.clone()
        };
        let mut tcp = HttpConnector::new_with_resolver(self.resolver.clone());
        tcp.enforce_http(false);
        tcp.set_nodelay(true);
        tcp.set_keepalive(Some(Duration::from_secs(30)));
        tcp.set_connect_timeout(Some(Duration::from_secs(10)));
        let connector = if secure {
            let name =
                ServerName::try_from(key.server_name.clone()).context("无法确定上游证书校验名")?;
            HttpsConnector::new(tcp, tls, true, Arc::new(FixedServerNameResolver::new(name)))
        } else {
            HttpsConnector::from((tcp, tls))
        };
        let client = Hyper::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(if h2c || ws { 1 } else { self.idle_limit })
            .http2_only(h2c)
            .retry_canceled_requests(false)
            .build(Dial {
                target: key.target.clone(),
                connector,
            });
        if pools.len() >= MAX_POOLS {
            // Drop an entire pool on eviction. Existing responses keep only their transport.
            let oldest = pools.values().map(|entry| entry.0).min();
            pools.retain(|_, (seen, _)| Some(*seen) != oldest);
        }
        pools.insert(key, (Instant::now(), client.clone()));
        Ok((client, uri))
    }
}
