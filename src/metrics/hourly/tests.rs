use super::*;
use rusqlite::Connection;
use std::{mem::size_of, path::PathBuf};
use tempfile::TempDir;

const DAY: u64 = 29_000_160; // Whole UTC day in epoch minutes.

struct Harness {
    _temp: TempDir,
    path: PathBuf,
    metrics: Metrics,
    writer: Writer,
    view: ArcSwap<Snapshot>,
}

impl Harness {
    fn new(hours: u16) -> Self {
        assert_eq!(DAY % 1_440, 0);
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("metrics-hourly.db");
        let mut metrics = Metrics::new();
        metrics.started_at_us = (DAY - 2) * MINUTE_US + 1;
        let writer = Writer::new(&metrics, hours);
        let view = ArcSwap::from_pointee(Snapshot {
            status: Status::new(hours),
            data: Arc::from([]),
        });
        Self {
            _temp: temp,
            path,
            metrics,
            writer,
            view,
        }
    }

    fn request(&self, shard: usize, minute: u64, ms: u64) {
        let mut data = lock(&self.metrics.shards[shard].0);
        data.account(
            minute * MINUTE_US,
            Traffic {
                requests: 1,
                errors: u64::from(ms > 30),
                bytes_in: 17,
                bytes_out: 25,
            },
        )
        .latency
        .http
        .observe(Duration::from_millis(ms));
    }

    fn advance(&mut self, minute: u64, final_flush: bool) -> Report {
        self.at(minute, minute, final_flush)
    }

    fn at(&mut self, wall: u64, mono: u64, final_flush: bool) -> Report {
        let now = wall * MINUTE_US;
        let start = self.metrics.started_at_us / MINUTE_US;
        let mono = self.metrics.started + Duration::from_secs(60 * (mono - start));
        self.writer.update(
            &self.path,
            &self.metrics,
            &self.view,
            now,
            mono,
            final_flush,
        );
        self.view.load().report(744, now)
    }
}

#[test]
fn startup_gap_idle_minutes_and_cross_day_histograms_are_distinct() {
    let mut h = Harness::new(3);
    let before = h.advance(DAY - 2, false);
    assert_eq!(before.status.status, "ready");
    assert!(
        before
            .series
            .iter()
            .all(|v| v.state == "missing" && v.summary.is_none())
    );
    h.request(0, DAY - 2, 3);
    h.request(1, DAY - 1, 45);
    let mut data = lock(&h.metrics.shards[2].0);
    data.account(
        (DAY - 1) * MINUTE_US,
        Traffic {
            requests: 1,
            bytes_in: 16,
            ..Traffic::default()
        },
    )
    .latency
    .other
    .observe(Duration::from_secs(120));
    drop(data);
    let report = h.advance(DAY + 1, false);
    let prev = &report.series[1];
    assert_eq!(prev.state, "partial");
    assert_eq!((prev.observed_minutes, prev.complete_minutes), (2, 1));
    let s = prev.summary.unwrap();
    assert_eq!(
        (s.requests, s.errors, s.bytes_in, s.bytes_out),
        (3, 1, 50, 50)
    );
    assert_eq!(
        (s.http_samples, s.http_avg_ms, s.http_p95_ms),
        (2, Some(24.), Some(45.))
    );
    let idle = report.series[2].summary.unwrap();
    assert_eq!(
        (idle.requests, idle.http_samples, idle.http_p95_ms),
        (0, 0, None)
    );
    let complete = h.advance(DAY + 60, false);
    assert_eq!(complete.series[1].state, "complete");
    assert_eq!(complete.series[1].complete_minutes, 60);
    assert!(complete.series[2].summary.is_none());
    let current = h.advance(DAY + 60, true);
    assert_eq!(current.series[2].complete_minutes, 0);
    assert_eq!(current.series[2].observed_minutes, 1);
    assert_eq!(current.status.dropped_minutes, 0);
}

