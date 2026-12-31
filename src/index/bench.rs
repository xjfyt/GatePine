//! Manual microbenchmark for normalization plus HTTP route lookup.
//! Keep the fixture usable on earlier revisions, without new dependencies.
use super::Index;
use crate::{
    model::{Config, Endpoint, Listener, Policy, Route, Service},
    policy, routing,
};
use axum::{body::Body, extract::Request};
use std::{hint::black_box, time::Instant};

const HOST: &str = "api.example.test";
const ORIGIN: &str = "https://app.example.test";
const ITERATIONS: usize = 20_000;

#[derive(Clone, Copy, Debug)]
enum Profile {
    Plain,
    Conditional,
    Preflight,
}

fn fixture(count: usize, profile: Profile) -> (Config, Vec<Request>) {
    let mut config = Config {
        listeners: vec![Listener {
            id: "web".into(),
            bind: "127.0.0.1".into(),
            port: 8080,
            protocol: "http".into(),
            ..Default::default()
        }],
        services: vec![Service {
            id: "api".into(),
            protocol: "http".into(),
            endpoints: vec![Endpoint {
                host: "127.0.0.1".into(),
                port: 9000,
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut requests = Vec::with_capacity(count);
    if !matches!(profile, Profile::Plain) {
        config.policies = (0..512)
            .map(|id| Policy {
                id: format!("policy-{id}"),
                ..Default::default()
            })
            .collect();
        config.policies[511].cors_origins.push(ORIGIN.into());
    }
    for i in 0..count {
        let mut route = Route {
            id: format!("api-{i}"),
            listener_id: "web".into(),
            host: HOST.into(),
            path_prefix: if count == 1 {
                "/".into()
            } else {
                format!("/api/{i}")
            },
            action: "proxy".into(),
            service_id: "api".into(),
            ..Default::default()
        };
        let uri = if count == 1 {
            "/echo?probe=1".into()
        } else {
            format!("/api/{i}/orders?lang=zh")
        };
        let mut request = Request::builder().uri(uri).header("host", HOST);
        if !matches!(profile, Profile::Plain) {
            route.methods.push("GET".into());
            route.headers.insert("x-tier".into(), "gold".into());
            route.query.insert("lang".into(), "zh".into());
            route.policy_ids.push("policy-511".into());
            request = request.header("x-tier", "gold");
            if matches!(profile, Profile::Preflight) {
                request = request
                    .method("OPTIONS")
                    .header("origin", ORIGIN)
                    .header("access-control-request-method", "GET");
            }
        }
        requests.push(request.body(Body::empty()).unwrap());
        config.routes.push(route);
    }
    routing::validate(&config).unwrap();
    policy::validate(&config).unwrap();
    (config, requests)
}

#[test]
#[ignore = "manual release-mode comparison, not an end-to-end throughput test"]
fn route_matching() {
    for count in [1, 100, 1_000, 10_000] {
        for profile in [Profile::Plain, Profile::Conditional, Profile::Preflight] {
            if count == 1 && !matches!(profile, Profile::Plain) {
                continue;
            }
            let (cfg, requests) = fixture(count, profile);
            let index = Index::new(&cfg);
            let lookup = |request: &Request| {
                let path = routing::normalize_path(request.uri().path()).unwrap();
                index.find(&cfg, "web", HOST, &path, request)
            };
            for (request, expected) in requests.iter().zip(&cfg.routes) {
                assert_eq!(lookup(request), Some(expected));
            }
            // Coprime with all fixture sizes. Each round visits every route
            // equally often, without scanning them in configuration order.
            let run = || {
                let start = Instant::now();
                for i in 0..ITERATIONS {
                    let request = &requests[(i * 53) % count];
                    let _ = black_box(lookup(black_box(request)));
                }
                start.elapsed().as_nanos() as f64 / ITERATIONS as f64
            };
            run();
            let mut samples = [0.0; 7];
            for sample in &mut samples {
                *sample = run();
            }
            let mut sorted = samples;
            sorted.sort_unstable_by(f64::total_cmp);
            println!(
                "{profile:?} routes={count} iterations={ITERATIONS} meanNs={samples:.2?} medianNs={:.2}",
                sorted[sorted.len() / 2]
            );
        }
    }
}
