use super::*;
use std::{net::Ipv4Addr, sync::Barrier, thread};

fn key(suffix: u8) -> Key {
    Key::client_ip("orders", Ipv4Addr::new(192, 0, 2, suffix).into())
}

fn fixture() -> Service {
    let ep = |host: &str, port| Endpoint {
        host: host.into(),
        port,
        weight: 1,
        ..Default::default()
    };
    Service {
        id: "stable".into(),
        protocol: "http".into(),
        endpoints: vec![
            ep("a.example.org", 8080),
            ep("b.example.org", 8080),
            ep("a.example.org", 8081),
        ],
        retries: 5,
        ..Default::default()
    }
}

fn choose(group: &Arc<Group>, key: Key) -> Selection {
    Pool::select_group(group.clone(), Some(key)).unwrap()
}

fn order(first: Selection) -> Vec<u8> {
    let mut result = vec![];
    let mut current = Some(first);
    while let Some(selection) = current {
        result.push(selection.node);
        current = selection.after_failure();
    }
    result
}

#[test]
fn fixed_vectors_survive_reordering_case_changes_and_restart() {
    let mut service = fixture();
    let keys = [
        key(1),
        key(3),
        key(5),
        key(9),
        Key::client_ip("orders", "2001:db8::7".parse().unwrap()),
        Key::consumer("orders", "users", "orchid"),
    ];
    let pick = |s: &Service| {
        let group = Arc::new(Group::new(s));
        keys.map(|k| choose(&group, k).node)
    };
    assert_eq!(pick(&service), [2, 2, 2, 1, 1, 2]);
    service.endpoints.truncate(2);
    assert_eq!(pick(&service), [0, 0, 1, 1, 1, 0]);
    service.endpoints[0].weight = 0;
    service.endpoints[1].weight = 3;
    assert_eq!(pick(&service), [0, 1, 1, 1, 1, 0]);
    service.endpoints[0].host.make_ascii_uppercase();
    service.endpoints.reverse();
    assert_eq!(pick(&service), [1, 0, 0, 0, 0, 1]);
}

#[test]
fn sticky_draws_and_retries_leave_round_robin_untouched() {
    let mut service = spec();
    service.retries = 1;
    let pool = Pool::new();
    let group = Arc::new(Group::new(&service));
    let backend = Backend {
        group: Some(&group),
        service: &service,
    };
    assert!(group.tags.get().is_none());
    let mut normal = Vec::new();
    for i in 1..=8 {
        normal.push(backend.select(&pool).unwrap().endpoint().port);
        if i == 1 {
            assert!(group.tags.get().is_none());
        }
        let selected = backend.select_with(&pool, Some(key(i))).unwrap();
        let first = selected.node;
        let next = selected.after_failure().unwrap();
        assert_ne!(next.node, first);
        next.report(true);
        let repeated = backend.select_with(&pool, Some(key(i))).unwrap();
        assert_eq!(repeated.node, first);
        repeated.report(true);
    }
    assert_eq!(normal, [1, 1, 2, 1, 1, 1, 2, 1]);
    assert_eq!(group.tags.get().unwrap().len(), 3);
}

#[test]
fn one_node_skips_tags_and_obeys_backoff_and_drain() {
    let mut service = fixture();
    service.endpoints.truncate(1);
    let group = Arc::new(Group::new(&service));
    assert_eq!(order(choose(&group, key(3))), [0, 0, 0]);
    assert!(Pool::select_group(group.clone(), Some(key(3))).is_none());
    group.record_node(0, false, true);
    let pending = choose(&group, key(3));
    group.activity[0].set_drain(true);
    assert!(pending.start().is_none());
    assert!(Pool::select_group(group.clone(), Some(key(3))).is_none());
    assert!(group.tags.get().is_none());
}

#[test]
fn new_or_reweighted_peer_only_changes_its_own_assignments() {
    let mut service = fixture();
    let full = Group::new(&service);
    service.endpoints.pop();
    let pair = Group::new(&service);
    service.endpoints[1].weight = 3;
    let biased = Group::new(&service);
    service.endpoints[1].weight = 1000;
    let hot = Group::new(&service);
    let mut b_counts = [0; 3];
    for i in 0..1024 {
        let k = Key::client_ip("sample", Ipv4Addr::from(i).into());
        let pick = |g: &Group| g.next(&[], Some(&k)).unwrap();
        let before = pick(&pair);
        let expanded = pick(&full);
        if expanded != 2 {
            assert_eq!(expanded, before);
        }
        let weighted = pick(&biased);
        let maximum = pick(&hot);
        assert!(before <= weighted && weighted <= maximum);
        for (count, node) in b_counts.iter_mut().zip([before, weighted, maximum]) {
            *count += u32::from(node);
        }
    }
    assert!((450..=574).contains(&b_counts[0]));
    assert!((706..=830).contains(&b_counts[1]));
    assert!(b_counts[2] >= 1012);
}

