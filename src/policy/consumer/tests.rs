use super::*;
use crate::{model::Route, policy::validate};
use http::HeaderValue;

fn caller(id: &str) -> Consumer {
    Consumer {
        id: id.to_owned(),
        key_envs: vec![format!("GATEPINE_KEY_{id}")],
        rpm: 1,
        ..Default::default()
    }
}
fn config() -> Config {
    Config {
        policies: vec![Policy {
            id: "auth".into(),
            consumers: vec![caller("A"), caller("B")],
            ..Default::default()
        }],
        routes: vec![Route {
            id: "r".into(),
            policy_ids: vec!["auth".into()],
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn credential_names_and_caller_identity_are_policy_scoped() {
    let mut c = config();
    let mut second = c.policies[0].clone();
    second.id = "different".into();
    c.policies.push(second);
    validate(&c).unwrap();
    c.routes[0].policy_ids.push("different".into());
    assert!(validate(&c).is_err());
    c.policies[1].consumers.clear();
    c.policies[1].api_key_env = "GATEPINE_KEY_OTHER".into();
    assert!(validate(&c).is_err());
    c.routes[0].policy_ids.reverse();
    assert!(validate(&c).is_err());
    c.routes[0].policy_ids.pop();
    c.policies[0].api_key_env = "GATEPINE_KEY_LEGACY".into();
    assert!(validate(&c).is_err());
}

#[test]
fn invalid_caller_fields_are_rejected_before_publication() {
    let mutations: &[fn(&mut Consumer)] = &[
        |v| v.id = "B".into(),
        |v| v.id = "..".into(),
        |v| v.id = "a".repeat(65),
        |v| v.note.push('\n'),
        |v| v.note = "备".repeat(513),
        |v| v.key_envs.clear(),
        |v| v.key_envs.push("GATEPINE_KEY_B".into()),
        |v| v.key_envs.push("GATEPINE_AI_X".into()),
        |v| v.key_envs.push("GATEPINE_KEY_".into()),
        |v| v.key_envs = (0..5).map(|i| format!("GATEPINE_KEY_K{i}")).collect(),
        |v| v.models = vec!["a".into(), "a".into()],
        |v| v.models = vec!["a//b".into()],
        |v| v.models = (0..129).map(|i| i.to_string()).collect(),
        |v| v.rpm = 1_000_001,
        |v| v.max_concurrency = 1_000_001,
    ];
    for (i, mutate) in mutations.iter().enumerate() {
        let mut cfg = config();
        mutate(&mut cfg.policies[0].consumers[0]);
        assert!(validate(&cfg).is_err(), "mutation {i}");
    }
}

#[test]
fn bounded_caller_sets_include_unbound_policies() {
    let mut cfg = config();
    cfg.policies[0].consumers = (0..64).map(|i| caller(&i.to_string())).collect();
    for i in 1..16 {
        let mut policy = cfg.policies[0].clone();
        policy.id = i.to_string();
        cfg.policies.push(policy);
    }
    validate(&cfg).unwrap();
    cfg.policies.push(Policy {
        id: "extra".into(),
        consumers: vec![caller("Z")],
        ..Default::default()
    });
    assert!(validate(&cfg).is_err());
    cfg.policies.truncate(1);
    cfg.policies[0].consumers.push(caller("Z"));
    assert!(validate(&cfg).is_err());
}

#[test]
fn credentials_are_consumed_once_and_ambiguous_values_never_choose_an_owner() {
    let mut p = config().policies.remove(0);
    p.consumers[0].key_envs.push("GATEPINE_KEY_A2".into());
    let keys = Credentials::load(&p, |name| {
        Some(
            if name.ends_with('2') {
                "rotated"
            } else {
                "shared"
            }
            .into(),
        )
    });
    let mut h = HeaderMap::new();
    assert_eq!(keys.identify(&mut h), Err(StatusCode::UNAUTHORIZED));
    h.insert(KEY_HEADER, HeaderValue::from_static("shared"));
    assert_eq!(keys.identify(&mut h), Err(StatusCode::SERVICE_UNAVAILABLE));
    h.append(KEY_HEADER, HeaderValue::from_static("rotated"));
    assert_eq!(keys.identify(&mut h), Err(StatusCode::UNAUTHORIZED));
    h.insert(KEY_HEADER, HeaderValue::from_static("rotated"));
    assert_eq!(keys.identify(&mut h), Ok(0));
    assert!(!h.contains_key(KEY_HEADER));
}

#[test]
fn missing_credential_does_not_disable_another_provisioned_key() {
    let p = config().policies.remove(0);
    let mut h = HeaderMap::new();
    h.insert(KEY_HEADER, HeaderValue::from_static("active"));
    for missing in [
        None,
        Some("".into()),
        Some("a b".into()),
        Some("x".repeat(4097)),
    ] {
        let keys = Credentials::load(&p, |_| missing.clone());
        assert_eq!(keys.identify(&mut h), Err(StatusCode::SERVICE_UNAVAILABLE));
    }
    let keys = Credentials::load(&p, |name| name.ends_with('B').then(|| "active".into()));
    assert_eq!(keys.identify(&mut h), Ok(1));
}

#[test]
fn fixed_window_persists_when_disabled_and_rounds_retry_after_upward() {
    let mut usage = Usage::default();
    let start = Instant::now();
    usage.admit(start, 0).unwrap();
    assert_eq!(
        usage.admit(start + Duration::from_millis(1), 1),
        Err(Denied::Rate(60))
    );
    assert_eq!(
        usage.admit(start + MINUTE - Duration::from_nanos(1), 1),
        Err(Denied::Rate(1))
    );
    usage.admit(start + MINUTE, 1).unwrap();
    assert_eq!(
        (usage.requests, usage.rejected, usage.window_requests),
        (2, 2, 1)
    );
}

#[test]
fn edits_preserve_counters_and_deleted_callers_cannot_recreate_them() {
    let registry = Registry::default();
    let cfg = config();
    let old = &cfg.policies[0];
    registry.reconcile(&cfg);
    registry.admit(old, &old.consumers[0], false).unwrap();
    let mut next = cfg.clone();
    let p = &mut next.policies[0];
    p.consumers[0].key_envs[0] = "GATEPINE_KEY_CHANGED".into();
    p.consumers.reverse();
    registry.reconcile(&next);
    let p = &next.policies[0];
    assert!(matches!(
        registry.admit(p, &p.consumers[1], false),
        Err(Denied::Rate(_))
    ));
    registry.admit(p, &p.consumers[0], false).unwrap();
    assert_eq!(
        registry.snapshot(&next)[1],
        json!({"policy":"auth","consumer":"A","requests":1,"rejected":1,"rpm":1,"windowRequests":1,
            "active":0, "maxConcurrency":0, "tpm":0, "windowTokens":0, "lateUsage":0,
            "concurrencyRejected":0, "tokenRejected":0})
    );
    next.policies[0].consumers.pop();
    registry.reconcile(&next);
    assert!(matches!(
        registry.admit(old, &old.consumers[0], false),
        Err(Denied::Inactive)
    ));
    assert_eq!(registry.snapshot(&next).as_array().unwrap().len(), 1);
}

#[test]
fn live_rate_applies_to_an_admission_racing_publication() {
    let registry = Registry::default();
    let mut cfg = config();
    cfg.policies[0].consumers[0].rpm = 0;
    let p = &cfg.policies[0];
    registry.reconcile(&cfg);
    registry.admit(p, &p.consumers[0], false).unwrap();
    registry.reconcile(&config());
    assert!(matches!(
        registry.admit(p, &p.consumers[0], false),
        Err(Denied::Rate(_))
    ));
    assert_eq!(registry.snapshot(&cfg)[0]["rpm"], 1);
}

#[test]
fn concurrent_attempts_share_exactly_one_budget() {
    let registry = Registry::default();
    let cfg = config();
    let p = &cfg.policies[0];
    registry.reconcile(&cfg);
    std::thread::scope(|s| {
        for _ in 0..16 {
            s.spawn(|| {
                let _ = registry.admit(p, &p.consumers[0], false);
            });
        }
    });
    let metrics = registry.snapshot(&cfg);
    assert_eq!(metrics[0]["requests"], 1);
    assert_eq!(metrics[0]["rejected"], 15);
}

#[test]
fn concurrency_covers_the_whole_body_and_the_same_identity_after_rotation() {
    let registry = Registry::default();
    let mut cfg = config();
    let caller = &mut cfg.policies[0].consumers[0];
    caller.rpm = 0;
    caller.max_concurrency = 1;
    registry.reconcile(&cfg);
    let first = registry
        .admit(&cfg.policies[0], &cfg.policies[0].consumers[0], true)
        .unwrap();
    cfg.policies[0].consumers[0]
        .key_envs
        .push("GATEPINE_KEY_NEW".into());
    registry.reconcile(&cfg);
    let p = &cfg.policies[0];
    assert!(matches!(
        registry.admit(p, &p.consumers[0], false),
        Err(Denied::Rate(1))
    ));
    let second = registry.admit(p, &p.consumers[1], true).unwrap();
    let metrics = registry.snapshot(&cfg);
    assert_eq!(metrics[0]["active"], 1);
    assert_eq!(metrics[1]["active"], 1);
    assert_eq!(metrics[0]["concurrencyRejected"], 1);
    drop(first);
    drop(second);
    assert!(registry.admit(p, &p.consumers[0], true).is_ok());
    assert_eq!(registry.snapshot(&cfg)[0]["active"], 0);
}

#[test]
fn known_usage_limits_future_ai_calls_without_charging_another_window_or_identity() {
    let registry = Registry::default();
    let mut cfg = config();
    let caller = &mut cfg.policies[0].consumers[0];
    caller.rpm = 0;
    caller.tpm = 100;
    registry.reconcile(&cfg);
    let p = &cfg.policies[0];
    let reserve = || registry.admit(p, &p.consumers[0], true);
    let first = reserve().unwrap();
    let second = reserve().unwrap();
    let late = reserve().unwrap();
    let replaced = reserve().unwrap();
    first.finish(Some((50, 10)));
    second.finish(Some((30, 30)));
    assert!(matches!(reserve(), Err(Denied::Rate(_))));
    let metrics = registry.snapshot(&cfg);
    assert_eq!(metrics[0]["windowTokens"], 120);
    assert_eq!(metrics[0]["tokenRejected"], 1);
    // A non-AI route on the same policy shares RPM and concurrency only.
    registry
        .admit(p, &p.consumers[0], false)
        .unwrap()
        .finish(Some((600, 400)));
    assert_eq!(registry.snapshot(&cfg)[0]["windowTokens"], 120);
    late.usage.lock().unwrap().start = Some(Instant::now() - MINUTE);
    reserve().unwrap().finish(None);
    late.finish(Some((99, 99)));
    let metrics = registry.snapshot(&cfg);
    assert_eq!(metrics[0]["windowTokens"], 0);
    assert_eq!(metrics[0]["lateUsage"], 1);
    registry.reconcile(&Config::default());
    registry.reconcile(&cfg);
    replaced.finish(Some((77, 77)));
    assert_eq!(registry.snapshot(&cfg)[0]["windowTokens"], 0);
    assert_eq!(registry.snapshot(&cfg)[0]["active"], 0);
}
