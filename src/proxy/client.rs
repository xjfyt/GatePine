//! Keep the selected endpoint, TLS verification name and HTTP authority independent.
//! The pool's key must include all three, even when many routes share an address.
use super::http1;
use crate::{
    model::{Endpoint, HostHeader, MAX_REQUEST_AUTHORITY_BYTES, Service},
    pool::{AddressLease, Resolver},
};
use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, Uri, header::HOST, uri::Authority},
    response::Response,
};
use hyper_rustls::{FixedServerNameResolver, HttpsConnector};
use hyper_util::{
    client::legacy::{Client as Hyper, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use rustls::{ClientConfig, RootCertStore, pki_types::ServerName};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::BufReader,
    path::Path,
    sync::{Arc, Mutex, Once, Weak},
    task::{Context as TaskContext, Poll},
    time::{Duration, Instant},
};
use tower::Service as Connect;

const DEFAULT_POOL_KEYS: usize = 256;
const MAX_POOL_KEYS: usize = 1024;

fn key_limit(value: Option<std::ffi::OsString>) -> Result<usize> {
    let Some(raw) = value else {
        return Ok(DEFAULT_POOL_KEYS);
    };
    let limit = raw
        .to_str()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|n| (1..=MAX_POOL_KEYS).contains(n))
        .context("GATEPINE_POOL_KEYS 应为 1 至 1024 的整数")?;
    Ok(limit)
}
const IDLE_RESERVE: usize = 256;
type Connector = HttpsConnector<HttpConnector<Resolver>>;

#[derive(Default)]
struct Registry {
    entries: HashMap<Key, Registered>,
    created: u64,
    evicted: u64,
}

struct Registered {
    used: Instant,
    lease: Option<AddressLease>,
    upstream: Arc<Upstream>,
}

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
    // A literal host retains even an explicit default port. A legacy
    // preserveHost request with the same bytes can use a different Host.
    literal: bool,
    secure: bool,
    h2c: bool,
    websocket: bool,
}

/// Keep alternating weighted backends and canaries off the registry lock.
/// Hints never own a socket, retain a downstream buffer or extend a pool's life.
const HINTS: usize = 4;
struct Recent {
    registry: Weak<Mutex<Registry>>,
    until: Instant,
    lease: Option<AddressLease>,
    key: Key,
    label: String,
    upstream: Weak<Upstream>,
}

impl Recent {
    fn usable(&self) -> bool {
        let now = Instant::now();
        now < self.until && self.lease.as_ref().is_none_or(|lease| lease.usable(now))
    }
}
thread_local! {
    static RECENT: std::cell::RefCell<VecDeque<Recent>> = const { std::cell::RefCell::new(VecDeque::new()) };
}

// Logs describe the configured endpoint, independent of TLS name, upstream
// Host or protocol. This lookup never selects a connection or a destination.
pub(super) fn record_target(endpoint: &Endpoint, target: &mut String) {
    RECENT.with_borrow(|recent| {
        if let Some(hint) = recent
            .iter()
            .find(|hint| hint.key.port == endpoint.port && hint.key.host == endpoint.host)
        {
            target.clone_from(&hint.label);
        } else {
            *target = address(&endpoint.host, endpoint.port);
        }
    });
}

pub(super) enum Upstream {
    Http(Arc<http1::Pool>),
    Other(Box<Negotiated>),
}

