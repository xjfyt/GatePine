//! Index routes and upstreams by position. Compile source address rules once per snapshot.
use crate::acl::{Acl, TrustedProxies};
use crate::model::{Config, Route, Service};
use crate::pool::{Backend, Group, Pool};
use crate::routing;
use axum::http::{HeaderMap, StatusCode};
use std::sync::Arc;
use std::{
    borrow::Cow,
    collections::HashMap,
    net::{IpAddr, SocketAddr},
};

#[cfg(test)]
mod bench;

#[derive(Default)]
pub struct Index {
    pub policies: crate::policy::Table,
    by_listener: HashMap<String, Domains>,
    services: HashMap<String, (usize, Acl)>,
    groups: Vec<Option<Arc<Group>>>,
    trusted_proxies: HashMap<String, Option<TrustedProxies>>,
}
#[derive(Default)]
struct Domains {
    exact: HashMap<String, Paths>,
    wildcard: HashMap<String, Paths>,
    fallback: Paths,
}

impl Domains {
    fn paths(&self, host: &str) -> &Paths {
        let raw = routing::bare(host);
        // The maps only grow at publication. With at most one explicit site,
        // compare it directly and skip lowercasing, hashing and suffix parsing.
        if self.wildcard.is_empty() && self.exact.len() <= 1 {
            return self
                .exact
                .iter()
                .next()
                .filter(|(name, _)| name.eq_ignore_ascii_case(raw))
                .map_or(&self.fallback, |(_, paths)| paths);
        }
        let normalized = if raw.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(raw.to_ascii_lowercase())
        } else {
            Cow::Borrowed(raw)
        };
        self.exact
            .get(normalized.as_ref())
            .or_else(|| {
                let (label, suffix) = normalized.split_once('.')?;
                if label.is_empty() {
                    return None;
                }
                self.wildcard.get(suffix)
            })
            .unwrap_or(&self.fallback)
    }
}
/// An exact host or a path often has just one rule. Keep that position
/// inline and allocate only when the same bucket receives another route.
#[derive(Default)]
enum Positions {
    #[default]
    Empty,
    One(usize),
    Several(Vec<usize>),
}
impl Positions {
    fn push(&mut self, id: usize) {
        match self {
            Self::Empty => *self = Self::One(id),
            Self::One(first) => *self = Self::Several(vec![*first, id]),
            Self::Several(ids) => ids.push(id),
        }
    }

    fn as_slice(&self) -> &[usize] {
        match self {
            Self::Empty => &[],
            Self::One(id) => std::slice::from_ref(id),
            Self::Several(ids) => ids,
        }
    }
}

