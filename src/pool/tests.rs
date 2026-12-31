use super::*;

fn spec() -> Service {
    let ep = |port, weight, backup| Endpoint {
        port,
        weight,
        backup,
        host: "127.0.0.1".into(),
    };
    Service {
        id: "svc".into(),
        protocol: "http".into(),
        endpoints: vec![ep(1, 3, false), ep(2, 1, false), ep(3, 1, true)],
        ..Default::default()
    }
}

#[test]
fn weighted_schedule_excludes_standby_until_needed() {
    let pool = Pool::new();
    let s = spec();
    pool.reconcile(&Config {
        services: vec![s.clone()],
        ..Default::default()
    });
    let schedule: Vec<_> = (0..8).map(|_| pool.pick(&s).unwrap().port).collect();
    assert_eq!(schedule, [1, 1, 2, 1, 1, 1, 2, 1]);
    for ep in &s.endpoints {
        for _ in 0..3 {
            pool.report(&s, ep, false);
        }
        assert_eq!(
            pool.pick(&s).map(|v| v.port),
            match ep.port {
                1 => Some(2),
                2 => Some(3),
                _ => None,
            }
        );
    }
}

#[test]
fn cooldown_admits_only_one_trial_and_recovers() {
    let mut service = spec();
    service.endpoints.truncate(1);
    let g = Group::new(&service);
    let ep = &service.endpoints[0];
    for _ in 0..3 {
        g.record(ep, false, false);
    }
    let now = Instant::now();
    assert!(g.choose(now).is_none());
    assert!(g.choose(now + INTERVAL).is_some());
    assert!(g.choose(now + INTERVAL).is_none());
    g.record(ep, false, true);
    assert!(g.choose(now + INTERVAL).is_some());
}

#[test]
fn active_recovery_requires_two_probes_not_late_replies() {
    let mut s = spec();
    s.health_path = "/health".into();
    let g = Group::new(&s);
    let ep = &s.endpoints[0];
    for _ in 0..3 {
        g.record(ep, true, false);
    }
    g.record(ep, true, true);
    g.record(ep, false, true);
    assert_eq!(g.choose(Instant::now() + INTERVAL).unwrap().port, 2);
    g.record(ep, true, true);
    assert_eq!(g.choose(Instant::now()).unwrap().port, 1);
}

#[test]
fn stale_report_cannot_remove_new_endpoint_and_unreferenced_states_are_removed() {
    let pool = Pool::new();
    let old = spec();
    pool.reconcile(&Config {
        services: vec![old.clone()],
        ..Default::default()
    });
    let ep = pool.pick(&old).unwrap();
    let mut new = old.clone();
    new.protocol = "https".into();
    pool.reconcile(&Config {
        services: vec![new.clone()],
        ..Default::default()
    });
    pool.pick(&new);
    for _ in 0..3 {
        pool.report(&old, &ep, false);
    }
    let cfg = Config {
        services: vec![new.clone()],
        ..Default::default()
    };
    assert_eq!(pool.health(&cfg)[0]["healthy"], true);
    for _ in 0..3 {
        pool.report(&new, &ep, false);
    }
    assert_eq!(pool.health(&cfg)[0]["healthy"], false);
    pool.pick(&old);
    pool.reconcile(&cfg);
    assert_eq!(pool.health(&cfg)[0]["healthy"], false);
    pool.reconcile(&Config::default());
    assert!(pool.existing(&new).is_none());
}

#[tokio::test]
async fn tcp_probe_dials_selected_local_target() {
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ep = Endpoint {
        port: listener.local_addr().unwrap().port(),
        host: "127.0.0.1".into(),
        ..Default::default()
    };
    let pool = Pool::new();
    assert!(tcp_probe(&pool, &ep).await);
    let (accepted, _) = listener.accept().await.unwrap();
    assert_eq!(accepted.local_addr().unwrap().port(), ep.port);
}

#[test]
fn publishing_unrelated_settings_keeps_scheduling_debt() {
    let pool = Pool::new();
    let primary = spec();
    let mut cfg = Config {
        services: vec![primary.clone()],
        ..Default::default()
    };
    pool.reconcile(&cfg);
    assert_eq!(pool.pick(&primary).unwrap().port, 1);
    assert_eq!(pool.pick(&primary).unwrap().port, 1);
    cfg.services.push(Service {
        id: "other".into(),
        ..spec()
    });
    pool.reconcile(&cfg);
    assert_eq!(pool.pick(&primary).unwrap().port, 2);
}

#[test]
fn editing_service_metadata_preserves_health_and_weight_state() {
    let pool = Pool::new();
    let mut config = Config {
        services: vec![spec()],
        ..Default::default()
    };
    pool.reconcile(&config);
    let svc = &config.services[0];
    for _ in 0..3 {
        pool.report(svc, &svc.endpoints[0], false);
    }
    let state = pool.existing(svc).unwrap();
    let svc = &mut config.services[0];
    svc.note = "总部订单接口".into();
    svc.allow_ips.push("192.0.2.0/24".into());
    svc.llm = true;
    pool.reconcile(&config);
    let current = &config.services[0];
    assert!(Arc::ptr_eq(&state, &pool.existing(current).unwrap()));
    assert_eq!(pool.pick(current).unwrap().port, 2);
}

#[test]
fn delayed_http_reports_remain_with_the_selected_generation() {
    let pool = Pool::new();
    let mut service = spec();
    service.endpoints.truncate(1);
    let publish = |s: &Service| {
        pool.reconcile(&Config {
            services: vec![s.clone()],
            ..Default::default()
        })
    };
    publish(&service);
    let pending: Vec<_> = (0..3).map(|_| pool.select(&service).unwrap()).collect();
    service.endpoints[0].port = 4;
    publish(&service);
    service.endpoints[0].port = 1;
    publish(&service);
    for old in pending {
        old.report(false);
    }
    assert_eq!(pool.select(&service).unwrap().endpoint().port, 1);
    for _ in 0..3 {
        pool.select(&service).unwrap().report(false);
    }
    assert!(pool.select(&service).is_none());
}

#[test]
fn single_node_fast_path_resets_streak_and_respects_probe_recovery() {
    let mut s = spec();
    s.endpoints.truncate(1);
    s.health_path = "/check".into();
    let g = Group::new(&s);
    let ep = &s.endpoints[0];
    assert!(g.single_clean.load(Ordering::Acquire));
    assert_eq!(g.choose_index(Instant::now()), Some(0));
    g.record(ep, false, true);
    for _ in 0..2 {
        g.record(ep, false, false);
    }
    g.record(ep, false, true);
    for _ in 0..2 {
        g.record(ep, false, false);
    }
    assert_eq!(g.choose_index(Instant::now()), Some(0));
    g.record(ep, true, false);
    assert!(g.choose(Instant::now() + INTERVAL).is_none());
    g.record(ep, true, true);
    g.record(ep, false, true);
    assert!(g.choose(Instant::now() + INTERVAL).is_none());
    g.record(ep, true, true);
    assert_eq!(g.choose_index(Instant::now()), Some(0));
    assert!(g.single_clean.load(Ordering::Acquire));
}
