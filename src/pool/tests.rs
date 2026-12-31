use super::*;

mod affinity_bench;
mod sticky;

fn spec() -> Service {
    let ep = |port, weight, backup| Endpoint {
        port,
        weight,
        backup,
        drain: false,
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
    let schedule: Vec<_> = (0..8)
        .map(|_| pool.select(&s).unwrap().endpoint().port)
        .collect();
    assert_eq!(schedule, [1, 1, 2, 1, 1, 1, 2, 1]);
    for ep in &s.endpoints {
        for _ in 0..3 {
            pool.existing(&s).unwrap().record(ep, false, false);
        }
        assert_eq!(
            pool.select(&s).map(|v| v.endpoint().port),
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
    assert!(g.choose_index(now, &[]).is_none());
    assert!(g.choose_index(now + INTERVAL, &[]).is_some());
    assert!(g.choose_index(now + INTERVAL, &[]).is_none());
    g.record(ep, false, true);
    assert!(g.choose_index(now + INTERVAL, &[]).is_some());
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
    assert_eq!(g.choose_index(Instant::now() + INTERVAL, &[]), Some(1));
    g.record(ep, true, true);
    assert_eq!(g.choose_index(Instant::now(), &[]), Some(0));
}

#[test]
fn stale_report_cannot_remove_new_endpoint_and_unreferenced_states_are_removed() {
    let pool = Pool::new();
    let old = spec();
    pool.reconcile(&Config {
        services: vec![old.clone()],
        ..Default::default()
    });
    let old_group = pool.existing(&old).unwrap();
    let ep = &old.endpoints[0];
    let mut new = old.clone();
    new.protocol = "https".into();
    pool.reconcile(&Config {
        services: vec![new.clone()],
        ..Default::default()
    });
    pool.select(&new);
    for _ in 0..3 {
        old_group.record(ep, false, false);
    }
    let cfg = Config {
        services: vec![new.clone()],
        ..Default::default()
    };
    let index = crate::index::Index::published(&cfg, &pool);
    assert_eq!(pool.health(&cfg, &index)[0]["healthy"], true);
    for _ in 0..3 {
        pool.existing(&new).unwrap().record(ep, false, false);
    }
    assert_eq!(pool.health(&cfg, &index)[0]["healthy"], false);
    pool.select(&old);
    pool.reconcile(&cfg);
    assert_eq!(pool.health(&cfg, &index)[0]["healthy"], false);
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
    assert_eq!(pool.select(&primary).unwrap().endpoint().port, 1);
    assert_eq!(pool.select(&primary).unwrap().endpoint().port, 1);
    cfg.services.push(Service {
        id: "other".into(),
        ..spec()
    });
    pool.reconcile(&cfg);
    assert_eq!(pool.select(&primary).unwrap().endpoint().port, 2);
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
        pool.existing(svc)
            .unwrap()
            .record(&svc.endpoints[0], false, false);
    }
    let state = pool.existing(svc).unwrap();
    let svc = &mut config.services[0];
    svc.note = "总部订单接口".into();
    svc.allow_ips.push("192.0.2.0/24".into());
    svc.llm = true;
    pool.reconcile(&config);
    let current = &config.services[0];
    assert!(Arc::ptr_eq(&state, &pool.existing(current).unwrap()));
    assert_eq!(pool.select(current).unwrap().endpoint().port, 2);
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
    assert_eq!(g.choose_index(Instant::now(), &[]), Some(0));
    g.record(ep, false, true);
    for _ in 0..2 {
        g.record(ep, false, false);
    }
    g.record(ep, false, true);
    for _ in 0..2 {
        g.record(ep, false, false);
    }
    assert_eq!(g.choose_index(Instant::now(), &[]), Some(0));
    g.record(ep, true, false);
    assert!(g.choose_index(Instant::now() + INTERVAL, &[]).is_none());
    g.record(ep, true, true);
    g.record(ep, false, true);
    assert!(g.choose_index(Instant::now() + INTERVAL, &[]).is_none());
    g.record(ep, true, true);
    assert_eq!(g.choose_index(Instant::now(), &[]), Some(0));
    assert!(g.single_clean.load(Ordering::Acquire));
}

#[test]
fn retries_use_each_primary_before_reusing_the_oldest_healthy_one() {
    let pool = Pool::new();
    let mut s = spec();
    s.retries = 5;
    s.endpoints[0].weight = 1000;
    s.endpoints.push(Endpoint {
        port: 4,
        weight: 2,
        ..s.endpoints[1].clone()
    });
    let mut selected = pool.select(&s);
    let mut attempts = Vec::new();
    while let Some(attempt) = selected {
        attempts.push(attempt.endpoint().port);
        selected = attempt.after_failure();
    }
    assert_eq!(attempts, [1, 4, 2, 1, 4, 2]);
}

#[test]
fn retries_respect_passive_health_and_standby_priority() {
    let pool = Pool::new();
    let mut s = spec();
    s.retries = 4;
    s.endpoints.remove(1);
    s.endpoints.push(Endpoint {
        port: 4,
        ..s.endpoints[1].clone()
    });
    s.endpoints[1].weight = 9;
    pool.reconcile(&Config {
        services: vec![s.clone()],
        ..Default::default()
    });
    let mut selected = pool.select(&s);
    let mut attempts = Vec::new();
    while let Some(attempt) = selected {
        attempts.push(attempt.endpoint().port);
        selected = attempt.after_failure();
    }
    assert_eq!(attempts, [1, 1, 1, 3, 4]);
    let state = pool.existing(&s).unwrap();
    let nodes = state.states();
    assert!(nodes[0].down_since.is_some());
    assert_eq!(nodes[1].failures, 1);
    assert_eq!(nodes[2].failures, 1);
}

#[test]
fn single_node_retry_budget_preserves_the_three_failure_cutoff() {
    let pool = Pool::new();
    let mut s = spec();
    s.endpoints.truncate(1);
    s.retries = 5;
    pool.reconcile(&Config {
        services: vec![s.clone()],
        ..Default::default()
    });
    let first = pool.select(&s).unwrap();
    let second = first.after_failure().unwrap();
    let third = second.after_failure().unwrap();
    assert!(third.after_failure().is_none());
    assert!(pool.select(&s).is_none());
}

#[test]
fn retry_keeps_selected_generation_and_does_not_advance_excluded_peer() {
    let pool = Pool::new();
    let mut s = spec();
    s.retries = 1;
    s.endpoints[0].weight = 9;
    pool.reconcile(&Config {
        services: vec![s.clone()],
        ..Default::default()
    });
    let first = pool.select(&s).unwrap();
    let original = first.group.clone();
    let score = original.states()[0].score;
    s.endpoints[1].port = 5;
    pool.reconcile(&Config {
        services: vec![s.clone()],
        ..Default::default()
    });
    let second = first.after_failure().unwrap();
    assert_eq!(second.endpoint().port, 2);
    assert!(!second.can_retry());
    assert!(second.after_failure().is_none());
    assert_eq!(original.states()[0].score, score);
    assert!(
        pool.existing(&s)
            .unwrap()
            .states()
            .iter()
            .all(|n| n.failures == 0)
    );
}

#[test]
fn retry_history_supports_the_last_index_of_a_full_service() {
    let pool = Pool::new();
    let mut s = spec();
    s.retries = 1;
    s.endpoints = (1..=256)
        .map(|port| Endpoint {
            port,
            weight: if port == 256 { 1000 } else { 1 },
            ..s.endpoints[0].clone()
        })
        .collect();
    let first = pool.select(&s).unwrap();
    assert_eq!(first.endpoint().port, 256);
    let second = first.after_failure().unwrap();
    assert_eq!(second.endpoint().port, 1);
    assert!(second.after_failure().is_none());
}

#[test]
fn indexed_upstream_keeps_only_compatible_scheduler_generations() {
    let pool = Pool::new();
    let original = Config {
        services: vec![spec()],
        ..Default::default()
    };
    pool.reconcile(&original);
    let index = crate::index::Index::published(&original, &pool);
    let (initial, _) = index.upstream(&original, "svc").unwrap();
    let mut edit = original.clone();
    edit.services[0].note = "new".into();
    pool.reconcile(&edit);
    let edited = crate::index::Index::published(&edit, &pool);
    let (same, _) = edited.upstream(&edit, "svc").unwrap();
    assert_eq!(same.service.note, "new");
    assert!(Arc::ptr_eq(initial.group.unwrap(), same.group.unwrap()));
    let mut next = original.clone();
    next.services[0].endpoints[0].port = 88;
    pool.reconcile(&next);
    let newest = crate::index::Index::published(&next, &pool);
    let (current, _) = newest.upstream(&next, "svc").unwrap();
    assert!(!Arc::ptr_eq(initial.group.unwrap(), current.group.unwrap()));
    assert_eq!(initial.select(&pool).unwrap().endpoint().port, 1);
    assert_eq!(current.select(&pool).unwrap().endpoint().port, 88);
}

#[test]
fn maintenance_survives_reordering_and_blocks_old_snapshot_retries() {
    let pool = Pool::new();
    let mut service = spec();
    service.retries = 1;
    let original = Config {
        services: vec![service.clone()],
        ..Default::default()
    };
    pool.reconcile(&original);
    let index = crate::index::Index::published(&original, &pool);
    let pending = pool.select(&service).unwrap();
    assert_eq!(pending.endpoint().port, 1);
    let (pending, active) = pending.start().unwrap();
    let stale = pool.select(&service).unwrap();
    assert_eq!(stale.endpoint().port, 1);
    service.endpoints[0].drain = true;
    service.endpoints[1].drain = true;
    service.endpoints.swap(2, 0);
    let updated = Config {
        services: vec![service.clone()],
        ..Default::default()
    };
    pool.reconcile(&updated);
    assert_eq!(stale.start().unwrap().0.endpoint().port, 3);
    assert_eq!(pending.after_failure().unwrap().endpoint().port, 3);
    assert_eq!(pool.select(&service).unwrap().endpoint().port, 3);
    let current = crate::index::Index::published(&updated, &pool);
    let row = &pool.health(&updated, &current)[2];
    assert_eq!(row["endpoint"], "127.0.0.1:1");
    assert_eq!(row["drain"], true);
    assert_eq!(row["healthy"], true);
    assert_eq!(row["inFlight"], 1);
    assert_eq!(pool.health(&original, &index)[0]["inFlight"], 1);
    drop(active);
    assert_eq!(pool.health(&updated, &current)[2]["inFlight"], 0);
}

#[test]
fn maintenance_does_not_clear_health_or_block_recovery_probes() {
    let pool = Pool::new();
    let mut service = spec();
    service.endpoints.truncate(1);
    service.health_path = "/check".into();
    let publish = |s: &Service| {
        pool.reconcile(&Config {
            services: vec![s.clone()],
            ..Default::default()
        });
        pool.existing(s).unwrap()
    };
    let initial = publish(&service);
    for _ in 0..3 {
        initial.record(&service.endpoints[0], true, false);
    }
    service.endpoints[0].drain = true;
    let maintained = publish(&service);
    assert!(pool.select(&service).is_none());
    maintained.record(&service.endpoints[0], true, true);
    service.endpoints[0].drain = false;
    let restored = publish(&service);
    assert!(pool.select(&service).is_none());
    restored.record(&service.endpoints[0], true, true);
    assert!(pool.select(&service).is_some());
    service.endpoints[0].drain = true;
    let paused = publish(&service);
    paused.record(&service.endpoints[0], true, true);
    assert!(pool.select(&service).is_none());
    assert!(Pool::select_group(restored, None).is_none());
    assert!(paused.choose_index(Instant::now(), &[]).is_none());
}

#[test]
fn changed_probe_authority_requires_fresh_health_but_keeps_live_count() {
    let pool = Pool::new();
    let mut cfg = Config {
        services: vec![spec()],
        ..Default::default()
    };
    cfg.services[0].health_path = "/ready".into();
    pool.reconcile(&cfg);
    let (_, pending) = pool.select(&cfg.services[0]).unwrap().start().unwrap();
    let original = pool.existing(&cfg.services[0]).unwrap();
    for _ in 0..3 {
        original.record_node(0, true, false);
    }
    cfg.services[0].health_host = "new.example.org".into();
    pool.reconcile(&cfg);
    let current = pool.existing(&cfg.services[0]).unwrap();
    assert!(!Arc::ptr_eq(&original, &current));
    assert_eq!(current.activity[0].count(), 1);
    assert!(current.states()[0].down_since.is_none());
    pool.reconcile(&Config::default());
    pool.reconcile(&cfg);
    let fresh = pool.existing(&cfg.services[0]).unwrap();
    assert_eq!(fresh.activity[0].count(), 0);
    drop(pending);
    assert_eq!(fresh.activity[0].count(), 0);
    assert_eq!(current.activity[0].count(), 0);
}

#[test]
fn changing_business_host_resets_passive_health_while_inflight_requests_stay_counted() {
    let pool = Pool::new();
    let mut service = spec();
    service.endpoints.truncate(1);
    let publish = |name: &str| {
        let mut site = service.clone();
        site.host_header = Some(Box::new(crate::model::HostHeader::Fixed {
            value: name.into(),
        }));
        pool.reconcile(&Config {
            services: vec![site.clone()],
            ..Default::default()
        });
        pool.existing(&site).unwrap()
    };
    let old = publish("one.example");
    let (_, pending) = pool.select(&old.spec).unwrap().start().unwrap();
    for _ in 0..3 {
        old.record_node(0, false, false);
    }
    assert!(pool.select(&old.spec).is_none());
    assert!(Arc::ptr_eq(&old, &publish("one.example")));
    let new = publish("two.example");
    assert!(pool.existing(&old.spec).is_none());
    assert!(pool.select(&new.spec).is_some());
    assert_eq!(new.activity[0].count(), 1);
    drop(pending);
    assert_eq!(new.activity[0].count(), 0);
}

#[test]
fn attempt_budget_caps_every_retry_and_never_refreshes_total() {
    let mut service = spec();
    let mut default = AttemptBudget::new(&service);
    assert_eq!(default.deadline(), default.total);
    assert!(default.advance_at(default.total - Duration::from_secs(1)));
    assert_eq!(default.deadline(), default.total);
    service.timeout_ms = 5000;
    service.attempt_timeout_ms = 2000;
    let mut budget = AttemptBudget::new(&service);
    let start = budget.total - Duration::from_secs(5);
    for end in [2, 4, 5] {
        assert_eq!(budget.deadline(), start + Duration::from_secs(end));
        assert_eq!(budget.advance_at(budget.deadline()), end < 5);
    }
    assert!(!budget.advance_at(start + Duration::from_secs(8)));
}