#[test]
fn final_partial_flush_and_same_minute_restart_merge_exactly_once() {
    let mut h = Harness::new(24);
    for i in 1..=3 {
        h.metrics = Metrics::new();
        h.metrics.started_at_us = DAY * MINUTE_US + i;
        h.writer = Writer::new(&h.metrics, 24);
        h.request(0, DAY, 42);
        let saved = h.advance(DAY, true);
        let row = saved.series.last().unwrap();
        assert_eq!((row.observed_minutes, row.complete_minutes), (1, 0));
        assert_eq!(row.summary.unwrap().requests, i);
        assert_eq!(row.summary.unwrap().http_p99_ms, Some(42.));
    }
}

#[test]
fn missed_ring_slots_expire_instead_of_appearing_as_zeroes() {
    let mut h = Harness::new(3);
    h.request(0, DAY - 1, 20);
    h.request(0, DAY + 59, 30);
    let saved = h.advance(DAY + 59, false);
    assert_eq!(saved.status.dropped_minutes, 2);
    assert!(saved.series[1].summary.is_none());
    assert_eq!(saved.series[2].summary.unwrap().requests, 0);
    assert_eq!(saved.series[2].complete_minutes, 59);
    let final_view = h.advance(DAY + 59, true);
    assert_eq!(final_view.series[2].summary.unwrap().requests, 1);
}

#[test]
fn clock_jump_leaves_gaps_and_rollback_never_replays_an_accounted_minute() {
    let mut h = Harness::new(8);
    h.request(0, DAY - 1, 30);
    h.advance(DAY, false);
    let back = h.at(DAY - 1, DAY + 1, false);
    assert_eq!(back.status.status, "degraded");
    let restored = h.at(DAY, DAY + 2, false);
    assert_eq!(restored.series[6].summary.unwrap().requests, 1);
    let jump = h.at(DAY + 180, DAY + 3, false);
    assert_eq!(jump.status.clock_skews, 2);
    assert!(jump.series[5..].iter().all(|v| v.state == "missing"));
}

#[test]
fn busy_storage_keeps_the_last_commit_and_recovers_absolute_hour_totals() {
    let mut h = Harness::new(3);
    h.request(0, DAY - 2, 50);
    let initial = h.advance(DAY - 1, false);
    let busy = Connection::open(&h.path).unwrap();
    busy.execute_batch("BEGIN EXCLUSIVE").unwrap();
    h.request(0, DAY - 1, 20);
    let failed = h.advance(DAY, false);
    assert_eq!(failed.status.status, "degraded");
    assert_eq!(failed.status.updated_at, initial.status.updated_at);
    assert_eq!(failed.series[1].summary.unwrap().requests, 1);
    busy.execute_batch("ROLLBACK").unwrap();
    let fixed = h.advance(DAY + 1, false);
    assert_eq!(fixed.status.status, "ready");
    assert_eq!(fixed.status.write_failures, 1);
    assert_eq!(fixed.series[1].summary.unwrap().requests, 2);
    let retried = h.advance(DAY + 1, false);
    assert_eq!(retried.series[1].summary.unwrap().requests, 2);
}

#[test]
fn data_directory_replacement_does_not_silently_start_another_archive() {
    let mut h = Harness::new(2);
    h.advance(DAY - 1, false);
    let moved = h.path.with_extension("old");
    std::fs::rename(&h.path, &moved).unwrap();
    let failed = h.advance(DAY, false);
    assert_eq!(failed.status.status, "degraded");
    assert!(!h.path.exists());
    let expired = h.advance(DAY + 60, false);
    assert!(expired.status.dropped_minutes >= 1);
    assert!(moved.is_file());
}

