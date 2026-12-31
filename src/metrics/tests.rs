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
