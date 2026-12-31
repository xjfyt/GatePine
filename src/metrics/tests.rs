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
fn logs_keep_the_routed_revision_in_completion_order_across_reuse() {
    let m = Metrics::new();
    let finish = |service: &str, revision: u64| {
        m.record_target_at(
            "orders",
            "GET",
            200,
            Duration::from_millis(1),
            "shared:8080",
            0,
            0,
            service,
            Trace {
                revision,
                ..Trace::default()
            },
        );
    };
    for _ in 0..LOGS {
        finish("green", 4);
    }
    // An older stream finished after a new canary request on the same route.
    finish("blue", 3);
    finish("", 5);
    finish("orders?token=private", 6);
    finish(&"a".repeat(ID_BYTES + 1), 7);
    m.record_target("db", "TCP", 200, Duration::ZERO, "", 0, 0, "primary");
    let snapshot = m.snapshot();
    let logs = snapshot["logs"].as_array().unwrap();
    assert_eq!(logs.len(), LOGS);
    let latest: Vec<_> = logs
        .iter()
        .take(6)
        .map(|row| {
            (
                row["service"].as_str().unwrap(),
                row["revision"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        latest,
        [
            ("primary", 0),
            ("", 7),
            ("", 6),
            ("", 5),
            ("blue", 3),
            ("green", 4)
        ]
    );
    assert!(!snapshot.to_string().contains("private"));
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
        let mut shard = lock(&m.shards[index].0);
        let slot = &mut shard.minutes[1];
        slot.epoch = 121;
        for _ in 0..samples {
            slot.latency.http.observe(Duration::from_millis(ms));
        }
    }
    let merged = m.collect(true);
    assert_eq!(series(&merged.minutes, 121)[59]["p95Ms"], 1.0);
    assert_eq!(series(&merged.minutes, 181)[59]["p95Ms"], 0.0);
}

#[test]
fn live_bytes_cross_minute_and_ring_boundaries_without_replay() {
    let m = Metrics::new();
    let feed = |epoch, bytes_in, bytes_out| {
        m.worker().account(
            epoch * MINUTE_US,
            Traffic {
                bytes_in,
                bytes_out,
                ..Traffic::default()
            },
        );
    };
    feed(119, 5, 7);
    feed(120, 3, 0);
    feed(120, 0, 9);
    let before = series(&m.collect(true).minutes, 120);
    for (position, incoming, outgoing) in [(58, 5, 7), (59, 3, 9)] {
        assert_eq!(before[position]["bytesIn"], incoming);
        assert_eq!(before[position]["bytesOut"], outgoing);
        assert_eq!(before[position]["requests"], 0);
        assert_eq!(before[position]["httpSamples"], 0);
    }
    feed(179, 1, 2);
    let after = series(&m.collect(true).minutes, 179);
    assert_eq!(after[0]["bytesIn"], 3);
    assert_eq!(after[59]["bytesIn"], 1);
    assert_eq!(after[59]["bytesOut"], 2);
    let trace = Trace {
        streamed_in: true,
        streamed_out: true,
        ..Trace::default()
    };
    m.record_target_at(
        "shell",
        "TCP",
        499,
        Duration::from_secs(3_600),
        "",
        9,
        18,
        "db",
        trace,
    );
    let view = m.snapshot();
    assert_eq!(view["requests"], 1);
    assert_eq!(view["errors"], 1);
    assert_eq!(view["bytesIn"], 9);
    assert_eq!(view["bytesOut"], 18);
    assert_eq!(view["services"][0]["bytesIn"], 9);
    assert_eq!(view["routes"][0]["bytesOut"], 18);
    assert_eq!(view["series"][59]["bytesIn"], 0);
    assert_eq!(view["series"][59]["bytesOut"], 0);
    assert_eq!(view["http"]["samples"], 0);
}

#[test]
fn http_extension_methods_and_limit_events_never_create_session_samples() {
    let metrics = Metrics::new();
    for method in ["TLS", "TCP", "UDP"] {
        metrics.record_target_at(
            "web",
            method,
            200,
            Duration::from_millis(1),
            "",
            0,
            0,
            "svc",
            Trace {
                http: true,
                ..Trace::default()
            },
        );
    }
    metrics.record("<limit>", "CONNECT", 503, Duration::ZERO, "", 0, 0);
    metrics.record("<udp-drop>", "UDP", 429, Duration::ZERO, "", 0, 0);
    metrics.record("tcp", "TCP", 200, Duration::from_secs(61), "", 0, 0);
    let view = metrics.snapshot();
    assert_eq!(view["requests"], 6);
    assert_eq!(view["http"]["samples"], 3);
    assert_eq!(view["http"]["avgMs"], 1.0);
    assert_eq!(view["http"]["p95Ms"], 1.0);
    assert_eq!(view["p95Ms"], 61_000.0);
    assert_eq!(view["apis"].as_array().unwrap().len(), 3);
    assert_eq!(view["protocols"][0]["requests"], 4);
    assert!(
        view["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["completed"] == 0)
    );
    let export = metrics.prometheus();
    assert!(export.contains("gatepine_http_request_duration_seconds_count 3\n"));
    assert!(export.contains("gatepine_request_duration_seconds_count 6\n"));
}

#[test]
fn ws_tunnel_preserves_the_handshake_and_accounts_each_direction_once() {
    let metrics = Arc::new(Metrics::new());
    let context = WsContext::new(Arc::clone(&metrics), "stream", "chat");
    metrics.record_target(
        "stream",
        "GET",
        101,
        Duration::from_millis(3),
        "",
        0,
        0,
        "chat",
    );
    let session = context.start();
    session.bytes_in(12);
    session.bytes_out(34);
    let live = metrics.snapshot();
    assert_eq!(live["requests"], 1);
    assert_eq!(live["bytesIn"], 12);
    assert_eq!(live["bytesOut"], 34);
    assert_eq!(live["sessions"][3]["active"], 1);
    assert_eq!(live["services"][0]["bytesIn"], 0);
    drop(session);
    let end = metrics.snapshot();
    assert_eq!(end["sessions"][3]["active"], 0);
    assert_eq!(end["sessions"][3]["completed"], 1);
    assert_eq!(end["bytesIn"], 12);
    assert_eq!(end["bytesOut"], 34);
    for group in ["services", "routes", "apis"] {
        assert_eq!(end[group][0]["bytesIn"], 12);
        assert_eq!(end[group][0]["bytesOut"], 34);
        assert_eq!(end[group][0]["requests"], 1);
    }
    assert_eq!(end["apis"][0]["p95Ms"], 3.0);
    assert_eq!(end["logs"].as_array().unwrap().len(), 1);
    assert_eq!(end["http"]["samples"], 1);
    assert_eq!(end["http"]["p95Ms"], 3.0);
    let export = metrics.prometheus();
    assert!(export.contains("gatepine_session_duration_seconds_count{protocol=\"WebSocket\"} 1\n"));
    assert!(export.contains("gatepine_sessions_active{protocol=\"WebSocket\"} 0\n"));
}

#[test]
fn long_sessions_keep_bounded_percentiles_above_the_http_cutoff() {
    let metrics = Metrics::new();
    {
        let mut guard = metrics.worker();
        let hist = &mut guard.live.sessions[0];
        for seconds in [181; 19].into_iter().chain([700_000]) {
            hist.observe_with(Duration::from_secs(seconds), &live::SESSION_UPPER_US);
        }
    }
    let view = metrics.snapshot();
    assert_eq!(view["sessions"][0]["completed"], 20);
    assert_eq!(view["sessions"][0]["p95Ms"], 300_000.0);
    assert_eq!(view["http"]["samples"], 0);
    let export = metrics.prometheus();
    assert!(
        export.contains(
            "gatepine_session_duration_seconds_bucket{protocol=\"TCP\",le=\"604800\"} 19\n"
        )
    );
    assert!(
        export.contains(
            "gatepine_session_duration_seconds_bucket{protocol=\"TCP\",le=\"+Inf\"} 20\n"
        )
    );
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

#[test]
fn service_changes_preserve_history_and_api_totals_use_real_route_and_method() {
    let m = Metrics::new();
    let empty = m.snapshot();
    assert_eq!(empty["apis"], json!([]));
    assert_eq!(empty["services"], json!([]));
    for (id, method, code, duration) in [
        ("blue", "GET", 200, 5),
        ("green", "GET", 502, 15),
        ("green", "POST", 403, 25),
    ] {
        m.record_target(
            "orders",
            method,
            code,
            Duration::from_millis(duration),
            "api.example:443",
            1,
            10,
            id,
        );
    }
    let v = m.snapshot();
    assert_eq!(v["requests"], 3);
    assert_eq!(
        v["services"],
        json!([
            {"id":"green","requests":2,"errors":2,"bytesIn":2,"bytesOut":20,"p95Ms":25.0},
            {"id":"blue","requests":1,"errors":0,"bytesIn":1,"bytesOut":10,"p95Ms":5.0}
        ])
    );
    assert_eq!(
        v["apis"],
        json!([
            {"route":"orders","method":"GET","requests":2,"errors":1,"bytesIn":2,"bytesOut":20,"p95Ms":15.0},
            {"route":"orders","method":"POST","requests":1,"errors":1,"bytesIn":1,"bytesOut":10,"p95Ms":25.0}
        ])
    );
}

#[test]
fn stream_services_static_routes_and_unmatched_events_stay_separate() {
    let m = Metrics::new();
    for proto in ["TCP", "TLS", "UDP"] {
        m.record_target(
            "forward",
            proto,
            200,
            Duration::from_secs(1),
            "",
            2,
            4,
            "store",
        );
    }
    m.record("site", "HEAD", 403, Duration::ZERO, "", 0, 0);
    m.record("<unmatched>", "GET", 404, Duration::ZERO, "", 0, 0);
    m.record("<limit>", "CONNECT", 503, Duration::ZERO, "", 0, 0);
    m.record_target(
        "invalid?q=secret",
        "GET",
        400,
        Duration::ZERO,
        "",
        0,
        0,
        "https://example.org/private",
    );
    let v = m.snapshot();
    assert_eq!(v["requests"], 7);
    assert_eq!(
        v["apis"],
        json!([
            {"route":"site","method":"HEAD","requests":1,"errors":1,"bytesIn":0,"bytesOut":0,"p95Ms":0.0}
        ])
    );
    assert_eq!(
        v["services"],
        json!([
            {"id":"store","requests":3,"errors":0,"bytesIn":6,"bytesOut":12,"p95Ms":1000.0}
        ])
    );
    assert!(!v.to_string().contains("secret"));
    assert!(!v.to_string().contains("private"));
}

#[test]
fn workers_merge_target_histograms_before_computing_quantiles() {
    let m = Metrics::new();
    thread::scope(|scope| {
        for (count, ms) in [(95, 1), (5, 1000)] {
            let m = &m;
            scope.spawn(move || {
                for _ in 0..count {
                    m.record_target(
                        "entry",
                        "GET",
                        200,
                        Duration::from_millis(ms),
                        "",
                        10,
                        25,
                        "orders",
                    );
                }
            });
        }
    });
    let v = m.snapshot();
    for axis in ["services", "apis"] {
        assert_eq!(v[axis][0]["requests"], 100);
        assert_eq!(v[axis][0]["bytesOut"], 2500);
        assert_eq!(v[axis][0]["p95Ms"], 1.0);
    }
}

#[test]
fn target_budgets_are_global_and_preserve_overflow_counts() {
    let m = Metrics::new();
    thread::scope(|scope| {
        for worker in 0..4 {
            let m = &m;
            scope.spawn(move || {
                for i in 0..600 {
                    let id = format!("endpoint-{worker}-{i}");
                    m.record_target(&id, "GET", 200, Duration::from_millis(5), "", 0, 0, &id);
                }
            });
        }
    });
    let v = m.snapshot();
    assert_eq!(v["services"].as_array().unwrap().len(), 1025);
    assert_eq!(v["services"][0]["id"], OTHER);
    assert_eq!(v["services"][0]["requests"], 2400 - 1024);
    assert_eq!(v["apis"].as_array().unwrap().len(), 2049);
    assert_eq!(v["apis"][0]["route"], OTHER);
    assert_eq!(v["apis"][0]["method"], "*");
    assert_eq!(v["apis"][0]["requests"], 2400 - 2048);
    for row in v["logs"].as_array().unwrap() {
        assert_eq!(row["service"], row["route"]);
        assert!(row["service"].as_str().unwrap().starts_with("endpoint-"));
    }
}

#[test]
fn shared_timing_respects_every_boundary_to_the_nanosecond() {
    let mut h = Histogram::default();
    for (i, limit) in UPPER_US.into_iter().enumerate() {
        let end = Duration::from_micros(limit);
        let at = h.observe(end);
        let after = h.observe(end + Duration::from_nanos(1));
        assert_eq!((at.us, at.bucket), (limit, i));
        assert_eq!((after.us, after.bucket), (limit + 1, i + 1));
    }
    let last = h.observe(Duration::MAX);
    assert_eq!(last.us, u64::MAX);
    assert_eq!(last.bucket, UPPER_US.len());
    assert_eq!(last.ns, Duration::MAX.as_nanos());
}

#[test]
fn frozen_admission_keeps_known_keys_and_collapses_new_labels() {
    let labels = targets::Labels::<2>::default();
    let first = labels.admit("first");
    let last = labels.admit("last");
    thread::scope(|scope| {
        scope.spawn(|| {
            assert!(Arc::ptr_eq(&first, &labels.admit("first")));
            assert!(Arc::ptr_eq(&last, &labels.admit("last")));
            let overflow = labels.admit("third");
            assert_eq!(&*overflow, OTHER);
            assert!(Arc::ptr_eq(&overflow, &labels.admit("fourth")));
        });
    });
}

#[test]
fn recent_hits_and_revisiting_rows_preserve_totals_log_order_and_redaction() {
    let m = Arc::new(Metrics::new());
    let count = LOGS as u64;
    for (route, method, service, status) in [
        ("orders", "GET", "blue", 200),
        ("order", "GET", "blue", 201),
        ("orders", "POST", "blue", 204),
        ("orders", "GET", "green", 403),
    ] {
        for _ in 0..count {
            m.enter().record_target(
                route,
                method,
                status,
                Duration::from_micros(50),
                "api.internal:8080",
                2,
                3,
                service,
            );
        }
        let v = m.snapshot();
        assert_eq!(v["active"], 0);
        assert_eq!(v["logs"][0]["status"], status);
        assert_eq!(v["logs"][LOGS - 1]["route"], route);
    }
    for _ in 0..2 {
        m.record_target(
            "orders/private",
            "POST?private",
            400,
            Duration::ZERO,
            "api.internal:8080/private",
            0,
            0,
            "blue/private",
        );
    }
    let view = m.snapshot();
    assert_eq!(view["routes"][0]["requests"], 3 * count);
    assert_eq!(view["services"][0]["requests"], 3 * count);
    assert_eq!(view["services"][1]["errors"], count);
    assert_eq!(view["apis"].as_array().unwrap().len(), 3);
    assert_eq!(view["apis"][0]["route"], "orders");
    assert_eq!(view["apis"][0]["method"], "GET");
    assert_eq!(view["apis"][0]["requests"], 2 * count);
    assert_eq!(view["apis"][0]["bytesIn"], 4 * count);
    assert_eq!(view["apis"][0]["bytesOut"], 6 * count);
    assert_eq!(view["apis"][0]["p95Ms"], 0.05);
    assert_eq!(view["logs"][0]["route"], UNMATCHED);
    assert_eq!(view["logs"][1]["upstream"], "-");
    assert_eq!(view["logs"][2]["upstream"], "api.internal:8080");
    assert!(!view.to_string().contains("private"));
    assert!(
        m.prometheus()
            .contains(&format!("gatepine_requests_total {}\n", 4 * count + 2))
    );
}