#[test]
fn retention_shrink_evicts_expired_rows_and_never_loads_more_than_requested() {
    let mut h = Harness::new(3);
    h.advance(DAY, false);
    h.advance(DAY + 35, false);
    h.metrics = Metrics::new();
    h.metrics.started_at_us = (DAY + 35) * MINUTE_US;
    h.writer = Writer::new(&h.metrics, 1);
    let short = h.advance(DAY + 35, false);
    assert_eq!(short.series.len(), 1);
    assert_eq!(short.series[0].observed_minutes, 35);
    let db = Connection::open(&h.path).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM hours", [], |r| r.get::<_, u64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn normal_hour_rollover_with_one_hour_retention_does_not_count_as_loss() {
    let mut h = Harness::new(1);
    h.request(0, DAY - 2, 20);
    h.request(0, DAY - 1, 40);
    let prev = h.advance(DAY - 1, false);
    assert_eq!(prev.series[0].summary.unwrap().requests, 1);
    let next = h.advance(DAY, false);
    assert_eq!(next.status.dropped_minutes, 0);
    assert!(next.series[0].summary.is_none());
}

#[test]
fn fixed_storage_and_projection_budget() {
    assert!(
        usize::from(MAX_HOURS) * (size_of::<Hour>() + 2 * size_of::<Projection>()) <= 512 * 1024
    );
}

#[tokio::test]
async fn disabled_does_not_create_storage_or_work() {
    let tmp = tempfile::tempdir().unwrap();
    let (reader, job) = start(tmp.path(), Arc::new(Metrics::new()), 0);
    assert!(reader.status().is_none() && job.0.is_none());
    let report = reader.report(24);
    assert_eq!(report.status.status, "disabled");
    assert!(report.series.is_empty());
    job.finish().await;
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[test]
fn late_load_after_a_restart_with_a_rolled_back_clock_preserves_both_hours() {
    let mut h = Harness::new(3);
    h.request(0, DAY - 1, 10);
    h.request(0, DAY, 20);
    h.advance(DAY, true);
    h.metrics = Metrics::new();
    h.metrics.started_at_us = (DAY - 1) * MINUTE_US;
    h.writer = Writer::new(&h.metrics, 3);
    let blocked = h.advance(DAY - 1, false);
    assert_eq!(blocked.status.status, "degraded");
    h.request(0, DAY - 1, 30);
    h.request(0, DAY, 40);
    let recovered = h.advance(DAY, true);
    assert_eq!(recovered.status.status, "ready");
    assert_eq!(recovered.series[1].summary.unwrap().requests, 2);
    assert_eq!(recovered.series[2].summary.unwrap().requests, 2);
    assert_eq!(h.writer.rows.len(), 2);
}

#[test]
fn startup_failure_reports_dropped_minutes_before_database_recovers() {
    let mut h = Harness::new(24);
    std::fs::write(&h.path, b"unavailable").unwrap();
    assert_eq!(h.advance(DAY, false).status.dropped_minutes, 0);
    let outage = h.advance(DAY + 90, false);
    assert_eq!(outage.status.dropped_minutes, 33);
    std::fs::remove_file(&h.path).unwrap();
    let ready = h.advance(DAY + 91, false);
    assert_eq!(
        (ready.status.status, ready.status.dropped_minutes),
        ("ready", 34)
    );
    assert_eq!(
        ready
            .series
            .iter()
            .map(|row| row.observed_minutes)
            .sum::<u32>(),
        59
    );
}

#[tokio::test]
async fn closing_the_signal_channel_finishes_despite_sqlite_contention() {
    let tmp = tempfile::tempdir().unwrap();
    let (reader, job) = start(tmp.path(), Arc::new(Metrics::new()), 24);
    tokio::time::timeout(Duration::from_secs(5), async {
        while reader.status().unwrap().status == "starting" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(reader.status().unwrap().status, "ready");
    let busy = Connection::open(tmp.path().join("metrics-hourly.db")).unwrap();
    busy.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let (signal, done) = job.0.unwrap();
    drop(signal);
    tokio::time::timeout(Duration::from_secs(2), done)
        .await
        .unwrap()
        .unwrap();
    let ending = reader.status().unwrap();
    assert_eq!(ending.status, "degraded");
    assert!(ending.dropped_minutes > 0);
}