#[derive(Default)]
struct Paths {
    all: Positions,
    by_prefix: HashMap<String, Positions>,
}
impl Paths {
    fn add(&mut self, id: usize) {
        self.all.push(id)
    }
    fn compile(&mut self, cfg: &Config) {
        let all = self.all.as_slice();
        if all.len() < 32 {
            return;
        }
        for &id in all {
            let prefix = &cfg.routes[id].path_prefix;
            self.by_prefix
                .entry(if prefix.is_empty() {
                    "/".into()
                } else {
                    prefix.clone()
                })
                .or_default()
                .push(id);
        }
    }
}
impl Index {
    /// Resolve the scheduler once, after the publisher has reconciled health.
    /// Old snapshots retain their own group when a destination changes.
    pub fn published(cfg: &Config, pool: &Pool) -> Self {
        let mut index = Self::new(cfg);
        index.groups = cfg
            .services
            .iter()
            .map(|service| pool.existing(service))
            .collect();
        index
    }
    pub fn new(cfg: &Config) -> Self {
        let mut index = Self {
            policies: crate::policy::Table::new(cfg),
            ..Self::default()
        };
        for listener in &cfg.listeners {
            if !listener.trusted_proxies.is_empty() {
                // Validation precedes publication. Keep an explicit failure
                // marker even if an unvalidated config reaches this builder.
                index
                    .trusted_proxies
                    .insert(listener.id.clone(), TrustedProxies::compile(listener).ok());
            }
        }
        for (idx, svc) in cfg.services.iter().enumerate() {
            // Publication validates every ACL first. If a caller constructs an
            // index without validation, omit invalid services rather than opening them.
            if let Ok(acl) = Acl::compile(svc) {
                index.services.insert(svc.id.clone(), (idx, acl));
            }
        }
        for (idx, route) in cfg.routes.iter().enumerate() {
            let domains = index
                .by_listener
                .entry(route.listener_id.clone())
                .or_default();
            let host = routing::bare(&route.host).to_ascii_lowercase();
            if host == "*" || host.is_empty() {
                domains.fallback.add(idx);
            } else if let Some(suffix) = host.strip_prefix("*.") {
                domains.wildcard.entry(suffix.into()).or_default().add(idx);
            } else {
                domains.exact.entry(host).or_default().add(idx);
            }
        }
        for d in index.by_listener.values_mut() {
            d.fallback.compile(cfg);
            for paths in d.exact.values_mut().chain(d.wildcard.values_mut()) {
                paths.compile(cfg);
            }
        }
        index
    }
    /// Resolve once per request, using the same snapshot as the service ACLs.
    /// A persistent downstream connection can span changes to the trust list.
    pub fn resolve_peer(
        &self,
        listener: &str,
        peer: SocketAddr,
        headers: &HeaderMap,
    ) -> Result<SocketAddr, StatusCode> {
        if self.trusted_proxies.is_empty() {
            return Ok(peer);
        }
        match self.trusted_proxies.get(listener) {
            None => Ok(peer),
            Some(Some(trust)) => trust.resolve(peer, headers),
            Some(None) => Err(StatusCode::INTERNAL_SERVER_ERROR),
        }
    }
    pub fn upstream<'a>(&'a self, cfg: &'a Config, id: &str) -> Option<(Backend<'a>, &'a Acl)> {
        let (n, acl) = self.services.get(id)?;
        let backend = Backend {
            service: &cfg.services[*n],
            group: self.groups.get(*n).and_then(Option::as_ref),
        };
        Some((backend, acl))
    }
    pub fn service<'a>(&self, cfg: &'a Config, id: &str) -> Option<&'a Service> {
        self.services.get(id).map(|(n, _)| &cfg.services[*n])
    }
    pub fn allows(&self, id: &str, peer: IpAddr) -> bool {
        self.services
            .get(id)
            .is_some_and(|(_, acl)| acl.allows(peer))
    }
    pub fn find<'a>(
        &self,
        cfg: &'a Config,
        listener: &str,
        host: &str,
        path: &str,
        req: &axum::extract::Request,
    ) -> Option<&'a Route> {
        let paths = self.by_listener.get(listener)?.paths(host);
        // Domain selection has already enforced listener and site precedence.
        let all = paths.all.as_slice();
        if let [i] = all {
            let route = &cfg.routes[*i];
            if route.headers.is_empty() && route.methods.is_empty() && route.query.is_empty() {
                return routing::path_matches(route, path).then_some(route);
            }
        }
        let method = req.method().as_str();
        let headers: &HeaderMap = req.headers();
        let query = req.uri().query().unwrap_or("");
        // The policy table already resolves CORS at publication. No policy
        // scans, credential reads or per-request maps on the data plane.
        let cors_enabled = |route: &Route| {
            self.policies
                .chain(cfg, route)
                .is_some_and(|chain| chain.cors().is_some())
        };
        // Very deep paths get one bounded pass rather than quadratic prefix hashing.
        if paths.by_prefix.is_empty() || path.bytes().filter(|&c| c == b'/').take(65).count() > 64 {
            return routing::choose(
                None,
                path,
                method,
                headers,
                query,
                all.iter().map(|&id| &cfg.routes[id]),
                cors_enabled,
            );
        }
        let ancestors = std::iter::successors(Some(path), |p| {
            if *p == "/" {
                None
            } else {
                p.rsplit_once('/')
                    .map(|(parent, _)| if parent.is_empty() { "/" } else { parent })
            }
        });
        let rows = ancestors
            .filter_map(|key| paths.by_prefix.get(key))
            .flat_map(Positions::as_slice)
            .map(|&i| &cfg.routes[i]);
        routing::choose(None, path, method, headers, query, rows, cors_enabled)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::Request};

    #[test]
    fn unique_prefixes_stay_inline_and_shared_rules_preserve_candidate_order() {
        let mut cfg = Config::default();
        for i in 0..35 {
            cfg.routes.push(Route {
                id: format!("r-{i}"),
                listener_id: "web".into(),
                host: "shop.example.org".into(),
                path_prefix: format!("/api/{}", i.min(32)),
                priority: i,
                ..Default::default()
            });
        }
        let index = Index::new(&cfg);
        let paths = index.by_listener["web"].paths("shop.example.org");
        assert!(matches!(paths.by_prefix["/api/4"], Positions::One(4)));
        assert_eq!(paths.by_prefix["/api/32"].as_slice(), &[32, 33, 34]);
        let req = Request::get("/api/32/orders").body(Body::empty()).unwrap();
        let matched = index.find(&cfg, "web", "shop.example.org", req.uri().path(), &req);
        assert_eq!(matched, Some(&cfg.routes[34]));
    }

    #[test]
    fn unknown_or_invalid_service_is_never_open() {
        let cfg = Config {
            services: vec![Service {
                id: "invalid".into(),
                deny_ips: vec!["not-an-address".into()],
                ..Default::default()
            }],
            ..Default::default()
        };
        let idx = Index::new(&cfg);
        let peer = "127.0.0.1".parse().unwrap();
        assert!(!idx.allows("missing", peer));
        assert!(!idx.allows("invalid", peer));
        assert!(idx.service(&cfg, "invalid").is_none());
    }

    #[test]
    fn exact_paths_work_with_single_route_and_compiled_index() {
        let request = Request::get("/?debug=1").body(Body::empty()).unwrap();
        for prefix in ["/", "/health"] {
            let mut cfg = Config::default();
            cfg.routes.push(Route {
                id: "exact".into(),
                listener_id: "web".into(),
                host: "*".into(),
                path_prefix: prefix.into(),
                exact_path: true,
                ..Default::default()
            });
            for count in [1, 2, 32] {
                while cfg.routes.len() < count {
                    cfg.routes.push(Route {
                        id: format!("other-{}", cfg.routes.len()),
                        listener_id: "web".into(),
                        host: "*".into(),
                        path_prefix: format!("/other/{}", cfg.routes.len()),
                        ..Default::default()
                    });
                }
                let index = Index::new(&cfg);
                for path in ["/", "/health", "/health/", "/health/live", "/other"] {
                    let matched = index.find(&cfg, "web", "test", path, &request);
                    assert_eq!(
                        matched.is_some(),
                        path == prefix,
                        "count={count} {prefix} {path}"
                    );
                    assert_eq!(
                        matched,
                        routing::select(
                            &cfg,
                            "web",
                            "test",
                            path,
                            "GET",
                            request.headers(),
                            "debug=1"
                        )
                    );
                }
            }
        }
    }

    #[test]
    fn compiled_buckets_match_reference_even_with_missing_prefixes() {
        let mut cfg = Config::default();
        for host in ["*", "*.example.org", "www.example.org"] {
            for id in 0..65 {
                cfg.routes.push(Route {
                    listener_id: "web".into(),
                    host: host.into(),
                    path_prefix: format!("/site/{id}"),
                    id: format!("{host}-{id}"),
                    ..Default::default()
                });
            }
        }
        cfg.routes.push(Route {
            listener_id: "web".into(),
            host: "*".into(),
            path_prefix: "/".into(),
            id: "fallback".into(),
            ..Default::default()
        });
        let index = Index::new(&cfg);
        let req = Request::new(Body::empty());
        for host in ["WWW.example.org.", "test.example.org", "other.org"] {
            for path in [
                "/site/24",
                "/site/3/",
                "/site/555",
                "/",
                "/site/25/lookup/other",
            ] {
                let slow = routing::select(&cfg, "web", host, path, "GET", req.headers(), "");
                let fast = index.find(&cfg, "web", host, path, &req);
                assert_eq!(slow, fast);
            }
        }
    }
}
