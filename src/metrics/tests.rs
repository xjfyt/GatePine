use super::*;
use std::thread;

#[test]
fn live_guards_are_send_and_cancellation_releases_them() {
    let m = Arc::new(Metrics::new());
    let guard = m.enter();
    let second = m.enter();
    assert_eq!(m.snapshot()["active"], 2);
    thread::spawn(move || drop(second)).join().unwrap();
    assert_eq!(m.snapshot()["active"], 1);
    drop(guard);
    let snapshot = m.snapshot();
    assert_eq!(snapshot["active"], 0);
    assert_eq!(snapshot["p99Ms"], 0.0);
    assert!(snapshot["logs"].as_array().unwrap().is_empty());
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(snapshot["rssBytes"].as_u64().unwrap() > 0);
}

#[test]
fn time_labels_and_recent_log_bounds() {
    let m = Metrics::new();
    for n in 0..(LOGS + 7) {
        let id = format!("r{n}");
        m.record(
            &id,
            "GET",
            399,
            Duration::from_micros(15),
            "[::1]:8080",
            3,
            4,
        );
    }
    let snapshot = m.snapshot();
    let logs = snapshot["logs"].as_array().unwrap();
    assert_eq!(logs.len(), LOGS);
    assert_eq!(logs.last().unwrap()["route"], "r7");
    assert_eq!(logs[0]["durationMs"], 0.015);
    assert_eq!(logs[0]["upstream"], "[::1]:8080");
    assert_eq!(snapshot["errors"], 0);
    assert_eq!(snapshot["series"].as_array().unwrap().len(), MINUTES);
    DateTime::parse_from_rfc3339(snapshot["startedAt"].as_str().unwrap()).unwrap();
    DateTime::parse_from_rfc3339(logs[0]["time"].as_str().unwrap()).unwrap();
}

#[test]
fn stale_slots_do_not_reappear_in_a_new_window() {
    let mut slots = [Minute::default(); MINUTES];
    slots[0].epoch = 60;
    slots[0].traffic.requests = 9;
    let before = series(&slots, 119);
    assert_eq!(before[0]["requests"], 9);
    assert_eq!(before[1]["requests"], 0);
    let after = series(&slots, 120);
    assert_eq!(after[59]["requests"], 0);
    assert_eq!(after[59]["time"], "1970-01-01T02:00:00.000Z");
}

#[test]
fn percentile_rank_and_overflow_bucket() {
    let mut hist = Histogram::default();
    for _ in 0..95 {
        hist.observe(Duration::from_millis(1));
    }
    for _ in 0..4 {
        hist.observe(Duration::from_micros(1001));
    }
    hist.observe(Duration::from_secs(180));
    assert_eq!(hist.percentile_ms(95), 1.0);
    assert_eq!(hist.percentile_ms(99), 2.5);
    assert_eq!(hist.percentile_ms(100), 180_000.0);
}

#[test]
fn cumulative_histogram_and_redaction() {
    let m = Metrics::new();
    m.record(
        "public",
        "GET",
        200,
        Duration::from_millis(1),
        "backend:443",
        3,
        2,
    );
    m.record(
        "path?secret",
        "GET\nsecret",
        400,
        Duration::from_secs(240),
        "https://host/path?secret",
        8,
        4,
    );
    let export = m.prometheus();
    assert!(export.contains("gatepine_requests_total 2\n"));
    assert!(export.contains("gatepine_errors_total 1\n"));
    assert!(export.contains("gatepine_request_duration_seconds_bucket{le=\"0.001\"} 1\n"));
    assert!(export.contains("gatepine_request_duration_seconds_bucket{le=\"+Inf\"} 2\n"));
    assert!(export.contains("gatepine_request_duration_seconds_count 2\n"));
    assert!(export.contains("gatepine_request_duration_seconds_sum 240.001\n"));
    assert!(export.contains("gatepine_route_requests_total{route=\"public\"} 1\n"));
    assert!(!export.contains("secret"));
    assert!(!export.contains("backend"));
    assert!(!m.snapshot().to_string().contains("secret"));
}