pub(super) struct Negotiated {
    client: Hyper<Dial, Body>,
    uri: Uri,
    explicit_host: Option<HeaderValue>,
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
                if let Some(host) = &upstream.explicit_host {
                    request.headers_mut().insert(HOST, host.clone());
                }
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
    key_limit: usize,
    burst: Option<Arc<tokio::sync::Semaphore>>,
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

fn request_name(original: Option<&HeaderValue>) -> Result<String> {
    let value = authority(original.context("缺少客户端主机")?.to_str()?)?;
    let name = value.host().trim_end_matches('.');
    ensure!(!name.is_empty(), "缺少客户端主机");
    Ok(name.to_ascii_lowercase())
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
        let configured = std::env::var("GATEPINE_POOL_IDLE")
            .ok()
            .map(|s| s.parse::<usize>())
            .transpose()
            .context("GATEPINE_POOL_IDLE 应为 1 至 256 的整数")?;
        let idle_limit = configured.unwrap_or(32);
        ensure!(
            (1..=256).contains(&idle_limit),
            "GATEPINE_POOL_IDLE 超出 1 至 256 的范围"
        );
        Ok(Self {
            key_limit: key_limit(std::env::var_os("GATEPINE_POOL_KEYS"))?,
            idle_limit,
            // Explicit settings remain hard ceilings. Only plain HTTP/1
            // shares the default reserve across all workers and upstreams.
            burst: configured
                .is_none()
                .then(|| Arc::new(tokio::sync::Semaphore::new(IDLE_RESERVE))),
            resolver,
            tls: Arc::new(tls),
            tls_h1: Arc::new(tls_h1),
            pools: Arc::default(),
            sweeper: Once::new(),
        })
    }
    /// Count currently registered pool keys, not live sockets. The only
    /// per-key information copied out of the registry is a bounded list
    /// of runtime IDs. Neither addresses nor incoming Host values escape.
    pub fn pool_stats(&self) -> serde_json::Value {
        let (reactors, created, evicted) = {
            let registry = self.pools.lock().unwrap_or_else(|err| err.into_inner());
            let ids: Vec<_> = registry.entries.keys().map(|key| key.reactor).collect();
            (ids, registry.created, registry.evicted)
        };
        let registered = reactors.len();
        let reactors = reactors.into_iter().collect::<HashSet<_>>().len();
        let (capacity, used) = self.burst.as_ref().map_or((0, 0), |budget| {
            (IDLE_RESERVE, IDLE_RESERVE - budget.available_permits())
        });
        serde_json::json!({
            "capacity": self.key_limit,
            "registered": registered,
            "reactors": reactors,
            "created": created,
            "evicted": evicted,
            "idleLimit": self.idle_limit,
            "reserveCapacity": capacity,
            "reserveInUse": used,
        })
    }

