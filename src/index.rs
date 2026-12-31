//! Retain numeric positions only. No duplicated route trees or upstream definitions.
use crate::model::{Config, Route, Service};
use crate::routing;
use axum::http::HeaderMap;
use std::{borrow::Cow, collections::HashMap};

#[derive(Default)]
pub struct Index {
    by_listener: HashMap<String, Domains>,
    services: HashMap<String, usize>,
}
#[derive(Default)]
struct Domains {
    exact: HashMap<String, Paths>,
    wildcard: HashMap<String, Paths>,
    fallback: Paths,
}
#[derive(Default)]
struct Paths {
    all: Vec<usize>,
    by_prefix: HashMap<String, Vec<usize>>,
}
impl Paths {
    fn add(&mut self, id: usize) {
        self.all.push(id)
    }
    fn compile(&mut self, cfg: &Config) {
        if self.all.len() < 32 {
            return;
        }
        for &id in &self.all {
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
    pub fn new(cfg: &Config) -> Self {
        let mut index = Self::default();
        for (idx, svc) in cfg.services.iter().enumerate() {
            index.services.insert(svc.id.clone(), idx);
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
    pub fn service<'a>(&self, cfg: &'a Config, id: &str) -> Option<&'a Service> {
        self.services.get(id).map(|&n| &cfg.services[n])
    }
    pub fn find<'a>(
        &self,
        cfg: &'a Config,
        listener: &str,
        host: &str,
        path: &str,
        req: &axum::extract::Request,
    ) -> Option<&'a Route> {
        let domains = self.by_listener.get(listener)?;
        let raw = routing::bare(host);
        let normalized = if raw.bytes().any(|b| b.is_ascii_uppercase()) {
            Cow::Owned(raw.to_ascii_lowercase())
        } else {
            Cow::Borrowed(raw)
        };
        let paths = domains
            .exact
            .get(normalized.as_ref())
            .or_else(|| {
                let (label, suffix) = normalized.split_once('.')?;
                if label.is_empty() {
                    return None;
                }
                domains.wildcard.get(suffix)
            })
            .unwrap_or(&domains.fallback);
        let method = req.method().as_str();
        let headers: &HeaderMap = req.headers();
        let query = req.uri().query().unwrap_or("");
        // Very deep paths get one bounded pass rather than quadratic prefix hashing.
        if paths.by_prefix.is_empty() || path.bytes().filter(|&c| c == b'/').take(65).count() > 64 {
            return routing::choose(
                cfg,
                listener,
                host,
                path,
                method,
                headers,
                query,
                paths.all.iter().map(|&id| &cfg.routes[id]),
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
            .flatten()
            .map(|&i| &cfg.routes[i]);
        routing::choose(cfg, listener, host, path, method, headers, query, rows)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::Request};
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