#[test]
fn concurrent_workers_share_one_label_budget() {
    let m = Metrics::new();
    thread::scope(|scope| {
        for i in 0..WORKERS {
            let m = &m;
            scope.spawn(move || {
                for j in 0..ROUTES {
                    m.record(
                        &format!("r{i}-{j}"),
                        "GET",
                        502,
                        Duration::from_micros(200),
                        "",
                        5,
                        1,
                    );
                }
            });
        }
    });
    let snapshot = m.snapshot();
    let requests = (WORKERS * ROUTES) as u64;
    assert_eq!(snapshot["requests"], requests);
    assert_eq!(snapshot["errors"], requests);
    assert_eq!(snapshot["bytesIn"], requests * 5);
    assert_eq!(snapshot["bytesOut"], requests);
    assert_eq!(snapshot["p95Ms"], 0.2);
    assert_eq!(snapshot["logs"].as_array().unwrap().len(), LOGS);
    assert_eq!(snapshot["routes"].as_array().unwrap().len(), ROUTES + 1);
    assert_eq!(snapshot["routes"][0]["id"], OTHER);
    assert_eq!(snapshot["routes"][0]["requests"], requests - ROUTES as u64);
    let sum = snapshot["series"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["requests"].as_u64().unwrap())
        .sum::<u64>();
    assert_eq!(sum, requests);
}

#[test]
fn dashboard_breakdown_and_non_cumulative_latency_cover_all_events() {
    let m = Metrics::new();
    let empty = m.snapshot();
    assert!(empty["cpuPercent"].is_null());
    assert_eq!(empty["rps"], 0.0);
    assert_eq!(empty["avgMs"], 0.0);
    for (method, status, ms) in [
        ("GET", 200, 1),
        ("POST", 308, 1),
        ("TCP", 408, 2),
        ("UDP", 502, 3),
        ("TLS", 101, 125_000),
    ] {
        m.record("entry", method, status, Duration::from_millis(ms), "", 0, 0);
    }
    let view = m.snapshot();
    assert_eq!(
        view["statusCodes"],
        json!({"success":1,"redirect":1,"clientError":1,"serverError":1,"other":1})
    );
    assert_eq!(
        view["protocols"],
        json!([
            {"name":"HTTP","requests":2},{"name":"TCP","requests":1},
            {"name":"UDP","requests":1},{"name":"TLS","requests":1}
        ])
    );
    assert_eq!(view["p50Ms"], 2.5);
    assert_eq!(view["p90Ms"], 125000.0);
    assert_eq!(view["avgMs"], 25001.4);
    let buckets = view["latencyBuckets"].as_array().unwrap();
    assert_eq!(buckets[3], json!({"leMs":1.0,"count":2}));
    assert_eq!(buckets[4], json!({"leMs":2.5,"count":1}));
    assert_eq!(buckets.last().unwrap(), &json!({"leMs":null,"count":1}));
    assert_eq!(
        buckets
            .iter()
            .map(|bucket| bucket["count"].as_u64().unwrap())
            .sum::<u64>(),
        5
    );
}

#[test]
fn minute_percentiles_merge_bucket_counts_across_workers() {
    let m = Metrics::new();
    for (index, samples, ms) in [(0, 95, 1), (1, 5, 800)] {
        let mut shard = lock(&m.shards[index]);
        let slot = &mut shard.minutes[1];
        slot.epoch = 121;
        for _ in 0..samples {
            slot.latency.observe(Duration::from_millis(ms));
        }
    }
    let merged = m.collect(true);
    assert_eq!(series(&merged.minutes, 121)[59]["p95Ms"], 1.0);
    assert_eq!(series(&merged.minutes, 181)[59]["p95Ms"], 0.0);
}

#[test]
fn rate_uses_monotonic_elapsed_during_warmup_then_complete_minutes() {
    let mut slots = [Minute::default(); MINUTES];
    slots[0].epoch = 120;
    slots[0].traffic.requests = 120;
    let now = MINUTE_US * 121 + 20_000_000;
    assert_eq!(
        dashboard::rate(&slots, 20, Duration::from_secs(10), now),
        2.0
    );
    assert_eq!(
        dashboard::rate(&slots, 150, Duration::from_secs(75), now),
        2.0
    );
    assert_eq!(
        dashboard::rate(&slots, 300, Duration::from_secs(80), now),
        2.0
    );
    assert_eq!(
        dashboard::rate(&slots, 300, Duration::from_secs(140), now + MINUTE_US),
        0.0
    );
}

#[test]
fn cpu_is_one_core_relative_and_reuses_short_samples() {
    let mut cpu = dashboard::Cpu::default();
    let now = Instant::now();
    assert_eq!(cpu.update(now, Duration::ZERO), None);
    assert_eq!(
        cpu.update(now + Duration::from_secs(1), Duration::from_millis(1250)),
        Some(125.0)
    );
    assert_eq!(
        cpu.update(
            now + Duration::from_millis(1010),
            Duration::from_millis(1251)
        ),
        Some(125.0)
    );
    assert_eq!(
        cpu.update(now + Duration::from_secs(2), Duration::from_millis(1250)),
        Some(0.0)
    );
}
