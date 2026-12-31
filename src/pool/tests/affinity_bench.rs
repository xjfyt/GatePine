//! Manual, single-threaded scheduling benchmark. No network or real identities.
use super::*;
use std::{hint::black_box, mem::size_of, net::Ipv4Addr};

const BATCH: usize = 16;
const SOURCES: usize = 1024;

#[derive(Clone, Copy)]
enum Mode {
    RoundRobin,
    Prepared,
    PerRequest,
    RetryRoundRobin,
    RetryPerRequest,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::RoundRobin => "roundRobin",
            Self::Prepared => "prepared",
            Self::PerRequest => "perRequest",
            Self::RetryRoundRobin => "retryRoundRobin",
            Self::RetryPerRequest => "retryPerRequest",
        }
    }
    fn retry(self) -> bool {
        matches!(self, Self::RetryRoundRobin | Self::RetryPerRequest)
    }
}

struct Source {
    ip: Ipv4Addr,
    key: Key,
}

fn service(count: usize) -> Service {
    Service {
        id: "stable".into(),
        protocol: "http".into(),
        retries: 1,
        endpoints: (0..count)
            .map(|i| Endpoint {
                host: "127.0.0.1".into(),
                port: 8000 + i as u16,
                weight: 1,
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    }
}

fn request(pool: &Pool, group: &Arc<Group>, mode: Mode, source: &Source) -> u8 {
    let key = match mode {
        Mode::RoundRobin | Mode::RetryRoundRobin => None,
        Mode::Prepared => Some(black_box(source.key)),
        Mode::PerRequest | Mode::RetryPerRequest => {
            Some(Key::client_ip("orders", black_box(source.ip).into()))
        }
    };
    let backend = Backend {
        service: &group.spec,
        group: Some(group),
    };
    let first = backend.select_with(pool, key).unwrap();
    let (first, slot) = first.start().unwrap();
    let index = black_box(first.node);
    if mode.retry() {
        drop(slot);
        let (second, _slot) = first.after_failure().unwrap().start().unwrap();
        assert_eq!(index == black_box(second.node), group.activity.len() == 1);
        second.report(true);
    } else {
        first.report(true);
    }
    index
}

fn report(nodes: usize, profile: Mode, phase: &str, requests: usize, mut times: Vec<f64>) {
    times.sort_by(f64::total_cmp);
    println!(
        "nodes={nodes} profile={} phase={phase} samples={} requestsPerSample={requests} \
         medianNs={:.1} minNs={:.1} maxNs={:.1}",
        profile.label(),
        times.len(),
        times[times.len() / 2],
        times[0],
        times.last().unwrap(),
    );
}

fn measure(pool: &Pool, spec: &Service, mode: Mode, sources: &[Source]) {
    let nodes = spec.endpoints.len();
    let first = sources
        .iter()
        .take(31)
        .map(|source| {
            let group = Arc::new(Group::new(spec));
            let start = Instant::now();
            request(pool, &group, mode, source);
            start.elapsed().as_nanos() as f64
        })
        .collect();
    report(nodes, mode, "first", 1, first);

    let groups: [_; BATCH] = std::array::from_fn(|_| Arc::new(Group::new(spec)));
    let repeats = (64 / nodes).clamp(1, 32);
    let requests = repeats * sources.len();
    let run = || {
        let mut elapsed = Duration::ZERO;
        for _ in 0..repeats {
            for batch in sources.chunks_exact(BATCH) {
                let mut selected = [0; BATCH];
                let start = Instant::now();
                for i in 0..BATCH {
                    selected[i] = request(pool, &groups[i], mode, &batch[i]);
                }
                elapsed += start.elapsed();
                if mode.retry() {
                    // A group serves only one request in each timed batch.
                    // Reset the synthetic failure streak outside the measurement.
                    for (group, node) in groups.iter().zip(selected) {
                        group.record_node(usize::from(node), false, true);
                    }
                }
            }
        }
        elapsed.as_nanos() as f64 / requests as f64
    };
    run();
    report(
        nodes,
        mode,
        "warm",
        requests,
        (0..7).map(|_| run()).collect(),
    );
    for group in groups {
        assert!(group.activity.iter().all(|a| a.count() == 0));
        assert!(group.states().iter().all(|s| s.failures == 0));
        let sticky = matches!(
            mode,
            Mode::Prepared | Mode::PerRequest | Mode::RetryPerRequest
        );
        assert_eq!(group.tags.get().is_some(), sticky && nodes > 1);
    }
}

#[test]
#[ignore = "manual release-mode scheduler comparison, not end-to-end throughput"]
fn weighted_selection() {
    let pool = Pool::new();
    let sources: Vec<_> = (0..SOURCES)
        .map(|i| {
            let ip = Ipv4Addr::from(0xc612_0000 + i as u32);
            Source {
                ip,
                key: Key::client_ip("orders", ip.into()),
            }
        })
        .collect();
    println!(
        "selectionBytes={} nodeFlightBytes={} tagBytes={}",
        size_of::<Selection>(),
        size_of::<NodeFlight>(),
        size_of::<EndpointTag>()
    );
    for count in [1, 4, 32, 256] {
        let spec = service(count);
        for mode in [
            Mode::RoundRobin,
            Mode::Prepared,
            Mode::PerRequest,
            Mode::RetryRoundRobin,
            Mode::RetryPerRequest,
        ] {
            measure(&pool, &spec, mode, &sources);
        }
    }
}
