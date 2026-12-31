//! Keep the selected endpoint, TLS verification name and HTTP authority independent.
//! The pool's key must include all three, even when many routes share an address.
use super::http1;
use crate::{
    model::{Endpoint, Service},
    pool::Resolver,
};
use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, Uri, uri::Authority},
    response::Response,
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
    sync::{Arc, Mutex, Once, Weak},
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tower::Service as Connect;

const MAX_POOLS: usize = 256;
type Connector = HttpsConnector<HttpConnector<Resolver>>;
type Registry = HashMap<Key, (Instant, Arc<Upstream>)>;

#[derive(Clone)]
struct Dial {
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

#[derive(Clone, Hash, Eq, PartialEq)]
struct Key {
    reactor: tokio::runtime::Id,
    host: String,
    port: u16,
    server_name: Option<String>,
    authority: Option<HeaderValue>,
    secure: bool,
    h2c: bool,
    websocket: bool,
}

/// The registry owns pools. This single-entry hint only holds weak references,
/// never a connection, request buffer or an additional origin.
struct Recent {
    registry: Weak<Mutex<Registry>>,
    until: Instant,
    key: Key,
    upstream: Weak<Upstream>,
}
thread_local! {
    static RECENT: std::cell::RefCell<Option<Recent>> = const { std::cell::RefCell::new(None) };
}

pub(super) enum Upstream {
    Http(Arc<http1::Pool>),
    Other(Box<Negotiated>),
}

pub(super) struct Negotiated {
    client: Hyper<Dial, Body>,
    uri: Uri,
}

impl Upstream {
    pub(super) async fn request(&self, mut request: Request) -> Result<Response> {
        match self {
            Self::Http(pool) => pool.request(request).await,
            Self::Other(upstream) => {
                let mut parts = upstream.uri.clone().into_parts();
                if let Some(path) = request.uri().path_and_query() {
                    parts.path_and_query = Some(path.clone());
                }
                *request.uri_mut() = Uri::from_parts(parts)?;
                Ok(upstream.client.request(request).await?.map(Body::new))
            }
        }
    }
}

pub struct Client {
    resolver: Resolver,
    tls: Arc<ClientConfig>,
    tls_h1: Arc<ClientConfig>,
    idle_limit: usize,
    pools: Arc<Mutex<Registry>>,
    sweeper: Once,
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
            pools: Arc::default(),
            sweeper: Once::new(),
        })
    }
    /// The health scheduler owns the timeout. Never collect an arbitrary health body.
    pub async fn probe(&self, service: &Service, endpoint: &Endpoint) -> bool {
        let path = if service.health_path.is_empty() {
            "/"
        } else {
            &service.health_path
        };
        let Ok(client) = self.upstream(service, endpoint, None, false) else {
            return false;
        };
        let Ok(mut request) = Request::get(path).body(Body::empty()) else {
            return false;
        };
        if service.protocol == "h2c" {
            *request.version_mut() = axum::http::Version::HTTP_2;
        }
        client
            .request(request)
            .await
            .is_ok_and(|reply| reply.status().is_success() || reply.status().is_redirection())
    }

    // A single timer for all clear HTTP origins. The registry is weak so a
    // dropped runtime never keeps its sockets alive for another interval.
    fn start_sweeper(&self) {
        self.sweeper.call_once(|| {
            let pools = Arc::downgrade(&self.pools);
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    let Some(registry) = pools.upgrade() else {
                        return;
                    };
                    let http: Vec<_> = registry
                        .lock()
                        .unwrap_or_else(|err| err.into_inner())
                        .values()
                        .filter_map(|(_, upstream)| match upstream.as_ref() {
                            Upstream::Http(pool) => Some(pool.clone()),
                            _ => None,
                        })
                        .collect();
                    let now = Instant::now();
                    for pool in http {
                        pool.sweep(now);
                    }
                }
            });
        });
    }

    pub(super) fn upstream(
        &self,
        service: &Service,
        endpoint: &Endpoint,
        original: Option<&HeaderValue>,
        ws: bool,
    ) -> Result<Arc<Upstream>> {
        let secure = service.protocol == "https";
        let h2c = service.protocol == "h2c";
        ensure!(!ws || !h2c, "WebSocket 上游需要 HTTP/1.1");
        ensure!(
            matches!(service.protocol.as_str(), "http" | "https" | "h2c"),
            "不兼容的回源协议"
        );
        let authority = original.filter(|_| service.preserve_host);
        let server_name =
            (secure && !service.server_name.is_empty()).then_some(service.server_name.as_str());
        // Bypass the shared map on a repeat hit; periodically touch the registry
        // so its eviction order remains useful under mixed workloads.
        let reactor = tokio::runtime::Handle::current().id();
        let cached = RECENT.with_borrow(|recent| {
            let hint = recent.as_ref()?;
            let key = &hint.key;
            if hint.registry.as_ptr() == Arc::as_ptr(&self.pools)
                && key.reactor == reactor
                && key.port == endpoint.port
                && key.host == endpoint.host
                && key.authority.as_ref() == authority
                && key.server_name.as_deref() == server_name
                && key.secure == secure
                && key.h2c == h2c
                && key.websocket == ws
                && Instant::now() < hint.until
            {
                hint.upstream.upgrade()
            } else {
                None
            }
        });
        if let Some(client) = cached {
            return Ok(client);
        }
        let mut key = Key {
            reactor,
            host: endpoint.host.clone(),
            port: endpoint.port,
            server_name: (secure && !service.server_name.is_empty())
                .then(|| service.server_name.clone()),
            authority: original.filter(|_| service.preserve_host).cloned(),
            secure,
            h2c,
            websocket: ws,
        };
        let mut pools = self.pools.lock().unwrap_or_else(|err| err.into_inner());
        if let Some((used, client)) = pools.get_mut(&key) {
            *used = Instant::now();
            let client = client.clone();
            drop(pools);
            if let Some(h) = &mut key.authority {
                *h = HeaderValue::from_bytes(h.as_bytes())?;
            }
            RECENT.set(Some(Recent {
                registry: Arc::downgrade(&self.pools),
                until: Instant::now() + Duration::from_secs(1),
                key,
                upstream: Arc::downgrade(&client),
            }));
            return Ok(client);
        }
        // Do not pin an inbound request buffer in the pool through HeaderValue.
        if let Some(header) = &mut key.authority {
            *header = HeaderValue::from_bytes(header.as_bytes())?;
        }
        let pool = Arc::new(self.build(&key)?);
        if pools.len() >= MAX_POOLS
            && let Some(oldest) = pools.values().map(|entry| entry.0).min()
        {
            pools.retain(|_, (seen, _)| *seen != oldest);
        }
        pools.insert(key, (Instant::now(), pool.clone()));
        Ok(pool)
    }

    fn build(&self, key: &Key) -> Result<Upstream> {
        let scheme = if key.secure { "https" } else { "http" };
        let destination = authority(&address(&key.host, key.port))?;
        let target = Uri::builder()
            .scheme(scheme)
            .authority(destination.clone())
            .path_and_query("/")
            .build()?;
        let host = match &key.authority {
            Some(value) => authority(value.to_str()?)?,
            None => match &key.server_name {
                Some(server_name) => authority(&address(server_name, key.port))?,
                None => destination,
            },
        };
        let tls = if key.websocket {
            self.tls_h1.clone()
        } else {
            self.tls.clone()
        };
        let mut tcp = HttpConnector::new_with_resolver(self.resolver.clone());
        tcp.enforce_http(false);
        tcp.set_nodelay(true);
        tcp.set_keepalive(Some(Duration::from_secs(30)));
        tcp.set_connect_timeout(Some(Duration::from_secs(10)));
        if !key.secure && !key.h2c && !key.websocket {
            self.start_sweeper();
            // Match Hyper's generated Host header, including default-port elision.
            let host = match host.port_u16() {
                None | Some(80) => HeaderValue::from_str(host.host())?,
                Some(_) => HeaderValue::from_str(host.as_str())?,
            };
            return Ok(Upstream::Http(Arc::new(http1::Pool::new(
                tcp,
                target,
                host,
                self.idle_limit,
            ))));
        }
        let uri = Uri::builder()
            .scheme(scheme)
            .authority(host)
            .path_and_query("/")
            .build()?;
        let connector = if key.secure {
            let name = key
                .server_name
                .as_ref()
                .unwrap_or(&key.host)
                .trim_matches(['[', ']']);
            let name = ServerName::try_from(name.to_owned()).context("无法确定上游证书校验名")?;
            HttpsConnector::new(tcp, tls, true, Arc::new(FixedServerNameResolver::new(name)))
        } else {
            HttpsConnector::from((tcp, tls))
        };
        let client = Hyper::builder(TokioExecutor::new())
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(if key.h2c || key.websocket {
                1
            } else {
                self.idle_limit
            })
            .http2_only(key.h2c)
            .retry_canceled_requests(false)
            .build(Dial { target, connector });
        Ok(Upstream::Other(Box::new(Negotiated { client, uri })))
    }
}