#[test]
fn retries_keep_key_and_prefer_untried_then_oldest_within_each_tier() {
    let mut service = fixture();
    let group = Arc::new(Group::new(&service));
    assert_eq!(order(choose(&group, key(9))), [1, 0, 2, 1, 0, 2]);
    service.endpoints[2].backup = true;
    let group = Arc::new(Group::new(&service));
    assert_eq!(order(choose(&group, key(1))), [0, 1, 0, 1, 0, 1]);
    assert_eq!(choose(&group, key(1)).node, 2);
    service.endpoints[1].backup = true;
    let group = Arc::new(Group::new(&service));
    assert_eq!(order(choose(&group, key(1))), [0, 0, 0, 2, 1, 2]);
}

#[test]
fn only_one_concurrent_retry_claims_a_passive_trial() {
    let group = Group::new(&fixture());
    for _ in 0..3 {
        group.record_node(2, false, false);
    }
    assert_eq!(group.next(&[], Some(&key(1))), Some(0));
    group.states()[2].down_since = Some(Instant::now() - INTERVAL);
    let ready = Barrier::new(8);
    let winners = thread::scope(|scope| {
        let jobs: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    ready.wait();
                    group.next(&[], Some(&key(1))).unwrap()
                })
            })
            .collect();
        jobs.into_iter()
            .map(|h| h.join().unwrap())
            .filter(|&i| i == 2)
            .count()
    });
    assert_eq!(winners, 1);
    group.record_node(2, false, true);
    assert_eq!(group.next(&[], Some(&key(1))), Some(2));
}

#[test]
fn active_recovery_requires_two_probes_even_if_cooldown_elapsed() {
    let mut service = fixture();
    service.health_path = "/health".into();
    let group = Group::new(&service);
    for _ in 0..3 {
        group.record_node(2, true, false);
    }
    group.states()[2].down_since = Some(Instant::now() - INTERVAL);
    group.record_node(2, true, true);
    group.record_node(2, false, true);
    assert_eq!(group.next(&[], Some(&key(1))), Some(0));
    group.record_node(2, true, true);
    assert_eq!(group.next(&[], Some(&key(1))), Some(2));
}

#[test]
fn maintenance_redraws_with_original_key_and_generation_without_spending_a_retry() {
    let pool = Pool::new();
    let original = Config {
        services: vec![fixture()],
        ..Default::default()
    };
    pool.reconcile(&original);
    let index = crate::index::Index::published(&original, &pool);
    let (backend, _) = index.upstream(&original, "stable").unwrap();
    let select = || backend.select_with(&pool, Some(key(5))).unwrap();
    let pending = select();
    assert_eq!(pending.node, 2);
    let (attempt, active) = select().start().unwrap();
    let mut updated = original.clone();
    let peers = &mut updated.services[0].endpoints;
    peers[2].drain = true;
    peers.reverse();
    pool.reconcile(&updated);
    let latest = pool.existing(&updated.services[0]).unwrap();
    assert_eq!(latest.activity[0].count(), 1);
    let (redrawn, slot) = pending.start().unwrap();
    assert_eq!(redrawn.node, 1);
    assert_eq!(redrawn.retries_used, 0);
    assert_eq!(redrawn.group.states()[2].failures, 0);
    assert_eq!(latest.activity[1].count(), 1);
    drop(slot);
    drop(active);
    let retry = attempt.after_failure().unwrap();
    assert_eq!(retry.node, 1);
    assert_eq!(retry.retries_used, 1);
    assert!(Arc::ptr_eq(&retry.group, backend.group.unwrap()));
    assert_eq!(latest.states()[0].failures, 0);
    assert!(latest.activity.iter().all(|a| a.count() == 0));
    assert_eq!(latest.next(&[], Some(&key(5))), Some(1));
    pool.reconcile(&original);
    assert_eq!(select().node, 2);
    assert_eq!(latest.next(&[], Some(&key(5))), Some(1));
}

#[test]
fn all_256_slots_can_compete_and_the_last_one_can_retry() {
    let mut service = fixture();
    service.endpoints = (1..=256)
        .map(|port| Endpoint {
            port,
            weight: if port == 256 { 1000 } else { 1 },
            ..service.endpoints[0].clone()
        })
        .collect();
    let group = Arc::new(Group::new(&service));
    let first = (1..=16)
        .map(|id| choose(&group, key(id)))
        .find(|s| s.node == 255)
        .unwrap();
    assert_eq!(group.tags.get().unwrap().len(), 256);
    let second = first.after_failure().unwrap();
    assert_ne!(second.node, 255);
    assert_eq!(second.tried[0], 255);
}