    /// The health scheduler owns the timeout. Never collect an arbitrary health body.
    pub async fn probe(&self, service: &Service, endpoint: &Endpoint) -> bool {
        let path = if service.health_path.is_empty() {
            "/"
        } else {
            &service.health_path
        };
        // The health checker has no inbound Host. Override only its HTTP
        // authority, leaving the endpoint, TLS identity and normal traffic alone.
        let host = (!service.health_host.is_empty()).then_some(service.health_host.as_bytes());
        let Ok(client) = self
            .for_authority(service, endpoint, host, false, false)
            .await
        else {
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
                        .entries
                        .values()
                        .filter_map(|entry| match entry.upstream.as_ref() {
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

    pub(super) async fn upstream(
        &self,
        service: &Service,
        endpoint: &Endpoint,
        original: Option<&HeaderValue>,
        ws: bool,
    ) -> Result<Arc<Upstream>> {
        // Borrow static overrides and the existing Host until a cache miss.
        // Only requestName needs a normalized value on the hot path.
        let normalized;
        let (host, literal) = match service.host_header.as_deref() {
            None => (
                original
                    .filter(|_| service.preserve_host)
                    .map(HeaderValue::as_bytes),
                false,
            ),
            Some(HostHeader::Fixed { value }) => (Some(value.as_bytes()), true),
            // Dispatch has already validated this request's authority, including
            // an explicit decimal port. Keep its exact spelling across retries.
            Some(HostHeader::RequestAuthority {}) => {
                (Some(original.context("缺少客户端主机")?.as_bytes()), true)
            }
            Some(HostHeader::RequestName {}) => {
                normalized = request_name(original)?;
                (Some(normalized.as_bytes()), false)
            }
        };
        self.for_authority(service, endpoint, host, literal, ws)
            .await
    }

    async fn for_authority(
        &self,
        service: &Service,
        endpoint: &Endpoint,
        authority: Option<&[u8]>,
        literal: bool,
        ws: bool,
    ) -> Result<Arc<Upstream>> {
        let secure = service.protocol == "https";
        let h2c = service.protocol == "h2c";
        ensure!(!ws || !h2c, "WebSocket 上游需要 HTTP/1.1");
        ensure!(
            matches!(service.protocol.as_str(), "http" | "https" | "h2c"),
            "不兼容的回源协议"
        );
        let server_name =
            (secure && !service.server_name.is_empty()).then_some(service.server_name.as_str());
        // Bypass the shared map on a repeat hit; periodically touch the registry
        // so its eviction order remains useful under mixed workloads.
        let reactor = tokio::runtime::Handle::current().id();
        let cached = RECENT.with_borrow(|recent| {
            recent.iter().find_map(|hint| {
                let key = &hint.key;
                if hint.registry.as_ptr() == Arc::as_ptr(&self.pools)
                    && key.reactor == reactor
                    && key.port == endpoint.port
                    && key.host == endpoint.host
                    && key.authority.as_ref().map(HeaderValue::as_bytes) == authority
                    && key.literal == literal
                    && key.server_name.as_deref() == server_name
                    && key.secure == secure
                    && key.h2c == h2c
                    && key.websocket == ws
                    && hint.usable()
                {
                    hint.upstream.upgrade()
                } else {
                    None
                }
            })
        });
        if let Some(client) = cached {
            return Ok(client);
        }
        let key = Key {
            reactor,
            host: endpoint.host.clone(),
            port: endpoint.port,
            server_name: server_name.map(str::to_owned),
            // Avoid retaining any inbound buffer in the registry.
            authority: authority.map(HeaderValue::from_bytes).transpose()?,
            literal,
            secure,
            h2c,
            websocket: ws,
        };
        // A hot origin can reuse an HTTP/1 or H2 socket indefinitely. Check
        // DNS independently of dialing, before acquiring the registry lock.
        let (lease, mut pools, now) = loop {
            let lease = self.resolver.lease(&endpoint.host).await?;
            let pools = self.pools.lock().unwrap_or_else(|err| err.into_inner());
            let now = Instant::now();
            // An eviction or refresh could have raced this lookup.
            if lease.as_ref().is_none_or(|l| l.usable(now)) {
                break (lease, pools, now);
            }
        };
        if let Some(entry) = pools.entries.get_mut(&key) {
            // Rotate the transport in place. It still occupies one key and
            // hasn't evicted another origin due to capacity pressure.
            let retired = if let (Some(old), Some(new)) = (&entry.lease, &lease)
                && !old.same_generation(new)
            {
                let fresh = Arc::new(self.build(&key)?);
                entry.lease = lease.clone();
                Some(std::mem::replace(&mut entry.upstream, fresh))
            } else {
                None
            };
            entry.used = now;
            let client = entry.upstream.clone();
            drop(pools);
            drop(retired);
            self.remember(key, lease, &client, now);
            return Ok(client);
        }
        let pool = Arc::new(self.build(&key)?);
        let size = pools.entries.len();
        if size >= self.key_limit
            && let Some(oldest) = pools.entries.values().map(|entry| entry.used).min()
        {
            pools.entries.retain(|_, entry| entry.used != oldest);
            let removed = size - pools.entries.len();
            pools.evicted = pools.evicted.saturating_add(removed as u64);
        }
        pools.entries.insert(
            key.clone(),
            Registered {
                used: now,
                lease: lease.clone(),
                upstream: pool.clone(),
            },
        );
        pools.created = pools.created.saturating_add(1);
        drop(pools);
        self.remember(key, lease, &pool, now);
        Ok(pool)
    }

    fn remember(
        &self,
        key: Key,
        lease: Option<AddressLease>,
        upstream: &Arc<Upstream>,
        now: Instant,
    ) {
        if key
            .authority
            .as_ref()
            .is_some_and(|h| h.len() > MAX_REQUEST_AUTHORITY_BYTES)
        {
            return;
        }
        RECENT.with_borrow_mut(|recent| {
            // DNS can invalidate a newer hint before an older one expires.
            recent.retain(|item| {
                item.until > now
                    && (item.key != key || item.registry.as_ptr() != Arc::as_ptr(&self.pools))
            });
            if recent.len() == HINTS {
                recent.pop_back();
            }
            recent.push_front(Recent {
                registry: Arc::downgrade(&self.pools),
                until: now + Duration::from_secs(1),
                lease,
                label: address(&key.host, key.port),
                key,
                upstream: Arc::downgrade(upstream),
            });
        });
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
            // Keep Hyper's default-port elision for legacy modes only.
            let host = if !key.literal && matches!(host.port_u16(), None | Some(80)) {
                HeaderValue::from_str(host.host())?
            } else {
                HeaderValue::from_str(host.as_str())?
            };
            return Ok(Upstream::Http(Arc::new(http1::Pool::new(
                tcp,
                target,
                host,
                self.idle_limit,
                self.burst.clone(),
            ))));
        }
        // Hyper generates HTTP/1 Host without default ports and normalizes
        // leading zeros. Supply the literal for these transports.
        // For TLS + ALPN the same bytes also populate HTTP/2 :authority.
        let explicit_host = if key.literal && !key.h2c && host.port().is_some() {
            key.authority.clone()
        } else {
            None
        };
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
        Ok(Upstream::Other(Box::new(Negotiated {
            client,
            uri,
            explicit_host,
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_name_strips_ports_and_trailing_dots_but_keeps_ipv6_brackets() {
        for (input, expected) in [
            ("Shop.Example.:8080", "shop.example"),
            ("LOCALHOST.", "localhost"),
            ("192.0.2.1:443", "192.0.2.1"),
            ("[2001:DB8::1]:80", "[2001:db8::1]"),
        ] {
            assert_eq!(
                request_name(Some(&HeaderValue::from_static(input))).unwrap(),
                expected
            );
        }
        assert!(request_name(None).is_err());
        for invalid in [".", "user@shop.example", "shop.example/path"] {
            assert!(request_name(Some(&HeaderValue::from_static(invalid))).is_err());
        }
    }

    #[tokio::test]
    async fn literal_request_hosts_share_only_identical_connection_keys() {
        let mut client = Client::new().unwrap();
        client.key_limit = 16;
        let service = Service {
            protocol: "http".into(),
            host_header: Some(Box::new(HostHeader::RequestAuthority {})),
            ..Default::default()
        };
        let ep = Endpoint {
            host: "127.0.0.1".into(),
            port: 8080,
            ..Default::default()
        };
        assert!(client.upstream(&service, &ep, None, false).await.is_err());
        assert_eq!(client.pool_stats()["created"], 0);
        let resolve = async |spec: &Service, text: &'static str| {
            let host = HeaderValue::from_static(text);
            client
                .upstream(spec, &ep, Some(&host), false)
                .await
                .unwrap()
        };
        let literal = "Shop.Test:80";
        let a = resolve(&service, literal).await;
        let fixed = Service {
            host_header: Some(Box::new(HostHeader::Fixed {
                value: literal.into(),
            })),
            ..service.clone()
        };
        let legacy = Service {
            preserve_host: true,
            host_header: None,
            ..service.clone()
        };
        assert!(Arc::ptr_eq(&a, &resolve(&fixed, "other.test").await));
        assert!(!Arc::ptr_eq(&a, &resolve(&legacy, literal).await));
        // Move the first entry out of the weak hints and check the registry too.
        for input in [
            "Shop.Test",
            "Shop.Test:00080",
            "shop.test:80",
            "Shop.Test.:80",
        ] {
            assert!(!Arc::ptr_eq(&a, &resolve(&service, input).await));
        }
        assert!(Arc::ptr_eq(&a, &resolve(&service, literal).await));
        assert_eq!(client.pool_stats()["registered"], 6);
    }

    #[tokio::test]
    async fn normalized_hosts_share_one_bounded_registry_without_retaining_raw_values() {
        let mut client = Client::new().unwrap();
        client.key_limit = 2;
        let service = Service {
            protocol: "http".into(),
            host_header: Some(Box::new(HostHeader::RequestName {})),
            ..Default::default()
        };
        let endpoint = Endpoint {
            host: "127.0.0.1".into(),
            port: 80,
            ..Default::default()
        };
        let resolve = async |text: &'static str| {
            let host = HeaderValue::from_static(text);
            client
                .upstream(&service, &endpoint, Some(&host), false)
                .await
                .unwrap()
        };
        let first = resolve("Tenant.example.:8443").await;
        assert!(Arc::ptr_eq(&first, &resolve("tenant.example:80").await));
        assert_eq!(client.pool_stats()["created"], 1);
        assert!(!Arc::ptr_eq(&first, &resolve("second.example").await));
        resolve("third.example").await;
        let stats = client.pool_stats();
        assert_eq!(stats["created"], 3);
        assert!(stats["registered"].as_u64().unwrap() <= 2);
        assert!(stats["evicted"].as_u64().unwrap() >= 1);
        assert!(!stats.to_string().contains("example"));
    }

    #[test]
    fn registry_capacity_has_a_default_and_rejects_invalid_values() {
        assert_eq!(key_limit(None).unwrap(), 256);
        for n in ["1", "512", "1024"] {
            assert_eq!(
                key_limit(Some(n.into())).unwrap(),
                n.parse::<usize>().unwrap()
            );
        }
        for invalid in ["", "0", "1025", "16.5", "-1"] {
            assert!(key_limit(Some(invalid.into())).is_err());
        }
    }

    #[tokio::test]
    async fn pool_stats_track_keys_and_evictions_not_requests_or_open_sockets() {
        let mut client = Client::new().unwrap();
        client.key_limit = DEFAULT_POOL_KEYS;
        let service = Service {
            protocol: "http".into(),
            ..Default::default()
        };
        client
            .resolver
            .set_answers("origin.test", &["127.0.0.1".parse().unwrap()])
            .await;
        let insert = async |port| {
            let node = Endpoint {
                host: "origin.test".into(),
                port,
                ..Default::default()
            };
            client.upstream(&service, &node, None, false).await.unwrap()
        };
        assert_eq!(client.pool_stats()["reactors"], 0);
        for port in 1..=DEFAULT_POOL_KEYS as u16 {
            insert(port).await;
        }
        // Cover the shared registry and thread-local hit paths.
        insert(1).await;
        insert(1).await;
        let full = client.pool_stats();
        assert_eq!(full["registered"], DEFAULT_POOL_KEYS);
        assert_eq!(full["created"], DEFAULT_POOL_KEYS);
        assert_eq!(full["evicted"], 0);
        assert_eq!(full["reactors"], 1);
        assert!(!full.to_string().contains("origin.test"));
        insert(DEFAULT_POOL_KEYS as u16 + 1).await;
        let after = client.pool_stats();
        assert_eq!(after["capacity"], DEFAULT_POOL_KEYS);
        assert_eq!(after["created"], DEFAULT_POOL_KEYS + 1);
        let removed = after["evicted"].as_u64().unwrap();
        assert!(removed >= 1);
        assert_eq!(after["registered"], DEFAULT_POOL_KEYS as u64 + 1 - removed);
    }

    #[test]
    fn pool_stats_group_reactors_and_report_shared_idle_reserve() {
        let mut client = Client::new().unwrap();
        client.burst = Some(Arc::new(tokio::sync::Semaphore::new(IDLE_RESERVE)));
        let slot = client.burst.as_ref().unwrap().try_acquire().unwrap();
        let service = Service {
            protocol: "http".into(),
            ..Default::default()
        };
        let node = Endpoint {
            host: "127.0.0.1".into(),
            port: 80,
            ..Default::default()
        };
        let (_guard, workers) = crate::workers::Workers::start(2).unwrap();
        for _ in 0..4 {
            workers
                .next()
                .block_on(client.upstream(&service, &node, None, false))
                .unwrap();
        }
        let stats = client.pool_stats();
        assert_eq!(stats["reactors"], 2);
        assert_eq!(stats["registered"], 2);
        assert_eq!(stats["created"], 2);
        assert_eq!(stats["reserveCapacity"], IDLE_RESERVE);
        assert_eq!(stats["reserveInUse"], 1);
        drop(slot);
        assert_eq!(client.pool_stats()["reserveInUse"], 0);
        client.burst = None;
        assert_eq!(client.pool_stats()["reserveCapacity"], 0);
    }

    #[tokio::test]
    async fn dns_generation_invalidation_reaches_each_workers_local_hint() {
        let client = Arc::new(Client::new().unwrap());
        let (_guard, workers) = crate::workers::Workers::start(2).unwrap();
        let host = "origin.test";
        let acquire = async || {
            let client = client.clone();
            workers
                .next()
                .spawn(async move {
                    let spec = Service {
                        protocol: "https".into(),
                        ..Default::default()
                    };
                    let node = Endpoint {
                        host: host.into(),
                        port: 443,
                        ..Default::default()
                    };
                    client.upstream(&spec, &node, None, false).await.unwrap()
                })
                .await
                .unwrap()
        };
        let a = "192.0.2.1".parse().unwrap();
        let b = "192.0.2.2".parse().unwrap();
        client.resolver.set_answers(host, &[a, b]).await;
        let previous = [acquire().await, acquire().await];
        assert!(!Arc::ptr_eq(&previous[0], &previous[1]));
        client.resolver.set_answers(host, &[b, a]).await;
        for old in &previous {
            assert!(Arc::ptr_eq(old, &acquire().await));
        }
        client.resolver.set_answers(host, &[b]).await;
        for old in &previous {
            assert!(!Arc::ptr_eq(old, &acquire().await));
        }
        let stats = client.pool_stats();
        assert_eq!(stats["registered"], 2);
        assert_eq!(stats["created"], 2);
        assert_eq!(stats["evicted"], 0);
    }

    #[tokio::test]
    async fn alternating_backends_cache_only_bounded_weak_hints_and_physical_labels() {
        let client = Client::new().unwrap();
        let service = Service {
            protocol: "http".into(),
            preserve_host: true,
            ..Default::default()
        };
        let host = HeaderValue::from_static("public.test:8443");
        client
            .resolver
            .set_answers("origin.test", &["127.0.0.1".parse().unwrap()])
            .await;
        let node = |port| Endpoint {
            host: if port == 1 { "::1" } else { "origin.test" }.into(),
            port,
            ..Default::default()
        };
        let get = async |client: &Client, port| {
            client
                .upstream(&service, &node(port), Some(&host), false)
                .await
                .unwrap()
        };
        let a = get(&client, 1).await;
        let b = get(&client, 2).await;
        let mut label = String::new();
        for (port, expected, origin) in [
            (1, "[::1]:1", &a),
            (2, "origin.test:2", &b),
            (1, "[::1]:1", &a),
        ] {
            record_target(&node(port), &mut label);
            assert_eq!(label, expected);
            assert!(Arc::ptr_eq(origin, &get(&client, port).await));
        }
        // A second registry on the same worker must create its own pool.
        let other = Client::new().unwrap();
        assert!(!Arc::ptr_eq(&a, &get(&other, 1).await));
        for port in 3..12 {
            get(&client, port).await;
        }
        RECENT.with_borrow(|hints| {
            assert_eq!(hints.len(), HINTS);
            assert_eq!(hints.front().unwrap().key.port, 11);
            assert!(!hints.iter().any(|h| h.key.port == 1));
        });
        // A miss must produce exactly the same label.
        record_target(&node(1), &mut label);
        assert_eq!(label, "[::1]:1");
        let weak = Arc::downgrade(&get(&client, 11).await);
        drop(client);
        assert!(weak.upgrade().is_none());
    }
}
